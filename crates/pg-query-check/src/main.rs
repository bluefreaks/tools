mod catalog;
mod check;
mod nullability;
mod predicate;
mod proof;
mod states;

use std::{
    collections::BTreeMap,
    env, io,
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use tokio_postgres::{Config, NoTls, config::SslMode};

use catalog::{Catalog, parse_statement};
use check::{Diagnostic, Query, TypeRule, verify};
use nullability::Analyzer;

#[derive(Parser)]
#[command(
    version,
    about = "Check declared row shapes against PostgreSQL prepared statements"
)]
struct Args {
    /// Name of the environment variable holding the PostgreSQL connection options
    #[arg(long, default_value = "PG_QUERY_CHECK_DATABASE_URL")]
    database_env: String,

    /// Convert snake_case output columns to camelCase row field names
    #[arg(long)]
    camel_case: bool,

    /// Schema to inspect for constraints, views, and functions
    #[arg(long)]
    schema: String,

    /// Maximum number of statement descriptions in flight
    #[arg(long, default_value = "256")]
    batch_size: NonZeroUsize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    queries: Vec<Query>,
    type_rules: BTreeMap<String, TypeRule>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report<'a> {
    diagnostics: Vec<Diagnostic<'a>>,
    referenced_enums: BTreeMap<String, Vec<String>>,
    describe_ms: u128,
    analyze_ms: u128,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    let input: Input = serde_json::from_reader(io::stdin().lock())
        .context("read JSON query manifest from stdin")?;
    let url = env::var(&args.database_env).with_context(|| format!("set {}", args.database_env))?;
    let mut config: Config = url
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid PostgreSQL connection options"))?;
    let local = config.get_hosts().iter().all(|host| match host {
        tokio_postgres::config::Host::Tcp(host) => {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
        #[cfg(unix)]
        tokio_postgres::config::Host::Unix(_) => true,
    });
    ensure!(
        local
            && config
                .get_hostaddrs()
                .iter()
                .all(std::net::IpAddr::is_loopback),
        "the database must be on loopback or a Unix socket"
    );
    config
        .ssl_mode(SslMode::Disable)
        .connect_timeout(Duration::from_secs(10));
    let (client, connection) = config
        .connect(NoTls)
        .await
        .context("connect to PostgreSQL")?;
    let connection = tokio::spawn(connection);
    client
        .batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
        .await?;
    let catalog = Catalog::load(&client, &args.schema)
        .await
        .context("read PostgreSQL catalogs")?;
    let analyzer = Analyzer::new(&catalog);
    let mut report = Report {
        diagnostics: Vec::new(),
        referenced_enums: BTreeMap::new(),
        describe_ms: 0,
        analyze_ms: 0,
    };

    for queries in input.queries.chunks(args.batch_size.get()) {
        let describe_start = Instant::now();
        let results = join_all(queries.iter().map(|query| client.prepare(&query.sql))).await;
        report.describe_ms += describe_start.elapsed().as_millis();
        let analyze_start = Instant::now();
        let mut described = Vec::with_capacity(queries.len());
        for (query, result) in queries.iter().zip(results) {
            match result {
                Ok(statement) => described.push((query, statement)),
                Err(error) => {
                    let Some(error) = error.as_db_error() else {
                        return Err(error).context("describe PostgreSQL statement");
                    };
                    report.diagnostics.push(query.diagnostic(
                        "PG_DESCRIBE_ERROR",
                        format!("{}: {}", error.code().code(), error.message()),
                    ));
                }
            }
        }
        let threads = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let next = AtomicUsize::new(0);
        let found = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut found = Vec::new();
                        let mut enums = BTreeMap::new();
                        while let Some((query, statement)) =
                            described.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            match parse_statement(&query.sql) {
                                Ok(parsed) => found.extend(verify(
                                    query,
                                    statement.columns(),
                                    &analyzer.analyze(&parsed, statement.columns()),
                                    &catalog,
                                    &input.type_rules,
                                    args.camel_case,
                                    &mut enums,
                                )),
                                Err(error) => {
                                    found.push(
                                        query.diagnostic("PG_PARSE_ERROR", error.to_string()),
                                    );
                                }
                            }
                        }
                        (found, enums)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("an analysis thread panicked"))
                .collect::<Vec<_>>()
        });
        for (diagnostics, enums) in found {
            report.diagnostics.extend(diagnostics);
            report.referenced_enums.extend(enums);
        }
        report.analyze_ms += analyze_start.elapsed().as_millis();
    }

    report
        .diagnostics
        .sort_by(|left, right| (left.file, left.line).cmp(&(right.file, right.line)));

    drop(client);
    connection.await.context("join PostgreSQL connection")??;
    serde_json::to_writer(io::stdout().lock(), &report)
        .context("write JSON verification report")?;
    println!();
    if !report.diagnostics.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}
