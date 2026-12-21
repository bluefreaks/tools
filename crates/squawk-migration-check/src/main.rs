mod squawk;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::{fs, io};

use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Parser};
use glob::Pattern;
use regex::Regex;

use squawk::{CONCURRENT_DDL, SYNTAX, Squawk, TRANSACTION_NESTING};

#[derive(Parser)]
#[command(about = "Lint PostgreSQL migration files and their execution boundaries with Squawk")]
#[command(group(ArgGroup::new("selection").args(["directory", "files"]).required(true).multiple(true)))]
struct Cli {
    /// Squawk configuration file
    #[arg(long)]
    config: PathBuf,

    /// Directory to scan for SQL files if no files are listed
    #[arg(long)]
    directory: Option<PathBuf>,

    /// Literal separator between separately executed SQL statements
    #[arg(long, allow_hyphen_values = true, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    statement_boundary: String,

    /// Literal first-line marker for a migration executed without a transaction
    #[arg(long, allow_hyphen_values = true, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    autocommit_marker: String,

    /// Installed Squawk executable
    #[arg(long, default_value = "squawk")]
    squawk: PathBuf,

    /// Selected migration files, relative to the working directory or absolute
    files: Vec<PathBuf>,
}

struct Migration {
    path: PathBuf,
    sql: String,
    transactional: bool,
    mentions_concurrently: bool,
}

impl Migration {
    fn chunks<'a>(&'a self, boundary: &'a str) -> Vec<&'a str> {
        self.sql.split(boundary).collect()
    }
}

fn load_migrations(args: &Cli) -> Result<Vec<Migration>> {
    let paths = if args.files.is_empty() {
        let directory = args
            .directory
            .as_ref()
            .context("provide files or --directory")?;
        let entries = fs::read_dir(directory)
            .with_context(|| format!("reading migration directory {}", directory.display()))?
            .collect::<io::Result<Vec<_>>>()?;
        let mut paths = entries
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "sql"))
            .collect::<Vec<_>>();
        paths.sort();
        paths
    } else {
        args.files.clone()
    };
    if paths.is_empty() {
        bail!("no SQL migration files selected");
    }

    let root = std::env::current_dir()?;
    let mut seen = HashSet::new();
    let keyword = Regex::new(r"(?i-u:\bconcurrently\b)")?;
    let mut migrations = Vec::new();
    for path in paths {
        let absolute = std::path::absolute(path)?;
        if !seen.insert(absolute.clone()) {
            continue;
        }
        let path = absolute.strip_prefix(&root).unwrap_or(&absolute).to_owned();
        let sql = fs::read_to_string(&path)
            .with_context(|| format!("reading migration {}", path.display()))?;
        let first_line = sql.split('\n').next().unwrap_or_default().trim_end();
        let transactional = first_line != args.autocommit_marker;
        let mentions_concurrently = keyword.is_match(&sql);
        migrations.push(Migration {
            path,
            sql,
            transactional,
            mentions_concurrently,
        });
    }
    Ok(migrations)
}

struct Chunk {
    migration: usize,
    index: usize,
    count_statements: bool,
    split: bool,
}

fn check_chunks(
    squawk: &Squawk,
    migrations: &[Migration],
    boundary: &str,
    scratch: &Path,
) -> Result<(bool, HashSet<usize>)> {
    let mut valid = true;
    let mut chunks = BTreeMap::<PathBuf, Chunk>::new();
    for (migration, source) in migrations.iter().enumerate() {
        let statements = source.chunks(boundary);
        let split = statements.len() > 1;
        for (index, sql) in statements.into_iter().enumerate() {
            if sql.starts_with('\u{FEFF}') {
                println!(
                    "{}: error[{SYNTAX}]: chunk {} starts with a UTF-8 BOM. Save migrations as UTF-8 without a BOM.",
                    source.path.display(),
                    index + 1,
                );
                valid = false;
            }
            let count_statements = sql
                .split_once(';')
                .is_some_and(|(_, rest)| rest.chars().any(|ch| ch != ';' && !ch.is_whitespace()));
            if !split && !source.mentions_concurrently && !count_statements {
                continue;
            }
            let prefix = if count_statements { "count" } else { "parse" };
            let path = scratch.join(format!("chunk-{prefix}-{:08}.sql", chunks.len()));
            fs::write(&path, sql)?;
            chunks.insert(
                path,
                Chunk {
                    migration,
                    index,
                    count_statements,
                    split,
                },
            );
        }
    }

    let mut invalid = HashSet::new();
    if chunks.is_empty() {
        return Ok((valid, invalid));
    }
    let counts = chunks
        .iter()
        .filter(|(_, chunk)| chunk.count_statements)
        .collect::<Vec<_>>();
    let (diagnostics, ast) = thread::scope(|scope| {
        let diagnostics = scope.spawn(|| squawk.violations(scratch, "chunk-*.sql", false));
        let ast = if counts.is_empty() {
            Vec::new()
        } else {
            squawk.statement_counts(scratch)?
        };
        Ok::<_, anyhow::Error>((diagnostics.join().expect("Squawk diagnostics thread")?, ast))
    })?;
    let mut malformed = HashSet::new();
    for diagnostic in diagnostics
        .into_iter()
        .filter(|item| item.rule_name == SYNTAX)
    {
        let chunk = chunks.get(&diagnostic.file).with_context(|| {
            format!(
                "unexpected Squawk diagnostic path {}",
                diagnostic.file.display()
            )
        })?;
        malformed.insert(diagnostic.file);
        invalid.insert(chunk.migration);
        if chunk.split {
            let name = migrations[chunk.migration].path.display();
            println!(
                "{name}: error[{SYNTAX}]: chunk {}, line {}: {}",
                chunk.index + 1,
                diagnostic.line + 1,
                diagnostic.message,
            );
            valid = false;
        }
    }
    if ast.len() != counts.len() {
        bail!("Squawk did not return one JSON AST per chunk");
    }
    for ((file, chunk), count) in counts.into_iter().zip(ast) {
        if count > 1 && !malformed.contains(file) {
            println!(
                "{}: error[statement-breakpoint]: chunk {} has multiple SQL statements. Separate statements with {boundary}.",
                migrations[chunk.migration].path.display(),
                chunk.index + 1,
            );
            valid = false;
        }
    }
    Ok((valid, invalid))
}

fn migration_line(chunks: &[&str], synthetic_row: usize) -> usize {
    let mut row = synthetic_row;
    let mut line = synthetic_row + 1;
    for chunk in chunks.iter().take(chunks.len() - 1) {
        let lines = chunk.bytes().filter(|&byte| byte == b'\n').count() + 1;
        if row < lines {
            break;
        }
        row -= lines;
        line -= 1;
    }
    line
}

fn check_concurrent_ddl(
    squawk: &Squawk,
    migrations: &[Migration],
    args: &Cli,
    scratch: &Path,
    transactional: bool,
    invalid: &HashSet<usize>,
) -> Result<bool> {
    let mut files = BTreeMap::new();
    let prefix = if transactional {
        "transactional"
    } else {
        "autocommit"
    };
    let directives = Regex::new(r"squawk-(ignore|disable-assume-in-transaction)")?;
    for (index, migration) in migrations.iter().enumerate() {
        if migration.transactional != transactional
            || !migration.mentions_concurrently
            || invalid.contains(&index)
        {
            continue;
        }

        let path = scratch.join(format!("{prefix}-{}.sql", files.len()));
        let source = migration.chunks(&args.statement_boundary).join("\n;");
        let source = directives.replace_all(
            source.strip_prefix('\u{FEFF}').unwrap_or(&source),
            "linted-$1",
        );
        if transactional {
            // A single statement is exempted by Squawk even when the runner wraps it.
            fs::write(&path, format!("{source}\n;\nSELECT 1;"))?;
        } else {
            fs::write(&path, source.as_bytes())?;
        }
        files.insert(path, migration);
    }
    if files.is_empty() {
        return Ok(true);
    }

    let mut valid = true;
    for item in squawk.violations(scratch, &format!("{prefix}-*.sql"), transactional)? {
        if item.rule_name != CONCURRENT_DDL
            && item.rule_name != SYNTAX
            && !(transactional && item.rule_name == TRANSACTION_NESTING)
        {
            continue;
        }
        let migration = files.get(&item.file).with_context(|| {
            format!("unexpected Squawk diagnostic path {}", item.file.display())
        })?;
        let chunks = migration.chunks(&args.statement_boundary);
        let line = migration_line(&chunks, item.line);
        let snippet = migration.sql.split('\n').nth(line - 1).unwrap_or_default();
        println!(
            "{}:{line}: error[{}]: {}\n  {snippet}",
            migration.path.display(),
            item.rule_name,
            item.message,
        );
        if item.rule_name == CONCURRENT_DDL {
            if transactional {
                println!(
                    "  help: use '{}' on the first line for concurrent DDL",
                    args.autocommit_marker,
                );
            } else {
                println!("  help: run the concurrent DDL outside any explicit transaction");
            }
        }
        valid = false;
    }
    Ok(valid)
}

fn check_runtime(
    squawk: &Squawk,
    migrations: &[Migration],
    args: &Cli,
    scratch: &Path,
) -> Result<bool> {
    let (valid, invalid) = check_chunks(squawk, migrations, &args.statement_boundary, scratch)?;
    let transactional = check_concurrent_ddl(squawk, migrations, args, scratch, true, &invalid)?;
    let autocommit = check_concurrent_ddl(squawk, migrations, args, scratch, false, &invalid)?;
    Ok(valid && transactional && autocommit)
}

fn check(args: &Cli) -> Result<bool> {
    let migrations = load_migrations(args)?;
    let scratch = tempfile::Builder::new()
        .prefix("squawk-migration-")
        .tempdir()?;
    let scratch_path = scratch.path().canonicalize()?;
    let squawk = Squawk::new(&args.squawk, &args.config, &scratch_path)?;

    thread::scope(|scope| {
        let lint = |transactional| -> Result<bool> {
            let paths = migrations
                .iter()
                .filter(|migration| migration.transactional == transactional)
                .map(|migration| {
                    let literal = migration.path.to_str().context("SQL path is not UTF-8")?;
                    Ok(Pattern::escape(literal))
                })
                .collect::<Result<Vec<_>>>()?;
            squawk.lint(paths, transactional)
        };
        let normal = scope.spawn(move || lint(true));
        let autocommit = scope.spawn(move || lint(false));
        let runtime = check_runtime(&squawk, &migrations, args, &scratch_path);
        let normal = normal.join().expect("Squawk lint thread");
        let autocommit = autocommit.join().expect("Squawk lint thread");
        Ok(normal? & autocommit? & runtime?)
    })
}

fn main() -> Result<ExitCode> {
    Ok(if check(&Cli::parse())? {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
