use std::{
    env,
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use percent_encoding::percent_decode_str;
use regex::Regex;
use rustix::process::{Pid, Signal, kill_process};
use tempfile::NamedTempFile;
use url::Url;

#[derive(Parser)]
#[command(about = "Filter and transactionally replay a PostgreSQL archive")]
struct Cli {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Run pg_restore --list and omit entries matching a regular expression.
    Prepare {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        exclude: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Replay a trusted archive and caller SQL on the URL in PGDATABASE.
    Restore {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        list: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        before_sql: String,
        #[arg(long, allow_hyphen_values = true)]
        after_sql: String,
        /// Abort pg_restore and psql when stdin closes or fails to read.
        #[arg(long)]
        abort_on_stdin_eof: bool,
    },
}

fn pg_restore() -> Command {
    let mut command = Command::new("pg_restore");
    command.stdin(Stdio::null()).env_remove("PGDATABASE");
    command
}

const PSQL_TERM_GRACE: Duration = Duration::from_secs(2);

enum ChildState {
    Running(Child),
    Exited(ExitStatus),
}

struct ManagedChild(Mutex<ChildState>);

impl ManagedChild {
    fn new(child: Child) -> Self {
        Self(Mutex::new(ChildState::Running(child)))
    }

    fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *state {
            ChildState::Running(child) => match child.try_wait()? {
                Some(status) => {
                    *state = ChildState::Exited(status);
                    Ok(Some(status))
                }
                None => Ok(None),
            },
            ChildState::Exited(status) => Ok(Some(*status)),
        }
    }

    fn wait_for(&self, duration: Duration) -> io::Result<Option<ExitStatus>> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            let Some(remaining) = duration.checked_sub(start.elapsed()) else {
                return Ok(None);
            };
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    fn wait(&self) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    // Check exit status and send the signal under the same lock so the child PID is never
    // signaled after wait/try_wait has reaped it.
    fn signal(&self, signal: Signal) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let ChildState::Running(child) = &mut *state {
            if let Some(status) = child.try_wait()? {
                *state = ChildState::Exited(status);
                return Ok(());
            }
            if let Err(error) = kill_process(Pid::from_child(child), signal)
                && error != rustix::io::Errno::SRCH
            {
                return Err(error.into());
            }
        }
        Ok(())
    }
}

fn ensure_not_aborted(aborted: &AtomicBool) -> Result<()> {
    ensure!(
        !aborted.load(Ordering::SeqCst),
        "atomic restore aborted because stdin closed"
    );
    Ok(())
}

fn abort_children(restore: &ManagedChild, psql: &ManagedChild, grace: Duration) {
    let _ = restore.signal(Signal::KILL);
    let _ = psql.signal(Signal::TERM);
    if psql.wait_for(grace).ok().flatten().is_none() {
        let _ = psql.signal(Signal::KILL);
    }
}

fn spawn_stdin_watcher(
    restore: Arc<ManagedChild>,
    psql: Arc<ManagedChild>,
    aborted: Arc<AtomicBool>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("stdin-watcher".to_owned())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buffer = [0u8; 256];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            aborted.store(true, Ordering::SeqCst);
            abort_children(&restore, &psql, PSQL_TERM_GRACE);
        })
        .map(|_| ())
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn prepare(archive: PathBuf, exclude: &str, output: PathBuf) -> Result<()> {
    let regex = Regex::new(exclude).context("invalid TOC exclusion pattern")?;
    let archive = archive.canonicalize().context("open PostgreSQL archive")?;
    let directory = output.parent().filter(|part| !part.as_os_str().is_empty());
    let mut file = NamedTempFile::new_in(directory.unwrap_or_else(|| std::path::Path::new(".")))?;
    let mut child = pg_restore()
        .arg("--list")
        .arg(archive)
        .stdout(Stdio::piped())
        .spawn()
        .context("start pg_restore --list")?;
    let lines = BufReader::new(child.stdout.take().context("read pg_restore TOC")?);
    let write_result = (|| -> Result<()> {
        let mut retained = 0;
        for line in lines.lines() {
            let line = line.context("read archive TOC line")?;
            if !regex.is_match(&line) {
                writeln!(file, "{line}")?;
                if !line.trim().is_empty() && !line.starts_with(';') {
                    retained += 1;
                }
            }
        }
        ensure!(retained > 0, "archive TOC has no retained entries");
        writeln!(file)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        stop(&mut child);
        return Err(error);
    }
    let status = child.wait().context("observe pg_restore --list status")?;
    ensure!(status.success(), "pg_restore --list failed ({status})");
    file.persist(output).context("write restore list")?;
    Ok(())
}

struct Connection {
    url: Url,
    password: Option<String>,
    secrets: Vec<String>,
}

fn connection(database: &str) -> Result<Connection> {
    let mut url =
        Url::parse(database).map_err(|_| anyhow::anyhow!("PGDATABASE must be a PostgreSQL URL"))?;
    ensure!(
        matches!(url.scheme(), "postgres" | "postgresql") && url.fragment().is_none(),
        "PGDATABASE must be a PostgreSQL URL"
    );
    let mut secrets = vec![database.to_owned()];
    let mut password = None;
    let mut add_password = |raw: &str| -> Result<()> {
        let decoded = percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| anyhow::anyhow!("invalid UTF-8 in the PostgreSQL password"))?
            .into_owned();
        if !decoded.is_empty() {
            secrets.push(raw.to_owned());
            secrets.push(decoded.clone());
        }
        password = Some(decoded);
        Ok(())
    };
    if let Some(raw) = url.password() {
        add_password(raw)?;
        url.set_password(None)
            .map_err(|()| anyhow::anyhow!("invalid PostgreSQL authority"))?;
    }
    if let Some(query) = url.query() {
        let mut options = Vec::new();
        for option in query.split('&') {
            if let Some((key, value)) = option.split_once('=')
                && percent_decode_str(key).eq(b"password".iter().copied())
            {
                add_password(value)?;
                continue;
            }
            options.push(option);
        }
        let options = options.join("&");
        url.set_query((!options.is_empty()).then_some(&options));
    }
    if let Ok(value) = env::var("PGPASSWORD")
        && !value.is_empty()
    {
        secrets.push(value);
    }
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    secrets.dedup();
    Ok(Connection {
        url,
        password,
        secrets,
    })
}

fn print_diagnostics(file: File, secrets: &[String]) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut file = file;
    file.seek(SeekFrom::Start(0))?;
    const LIMIT: usize = 2048;
    let lookahead = secrets.iter().map(String::len).max().unwrap_or(0);
    let mut bytes = Vec::new();
    file.take((LIMIT + lookahead) as u64)
        .read_to_end(&mut bytes)?;
    let text = diagnostic_prefix(&bytes, LIMIT, secrets);
    if !text.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&text));
    }
    Ok(())
}

fn diagnostic_prefix(bytes: &[u8], limit: usize, secrets: &[String]) -> Vec<u8> {
    let boundary = bytes.len().min(limit);
    let mut output = Vec::with_capacity(boundary);
    let mut offset = 0;
    while offset < boundary {
        let matched = secrets
            .iter()
            .filter(|secret| !secret.is_empty())
            .map(String::as_bytes)
            .find(|secret| bytes[offset..].starts_with(secret));
        if let Some(secret) = matched {
            output.extend_from_slice(b"***");
            offset += secret.len();
        } else {
            output.push(bytes[offset]);
            offset += 1;
        }
    }
    output
}

/// Entries sent before reading results. Bounds the unread results so neither side blocks.
const BATCH_ENTRIES: usize = 200;

fn restrict_key() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .context("generate the psql restriction key")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Forwards a pg_restore script, sending everything except table data in psql pipelines, so
/// that a distant server costs a round trip per batch instead of one per statement.
fn replay(
    mut script: impl BufRead,
    output: &mut impl Write,
    key: &str,
    aborted: &AtomicBool,
) -> Result<()> {
    let mut line = Vec::new();
    let mut after_comment_marker = false;
    let mut pipelined = None;
    while next_line(&mut script, &mut line)? {
        ensure_not_aborted(aborted)?;
        if after_comment_marker {
            let schema_entry = line.starts_with(b"-- Name: ");
            let batch_ends = line.starts_with(b"-- Data for Name: ")
                || line.starts_with(b"-- PostgreSQL database dump complete")
                || (schema_entry && pipelined == Some(BATCH_ENTRIES));
            if batch_ends && pipelined.take().is_some() {
                // psql exits successfully after a pipelined error; this statement then fails.
                write!(
                    output,
                    "\\unrestrict {key}\n\\endpipeline\n\\restrict {key}\nSELECT 1;\n"
                )?;
            }
            if schema_entry {
                if pipelined.is_none() {
                    write!(
                        output,
                        "\\unrestrict {key}\n\\startpipeline\n\\restrict {key}\n"
                    )?;
                }
                pipelined = Some(pipelined.unwrap_or(0) + 1);
            }
        }
        if line.starts_with(b"COPY ") && line.ends_with(b" FROM stdin;\n") {
            forward_table_data(&mut script, output, &mut line, aborted)?;
            after_comment_marker = false;
            continue;
        }
        after_comment_marker = line == b"--\n";
        output.write_all(&line)?;
    }
    Ok(())
}

/// Forwards one COPY, or nothing when the table is empty.
fn forward_table_data(
    script: &mut impl BufRead,
    output: &mut impl Write,
    line: &mut Vec<u8>,
    aborted: &AtomicBool,
) -> Result<()> {
    let copy = line.clone();
    ensure!(
        next_line(script, line)?,
        "pg_restore ended inside table data"
    );
    ensure_not_aborted(aborted)?;
    if line == b"\\.\n" {
        return Ok(());
    }
    output.write_all(&copy)?;
    while line != b"\\.\n" {
        ensure_not_aborted(aborted)?;
        output.write_all(line)?;
        ensure!(
            next_line(script, line)?,
            "pg_restore ended inside table data"
        );
    }
    ensure_not_aborted(aborted)?;
    output.write_all(line)?;
    Ok(())
}

fn next_line(script: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool> {
    line.clear();
    Ok(script
        .read_until(b'\n', line)
        .context("read pg_restore output")?
        > 0)
}

fn restore(
    archive: PathBuf,
    list: PathBuf,
    before: &str,
    after: &str,
    abort_on_stdin_eof: bool,
) -> Result<()> {
    let database = env::var("PGDATABASE").context("PGDATABASE must specify the target URL")?;
    let connection = connection(&database)?;
    let archive = archive.canonicalize().context("open PostgreSQL archive")?;
    let list = list.canonicalize().context("open archive restore list")?;
    let restore_log = tempfile::tempfile().context("open pg_restore diagnostic stream")?;
    let psql_log = tempfile::tempfile().context("open psql diagnostic stream")?;
    let psql_stderr = psql_log.try_clone()?;
    let key = restrict_key()?;
    let mut restore = pg_restore()
        .arg(format!("--restrict-key={key}"))
        .args([
            "--no-owner",
            "--no-subscriptions",
            "--file",
            "-",
            "--use-list",
        ])
        .arg(list)
        .arg(archive)
        .stdout(Stdio::piped())
        .stderr(restore_log.try_clone()?)
        .spawn()
        .context("start pg_restore")?;
    let mut psql_command = Command::new("psql");
    psql_command
        .args([
            "-X",
            "-w",
            "-v",
            "ON_ERROR_STOP=1",
            "--file",
            "-",
            "--dbname",
        ])
        .arg(connection.url.as_str())
        .env_remove("PGDATABASE")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(psql_stderr);
    if let Some(password) = connection.password {
        psql_command.env("PGPASSWORD", password);
    }
    let mut psql = match psql_command.spawn() {
        Ok(child) => child,
        Err(error) => {
            stop(&mut restore);
            return Err(error).context("start psql");
        }
    };
    let restore_stdout = restore.stdout.take();
    let psql_stdin = psql.stdin.take();
    let restore = Arc::new(ManagedChild::new(restore));
    let psql = Arc::new(ManagedChild::new(psql));
    let aborted = Arc::new(AtomicBool::new(false));
    if abort_on_stdin_eof
        && let Err(error) = spawn_stdin_watcher(
            Arc::clone(&restore),
            Arc::clone(&psql),
            Arc::clone(&aborted),
        )
    {
        abort_children(&restore, &psql, PSQL_TERM_GRACE);
        let _ = restore.wait();
        let _ = psql.wait();
        return Err(error).context("start stdin watcher");
    }

    let write = (|| -> Result<ExitStatus> {
        let mut input = BufWriter::new(psql_stdin.context("open psql input")?);
        let dump = BufReader::new(restore_stdout.context("open pg_restore output")?);
        ensure_not_aborted(&aborted)?;
        writeln!(input, "BEGIN;\n{before}").context("send pre-restore SQL")?;
        replay(dump, &mut input, &key, &aborted).context("stream pg_restore output to psql")?;
        ensure_not_aborted(&aborted)?;
        let status = restore.wait().context("observe pg_restore status")?;
        ensure_not_aborted(&aborted)?;
        // When the producer fails or is interrupted the stream ends without a COMMIT.
        if status.success() {
            writeln!(input, "\n{after}\nCOMMIT;").context("send post-restore SQL")?;
        }
        input.flush().context("send SQL to psql")?;
        ensure_not_aborted(&aborted)?;
        Ok(status)
    })();
    if write.is_err() {
        let _ = restore.signal(Signal::KILL);
        let _ = restore.wait();
    }
    let psql_status = psql.wait().context("observe psql status")?;
    print_diagnostics(restore_log, &connection.secrets)?;
    print_diagnostics(psql_log, &connection.secrets)?;
    match write {
        Ok(restore_status) if restore_status.success() && psql_status.success() => Ok(()),
        Ok(restore_status) if aborted.load(Ordering::SeqCst) => {
            bail!(
                "atomic restore aborted because stdin closed (pg_restore: {restore_status}, psql: {psql_status})"
            )
        }
        Ok(restore_status) => {
            bail!("atomic restore failed (pg_restore: {restore_status}, psql: {psql_status})")
        }
        Err(error) => {
            Err(error).with_context(|| format!("atomic restore failed (psql: {psql_status})"))
        }
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Operation::Prepare {
            archive,
            exclude,
            output,
        } => prepare(archive, &exclude, output),
        Operation::Restore {
            archive,
            list,
            before_sql,
            after_sql,
            abort_on_stdin_eof,
        } => restore(archive, list, &before_sql, &after_sql, abort_on_stdin_eof),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::{BATCH_ENTRIES, diagnostic_prefix, replay};

    fn replayed(script: &str) -> String {
        let mut output = Vec::new();
        replay(script.as_bytes(), &mut output, "k", &AtomicBool::new(false)).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn table_data_stays_outside_pipelines_and_is_never_read_as_an_entry() {
        let script = "--\n-- Name: t; Type: TABLE; Schema: app; Owner: -\n--\nCREATE TABLE app.t (a text);\n\
                      --\n-- Data for Name: t; Type: TABLE DATA; Schema: app; Owner: -\n--\n\
                      COPY app.t (a) FROM stdin;\n--\n-- Name: member text\n\\.\n\
                      COPY app.empty (a) FROM stdin;\n\\.\n";
        let output = replayed(script);
        assert_eq!(output.matches("\\startpipeline").count(), 1);
        assert!(output.contains("SELECT 1;\n-- Data for Name: t;"));
        assert!(output.ends_with("COPY app.t (a) FROM stdin;\n--\n-- Name: member text\n\\.\n"));
    }

    #[test]
    fn every_full_batch_is_checked_before_the_next_one() {
        let entry = "--\n-- Name: i; Type: INDEX; Schema: app; Owner: -\n--\nSELECT 2;\n";
        let script =
            entry.repeat(BATCH_ENTRIES + 1) + "--\n-- PostgreSQL database dump complete\n--\n";
        let output = replayed(&script);
        assert_eq!(output.matches("\\startpipeline").count(), 2);
        assert_eq!(
            output
                .matches("\\endpipeline\n\\restrict k\nSELECT 1;")
                .count(),
            2
        );
    }

    #[test]
    fn truncated_table_data_is_refused() {
        let script = "COPY app.t (a) FROM stdin;\nrow\n";
        assert!(
            replay(
                script.as_bytes(),
                &mut Vec::new(),
                "k",
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }

    #[test]
    fn diagnostic_redaction_retains_the_original_display_boundary() {
        let secrets = vec!["fictional-password".to_owned(), "another-secret".to_owned()];
        let input = b"fictional-password: another-secret: avoid exposing later bytes";
        assert_eq!(diagnostic_prefix(input, 25, &secrets), b"***: ***");
        assert_eq!(diagnostic_prefix(input, 20, &secrets), b"***: ");
    }

    #[test]
    fn diagnostic_redaction_omits_incomplete_matches_beyond_the_display_boundary() {
        let secrets = vec!["fictional-password".to_owned()];
        let input = b"fictional-password: detail: fictional-pass";
        assert_eq!(diagnostic_prefix(input, 24, &secrets), b"***: deta");
    }
}
