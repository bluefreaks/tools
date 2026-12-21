use std::{
    env,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use percent_encoding::percent_decode_str;
use regex::Regex;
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
    },
}

fn pg_restore() -> Command {
    let mut command = Command::new("pg_restore");
    command.stdin(Stdio::null()).env_remove("PGDATABASE");
    command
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
    use std::io::{Read, Seek, SeekFrom};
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

fn restore(archive: PathBuf, list: PathBuf, before: &str, after: &str) -> Result<()> {
    let database = env::var("PGDATABASE").context("PGDATABASE must specify the target URL")?;
    let connection = connection(&database)?;
    let archive = archive.canonicalize().context("open PostgreSQL archive")?;
    let list = list.canonicalize().context("open archive restore list")?;
    let restore_log = tempfile::tempfile().context("open pg_restore diagnostic stream")?;
    let psql_log = tempfile::tempfile().context("open psql diagnostic stream")?;
    let psql_stderr = psql_log.try_clone()?;
    let mut restore = pg_restore()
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

    let write = (|| -> Result<ExitStatus> {
        let mut input = psql.stdin.take().context("open psql input")?;
        let mut dump = restore.stdout.take().context("open pg_restore output")?;
        writeln!(input, "BEGIN;\n{before}").context("send pre-restore SQL")?;
        io::copy(&mut dump, &mut input).context("stream pg_restore output to psql")?;
        let status = restore.wait().context("observe pg_restore status")?;
        // When the producer fails or is interrupted the stream ends without a COMMIT.
        if status.success() {
            writeln!(input, "\n{after}\nCOMMIT;").context("send post-restore SQL")?;
        }
        Ok(status)
    })();
    if write.is_err() {
        stop(&mut restore);
    }
    let psql_status = psql.wait().context("observe psql status")?;
    print_diagnostics(restore_log, &connection.secrets)?;
    print_diagnostics(psql_log, &connection.secrets)?;
    match write {
        Ok(restore_status) if restore_status.success() && psql_status.success() => Ok(()),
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
        } => restore(archive, list, &before_sql, &after_sql),
    }
}

#[cfg(test)]
mod tests {
    use super::diagnostic_prefix;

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
