use super::Compact;
use crate::check_interrupt;
use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Docker {
    name: String,
    image: String,
    built: bool,
    container_id: PathBuf,
}

impl Docker {
    pub(super) fn boot(
        args: &Compact,
        context: &Path,
        source: &str,
        scratch: &Path,
    ) -> Result<Self> {
        let nonce = scratch
            .file_name()
            .and_then(|name| name.to_str())
            .context("Scratch identifier")?;
        let mut docker = Self {
            name: nonce.into(),
            image: format!("migration-proof:{nonce}"),
            built: false,
            container_id: scratch.join("container.id"),
        };
        let tar = scratch.join("source.tar");
        capture(
            Command::new("git")
                .args(["--no-replace-objects", "archive", "-o"])
                .arg(&tar)
                .arg(source)
                .arg(context)
                .args(&args.archive),
        )?;
        capture(
            Command::new("tar")
                .arg("-xf")
                .arg(&tar)
                .arg("-C")
                .arg(scratch),
        )?;
        let mut build = Command::new("docker");
        build.args(["build", "--quiet", "--tag", &docker.image]);
        for context in &args.build_context {
            let (name, path) = context
                .split_once('=')
                .context("--build-context must be NAME=PATH")?;
            build
                .arg("--build-context")
                .arg(format!("{name}={}", scratch.join(path).display()));
        }
        run_command(
            build.arg(scratch.join(context)),
            Duration::from_secs(55 * 60),
            true,
        )?;
        docker.built = true;
        let mut run = Command::new("docker");
        run.args([
            "run",
            "--detach",
            "--name",
            &docker.name,
            "--publish",
            "127.0.0.1::5432",
        ]);
        run.arg("--cidfile").arg(&docker.container_id);
        if let Some(tmpfs) = &args.docker_tmpfs {
            run.args(["--tmpfs", tmpfs]);
        }
        for var in &args.docker_env {
            run.args(["--env", var]);
        }
        capture(run.args([
            &docker.image,
            "-c",
            "fsync=off",
            "-c",
            "synchronous_commit=off",
        ]))?;
        let user = args
            .postgres_user
            .as_deref()
            .context("--postgres-user required for Docker")?;
        for _ in 0..30 {
            if capture(docker.command("pg_isready", user).args([
                "-h",
                "127.0.0.1",
                "-d",
                "postgres",
                "-q",
            ]))
            .is_ok()
            {
                return Ok(docker);
            }
            check_interrupt()?;
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Ok(logs) = capture(Command::new("docker").args(["logs", &docker.name])) {
            eprintln!("{logs}");
        }
        bail!("Historical PostgreSQL never became ready");
    }

    pub(super) fn admin_url(&self, args: &Compact) -> Result<String> {
        let port = capture(Command::new("docker").args(["port", &self.name, "5432/tcp"]))?;
        let port = port
            .trim()
            .strip_prefix("127.0.0.1:")
            .context("Historical PostgreSQL must publish a loopback port")?
            .parse::<u16>()?;
        let user = args
            .postgres_user
            .as_deref()
            .context("--postgres-user required for Docker")?;
        let password = args
            .docker_env
            .iter()
            .find_map(|var| var.strip_prefix("POSTGRES_PASSWORD="))
            .context("POSTGRES_PASSWORD must be specified for the scratch cluster")?;
        ensure!(
            [user, password].into_iter().all(|value| !value.is_empty()
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))),
            "Use alphanumeric scratch credentials (underscores and hyphens allowed)"
        );
        Ok(format!(
            "postgresql://{user}:{password}@127.0.0.1:{port}/postgres?sslmode=disable"
        ))
    }

    pub(super) fn command(&self, program: &str, user: &str) -> Command {
        let mut command = Command::new("docker");
        command.args(["exec", "-i", &self.name, program, "-U", user]);
        command
    }
}

impl Drop for Docker {
    fn drop(&mut self) {
        let cleanup = |args: &[&str]| {
            let _ = run_command(
                Command::new("docker").args(args).stderr(Stdio::null()),
                Duration::from_secs(4),
                false,
            );
        };
        if let Ok(content) = fs::read_to_string(&self.container_id) {
            let id = content.trim_end();
            if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
                cleanup(&["rm", "-f", "-v", id]);
            }
        }
        if self.built {
            cleanup(&["image", "rm", &self.image]);
        }
    }
}

pub(super) fn capture(command: &mut Command) -> Result<String> {
    run_command(command, Duration::from_secs(120), true)
}

fn run_command(command: &mut Command, timeout: Duration, interruptible: bool) -> Result<String> {
    if interruptible {
        check_interrupt()?;
    }
    let mut data = tempfile::tempfile()?;
    let program = command.get_program().to_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(data.try_clone()?)
        .spawn()
        .with_context(|| format!("Running {}", program.to_string_lossy()))?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "{} exited with {status}",
                program.to_string_lossy()
            );
            use std::io::Seek;
            data.rewind()?;
            let mut result = String::new();
            data.take(128 * 1024 * 1024 + 1)
                .read_to_string(&mut result)?;
            ensure!(
                result.len() <= 128 * 1024 * 1024,
                "Command output exceeded 128 MiB"
            );
            return Ok(result);
        }
        if (interruptible && check_interrupt().is_err()) || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            check_interrupt()?;
            bail!("{} timed out", program.to_string_lossy());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
