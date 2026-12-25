use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

/// A change stays in the queue only while its process holds the file lock.
pub struct Entry {
    pub path: PathBuf,
    pub tip: String,
}

impl Entry {
    /// Output of the check that this change fails.
    pub fn log(&self) -> PathBuf {
        let name = self.path.file_name().unwrap_or_default();
        self.path
            .with_file_name(format!(".{}.log", name.to_string_lossy()))
    }

    /// True when the process that waited on this entry stopped. Its author no longer asks to land the change.
    pub fn abandoned(&self) -> Result<bool> {
        let Ok(file) = File::open(&self.path) else {
            return Ok(true);
        };
        match file.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Tell the process that waits on this entry how its change ended.
    pub fn settle(&self, state: &str) -> Result<()> {
        // The process may have stopped meanwhile. Then nobody needs the answer.
        if let Ok(mut file) = OpenOptions::new().write(true).open(&self.path) {
            // One write that covers the tip, so that nobody reads a mixture.
            file.write_all(format!("{state:<48}").as_bytes())?;
        }
        Ok(())
    }

    pub fn settled(&self) -> Result<Option<Outcome>> {
        let state = fs::read_to_string(&self.path)?;
        Ok(match state.trim_end() {
            "conflict" => Some(Outcome::Conflict),
            "rejected" => Some(Outcome::Rejected(fs::read_to_string(self.log())?)),
            state => state
                .strip_prefix("landed ")
                .map(|commit| Outcome::Landed(commit.to_owned())),
        })
    }
}

pub enum Outcome {
    Landed(String),
    Conflict,
    /// The change fails a check. Holds what its author needs to know.
    Rejected(String),
    /// The named check fails without any waiting change.
    Broken(String),
}

pub fn enqueue(queue: &Path, tip: &str) -> Result<(Entry, File)> {
    let arrived = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = queue.join(format!("{arrived:039}-{}", std::process::id()));
    // Lock before the entry becomes visible, so nobody takes it for an abandoned one.
    let hidden = queue.join(format!(".{}", std::process::id()));
    let mut file = File::create(&hidden)?;
    file.lock()?;
    file.write_all(tip.as_bytes())?;
    fs::rename(&hidden, &path)?;
    let tip = tip.to_owned();
    Ok((Entry { path, tip }, file))
}

pub fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Waiting changes in arrival order, with this process first. Abandoned entries are removed.
pub fn waiting(queue: &Path, own: &Entry) -> Result<Vec<Entry>> {
    let mut paths = fs::read_dir(queue)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    let mut entries = vec![Entry {
        path: own.path.clone(),
        tip: own.tip.clone(),
    }];
    for path in paths {
        let hidden = path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if path == own.path || hidden {
            continue;
        }
        let mut entry = Entry {
            path,
            tip: String::new(),
        };
        if entry.abandoned()? {
            remove(&entry.log())?;
            remove(&entry.path)?;
            continue;
        }
        let Ok(state) = fs::read_to_string(&entry.path) else {
            continue; // Its process finished since the directory was read.
        };
        if state.len() == own.tip.len() {
            entry.tip = state;
            entries.push(entry);
        }
    }
    Ok(entries)
}
