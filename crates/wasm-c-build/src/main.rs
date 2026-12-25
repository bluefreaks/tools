use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use wasmparser::{Encoding, Parser as WasmParser, Payload, Validator};

#[derive(Parser)]
#[command(about = "Build a self-contained C WebAssembly module with Zig")]
struct Args {
    /// JSON build manifest.
    #[arg(long)]
    manifest: PathBuf,
    /// Destination for the validated module and its sibling SHA-256 stamp.
    #[arg(long)]
    output: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    archive_url: String,
    archive_sha256: String,
    archive_root: PathBuf,
    zig_version: String,
    max_memory_bytes: u32,
    local_sources: Vec<PathBuf>,
    #[serde(default)]
    local_inputs: Vec<PathBuf>,
    archive_sources: Vec<PathBuf>,
    exports: Vec<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.output
            .extension()
            .is_some_and(|extension| extension == "wasm"),
        "Output path must have a .wasm extension"
    );

    let manifest =
        fs::read(&args.manifest).with_context(|| format!("Reading {}", args.manifest.display()))?;
    let build: Build = serde_json::from_slice(&manifest).context("Reading build manifest JSON")?;
    build.validate()?;

    let root = args.manifest.parent().unwrap_or_else(|| Path::new("."));
    let local_sources: Vec<_> = build
        .local_sources
        .iter()
        .map(|source| root.join(source))
        .collect();
    let mut input_hash = Sha256::new();
    digest_input(
        &mut input_hash,
        &fs::read(std::env::current_exe()?).context("Reading this executable")?,
    );
    digest_input(&mut input_hash, &manifest);
    let local_inputs = build.local_inputs.iter().map(|input| root.join(input));
    for source in local_sources.iter().cloned().chain(local_inputs) {
        digest_input(
            &mut input_hash,
            &fs::read(&source).with_context(|| format!("Reading {}", source.display()))?,
        );
    }
    let input_hash = hex::encode(input_hash.finalize());

    let directory = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    let stamp = args.output.with_extension("sha256");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(args.output.with_extension("lock"))
        .context("Opening build lock")?;
    lock.lock().context("Locking output")?;
    if current(&args.output, &stamp, &input_hash)? {
        return Ok(());
    }
    let binary = build.compile(&local_sources)?;
    install(&args.output, directory, &binary)?;
    install(
        &stamp,
        directory,
        fingerprint(&input_hash, &binary).as_bytes(),
    )?;
    Ok(())
}

impl Build {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.archive_url.starts_with("https://"),
            "Archive URL must use HTTPS"
        );
        ensure!(
            self.archive_sha256.len() == 64
                && self
                    .archive_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()),
            "Expected a SHA-256 archive checksum"
        );
        ensure!(
            relative(&self.archive_root) && self.archive_sources.iter().all(|path| relative(path)),
            "Archive root and source paths must stay inside the archive"
        );
        ensure!(
            self.max_memory_bytes > 0 && self.max_memory_bytes.is_multiple_of(65536),
            "Maximum memory must be a positive multiple of a WebAssembly page (65536 bytes)"
        );
        ensure!(
            !self.local_sources.is_empty() || !self.archive_sources.is_empty(),
            "At least one C source is required"
        );
        ensure!(
            !self.exports.is_empty()
                && self.exports.iter().all(|name| {
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                }),
            "At least one valid C symbol is required"
        );
        Ok(())
    }

    fn compile(&self, local_sources: &[PathBuf]) -> Result<Vec<u8>> {
        let version = Command::new("zig")
            .arg("version")
            .output()
            .context("Running zig version")?;
        ensure!(
            version.status.success(),
            "zig version failed: {}",
            version.status
        );
        let version = std::str::from_utf8(&version.stdout)?.trim();
        ensure!(
            version == self.zig_version,
            "Expected Zig {}, received {version}",
            self.zig_version
        );

        let scratch = tempfile::tempdir().context("Creating build directory")?;
        let archive_path = scratch.path().join("source.tar.gz");
        run(
            Command::new("curl")
                .args([
                    "--disable",
                    "--fail",
                    "--silent",
                    "--show-error",
                    "--location",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-time",
                    "45",
                    "--max-filesize",
                    "67108864",
                    "--output",
                ])
                .arg(&archive_path)
                .arg("--url")
                .arg(&self.archive_url),
            "Downloading source archive",
        )?;
        let archive = fs::read(&archive_path)?;
        ensure!(
            hex::encode(Sha256::digest(archive)) == self.archive_sha256.to_ascii_lowercase(),
            "Source archive checksum mismatch"
        );
        run(
            Command::new("tar")
                .arg("-xf")
                .arg(&archive_path)
                .arg("-C")
                .arg(scratch.path()),
            "Extracting source archive",
        )?;

        let source = scratch.path().join(&self.archive_root);
        let binary = scratch.path().join("source.wasm");
        run(
            Command::new("zig")
                .args([
                    "cc",
                    "-target",
                    "wasm32-wasi",
                    "-mexec-model=reactor",
                    "-Oz",
                    "-fno-stack-protector",
                    "-fdata-sections",
                    "-ffunction-sections",
                    "-Wl,--strip-all",
                ])
                .arg(format!("-Wl,--max-memory={}", self.max_memory_bytes))
                .arg("-I")
                .arg(&source)
                .args(
                    self.exports
                        .iter()
                        .map(|name| format!("-Wl,--export={name}")),
                )
                .args(
                    local_sources
                        .iter()
                        .map(std::path::absolute)
                        .collect::<io::Result<Vec<_>>>()?,
                )
                .args(self.archive_sources.iter().map(|path| source.join(path)))
                .arg("-o")
                .arg(&binary),
            "Compiling C sources to WebAssembly",
        )?;

        let binary = fs::read(binary)?;
        let mut max_memory = None;
        for payload in WasmParser::new(0).parse_all(&binary) {
            match payload? {
                Payload::Version { encoding, .. } => ensure!(
                    encoding == Encoding::Module,
                    "Expected a core WebAssembly module"
                ),
                Payload::ImportSection(section) => ensure!(
                    section.count() == 0,
                    "WebAssembly module requires runtime imports"
                ),
                Payload::MemorySection(section) => {
                    ensure!(section.count() == 1, "Expected one WebAssembly memory");
                    let memory = section
                        .into_iter()
                        .next()
                        .context("Missing WebAssembly memory")??;
                    max_memory = memory.maximum;
                }
                _ => {}
            }
        }
        ensure!(
            max_memory == Some(u64::from(self.max_memory_bytes / 65536)),
            "WebAssembly memory limit does not match the build manifest"
        );
        Validator::new()
            .validate_all(&binary)
            .context("Validating WebAssembly")?;
        Ok(binary)
    }
}

fn run(command: &mut Command, purpose: &str) -> Result<()> {
    let status = command.status().with_context(|| purpose.to_owned())?;
    ensure!(status.success(), "{purpose} failed: {status}");
    Ok(())
}

fn relative(path: &Path) -> bool {
    path.components().next().is_some()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn digest_input(hash: &mut Sha256, bytes: &[u8]) {
    hash.update(bytes.len().to_le_bytes());
    hash.update(bytes);
}

fn current(binary: &Path, stamp: &Path, inputs: &str) -> Result<bool> {
    let recorded = match fs::read_to_string(stamp) {
        Ok(recorded) => recorded,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("Reading {}", stamp.display())),
    };
    let bytes = match fs::read(binary) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("Reading {}", binary.display())),
    };
    Ok(recorded == fingerprint(inputs, &bytes))
}

fn fingerprint(inputs: &str, bytes: &[u8]) -> String {
    format!("{inputs} {}\n", hex::encode(Sha256::digest(bytes)))
}

fn install(path: &Path, directory: &Path, bytes: &[u8]) -> Result<File> {
    let mut file = NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("Installing {}", path.display()))
}
