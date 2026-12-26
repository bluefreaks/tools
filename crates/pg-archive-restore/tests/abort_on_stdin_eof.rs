use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    bin_dir: PathBuf,
    archive: PathBuf,
    list: PathBuf,
    sql_log: PathBuf,
    ready_marker: PathBuf,
    term_marker: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let archive = dir.path().join("snapshot.dump");
        let list = dir.path().join("restore.list");
        fs::write(&archive, b"").unwrap();
        fs::write(&list, b"").unwrap();
        Self {
            sql_log: dir.path().join("psql.sql"),
            ready_marker: dir.path().join("psql.ready"),
            term_marker: dir.path().join("psql.term"),
            _dir: dir,
            bin_dir,
            archive,
            list,
        }
    }

    fn write_script(&self, name: &str, body: &str) {
        let path = self.bin_dir.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(body.as_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, abort_on_stdin_eof: bool, stdin: Stdio) -> Command {
        let mut paths = vec![self.bin_dir.clone()];
        if let Some(existing) = env::var_os("PATH") {
            paths.extend(env::split_paths(&existing));
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_pg-archive-restore"));
        command
            .args(["restore", "--archive"])
            .arg(&self.archive)
            .arg("--list")
            .arg(&self.list)
            .args([
                "--before-sql",
                "SET LOCAL lock_timeout = 1000;",
                "--after-sql",
                "SELECT 1; -- after-sql",
            ])
            .env("PATH", env::join_paths(paths).unwrap())
            .env("PGDATABASE", "postgres://localhost/testdb")
            .env("SQL_LOG", &self.sql_log)
            .env("READY_MARKER", &self.ready_marker)
            .env("TERM_MARKER", &self.term_marker)
            .stdin(stdin)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if abort_on_stdin_eof {
            command.arg("--abort-on-stdin-eof");
        }
        command
    }

    fn sql(&self) -> String {
        fs::read_to_string(&self.sql_log).unwrap_or_default()
    }
}

fn slow_pg_restore_script() -> &'static str {
    // Emit more than BufWriter's 8 KiB buffer so BEGIN; reaches fake psql before sleep.
    "#!/bin/sh\n\
     printf '%s\\n' '--' '-- Name: t; Type: TABLE; Schema: app; Owner: -' '--' 'CREATE TABLE app.t (a text);'\n\
     i=0\n\
     while [ \"$i\" -lt 300 ]; do\n\
       printf -- '-- padding line %04d 0123456789012345678901234567890123456789\\n' \"$i\"\n\
       i=$((i + 1))\n\
     done\n\
     exec sleep 30\n"
}

fn complete_pg_restore_script() -> &'static str {
    "#!/bin/sh\n\
     printf '%s\\n' '--' '-- Name: t; Type: TABLE; Schema: app; Owner: -' '--' 'CREATE TABLE app.t (a text);' '--' '-- PostgreSQL database dump complete' '--'\n"
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> (ExitStatus, String) {
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out waiting for pg-archive-restore to exit");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        std::io::Read::read_to_string(&mut pipe, &mut stderr).unwrap();
    }
    (status, stderr)
}

#[test]
fn aborts_with_sigterm_when_stdin_closes_mid_restore() {
    let fixture = Fixture::new();
    fixture.write_script("pg_restore", slow_pg_restore_script());
    fixture.write_script(
        "psql",
        "#!/bin/sh\n\
         on_term() {\n\
           printf 'SIGTERM\\n' > \"$TERM_MARKER\"\n\
           [ -n \"${sleep_pid:-}\" ] && kill \"$sleep_pid\" 2>/dev/null || true\n\
           [ -n \"${cat_pid:-}\" ] && kill \"$cat_pid\" 2>/dev/null || true\n\
           exit 143\n\
         }\n\
         trap on_term TERM\n\
         IFS= read -r first\n\
         printf '%s\\n' \"$first\" > \"$SQL_LOG\"\n\
         touch \"$READY_MARKER\"\n\
         cat >> \"$SQL_LOG\" &\n\
         cat_pid=$!\n\
         sleep 30 &\n\
         sleep_pid=$!\n\
         wait \"$sleep_pid\"\n",
    );

    let mut child = fixture.command(true, Stdio::piped()).spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    wait_for_file(&fixture.ready_marker, Duration::from_secs(5));

    let started = Instant::now();
    drop(stdin);
    let (status, stderr) = wait_for_exit(&mut child, Duration::from_secs(10));

    assert!(!status.success(), "expected non-zero exit; stderr={stderr}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "expected prompt abort, took {:?}",
        started.elapsed()
    );
    assert!(
        fixture.term_marker.exists(),
        "expected fake psql to receive SIGTERM; stderr={stderr}"
    );
    let sql = fixture.sql();
    assert!(sql.contains("BEGIN;"), "expected BEGIN; in {sql:?}");
    assert!(!sql.contains("COMMIT;"), "unexpected COMMIT; in {sql:?}");
}

#[test]
fn falls_back_to_sigkill_when_psql_ignores_sigterm() {
    let fixture = Fixture::new();
    fixture.write_script("pg_restore", slow_pg_restore_script());
    fixture.write_script(
        "psql",
        "#!/bin/sh\n\
         trap '' TERM\n\
         IFS= read -r first\n\
         printf '%s\\n' \"$first\" > \"$SQL_LOG\"\n\
         touch \"$READY_MARKER\"\n\
         while IFS= read -r line; do\n\
           printf '%s\\n' \"$line\" >> \"$SQL_LOG\"\n\
         done\n\
         exec sleep 30\n",
    );

    let mut child = fixture.command(true, Stdio::piped()).spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    wait_for_file(&fixture.ready_marker, Duration::from_secs(5));

    let started = Instant::now();
    drop(stdin);
    let (status, stderr) = wait_for_exit(&mut child, Duration::from_secs(15));
    let elapsed = started.elapsed();

    assert!(!status.success(), "expected non-zero exit; stderr={stderr}");
    assert!(
        elapsed >= Duration::from_millis(1500) && elapsed < Duration::from_secs(10),
        "expected SIGKILL fallback after grace period, took {elapsed:?}; stderr={stderr}"
    );
    assert!(
        stderr.contains("signal: 9"),
        "expected psql to be killed with SIGKILL; stderr={stderr}"
    );
    let sql = fixture.sql();
    assert!(sql.contains("BEGIN;"), "expected BEGIN; in {sql:?}");
    assert!(!sql.contains("COMMIT;"), "unexpected COMMIT; in {sql:?}");
}

#[test]
fn succeeds_with_null_stdin_without_abort_flag() {
    let fixture = Fixture::new();
    fixture.write_script("pg_restore", complete_pg_restore_script());
    fixture.write_script("psql", "#!/bin/sh\nexec cat > \"$SQL_LOG\"\n");

    let mut child = fixture.command(false, Stdio::null()).spawn().unwrap();
    let (status, stderr) = wait_for_exit(&mut child, Duration::from_secs(10));

    assert!(status.success(), "expected success; stderr={stderr}");
    let sql = fixture.sql();
    assert!(sql.contains("CREATE TABLE app.t (a text);"), "sql={sql:?}");
    assert!(sql.contains("SELECT 1; -- after-sql"), "sql={sql:?}");
    assert!(sql.contains("COMMIT;"), "expected COMMIT; in {sql:?}");
}

#[test]
fn succeeds_and_exits_promptly_with_open_stdin_and_abort_flag() {
    let fixture = Fixture::new();
    fixture.write_script("pg_restore", complete_pg_restore_script());
    fixture.write_script("psql", "#!/bin/sh\nexec cat > \"$SQL_LOG\"\n");

    let mut child = fixture.command(true, Stdio::piped()).spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let (status, stderr) = wait_for_exit(&mut child, Duration::from_secs(10));
    drop(stdin);

    assert!(status.success(), "expected success; stderr={stderr}");
    let sql = fixture.sql();
    assert!(sql.contains("CREATE TABLE app.t (a text);"), "sql={sql:?}");
    assert!(sql.contains("SELECT 1; -- after-sql"), "sql={sql:?}");
    assert!(sql.contains("COMMIT;"), "expected COMMIT; in {sql:?}");
}
