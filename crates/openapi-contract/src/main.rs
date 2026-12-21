mod declarations;
mod intern;
mod references;

use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::Value;
use tempfile::NamedTempFile;

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inline reusable operation parameters and responses, keeping schema references.
    Expand {
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
    },
    /// Move duplicate operation parameters, responses and headers into components.
    Normalize {
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Intern even a single response containing this media type. Repeat for each type.
        #[arg(long, value_name = "TYPE")]
        response_media: Vec<String>,
    },
    /// Generate compact TypeScript declarations for an OpenAPI client.
    Dts {
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
        /// Document extension containing the operation IDs to emit.
        #[arg(long, value_name = "KEY")]
        operations_extension: String,
        /// Include only components reachable from the selected operations.
        #[arg(long)]
        referenced_only: bool,
        /// Omit a header supplied by the client transport. Repeat for each header.
        #[arg(long, value_name = "NAME")]
        implicit_header: Vec<String>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Expand { input } => {
            let document = read_document(&input)?;
            let expanded = references::expand(&document)
                .with_context(|| format!("expand {}", input.display()))?;
            write_json(&expanded)?;
        }
        Command::Normalize {
            input,
            response_media,
        } => {
            let document = read_document(&input)?;
            let normalized = intern::normalize(document, &response_media)
                .with_context(|| format!("normalize {}", input.display()))?;
            let mut stdout = io::stdout().lock();
            serde_json::to_writer_pretty(&mut stdout, &normalized)?;
            writeln!(stdout)?;
            stdout.flush()?;
        }
        Command::Dts {
            input,
            output,
            operations_extension,
            referenced_only,
            implicit_header,
        } => {
            let source = declarations::render(
                &read_document(&input)?,
                &operations_extension,
                referenced_only,
                &implicit_header,
            )
            .with_context(|| format!("generate declarations from {}", input.display()))?;
            write_source(&output, &source)
                .with_context(|| format!("write {}", output.display()))?;
        }
    }
    Ok(())
}

fn read_document(path: &Path) -> Result<Value> {
    let document: Value = if path == Path::new("-") {
        serde_json::from_reader(io::stdin().lock())
    } else {
        serde_json::from_reader(BufReader::new(
            File::open(path).with_context(|| format!("open {}", path.display()))?,
        ))
    }
    .with_context(|| format!("parse JSON in {}", path.display()))?;
    ensure!(
        document.is_object() && document["paths"].is_object(),
        "{} must contain an OpenAPI paths object",
        path.display()
    );
    Ok(document)
}

fn write_json(document: &Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, document)?;
    stdout.flush()?;
    Ok(())
}

fn write_source(path: &Path, source: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(source.as_bytes())?;
    file.persist(path)?;
    Ok(())
}
