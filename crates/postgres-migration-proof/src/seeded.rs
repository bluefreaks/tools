use crate::runtime::{Runtime, clone_database};
use crate::{Migration, RuntimeArgs};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct Seeded {
    #[arg(long)]
    database_prefix: String,
    #[arg(long)]
    seed_file: PathBuf,
    #[arg(long)]
    catalog_query: PathBuf,
    #[arg(long)]
    routine_setup: PathBuf,
    #[arg(long)]
    routine_query: PathBuf,
    #[arg(long)]
    plpgsql_only: bool,
    #[arg(long)]
    full: bool,
    #[arg(long, default_value = "5", allow_hyphen_values = true)]
    window: String,
    #[arg(long, allow_hyphen_values = true)]
    concurrency: Option<String>,
    #[arg(long)]
    ci: bool,
}

struct Checkpoint<'a> {
    after: u64,
    sections: Vec<&'a str>,
}

fn checkpoints(source: &str) -> Result<Vec<Checkpoint<'_>>> {
    let mut sections = Vec::<(u64, usize)>::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let header = line.strip_suffix('\n').unwrap_or(line);
        if let Some(rest) = header.strip_prefix("-- seed-after:") {
            let previous = sections.last().map_or(0, |(id, _)| *id);
            let after = rest
                .strip_prefix(' ')
                .filter(|id| id.len() == 4 && id.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|id| id.parse().ok())
                .filter(|id| *id >= previous);
            sections.push((
                after.with_context(|| {
                    format!("{header} must name a four-digit migration id at or after {previous}")
                })?,
                offset,
            ));
        }
        offset += line.len();
    }
    ensure!(
        sections.first().is_some_and(|(_, position)| *position == 0),
        "Seed file must start with -- seed-after: NNNN"
    );
    let mut checkpoints = Vec::<Checkpoint>::new();
    for (i, &(after, position)) in sections.iter().enumerate() {
        let end = sections
            .get(i + 1)
            .map_or(source.len(), |(_, next)| next - 1);
        let sql = &source[position..end];
        if let Some(previous) = checkpoints
            .last_mut()
            .filter(|previous| previous.after == after)
        {
            previous.sections.push(sql);
        } else {
            checkpoints.push(Checkpoint {
                after,
                sections: vec![sql],
            });
        }
    }
    Ok(checkpoints)
}

fn configured_integer(raw: &str) -> Option<usize> {
    let number: f64 = raw.trim().parse().ok()?;
    (number >= 0.0 && number <= usize::MAX as f64 && number.fract() == 0.0)
        .then_some(number as usize)
}

fn verify_catalog(expected: &[String], actual: &[String], label: &str) -> Result<()> {
    let before: BTreeSet<_> = expected.iter().collect();
    let after: BTreeSet<_> = actual.iter().collect();
    if before == after && expected.len() == actual.len() {
        return Ok(());
    }
    let differences = before
        .difference(&after)
        .map(|line| format!("- {line}"))
        .chain(after.difference(&before).map(|line| format!("+ {line}")))
        .collect::<Vec<_>>()
        .join("\n");
    bail!("pg_catalog drift ({label}):\n{differences}");
}

fn advance(
    runtime: &Runtime,
    database: &str,
    migrations: &[Migration],
    reconcile: bool,
    deadline: Instant,
) -> Result<Vec<(u64, String)>> {
    runtime.call_before(
        if reconcile { "reconcile" } else { "apply" },
        json!({"database": database, "migrations": migrations}),
        deadline,
    )
}

fn catalog(
    runtime: &Runtime,
    database: &str,
    query: &Path,
    deadline: Instant,
) -> Result<Vec<String>> {
    let rows: Vec<CatalogRow> = runtime.call_before(
        "query",
        json!({"database": database, "query": query}),
        deadline,
    )?;
    Ok(rows.into_iter().map(|row| row.line).collect())
}

#[derive(serde::Deserialize)]
struct CatalogRow {
    line: String,
}

impl Seeded {
    pub fn run(&self, args: &RuntimeArgs) -> Result<()> {
        let seed = if self.plpgsql_only {
            None
        } else {
            let content = fs::read_to_string(&self.seed_file)
                .with_context(|| format!("Reading {}", self.seed_file.display()))?;
            Some(content)
        };
        let checkpoints = seed.as_deref().map(checkpoints).transpose()?;
        ensure!(
            !self.database_prefix.is_empty()
                && self.database_prefix.len() <= 20
                && self
                    .database_prefix
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'),
            "Database prefix must be 1–20 lowercase ASCII letters, digits or underscores"
        );
        let scratch = tempfile::Builder::new()
            .prefix("migration-proof-")
            .tempdir()?;
        let runtime = Runtime::start(args, None)?;
        let deadline = Instant::now() + Duration::from_secs(55 * 60);
        let fresh_deadline = if self.plpgsql_only {
            deadline
        } else {
            Instant::now() + Duration::from_secs(3 * 60)
        };
        let prefix = format!(
            "{}_{}",
            self.database_prefix,
            scratch
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace('-', "_")
        );
        let database = |suffix: &str| format!("{prefix}_{suffix}");
        let _: () = runtime.call("reap", Value::Null)?;
        let current: Vec<Migration> = runtime.call("catalog", Value::Null)?;
        let fresh = database("fresh");
        let routines = || -> Result<()> {
            clone_database(&runtime, &fresh, &args.template, fresh_deadline)?;
            advance(&runtime, &fresh, &current, true, fresh_deadline)?;
            let findings: Vec<Value> = runtime.call_before(
                "query",
                json!({
                    "database": fresh, "query": self.routine_query, "setup": self.routine_setup,
                }),
                fresh_deadline,
            )?;
            if !findings.is_empty() {
                let formatted = findings
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                bail!(
                    "plpgsql_check found {} issue(s) in PL/pgSQL functions:\n{formatted}",
                    findings.len()
                );
            }
            println!("plpgsql_check: no errors or warnings in PL/pgSQL functions");
            runtime.call_before("drop", json!({"database": fresh}), fresh_deadline)
        };
        let Some(checkpoints) = checkpoints else {
            routines()?;
            return runtime.finish();
        };
        let history: Vec<Migration> = runtime.call("expand", Value::Null)?;
        let parallelism = thread::available_parallelism().map_or(1, |value| value.get());
        let default = if self.ci { 4 } else { parallelism.clamp(2, 6) };
        let workers = self
            .concurrency
            .as_deref()
            .and_then(configured_integer)
            .filter(|v| *v > 0)
            .unwrap_or(default)
            .min(parallelism);
        let window = if self.full {
            checkpoints.len()
        } else {
            configured_integer(&self.window).unwrap_or(5)
        };
        let base = database("base");
        clone_database(&runtime, &base, &args.template, deadline)?;
        let history = &history;
        let runtime_ref = &runtime;
        let error = std::sync::OnceLock::new();
        let stop = |cause| {
            let _ = error.set(cause);
            runtime_ref.cancel();
        };
        let (snapshot, cumulative) = thread::scope(|scope| {
            let snapshot = scope.spawn(|| {
                let build = (|| -> Result<_> {
                    routines()?;
                    let historical = database("historical");
                    clone_database(runtime_ref, &historical, &args.template, fresh_deadline)?;
                    advance(runtime_ref, &historical, history, true, fresh_deadline)?;
                    let lines = catalog(
                        runtime_ref,
                        &historical,
                        &self.catalog_query,
                        fresh_deadline,
                    )?;
                    let _: () = runtime_ref.call_before(
                        "drop",
                        json!({"database": historical}),
                        fresh_deadline,
                    )?;
                    Ok(lines)
                })();
                build.map_err(&stop)
            });
            let cumulative = (|| -> Result<_> {
                let mut targets = Vec::new();
                let isolate = checkpoints.len().saturating_sub(window);
                for (i, checkpoint) in checkpoints.iter().enumerate() {
                    let end = history.partition_point(|file| file.id <= checkpoint.after);
                    advance(runtime_ref, &base, &history[..end], false, deadline)?;
                    for sql in &checkpoint.sections {
                        let _: () = runtime_ref
                            .call_before("seed", json!({"database": base, "sql": sql}), deadline)
                            .with_context(|| {
                                format!("Seed section after {:04} failed", checkpoint.after)
                            })?;
                    }
                    if i >= isolate {
                        let name = database(&(i + 1).to_string());
                        clone_database(runtime_ref, &name, &base, deadline)?;
                        targets.push((checkpoint.after, name));
                    }
                }
                advance(runtime_ref, &base, history, true, deadline)?;
                println!(
                    "cumulative pass committed across all {} seed checkpoints through latest migration",
                    checkpoints.len()
                );
                Ok(targets)
            })().map_err(&stop);
            (snapshot.join(), cumulative)
        });
        if let Some(error) = error.into_inner() {
            return Err(error);
        }
        let expected = snapshot
            .ok()
            .and_then(Result::ok)
            .context("Fresh catalog worker stopped")?;
        let targets = cumulative.ok().context("Cumulative pass stopped")?;
        verify_catalog(
            &expected,
            &catalog(&runtime, &base, &self.catalog_query, deadline)?,
            "cumulative seeded pass",
        )?;
        let next = AtomicUsize::new(0);
        thread::scope(|scope| -> Result<()> {
            let mut pool = Vec::new();
            for _ in 0..workers.min(targets.len()) {
                pool.push(scope.spawn(|| -> Result<()> {
                    while let Some((after, name)) = targets.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let later = advance(runtime_ref, name, history, true, deadline)?;
                        let label = format!("seed-after {after:04}");
                        match (later.first(), later.last()) {
                            (Some((first, first_name)), Some((last, last_name))) => println!("{label} committed; applied {} later migrations from {first:04}_{first_name} through {last:04}_{last_name}", later.len()),
                            _ => println!("{label} committed; no later migrations"),
                        }
                        verify_catalog(&expected, &catalog(runtime_ref, name, &self.catalog_query, deadline)?, &label)?;
                    }
                    Ok(())
                }));
            }
            for worker in pool {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Checkpoint replay worker stopped"))??;
            }
            Ok(())
        })?;
        runtime.finish()
    }
}
