use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command as Process;

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use regex::Regex;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use yaml_rust2::YamlLoader;

#[derive(Subcommand)]
pub enum Command {
    /// Print the hosted sqlite3 package checksum from a Dart pub lockfile.
    SqlitePackageChecksum {
        #[arg(long)]
        lockfile: PathBuf,
    },
    /// Prefetch a verified sqlite3.dart native asset into its build hook cache.
    PrefetchSqlite {
        #[arg(long)]
        lockfile: PathBuf,
        #[arg(long)]
        pub_cache: PathBuf,
        #[arg(long)]
        hook_cache: PathBuf,
        #[arg(long)]
        asset: String,
        #[arg(long)]
        output_name: String,
    },
}

impl Command {
    pub fn run(self) -> Result<()> {
        let lockfile = match &self {
            Self::SqlitePackageChecksum { lockfile } | Self::PrefetchSqlite { lockfile, .. } => {
                lockfile
            }
        };
        let yaml =
            fs::read_to_string(lockfile).with_context(|| format!("Read {}", lockfile.display()))?;
        let documents = YamlLoader::load_from_str(&yaml)?;
        ensure!(documents.len() == 1, "Expected one lockfile document");
        let sqlite = &documents[0]["packages"]["sqlite3"];
        match self {
            Self::SqlitePackageChecksum { .. } => {
                let digest = sqlite["description"]["sha256"]
                    .as_str()
                    .context("Missing sqlite3 lockfile checksum")?;
                validate_digest(digest)?;
                println!("{digest}");
            }
            Self::PrefetchSqlite {
                pub_cache,
                hook_cache,
                asset,
                output_name,
                ..
            } => {
                let valid_filename = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")?;
                for filename in [&asset, &output_name] {
                    ensure!(
                        valid_filename.is_match(filename),
                        "Invalid SQLite asset filename {filename:?}"
                    );
                }
                let version = sqlite["version"]
                    .as_str()
                    .context("Missing sqlite3 package version")?;
                ensure!(
                    Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.+-]+)?$")?
                        .is_match(version),
                    "Invalid sqlite3 package version"
                );
                let manifest = pub_cache.join(format!(
                    "hosted/pub.dev/sqlite3-{version}/lib/src/hook/asset_hashes.dart"
                ));
                let hashes = fs::read_to_string(&manifest)
                    .with_context(|| format!("Read {}", manifest.display()))?;
                let release =
                    Regex::new(r"(?m)^const String\? releaseTag\s*=\s*'([A-Za-z0-9._-]+)';")?
                        .captures(&hashes)
                        .context("Missing SQLite release tag")?;
                let expected = Regex::new(&format!(
                    r"(?m)^\s*'{}':\s*'([0-9A-Fa-f]{{64}})'",
                    regex::escape(&asset)
                ))?
                .captures(&hashes)
                .with_context(|| format!("Missing SQLite asset hash for {asset}"))?;
                let expected = expected[1].to_ascii_lowercase();
                let directory = hook_cache.join(format!("download-{}", &expected[..8]));
                let target = directory.join(output_name);
                if let Ok(file) = File::open(&target)
                    && digest(file)? == expected
                {
                    println!("Verified SQLite native asset cache hit.");
                    return Ok(());
                }
                fs::create_dir_all(&directory)?;
                let temporary = NamedTempFile::new_in(directory)?;
                let status = Process::new("curl")
                    .args([
                        "--fail",
                        "--location",
                        "--retry",
                        "5",
                        "--retry-all-errors",
                        "--retry-delay",
                        "5",
                        "--connect-timeout",
                        "20",
                        "--max-time",
                        "300",
                        "--output",
                    ])
                    .arg(temporary.path())
                    .arg(format!(
                        "https://github.com/simolus3/sqlite3.dart/releases/download/{}/{asset}",
                        &release[1]
                    ))
                    .status()?;
                ensure!(
                    status.success(),
                    "Download of SQLite asset {asset} failed: {status}"
                );
                ensure!(
                    digest(File::open(temporary.path())?)? == expected,
                    "Downloaded SQLite native asset hash did not match the package hash"
                );
                temporary.persist(target)?;
            }
        }
        Ok(())
    }
}

fn validate_digest(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid sqlite3 package checksum"
    );
    Ok(())
}

fn digest(mut file: File) -> Result<String> {
    let mut digest = Sha256::new();
    let mut bytes = [0; 16384];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        digest.update(&bytes[..count]);
    }
    Ok(hex::encode(digest.finalize()))
}
