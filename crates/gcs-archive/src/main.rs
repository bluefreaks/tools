use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use google_cloud_auth::credentials::{Credentials, anonymous};
use google_cloud_gax::error::Error as ServiceError;
use google_cloud_gax::error::rpc::Code;
use google_cloud_gax::paginator::ItemPaginator as _;
use google_cloud_storage::client::{Storage, StorageControl};
use google_cloud_storage::error::{ReadError, WriteError};
use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::TimeZone};
use regex::Regex;
use tokio::io::AsyncWriteExt;

const CLOCK_SKEW: SignedDuration = SignedDuration::from_mins(5);

#[derive(Parser)]
#[command(about = "Store and stream immutable Cloud Storage archives with integrity checks")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Upload a file as a new object, refusing to replace an existing one.
    Create {
        bucket: String,
        name: String,
        file: PathBuf,
    },
    /// Stream one generation of an object to standard output.
    Read {
        bucket: String,
        name: String,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        generation: i64,
        #[command(flatten)]
        output: Output,
    },
    /// Stream the newest object, judged by the UTC time in its name, to standard output.
    ReadLatest {
        bucket: String,
        #[command(flatten)]
        names: Names,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        max_age_hours: u32,
        #[command(flatten)]
        output: Output,
    },
    /// Print the first capture of every object name, failing on a name that does not match.
    List {
        bucket: String,
        #[command(flatten)]
        names: Names,
    },
}

#[derive(clap::Args)]
struct Names {
    /// Only objects below this prefix are listed.
    #[arg(long)]
    prefix: String,
    /// Regular expression for the whole rest of the name. The first group is the captured value.
    #[arg(long, value_parser = whole_name)]
    pattern: Regex,
}

#[derive(clap::Args)]
struct Output {
    /// File that receives `NAME#GENERATION` after the checksum matches.
    #[arg(long)]
    selection: PathBuf,
}

fn whole_name(pattern: &str) -> Result<Regex> {
    let regex = Regex::new(&format!("^(?:{pattern})$"))?;
    ensure!(regex.captures_len() > 1, "The pattern needs a group");
    Ok(regex)
}

impl Names {
    fn capture<'a>(&self, name: &'a str) -> Option<&'a str> {
        let rest = name.strip_prefix(&self.prefix)?;
        Some(self.pattern.captures(rest)?.get(1)?.as_str())
    }
}

struct Endpoint {
    address: String,
    credentials: Credentials,
}

/// The emulator variables follow the other Google Cloud Storage clients.
fn emulator(variable: &str) -> Option<Endpoint> {
    let host = env::var(variable).ok().filter(|host| !host.is_empty())?;
    Some(Endpoint {
        address: if host.contains("://") {
            host
        } else {
            format!("http://{host}")
        },
        credentials: anonymous::Builder::new().build(),
    })
}

async fn storage() -> Result<Storage> {
    let mut builder = Storage::builder();
    if let Some(endpoint) = emulator("STORAGE_EMULATOR_HOST") {
        builder = builder
            .with_endpoint(endpoint.address)
            .with_credentials(endpoint.credentials);
    }
    builder.build().await.context("client setup failed")
}

async fn control() -> Result<StorageControl> {
    let mut builder = StorageControl::builder();
    if let Some(endpoint) = emulator("STORAGE_EMULATOR_HOST_GRPC") {
        builder = builder
            .with_endpoint(endpoint.address)
            .with_credentials(endpoint.credentials);
    }
    builder.build().await.context("client setup failed")
}

fn resource(bucket: &str) -> String {
    format!("projects/_/buckets/{bucket}")
}

async fn names(bucket: &str, prefix: &str) -> Result<Vec<(String, i64)>> {
    let mut objects = control()
        .await?
        .list_objects()
        .set_parent(resource(bucket))
        .set_prefix(prefix)
        .by_item();
    let mut found = Vec::new();
    while let Some(object) = objects.next().await.transpose()? {
        found.push((object.name, object.generation));
    }
    Ok(found)
}

fn written_at(text: &str) -> Option<Timestamp> {
    DateTime::strptime("%Y%m%dT%H%M%SZ", text)
        .ok()?
        .to_zoned(TimeZone::UTC)
        .ok()
        .map(|time| time.timestamp())
}

fn newest(
    objects: Vec<(String, i64)>,
    names: &Names,
    now: Timestamp,
    max_age: SignedDuration,
) -> Result<(String, i64)> {
    let (time, name, generation) = objects
        .into_iter()
        .filter_map(|(name, generation)| {
            let time = written_at(names.capture(&name)?)?;
            (time <= now + CLOCK_SKEW).then_some((time, name, generation))
        })
        .max()
        .context("No valid archive found")?;
    ensure!(
        now.duration_since(time) <= max_age,
        "Latest archive exceeds the maximum age"
    );
    Ok((name, generation))
}

fn output_error(error: io::Error) -> anyhow::Error {
    anyhow::anyhow!(if error.kind() == io::ErrorKind::BrokenPipe {
        "downstream closed"
    } else {
        "output could not be written"
    })
}

async fn create(bucket: &str, name: &str, file: &Path) -> Result<()> {
    let payload = tokio::fs::File::open(file)
        .await
        .context("Archive file is unavailable")?;
    storage()
        .await?
        .write_object(resource(bucket), name, payload)
        .set_if_generation_match(0)
        .set_content_type("application/octet-stream")
        .with_resumable_upload_threshold(0_usize)
        .send_unbuffered()
        .await?;
    Ok(())
}

async fn read(bucket: &str, name: &str, generation: i64, selection: &Path) -> Result<()> {
    let mut response = storage()
        .await?
        .read_object(resource(bucket), name)
        .set_generation(generation)
        .set_if_generation_match(generation)
        .with_automatic_decompression(false)
        .send()
        .await?;
    let object = response.object();
    ensure!(
        object.generation == generation,
        "Archive generation does not match the selection"
    );
    // The client compares the checksum at the end of the stream only when the service sent one.
    ensure!(
        object.checksums.is_some_and(|sums| sums.crc32c.is_some()),
        "Archive CRC32C metadata is missing"
    );
    let mut stdout = tokio::io::stdout();
    while let Some(chunk) = response.next().await {
        stdout.write_all(&chunk?).await.map_err(output_error)?;
    }
    stdout.flush().await.map_err(output_error)?;
    tokio::fs::write(selection, format!("{name}#{generation}"))
        .await
        .context("Selection file could not be written")
}

async fn run(command: Command) -> Result<()> {
    match command {
        Command::Create { bucket, name, file } => create(&bucket, &name, &file).await,
        Command::Read {
            bucket,
            name,
            generation,
            output,
        } => read(&bucket, &name, generation, &output.selection).await,
        Command::ReadLatest {
            bucket,
            names: rule,
            max_age_hours,
            output,
        } => {
            let objects = names(&bucket, &rule.prefix).await?;
            let max_age = SignedDuration::from_hours(max_age_hours.into());
            let (name, generation) = newest(objects, &rule, Timestamp::now(), max_age)?;
            read(&bucket, &name, generation, &output.selection).await
        }
        Command::List {
            bucket,
            names: rule,
        } => {
            let mut lines = String::new();
            for (name, _) in names(&bucket, &rule.prefix).await? {
                let Some(value) = rule.capture(&name) else {
                    bail!("An object name does not match the pattern");
                };
                lines.push_str(value);
                lines.push('\n');
            }
            let mut stdout = tokio::io::stdout();
            stdout
                .write_all(lines.as_bytes())
                .await
                .map_err(output_error)?;
            stdout.flush().await.map_err(output_error)
        }
    }
}

fn damaged(error: &ServiceError) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if cause.is::<ReadError>()
            || matches!(
                cause.downcast_ref(),
                Some(WriteError::ChecksumMismatch { .. })
            )
        {
            return true;
        }
        source = cause.source();
    }
    false
}

/// Service messages can name objects and accounts, so only the class of a failure is printed.
fn cause(error: &anyhow::Error) -> String {
    if let Some(error) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ServiceError>())
    {
        let code = error.status().map(|status| status.code);
        let class = match (error.http_status_code(), code) {
            (Some(401 | 403), _) | (_, Some(Code::PermissionDenied | Code::Unauthenticated)) => {
                "permission denied"
            }
            (Some(404), _) | (_, Some(Code::NotFound)) => "bucket or object not found",
            (Some(412), _) | (_, Some(Code::FailedPrecondition)) => {
                "generation precondition failed"
            }
            (Some(429), _) | (_, Some(Code::ResourceExhausted)) => "request rate limited",
            (Some(408 | 504), _) | (_, Some(Code::DeadlineExceeded)) => "request timed out",
            (Some(500..), _) | (_, Some(Code::Unavailable | Code::Internal)) => {
                "storage service unavailable"
            }
            _ if error.is_authentication() => "credentials are unavailable",
            _ if error.is_timeout() => "request timed out",
            _ if damaged(error) => "archive checksum or length mismatch",
            _ if error.is_connect() || error.is_io() => "storage connection failed",
            _ => "request failed",
        };
        return match error.http_status_code() {
            Some(status) => format!("{class} (HTTP {status})"),
            None => class.to_owned(),
        };
    }
    error.to_string()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Cli::parse().command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cloud Storage: {}", cause(&error));
            ExitCode::FAILURE
        }
    }
}
