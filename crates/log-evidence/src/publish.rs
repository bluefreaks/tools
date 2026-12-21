use std::fs::{self, File, Permissions};
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};

use crate::redact::Redactor;

const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "mp4", "zip", "pdf",
];

pub fn publish(
    source: &Path,
    destination: &Path,
    mut redactor: Redactor,
    stop: &AtomicBool,
) -> Result<PathBuf> {
    ensure!(
        source.symlink_metadata()?.is_dir(),
        "evidence source must be a real directory"
    );
    let source = source.canonicalize()?;
    let mut files = Vec::new();
    let mut directories = vec![PathBuf::new()];
    let mut index = 0;
    let mut chunk = vec![0; 1024 * 1024];
    let mut pending = Vec::new();
    while let Some(directory) = directories.get(index) {
        ensure!(!stop.load(Ordering::Relaxed), "publication interrupted");
        let directory = directory.clone();
        index += 1;
        for entry in source.join(&directory).read_dir()? {
            let entry = entry?;
            let relative = directory.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(relative);
                continue;
            }
            ensure!(
                kind.is_file(),
                "evidence contains a symlink or special file"
            );
            let binary_extension = relative.extension().is_some_and(|extension| {
                BINARY_EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            });
            let mut binary = binary_extension;
            if !binary_extension {
                let mut input = File::open(entry.path())?;
                pending.clear();
                loop {
                    ensure!(!stop.load(Ordering::Relaxed), "publication interrupted");
                    let count = input.read(&mut chunk)?;
                    if count == 0 {
                        break;
                    }
                    binary |= chunk[..count].contains(&0);
                    pending.extend_from_slice(&chunk[..count]);
                    redactor.observe(&pending)?;
                    redactor.retain_tail(&mut pending);
                }
            }
            files.push((relative, binary));
        }
    }
    let absolute_destination = std::path::absolute(destination)?;
    if let Some(ancestor) = absolute_destination
        .ancestors()
        .find_map(|path| path.canonicalize().ok())
    {
        ensure!(
            !ancestor.starts_with(&source),
            "evidence destination is inside its source"
        );
    }
    fs::create_dir_all(destination)?;
    ensure!(
        !destination.canonicalize()?.starts_with(&source),
        "evidence destination is inside its source"
    );
    let stage = tempfile::Builder::new()
        .prefix(".log-evidence-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(destination)?;
    let safe = stage.path().join("evidence");
    for directory in directories {
        ensure!(
            !redactor.contains(directory.as_os_str().as_encoded_bytes()),
            "evidence directory name contains a secret"
        );
        fs::create_dir(safe.join(directory))?;
    }
    for (relative, binary) in files {
        ensure!(
            !redactor.contains(relative.as_os_str().as_encoded_bytes()),
            "evidence file name contains a secret"
        );
        let mut input = File::open(source.join(&relative))?;
        let mut output = BufWriter::new(File::create(safe.join(relative))?);
        pending.clear();
        loop {
            ensure!(!stop.load(Ordering::Relaxed), "publication interrupted");
            let count = input.read(&mut chunk)?;
            pending.extend_from_slice(&chunk[..count]);
            if binary {
                ensure!(
                    !redactor.contains(&pending),
                    "binary evidence contains a secret"
                );
                let retained = redactor.retain_tail_index(pending.len());
                let cut = if count == 0 { pending.len() } else { retained };
                output.write_all(&pending[..cut])?;
                pending.drain(..cut);
            } else {
                if chunk[..count].contains(&0) {
                    bail!("evidence changed during publication");
                }
                redactor.write(&mut pending, &mut output, count == 0)?;
            }
            if count == 0 {
                break;
            }
        }
        output.flush()?;
    }
    let suffix = stage
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".log-evidence-"))
        .context("invalid temporary directory name")?;
    let run = destination.join(format!("run-{suffix}"));
    ensure!(!stop.load(Ordering::Relaxed), "publication interrupted");
    fs::rename(stage.path(), &run).context("publish sanitized evidence")?;
    Ok(run.join("evidence"))
}
