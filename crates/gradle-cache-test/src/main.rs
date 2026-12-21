use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use shared_cache::{Cache, CacheLock, Lease, MarkerLocation, cache_key, remove};

#[derive(Parser)]
#[command(about = "Run Gradle with a leased read-only dependency cache")]
struct Args {
    #[arg(long)]
    cache: PathBuf,
    #[arg(long)]
    user_home: PathBuf,
    #[arg(long)]
    work_dir: PathBuf,
    #[arg(long)]
    key_root: PathBuf,
    #[arg(long, required = true)]
    key_input: Vec<String>,
    #[arg(long)]
    keep: usize,
    #[arg(long)]
    wait_seconds: u64,
    #[arg(last = true, required = true, num_args = 1..)]
    command: Vec<OsString>,
}

#[derive(Debug)]
struct GradleExit(i32);
impl std::fmt::Display for GradleExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Gradle exited with status {}", self.0)
    }
}
impl std::error::Error for GradleExit {}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(
                error
                    .downcast_ref::<GradleExit>()
                    .map_or(1, |error| error.0 as u8),
            )
        }
    }
}

fn run(args: &Args) -> Result<()> {
    let paths: Vec<_> = args.key_input.iter().map(String::as_str).collect();
    let key = cache_key(&args.key_root, &paths, true)?;
    let timeout = Duration::from_secs(args.wait_seconds);
    let cache_path = std::path::absolute(&args.cache)?;
    let user_home = std::path::absolute(&args.user_home)?;
    let cache = Cache::new(&cache_path, MarkerLocation::Inside);
    let interrupt = Arc::new(AtomicUsize::new(0));
    for signal in [libc::SIGINT, libc::SIGTERM] {
        signal_hook::flag::register_usize(signal, Arc::clone(&interrupt), signal as usize)?;
    }
    fs::create_dir_all(&user_home)?;
    let worktree = CacheLock::wait_exclusive(&user_home.join(".access.lock"), timeout)?;
    let lease = cache.lease(&key, timeout, |stage, lock| {
        let home = stage.join("home");
        fs::create_dir(&home)?;
        warm(&cache, &cache_path.join(&key), &home, lock)?;
        let mut command = gradle(args, &home);
        command.env_remove("GRADLE_RO_DEP_CACHE");
        worktree.protect(&mut command)?;
        lock.protect(&mut command)?;
        run_gradle(&mut command, &interrupt)?;
        prepare_entry(&home, &stage.join("entry"))
    })?;
    sync_wrapper(&lease, &user_home, &key, &worktree)?;
    if !lease.seeded() {
        let mut command = gradle(args, &user_home);
        command.env("GRADLE_RO_DEP_CACHE", lease.path().join("ro"));
        worktree.protect(&mut command)?;
        lease.protect(&mut command)?;
        run_gradle(&mut command, &interrupt)?;
    }
    drop(lease);
    cache.prune(args.keep)
}

fn gradle(args: &Args, home: &Path) -> Command {
    let mut command = Command::new(&args.command[0]);
    command
        .args(&args.command[1..])
        .current_dir(&args.work_dir)
        .env("GRADLE_USER_HOME", home)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    command
}

fn run_gradle(command: &mut Command, interrupt: &AtomicUsize) -> Result<()> {
    let pending = interrupt.load(Ordering::Relaxed) as i32;
    if pending != 0 {
        return Err(GradleExit(128 + pending).into());
    }
    let mut child = command.process_group(0).spawn().context("start Gradle")?;
    let group = -(child.id() as i32);
    let mut stopping = None;
    loop {
        if let Some(status) = child.try_wait()? {
            let code = stopping.map_or_else(
                || {
                    status
                        .code()
                        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
                },
                |(signal, _)| 128 + signal,
            );
            if code == 0 {
                return Ok(());
            }
            return Err(GradleExit(code).into());
        }
        if let Some((_, started)) = stopping {
            if Instant::now().duration_since(started) >= Duration::from_secs(5) {
                unsafe { libc::kill(group, libc::SIGKILL) };
            }
        } else {
            let signal = interrupt.load(Ordering::Relaxed) as i32;
            if signal != 0 {
                unsafe { libc::kill(group, libc::SIGTERM) };
                stopping = Some((signal, Instant::now()));
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn copy_tree(source: &Path, destination: &Path, locks: &[&CacheLock]) -> Result<()> {
    let mut copy = Command::new("cp");
    if cfg!(target_os = "macos") {
        copy.arg("-cRp");
    } else {
        copy.args(["--reflink=auto", "-a"]);
    }
    fs::create_dir_all(
        destination
            .parent()
            .context("copy destination needs a parent")?,
    )?;
    for lock in locks {
        lock.protect(&mut copy)?;
    }
    if !copy.arg(source).arg(destination).status()?.success() {
        remove(destination)?;
        let mut fallback = Command::new("cp");
        for lock in locks {
            lock.protect(&mut fallback)?;
        }
        let status = fallback.arg("-Rp").arg(source).arg(destination).status()?;
        ensure!(
            status.success(),
            "copy {} to {} failed ({status})",
            source.display(),
            destination.display()
        );
    }
    Ok(())
}

fn warm(cache: &Cache, target: &Path, home: &Path, lock: &CacheLock) -> Result<()> {
    for candidate in cache.try_recent(target)? {
        let Some(previous) = cache.try_read(&candidate)? else {
            continue;
        };
        if warm_from(previous.path(), home, &[lock, previous.lock()]).is_ok() {
            return Ok(());
        }
        remove(&home.join("wrapper"))?;
        remove(&home.join("caches"))?;
    }
    Ok(())
}

fn warm_from(previous: &Path, home: &Path, locks: &[&CacheLock]) -> Result<()> {
    let dists = previous.join("wrapper/dists");
    if dists.is_dir() {
        copy_tree(&dists, &home.join("wrapper/dists"), locks)?;
    }
    let modules = previous.join("ro/modules-2");
    if modules.is_dir() {
        let target = home.join("caches/modules-2");
        copy_tree(&modules, &target, locks)?;
        set_module_permissions(&target, false)?;
    }
    Ok(())
}

fn set_module_permissions(path: &Path, read_only: bool) -> Result<()> {
    let metadata = path.symlink_metadata()?;
    let mode = metadata.permissions().mode();
    if metadata.is_dir() {
        if !read_only {
            fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700))?;
        }
        for child in fs::read_dir(path)? {
            set_module_permissions(&child?.path(), read_only)?;
        }
    } else if read_only {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if name == "gc.properties" || name.ends_with(".lock") {
            fs::remove_file(path)?;
        } else if !metadata.is_symlink() {
            fs::set_permissions(path, fs::Permissions::from_mode(mode & !0o222))?;
        }
    } else if !metadata.is_symlink() {
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200))?;
    }
    Ok(())
}

fn prepare_entry(home: &Path, entry: &Path) -> Result<()> {
    let modules = home.join("caches/modules-2");
    ensure!(
        modules.symlink_metadata().is_ok_and(|entry| entry.is_dir()),
        "Gradle seed produced no modules-2 directory at {}",
        modules.display()
    );
    let ro = entry.join("ro");
    fs::create_dir_all(&ro)?;
    let read_only = ro.join("modules-2");
    fs::rename(modules, &read_only)?;
    set_module_permissions(&read_only, true)?;
    let dists = home.join("wrapper/dists");
    if dists.is_dir() {
        let wrapper = entry.join("wrapper");
        fs::create_dir(&wrapper)?;
        fs::rename(dists, wrapper.join("dists"))?;
    }
    Ok(())
}

fn sync_wrapper(lease: &Lease, home: &Path, key: &str, worktree: &CacheLock) -> Result<()> {
    let source = lease.path().join("wrapper/dists");
    if !source.is_dir() {
        return Ok(());
    }
    let destination = home.join("wrapper/dists");
    let hash = destination.join(".hash");
    if hash.is_file() && fs::read_to_string(hash)?.trim() == key {
        return Ok(());
    }
    let stage = home.join("wrapper/.dists.stage");
    remove(&stage)?;
    copy_tree(&source, &stage, &[worktree, lease.lock()])?;
    fs::write(stage.join(".hash"), format!("{key}\n"))?;
    remove(&destination)?;
    fs::rename(stage, destination)?;
    Ok(())
}
