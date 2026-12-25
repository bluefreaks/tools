use std::{
    fs::{self, File, TryLockError},
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use sha2::{Digest, Sha256};

mod process;

use process::{ProcessError, bounded, check_status, retry, successful};

const WORKTREE_COMMENT: &str = "worktree:";

#[derive(Parser)]
#[command(
    about = "Provision a PostgreSQL database in a Compose service shared by build specification"
)]
struct Args {
    #[arg(long, required = true)]
    spec: Vec<PathBuf>,
    #[arg(long)]
    compose: PathBuf,
    #[arg(long)]
    service: String,
    #[arg(long)]
    container_prefix: String,
    #[arg(long)]
    image_prefix: String,
    #[arg(long)]
    registry: Option<String>,
    #[arg(long)]
    spec_label: String,
    #[arg(long)]
    spec_variable: String,
    #[arg(long)]
    port_variable: String,
    #[arg(long)]
    port: u16,
    #[arg(long, default_value_t = 5432)]
    container_port: u16,
    #[arg(long)]
    cache: PathBuf,
    #[arg(long)]
    database: String,
    #[arg(long)]
    template: String,
    #[arg(long)]
    owner: String,
    #[arg(long)]
    login: String,
    #[arg(long, conflicts_with = "print_port")]
    print_container: bool,
    #[arg(long)]
    print_port: bool,
}

#[derive(Debug)]
struct Container {
    id: String,
    started_at: String,
    running: bool,
    healthy: bool,
    spec: String,
    port: Option<u16>,
}

fn inspect_format(label: &str, port: u16) -> String {
    format!(
        "{{{{.Id}}}}|{{{{.State.StartedAt}}}}|{{{{.State.Running}}}}|\
             {{{{if .State.Health}}}}{{{{.State.Health.Status}}}}{{{{else}}}}none{{{{end}}}}|\
             {{{{index .Config.Labels \"{label}\"}}}}|\
             {{{{with index .NetworkSettings.Ports \"{port}/tcp\"}}}}{{{{(index . 0).HostPort}}}}{{{{end}}}}"
    )
}

impl Container {
    fn parse(raw: &str) -> Result<Self> {
        let fields: Vec<_> = raw.trim_end().split('|').collect();
        let [id, started_at, running, health, spec, port] = fields.as_slice() else {
            bail!("Unexpected Docker inspect result");
        };
        ensure!(
            !id.is_empty(),
            "Docker inspect returned an empty container ID"
        );
        Ok(Self {
            id: (*id).to_owned(),
            started_at: (*started_at).to_owned(),
            running: running.parse().context("Invalid Docker running state")?,
            healthy: *health == "healthy",
            spec: (*spec).to_owned(),
            port: port.parse().ok(),
        })
    }

    fn identity(&self) -> String {
        format!("{}|{}", self.id, self.started_at)
    }
}

struct Worktree {
    args: Args,
    hash: String,
    container_name: String,
    image: String,
    lock: PathBuf,
    port: PathBuf,
}

impl Worktree {
    fn new(args: Args) -> Result<Self> {
        for value in [&args.database, &args.template, &args.owner, &args.login] {
            let mut bytes = value.bytes();
            ensure!(
                value.len() <= 63
                    && bytes
                        .next()
                        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
                    && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "Invalid PostgreSQL identifier: {value}"
            );
        }
        ensure!(
            !args.spec_label.is_empty()
                && args
                    .spec_label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "Invalid Docker specification label"
        );
        for variable in [&args.spec_variable, &args.port_variable] {
            ensure!(
                !variable.is_empty()
                    && variable
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "Invalid Compose variable name"
            );
        }
        let mut digest = Sha256::new();
        for path in &args.spec {
            let mut input =
                File::open(path).with_context(|| format!("Opening {}", path.display()))?;
            let mut buffer = [0; 8192];
            loop {
                let len = input.read(&mut buffer)?;
                if len == 0 {
                    break;
                }
                digest.update(&buffer[..len]);
            }
        }
        let hash = digest.finalize()[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let container_name = format!("{}{hash}", args.container_prefix);
        let image = format!("{}{hash}", args.image_prefix);
        let lock = args.cache.join("locks").join(format!("pg-{hash}.lock"));
        let port = args.cache.join("pg").join(format!("{hash}.port"));
        Ok(Self {
            args,
            hash,
            container_name,
            image,
            lock,
            port,
        })
    }

    fn inspect(&self) -> Result<Option<Container>> {
        let label = &self.args.spec_label;
        let port = self.args.container_port;
        let format = inspect_format(label, port);
        let output = bounded(
            Command::new("docker").args([
                "container",
                "inspect",
                "--format",
                &format,
                "--",
                &self.container_name,
            ]),
            5,
        )?;
        if output.status.success() {
            return Ok(Some(Container::parse(std::str::from_utf8(
                &output.stdout,
            )?)?));
        }
        let detail = String::from_utf8_lossy(&output.stderr);
        if detail.contains("No such container:") || detail.contains("No such object:") {
            return Ok(None);
        }
        bail!("Docker inspect failed: {}", detail.trim_end());
    }

    fn healthy(&self, container: &Container) -> Option<u16> {
        (container.running
            && container.healthy
            && !container.started_at.is_empty()
            && container.spec == self.hash)
            .then_some(container.port)
            .flatten()
    }

    fn compose(&self, port: u16) -> Command {
        let mut command = Command::new("docker");
        command
            .args(["compose", "--project-name", &self.container_name, "--file"])
            .arg(&self.args.compose)
            .env(&self.args.spec_variable, &self.hash)
            .env(&self.args.port_variable, port.to_string());
        command
    }

    fn psql(&self, seconds: u64, statement: &str) -> Result<String> {
        let inner = (seconds - 2).to_string();
        let output = bounded(
            Command::new("docker").args([
                "exec", "-e", "PGCONNECT_TIMEOUT=5", "-e",
                "PGOPTIONS=-c lock_timeout=5s -c statement_timeout=15s -c idle_in_transaction_session_timeout=15s -c transaction_timeout=18s",
                &self.container_name, "timeout", "-k", "2", &inner, "psql", "--username",
                &self.args.login, "--dbname=postgres", "--no-psqlrc", "--quiet", "--tuples-only",
                "--no-align", "--set=ON_ERROR_STOP=1", "--command", statement,
            ]),
            seconds,
        )?;
        let output = successful(output, "psql")?;
        String::from_utf8(output).context("psql output is not UTF-8")
    }

    fn ensure_database(&self, identity: &str) -> Result<()> {
        let Args {
            database,
            template,
            owner,
            ..
        } = &self.args;
        let exists = self.psql(
            15,
            &format!("SELECT 1 FROM pg_database WHERE datname = '{database}'"),
        )?;
        let created = match exists.trim() {
            "1" => false,
            "" => {
                self.psql(
                    20,
                    &format!("CREATE DATABASE \"{database}\" TEMPLATE \"{template}\" STRATEGY = WAL_LOG OWNER \"{owner}\""),
                )?;
                true
            }
            _ => bail!("Unexpected PostgreSQL database existence result"),
        };
        let worktree = worktree_root(&self.args.compose)?;
        self.psql(
            15,
            &format!(
                "COMMENT ON DATABASE \"{database}\" IS '{WORKTREE_COMMENT}{}'",
                worktree.replace('\'', "''")
            ),
        )?;
        if created && let Err(error) = self.drop_abandoned() {
            eprintln!("Could not drop databases of removed worktrees: {error:#}");
        }
        atomic_write(&self.ready(database), identity)
    }

    fn ready(&self, database: &str) -> PathBuf {
        self.args
            .cache
            .join("pg")
            .join(format!("{}.{database}.cid", self.hash))
    }

    fn drop_abandoned(&self) -> Result<()> {
        let databases = self.psql(
            15,
            &format!(
                "SELECT datname || '|' || shobj_description(oid, 'pg_database') FROM pg_database \
                 WHERE starts_with(shobj_description(oid, 'pg_database'), '{WORKTREE_COMMENT}')"
            ),
        )?;
        for database in abandoned(&databases) {
            match fs::remove_file(self.ready(database)) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
            if let Err(error) = self.psql(20, &format!("DROP DATABASE IF EXISTS \"{database}\"")) {
                eprintln!("Kept the database {database} of a removed worktree: {error:#}");
            }
        }
        Ok(())
    }

    fn start(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if bounded(
                Command::new("docker").args(["info", "--format", "{{.ServerVersion}}"]),
                5,
            )
            .is_ok_and(|output| output.status.success())
            {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "Docker daemon is not reachable within 60s. Start Docker and retry."
            );
            thread::sleep(Duration::from_secs(2));
        }
        let _lock = lock(&self.lock)?;
        if let Some(container) = self.inspect()? {
            ensure!(
                container.spec == self.hash,
                "The container {} is owned by a different specification",
                self.container_name
            );
            if let Some(port) = self.healthy(&container) {
                atomic_write(&self.port, &port.to_string())?;
                return self.ensure_database(&container.identity());
            }
            successful(
                bounded(
                    Command::new("docker").args(["rm", "-f", "--", &container.id]),
                    20,
                )?,
                "Removing the stopped or unhealthy PostgreSQL container",
            )?;
        }
        let image = &self.image;
        if !bounded(
            Command::new("docker").args(["image", "inspect", "--", image]),
            10,
        )?
        .status
        .success()
        {
            let pulled = if let Some(registry) =
                self.args.registry.as_deref().filter(|v| !v.is_empty())
            {
                let remote = format!("{registry}:{}", self.hash);
                if retry(Command::new("docker").args(["pull", "--", &remote]), false)?.success() {
                    successful(
                        bounded(
                            Command::new("docker").args(["tag", "--", &remote, image]),
                            20,
                        )?,
                        "Tagging PostgreSQL image",
                    )?;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !pulled {
                let status = retry(
                    self.compose(self.args.port)
                        .args(["build", &self.args.service]),
                    true,
                )?;
                check_status(status, "Docker Compose build failed")?;
            }
        }
        let preferred = self.args.port;
        let port = if TcpListener::bind((Ipv4Addr::LOCALHOST, preferred)).is_ok() {
            preferred
        } else {
            0
        };
        let status = retry(
            self.compose(port).args([
                "up",
                "--detach",
                "--wait",
                "--wait-timeout",
                "60",
                &self.args.service,
            ]),
            true,
        )?;
        check_status(status, "Docker Compose up failed")?;
        let container = self
            .inspect()?
            .context("PostgreSQL container is missing after Compose up")?;
        let port = self.healthy(&container).with_context(|| {
            format!(
                "PostgreSQL container {} did not reach healthy state",
                self.container_name
            )
        })?;
        atomic_write(&self.port, &port.to_string())?;
        self.ensure_database(&container.identity())
    }

    fn run(self) -> Result<()> {
        if self.args.print_container {
            println!("{}", self.container_name);
            return Ok(());
        }
        let current = self.inspect().ok().flatten();
        if self.args.print_port {
            let port = current
                .as_ref()
                .filter(|container| container.running && container.spec == self.hash)
                .and_then(|container| container.port)
                .or_else(|| fs::read_to_string(&self.port).ok()?.trim_end().parse().ok())
                .unwrap_or(self.args.port);
            println!("{port}");
            return Ok(());
        }
        if let Some(container) = current
            && let Some(port) = self.healthy(&container)
            && fs::read_to_string(&self.port)
                .is_ok_and(|stored| stored.trim_end() == port.to_string())
            && fs::read_to_string(self.ready(&self.args.database))
                .is_ok_and(|stored| stored.trim_end() == container.identity())
        {
            return Ok(());
        }
        self.start()
    }
}

fn worktree_root(compose: &Path) -> Result<String> {
    let compose = compose
        .canonicalize()
        .with_context(|| format!("Resolving {}", compose.display()))?;
    compose
        .parent()
        .and_then(Path::to_str)
        .map(str::to_owned)
        .context("The Compose file has no UTF-8 parent directory")
}

fn abandoned(databases: &str) -> impl Iterator<Item = &str> {
    databases.lines().filter_map(|line| {
        let (database, comment) = line.split_once('|')?;
        let worktree = Path::new(comment.strip_prefix(WORKTREE_COMMENT)?);
        matches!(worktree.try_exists(), Ok(false)).then_some(database)
    })
}

fn atomic_write(path: &Path, contents: &str) -> Result<()> {
    let directory = path
        .parent()
        .context("Cache file has no parent directory")?;
    fs::create_dir_all(directory)?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    writeln!(temp, "{contents}")?;
    temp.persist(path)?;
    Ok(())
}

fn lock(path: &Path) -> Result<File> {
    let directory = path.parent().context("Lock file has no parent directory")?;
    fs::create_dir_all(directory)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                ensure!(
                    Instant::now() < deadline,
                    "Timed out waiting 90s for Postgres lock {}",
                    path.display()
                );
                thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn main() -> ExitCode {
    match Worktree::new(Args::parse()).and_then(Worktree::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            error
                .downcast_ref::<ProcessError>()
                .map_or(ExitCode::FAILURE, |error| ExitCode::from(error.code))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_preserves_exact_spec_and_port_fields() {
        let template = inspect_format("example.spec", 5432);
        let line = regex::Regex::new(r"\{\{.*?\}\}")
            .unwrap()
            .replace_all(&template, "");
        assert_eq!(line, "|||none||");
        let ready = Container::parse("a1|start|true|healthy|abcd|25432\n").unwrap();
        assert_eq!(ready.spec, "abcd");
        assert_eq!(ready.port, Some(25432));
        assert!(ready.healthy);
    }

    #[test]
    fn only_databases_of_removed_worktrees_are_abandoned() {
        let parent = tempfile::tempdir().unwrap();
        let live = parent.path().display();
        let databases = format!("live|worktree:{live}\ngone|worktree:{live}/gone\nother|note\n");
        assert_eq!(abandoned(&databases).collect::<Vec<_>>(), ["gone"]);
    }
}
