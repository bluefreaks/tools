use std::{
    ffi::OsStr,
    path::PathBuf,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[derive(Parser)]
pub struct Args {
    /// Terraform's initialized backend configuration file
    #[arg(long)]
    backend_metadata: PathBuf,
    #[arg(long)]
    endpoint: String,
    #[arg(long)]
    region: String,
    #[arg(long)]
    bucket: String,
    #[arg(long)]
    snapshot_prefix: String,
    /// Unique invocation identifier, e.g. workflow run and attempt
    #[arg(long)]
    invocation: String,
    /// Directory in which to create private temporary files
    #[arg(long)]
    temporary: PathBuf,
}

pub fn run(args: Args) -> Result<()> {
    let metadata = super::read_json(&args.backend_metadata)?;
    let state_key = metadata
        .pointer("/backend/config/key")
        .and_then(|v| v.as_str())
        .filter(|key| !key.is_empty())
        .context("missing backend.config.key")?;
    let scratch = TempDir::new_in(&args.temporary)?;
    let before = scratch.path().join("before");
    let downloaded = scratch.path().join("downloaded");
    let aws = || {
        let mut command = Command::new("aws");
        command
            .args([
                "--no-cli-pager",
                "--region",
                &args.region,
                "--endpoint-url",
                &args.endpoint,
                "s3api",
            ])
            .stdout(Stdio::null());
        command
    };
    let get = |key: &str, destination: &OsStr| {
        super::command_status(
            aws()
                .args(["get-object", "--bucket", &args.bucket, "--key", key])
                .arg(destination),
            "aws s3api get-object",
        )
    };
    get(state_key, before.as_os_str())?;
    let contents = std::fs::read(&before)?;
    let key = format!(
        "{}/{state_key}/{}-{:x}",
        args.snapshot_prefix.trim_end_matches('/'),
        args.invocation,
        Sha256::digest(&contents)
    );
    super::command_status(
        aws()
            .args([
                "put-object",
                "--bucket",
                &args.bucket,
                "--key",
                &key,
                "--body",
            ])
            .arg(&before)
            .args(["--if-none-match", "*"]),
        "aws s3api put-object",
    )?;
    get(&key, downloaded.as_os_str())?;
    ensure!(
        contents == std::fs::read(downloaded)?,
        "remote state snapshot did not match the original"
    );
    Ok(())
}
