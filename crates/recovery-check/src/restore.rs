use std::{
    env,
    fs::File,
    path::PathBuf,
    process::{self, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use tempfile::TempDir;

#[derive(Args)]
pub struct Restore {
    #[arg(long)]
    container: String,
    #[arg(long)]
    admin: String,
    #[arg(long)]
    owner: String,
    #[arg(long)]
    source_template: String,
    #[arg(long)]
    migration_program: String,
    #[arg(long)]
    migration_file: PathBuf,
    #[arg(long)]
    migration_url_env: String,
    #[arg(long)]
    fingerprints: PathBuf,
    #[arg(long)]
    assertions: PathBuf,
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn valid_identifier(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 63
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

impl Restore {
    fn postgres(&self, executable: &str, args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        command.args([
            "exec",
            "-i",
            &self.container,
            "timeout",
            "-k",
            "5",
            "120",
            executable,
        ]);
        command.args(args);
        command
    }

    fn psql(&self, database: &str) -> Command {
        self.postgres(
            "psql",
            &[
                "-XqAt",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                &self.admin,
                "-d",
                database,
            ],
        )
    }

    fn migrate(&self, database: &str, url: &str, restore: bool) -> Result<()> {
        let mut command = Command::new(&self.migration_program);
        command.arg(&self.migration_file);
        command.env_remove("RESTORE_CHECK_DATABASE_URL");
        command.env(&self.migration_url_env, url.replace("{database}", database));
        if restore {
            command.arg("--restore");
        }
        run(&mut command, "database migrations")
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            [&self.admin, &self.owner, &self.source_template]
                .into_iter()
                .all(|name| valid_identifier(name)),
            "invalid PostgreSQL role or template identifier"
        );
        for file in [&self.migration_file, &self.fingerprints, &self.assertions] {
            ensure!(file.is_file(), "missing required input {}", file.display());
        }
        let url =
            env::var("RESTORE_CHECK_DATABASE_URL").context("set RESTORE_CHECK_DATABASE_URL")?;
        ensure!(
            url.matches("{database}").count() == 1,
            "expected one database placeholder"
        );
        let directory = tempfile::Builder::new().prefix("pg-restore-").tempdir()?;
        let nonce = directory
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid scratch directory name")?
            .replace('-', "_");
        let source = format!("{}_{}_source", nonce, process::id());
        let target = format!("{}_{}_target", nonce, process::id());
        ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::Relaxed))
            .context("handle interruption")?;
        let mut created = Vec::new();
        let result = (|| {
            for (database, template) in [
                (&source, self.source_template.as_str()),
                (&target, "template0"),
            ] {
                let sql = format!(
                    "CREATE DATABASE \"{database}\" TEMPLATE \"{template}\" STRATEGY WAL_LOG OWNER \"{}\"",
                    self.owner
                );
                let status = self.psql("postgres").arg("-c").arg(sql).status()?;
                ensure!(status.success(), "create restore database failed: {status}");
                created.push(database.as_str());
                ensure!(
                    !INTERRUPTED.load(Ordering::Relaxed),
                    "restore verification interrupted"
                );
            }
            self.round_trip(&directory, &source, &target, &url)
        })();
        let mut cleanup = Ok(());
        for database in created.into_iter().rev() {
            let status = self
                .postgres(
                    "dropdb",
                    &["-U", &self.admin, "--if-exists", "--force", database],
                )
                .status();
            match status {
                Ok(status) if status.success() => {}
                error => {
                    eprintln!("could not remove temporary database {database}: {error:?}");
                    cleanup = Err(anyhow::anyhow!("restore database cleanup failed"));
                }
            }
        }
        let directory_cleanup = directory.close().context("remove scratch workspace");
        result.and(cleanup).and(directory_cleanup)
    }

    fn round_trip(&self, scratch: &TempDir, source: &str, target: &str, url: &str) -> Result<()> {
        self.migrate(source, url, false)?;

        let archive = scratch.path().join("source.dump");
        run(
            self.postgres("pg_dump", &["-U", &self.admin, "--format=custom", source])
                .stdout(File::create(&archive)?),
            "write PostgreSQL archive",
        )?;
        run(
            self.postgres(
                "pg_restore",
                &["-U", &self.admin, "--exit-on-error", "--dbname", target],
            )
            .stdin(File::open(&archive)?),
            "restore PostgreSQL archive",
        )?;
        self.migrate(target, url, true)?;
        for (database, filename) in [(source, "source.txt"), (target, "target.txt")] {
            run(
                self.psql(database)
                    .stdin(File::open(&self.fingerprints)?)
                    .stdout(File::create(scratch.path().join(filename))?),
                "collect restore fingerprints",
            )?;
        }
        run(
            Command::new("diff")
                .arg("-u")
                .arg(scratch.path().join("source.txt"))
                .arg(scratch.path().join("target.txt")),
            "compare restore fingerprints",
        )?;
        let result = self
            .psql(target)
            .stdin(File::open(&self.assertions)?)
            .stderr(Stdio::inherit())
            .output()?;
        ensure!(
            result.status.success(),
            "run restore assertions SQL: {}",
            result.status
        );
        ensure!(
            String::from_utf8(result.stdout)?.trim() == "t",
            "restore assertions did not return true"
        );
        println!("Custom archive restored. Fingerprints and post-restore assertions passed.");
        Ok(())
    }
}

fn run(command: &mut Command, action: &str) -> Result<()> {
    ensure!(
        !INTERRUPTED.load(Ordering::Relaxed),
        "restore verification interrupted"
    );
    let status = command.status().with_context(|| action.to_owned())?;
    ensure!(status.success(), "{action} failed: {status}");
    ensure!(
        !INTERRUPTED.load(Ordering::Relaxed),
        "restore verification interrupted"
    );
    Ok(())
}
