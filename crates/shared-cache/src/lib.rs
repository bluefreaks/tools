use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

pub fn cache_key(root: &Path, paths: &[&str], include_names: bool) -> Result<String> {
    let system = match std::env::consts::OS {
        "macos" => "Darwin",
        "linux" => "Linux",
        os => bail!("unsupported cache platform: {os}"),
    };
    let machine = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        (_, "x86") => "i686",
        (_, arch) => arch,
    };
    let mut digest = Sha256::new();
    digest.update(format!("{system}-{machine}\n"));
    for path in paths {
        if include_names {
            digest.update(path);
            digest.update([0]);
        }
        let file = root.join(path);
        digest.update(fs::read(&file).with_context(|| format!("read {}", file.display()))?);
    }
    Ok(format!("{:x}", digest.finalize())[..16].to_owned())
}

#[derive(Clone, Copy)]
pub enum MarkerLocation {
    Inside,
    Sibling,
}

pub struct Cache {
    root: PathBuf,
    markers: MarkerLocation,
}

pub struct CacheLock(File);

impl CacheLock {
    fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open lock {}", path.display()))?;
        Ok(Self(file))
    }

    pub fn wait_exclusive(path: &Path, timeout: Duration) -> Result<Self> {
        let lock = Self::open(path)?;
        let started = Instant::now();
        while !lock.try_acquire(false)? {
            ensure!(
                started.elapsed() < timeout,
                "timed out waiting for cache lock {}",
                path.display()
            );
            thread::sleep(Duration::from_millis(100));
        }
        Ok(lock)
    }

    fn try_acquire(&self, shared: bool) -> Result<bool> {
        let result = if shared {
            self.0.try_lock_shared()
        } else {
            self.0.try_lock()
        };
        match result {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Keeps the lock held by a synchronous child even if the caller is killed.
    /// Use only with commands whose descendants exit or close inherited file descriptors.
    pub fn protect(&self, command: &mut Command) -> Result<()> {
        let file = self.0.try_clone()?;
        // Only change the child's copy of the close-on-exec flag.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}

pub struct Lease {
    path: PathBuf,
    lock: CacheLock,
    seeded: bool,
}

impl Lease {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn lock(&self) -> &CacheLock {
        &self.lock
    }

    pub fn seeded(&self) -> bool {
        self.seeded
    }

    pub fn protect(&self, command: &mut Command) -> Result<()> {
        self.lock.protect(command)
    }
}

impl Cache {
    pub fn new(root: impl Into<PathBuf>, markers: MarkerLocation) -> Self {
        Self {
            root: root.into(),
            markers,
        }
    }

    pub fn lease(
        &self,
        key: &str,
        timeout: Duration,
        populate: impl FnOnce(&Path, &CacheLock) -> Result<()>,
    ) -> Result<Lease> {
        ensure!(is_key(key), "invalid cache key: {key}");
        fs::create_dir_all(&self.root)?;
        let path = self.root.join(key);
        let started = Instant::now();
        let mut seeded = false;
        let mut populate = Some(populate);
        loop {
            let lock = CacheLock::open(&path.with_extension("lock"))?;
            if lock.try_acquire(true)? {
                if self.ready(&path) {
                    File::options()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(self.marker(&path, "last-used"))?
                        .set_modified(SystemTime::now())?;
                    return Ok(Lease { path, lock, seeded });
                }
                lock.0.unlock()?;
                if lock.try_acquire(false)? && !self.ready(&path) {
                    let populate = populate
                        .take()
                        .context("cache entry was removed during publication")?;
                    self.publish(&path, &lock, populate)?;
                    seeded = true;
                    continue;
                }
            }
            drop(lock);
            ensure!(
                started.elapsed() < timeout,
                "timed out waiting for cache lock {}",
                path.display()
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn try_recent(&self, except: &Path) -> Result<Vec<PathBuf>> {
        let mut entries = self.entries()?;
        entries.retain(|(ready, _, path)| *ready && path != except);
        Ok(entries.into_iter().map(|(_, _, path)| path).collect())
    }

    pub fn try_read(&self, path: &Path) -> Result<Option<Lease>> {
        let lock = CacheLock::open(&path.with_extension("lock"))?;
        if lock.try_acquire(true)? && self.ready(path) {
            return Ok(Some(Lease {
                path: path.to_path_buf(),
                lock,
                seeded: false,
            }));
        }
        Ok(None)
    }

    pub fn prune(&self, keep: usize) -> Result<()> {
        let pruning = CacheLock::open(&self.root.join(".prune.lock"))?;
        if !pruning.try_acquire(false)? {
            return Ok(());
        }
        for (rank, (ready, used, path)) in self.entries()?.into_iter().enumerate() {
            if ready && rank < keep {
                continue;
            }
            let lock = CacheLock::open(&path.with_extension("lock"))?;
            if lock.try_acquire(false)? && self.ready(&path) == ready && last_used(&path) == used {
                remove(&self.marker(&path, "ready"))?;
                remove(&path)?;
                remove(&self.marker(&path, "last-used"))?;
            }
        }
        for item in fs::read_dir(&self.root)? {
            let stage = item?.path();
            if stage.extension().is_some_and(|ext| ext == "stage")
                && stage
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(is_key)
            {
                let lock = CacheLock::open(&stage.with_extension("lock"))?;
                if lock.try_acquire(false)? {
                    remove(&stage)?;
                }
            }
        }
        // A persistent lock path is required for clients already waiting on its inode.
        Ok(())
    }

    fn marker(&self, path: &Path, name: &str) -> PathBuf {
        match self.markers {
            MarkerLocation::Inside => path.join(format!(".{name}")),
            MarkerLocation::Sibling => path.with_extension(name),
        }
    }

    fn ready(&self, path: &Path) -> bool {
        is_directory(path) && self.marker(path, "ready").is_file()
    }

    fn entries(&self) -> Result<Vec<(bool, Option<SystemTime>, PathBuf)>> {
        let mut entries = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let path = item?.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_key)
                && is_directory(&path)
            {
                entries.push((self.ready(&path), last_used(&path), path));
            }
        }
        entries.sort_unstable_by(|a, b| b.cmp(a));
        Ok(entries)
    }

    fn publish(
        &self,
        path: &Path,
        lock: &CacheLock,
        populate: impl FnOnce(&Path, &CacheLock) -> Result<()>,
    ) -> Result<()> {
        let stage = path.with_extension("stage");
        remove(&stage)?;
        fs::create_dir(&stage)?;
        let entry = stage.join("entry");
        let result = (|| {
            populate(&stage, lock)?;
            ensure!(
                is_directory(&entry),
                "initializer did not create {}",
                entry.display()
            );
            if matches!(self.markers, MarkerLocation::Inside) {
                fs::write(entry.join(".ready"), "ok\n")?;
            }
            if matches!(self.markers, MarkerLocation::Sibling) {
                remove(&self.marker(path, "ready"))?;
            }
            remove(path)?;
            fs::rename(entry, path)?;
            if matches!(self.markers, MarkerLocation::Sibling) {
                File::create_new(self.marker(path, "ready"))?;
            }
            Ok(())
        })();
        let cleanup = remove(&stage);
        result.and(cleanup)
    }
}

fn is_key(key: &str) -> bool {
    key.len() == 16
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn last_used(path: &Path) -> Option<SystemTime> {
    [
        path.with_extension("last-used"),
        path.join(".last-used"),
        path.to_owned(),
    ]
    .into_iter()
    .find_map(|candidate| {
        candidate
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
    })
}

pub fn remove(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            if let Err(error) = fs::remove_dir_all(path) {
                if error.kind() != ErrorKind::PermissionDenied {
                    return Err(error.into());
                }
                make_directories_writable(path)?;
                fs::remove_dir_all(path)?;
            }
        }
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn make_directories_writable(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let mode = metadata.permissions().mode();
    if mode & 0o700 != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700))?;
    }
    for child in fs::read_dir(path)? {
        let child = child?;
        if child.file_type()?.is_dir() {
            make_directories_writable(&child.path())?;
        }
    }
    Ok(())
}
