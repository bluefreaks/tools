use crate::runtime::{Runtime, clone_database};
use crate::{Migration, RuntimeArgs};
use postgres::{Docker, capture};
mod postgres;
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use clap::{ArgGroup, Args};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Args)]
#[command(group(ArgGroup::new("mode").required(true).args(["verify", "through"])), group(ArgGroup::new("postgres").required(true).args(["native", "docker_context"])))]
pub struct Compact {
    source_ref: String,
    #[arg(long, requires = "output")]
    through: Option<u64>,
    #[arg(long, requires = "through")]
    output: Option<PathBuf>,
    #[arg(long)]
    verify: Option<PathBuf>,
    /// Use the caller's loopback scratch cluster and libpq connection environment.
    #[arg(long)]
    native: bool,
    /// Build the historic PostgreSQL image from this directory in the source commit.
    #[arg(long)]
    docker_context: Option<PathBuf>,
    /// Named Docker build context within the historical archive.
    #[arg(long, requires = "docker_context")]
    build_context: Vec<String>,
    /// Extra path to retrieve from the historical archive.
    #[arg(long, requires = "docker_context")]
    archive: Vec<PathBuf>,
    #[arg(long, requires = "docker_context")]
    docker_env: Vec<String>,
    #[arg(long, requires = "docker_context")]
    docker_tmpfs: Option<String>,
    #[arg(long, requires = "docker_context")]
    postgres_user: Option<String>,
    #[arg(long)]
    exclude_table: String,
    #[arg(long)]
    native_extension: Vec<String>,
    #[arg(long)]
    omit_extension_comment: Vec<String>,
    #[arg(long)]
    omit_owner: Option<String>,
    #[arg(long)]
    statement_breakpoint: String,
}

#[derive(Deserialize)]
struct History {
    header: String,
    migrations: Vec<Migration>,
}

struct Postgres<'a> {
    docker: Option<&'a Docker>,
    args: &'a Compact,
}

impl Postgres<'_> {
    fn command(&self, program: &str) -> Command {
        match self.docker {
            Some(docker) => docker.command(program, self.args.postgres_user.as_deref().unwrap()),
            None => Command::new(program),
        }
    }

    fn query(&self, database: &str, sql: &str) -> Result<String> {
        capture(self.command("psql").args([
            "-XqAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            database,
            "-c",
            sql,
        ]))
    }

    fn extensions(&self, database: &str) -> Result<String> {
        self.query(database, "SELECT extname, extversion, extnamespace::regnamespace, extowner::regrole FROM pg_extension ORDER BY extname")
    }

    fn clock(&self, database: &str) -> Result<i64> {
        Ok(self
            .query(
                database,
                "SELECT floor(extract(epoch from clock_timestamp()) * 1000)::bigint",
            )?
            .trim_end()
            .parse()?)
    }

    fn snapshot(&self, database: &str, scratch: &Path) -> Result<Vec<String>> {
        let mut dump = self.command("pg_dump");
        dump.args(["--column-inserts", "--no-statistics"]);
        dump.arg(format!("--exclude-table={}", self.args.exclude_table));
        for ext in &self.args.native_extension {
            dump.arg(format!("--exclude-extension={ext}"));
        }
        let raw = capture(dump.arg(database))?;
        let restrict = Regex::new(r"(?m)^\\(?:un)?restrict .*\n")?;
        let sql = restrict.replace_all(&raw, "");
        let file = scratch.join(format!("{database}.sql"));
        fs::write(&file, sql.as_bytes())?;
        let tree = capture(Command::new("squawk").args(["--debug", "parse"]).arg(&file))?;
        let errors = Regex::new(r"(?m)^ +ERROR@|^error ")?;
        ensure!(
            !errors.is_match(&tree),
            "Squawk could not parse {}",
            file.display()
        );
        let statements = Regex::new(r"(?m)^ {2}([A-Z_]+)@(\d+)\.\.(\d+)")?;
        statements
            .captures_iter(&tree)
            .filter_map(|capture| {
                let [kind, start, end] = capture.extract().1;
                let range = start.parse::<usize>().ok()?..end.parse::<usize>().ok()?;
                let Some(statement) = sql.get(range) else {
                    return Some(Err(anyhow::anyhow!("Parser returned invalid UTF-8 range")));
                };
                let skip = matches!(kind, "SET" | "WHITESPACE")
                    || (kind == "COMMENT"
                        && (statement.starts_with("--") || statement.starts_with("/*")))
                    || (kind == "SELECT" && statement.starts_with("SELECT pg_catalog.set_config"));
                (!skip).then(|| Ok(statement.to_owned()))
            })
            .collect()
    }
}

fn compare(expected: &[String], actual: &[String], output: &Path, name: &str) -> Result<()> {
    let render = |statements: &[String]| {
        let mut sorted = statements.to_vec();
        sorted.sort_unstable();
        format!("{}\n", sorted.join("\n\n"))
    };
    let directory = output.join(name);
    fs::create_dir_all(&directory)?;
    let before = directory.join("legacy.sql");
    let after = directory.join("compacted.sql");
    let expected_sql = render(expected);
    let actual_sql = render(actual);
    fs::write(&before, &expected_sql)?;
    fs::write(&after, &actual_sql)?;
    let difference = if expected_sql == actual_sql {
        String::new()
    } else {
        let result = Command::new("diff")
            .arg("-u")
            .arg(before)
            .arg(after)
            .output()?;
        ensure!(
            result.status.code() == Some(1),
            "diff exited with {}",
            result.status
        );
        String::from_utf8(result.stdout)?
    };
    fs::write(directory.join("diff.patch"), &difference)?;
    ensure!(
        difference.is_empty(),
        "Catalog and data differ in {}\n{}",
        directory.display(),
        difference.chars().take(4000).collect::<String>()
    );
    println!(
        "{name}: empty catalog and data diff ({} statements)",
        expected.len()
    );
    Ok(())
}

fn rows(sql: &str) -> bool {
    sql.starts_with("INSERT INTO ") || sql.starts_with("SELECT pg_catalog.setval(")
}

fn normalize(statements: &[String], start: i64, end: i64) -> Result<Vec<String>> {
    ensure!(
        start <= end && end - start <= 120_000,
        "Invalid migration replay interval"
    );
    let generated = Regex::new(
        r"(?-u:\b)(?:[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}|[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?\+00|[0-9]{13})(?-u:\b)",
    )?;
    let mut groups: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for sql in statements
        .iter()
        .filter(|sql| sql.starts_with("INSERT INTO "))
    {
        for token in generated.find_iter(sql).map(|found| found.as_str()) {
            let (kind, millis) = match token.len() {
                36 => (
                    "uuid",
                    i64::from_str_radix(&token[..13].replace('-', ""), 16).ok(),
                ),
                13 => ("millis", token.parse().ok()),
                _ => (
                    "time",
                    DateTime::parse_from_str(&format!("{token}00"), "%Y-%m-%d %H:%M:%S%.f%z")
                        .ok()
                        .map(|time| time.timestamp_millis()),
                ),
            };
            if millis.is_some_and(|ms| (start..=end).contains(&ms)) {
                groups.entry(kind).or_default().insert(token);
            }
        }
    }
    let replacements: BTreeMap<_, _> = groups
        .into_iter()
        .flat_map(|(kind, set)| {
            set.into_iter()
                .enumerate()
                .map(move |(i, value)| (value, format!("@{kind}_{i}")))
        })
        .collect();
    Ok(statements
        .iter()
        .map(|sql| {
            if sql.starts_with("INSERT INTO ") {
                generated
                    .replace_all(sql, |found: &regex::Captures<'_>| {
                        replacements
                            .get(&found[0])
                            .cloned()
                            .unwrap_or_else(|| found[0].to_owned())
                    })
                    .into_owned()
            } else {
                sql.clone()
            }
        })
        .collect())
}

impl Compact {
    pub fn run(&self, args: &RuntimeArgs) -> Result<()> {
        if self.native {
            let host =
                std::env::var("PGHOST").context("PGHOST is required for native PostgreSQL")?;
            let port =
                std::env::var("PGPORT").context("PGPORT is required for native PostgreSQL")?;
            ensure!(
                matches!(host.as_str(), "127.0.0.1" | "::1")
                    && port.parse::<u16>().is_ok_and(|port| port > 0),
                "Native PostgreSQL requires an explicit loopback PGHOST and PGPORT"
            );
        }
        let (boundary, candidate) = match &self.verify {
            Some(path) => {
                let name = path
                    .file_name()
                    .and_then(|file| file.to_str())
                    .context("Invalid baseline filename")?;
                let id = name
                    .strip_suffix("_baseline.sql")
                    .context("Expected NNNN_baseline.sql")?
                    .parse::<u64>()?;
                ensure!(
                    name == format!("{id:04}_baseline.sql"),
                    "Expected NNNN_baseline.sql"
                );
                (
                    id,
                    Some(
                        fs::read_to_string(path)
                            .with_context(|| format!("Reading {}", path.display()))?,
                    ),
                )
            }
            None => (self.through.context("Missing migration boundary")?, None),
        };
        let source = capture(
            Command::new("git")
                .args([
                    "--no-replace-objects",
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                ])
                .arg(format!("{}^{{commit}}", self.source_ref)),
        )?;
        let source = source.trim();
        let scratch = tempfile::Builder::new()
            .prefix("migration-proof-")
            .tempdir()?;
        let output = self
            .output
            .clone()
            .unwrap_or_else(|| scratch.path().join("proof"));
        let docker = self
            .docker_context
            .as_ref()
            .map(|context| Docker::boot(self, context, source, scratch.path()))
            .transpose()?;
        let admin_url = docker
            .as_ref()
            .map(|docker| docker.admin_url(self))
            .transpose()?;
        let postgres = Postgres {
            docker: docker.as_ref(),
            args: self,
        };
        let runtime = Runtime::start(args, admin_url.as_deref())?;
        let history: History = runtime.call(
            "historical-prefix",
            json!({"source": source, "scratch": scratch.path(), "boundary": boundary }),
        )?;
        let captured = Regex::new(r"^-- Captured: ([0-9]{13}) ([0-9]{13})\n")?;
        let interval = candidate
            .as_ref()
            .map(|text| {
                let captures = text
                    .strip_prefix(&history.header)
                    .and_then(|rest| rest.strip_prefix('\n'))
                    .and_then(|rest| captured.captures(rest))
                    .context("Baseline header disagrees with source history")?;
                Ok::<_, anyhow::Error>((captures[1].parse::<i64>()?, captures[2].parse::<i64>()?))
            })
            .transpose()?;
        let name = format!("{boundary:04}_baseline.sql");
        let prefix = format!(
            "compact_{}",
            scratch
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace('-', "_")
        );
        let legacy = format!("{prefix}_legacy");
        let normalized = format!("{prefix}_normalized");
        let candidate_db = format!("{prefix}_candidate");
        let deadline = Instant::now() + Duration::from_secs(3000);
        for (database, template) in [
            (&legacy, args.template.as_str()),
            (&normalized, "template0"),
            (&candidate_db, "template0"),
        ] {
            clone_database(&runtime, database, template, deadline)?;
        }
        ensure!(
            postgres.extensions(&legacy)? == postgres.extensions(&candidate_db)?,
            "Historical database must start with the native extensions"
        );
        let start = postgres.clock(&legacy)?;
        let _: Value = runtime.call(
            "apply",
            json!({"database": legacy, "migrations": &history.migrations }),
        )?;
        let end = postgres.clock(&legacy)?;
        let clean = postgres.snapshot(&legacy, scratch.path())?;
        let baseline = |statements: &[String]| {
            let mut chunks = vec![
                "SET LOCAL search_path = '';",
                "SET LOCAL check_function_bodies = false;",
            ];
            chunks.extend(statements.iter().map(String::as_str));
            format!(
                "{}\n-- Captured: {start} {end}\n{}\n",
                history.header,
                chunks.join(&format!("\n{}\n", self.statement_breakpoint))
            )
        };
        let install = |database: &str, sql: &str| -> Result<()> {
            let dir = scratch.path().join(database);
            fs::create_dir(&dir)?;
            let file = dir.join(&name);
            fs::write(&file, sql)?;
            let _: Value = runtime.call(
                "apply",
                json!({"database": database, "migrations": [{"id": boundary, "name":"baseline", "path": file}]}),
            )?;
            Ok(())
        };
        install(&normalized, &baseline(&clean))?;
        let canonical = postgres.snapshot(&normalized, scratch.path())?;
        let owner = self
            .omit_owner
            .as_ref()
            .map(|owner| format!(" OWNER TO {owner};"));
        let text = match candidate.as_ref() {
            Some(text) => text.clone(),
            None => baseline(
                &canonical
                    .iter()
                    .filter(|statement| {
                        !(owner.as_ref().is_some_and(|suffix| {
                            statement.starts_with("ALTER ")
                                && statement.ends_with(suffix)
                                && !statement.contains('\n')
                        }) || self.omit_extension_comment.iter().any(|ext| {
                            statement.starts_with(&format!("COMMENT ON EXTENSION {ext} "))
                        }))
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
        };
        install(&candidate_db, &text)?;
        ensure!(
            postgres.extensions(&legacy)? == postgres.extensions(&candidate_db)?,
            "Compaction changed PostgreSQL extensions"
        );
        let data = |statements: &[String]| {
            statements
                .iter()
                .filter(|sql| rows(sql))
                .cloned()
                .collect::<Vec<_>>()
        };
        compare(&data(&clean), &data(&canonical), &output, "reference")?;
        let applied = postgres.snapshot(&candidate_db, scratch.path())?;
        if let Some((begin, finish)) = interval {
            compare(
                &normalize(&canonical, start, end)?,
                &normalize(&applied, begin, finish)?,
                &output,
                "catalog",
            )?;
        } else {
            compare(&canonical, &applied, &output, "catalog")?;
            fs::write(output.join(name), text)?;
        }
        println!(
            "Replayed {} migrations from {source}",
            history.migrations.len()
        );
        runtime.finish()
    }
}
