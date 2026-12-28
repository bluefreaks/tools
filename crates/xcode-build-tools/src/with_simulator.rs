use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use serde::Deserialize;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use wait_timeout::ChildExt;

const NAME: &str = "with-simulator-";
const QUERY: Duration = Duration::from_secs(120);
const BOOT: Duration = Duration::from_secs(900);

#[derive(clap::Args)]
pub struct WithSimulator {
    /// Oldest iOS version the simulator may run.
    #[arg(long)]
    minimum: Option<String>,
    /// Device to prefer when the newest runtime supports it.
    #[arg(long)]
    prefer: Option<String>,
    /// Command that receives the simulator in `SIMULATOR_UDID`.
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

#[derive(Deserialize)]
struct Listing {
    runtimes: Vec<Runtime>,
    devices: std::collections::HashMap<String, Vec<Device>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    #[serde(default)]
    platform: String,
    version: String,
    is_available: bool,
    #[serde(default)]
    supported_device_types: Vec<DeviceType>,
}

#[derive(Deserialize)]
struct DeviceType {
    identifier: String,
    name: String,
}

#[derive(Deserialize)]
struct Device {
    name: String,
    udid: String,
}

struct Simulator(String);

impl Drop for Simulator {
    fn drop(&mut self) {
        let _ = simctl(&["shutdown", &self.0], QUERY);
        if let Err(error) = simctl(&["delete", &self.0], QUERY) {
            eprintln!("with-simulator: {} was left behind: {error:#}", self.0);
        }
    }
}

fn simctl(args: &[&str], limit: Duration) -> Result<String> {
    let output = tempfile::NamedTempFile::new()?;
    let errors = tempfile::NamedTempFile::new()?;
    let mut child = Command::new("xcrun")
        .arg("simctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(output.reopen()?)
        .stderr(errors.reopen()?)
        .spawn()
        .context("Start xcrun simctl")?;
    let Some(status) = child.wait_timeout(limit)? else {
        child.kill()?;
        child.wait()?;
        bail!("simctl {} did not finish in {limit:?}", args[0]);
    };
    ensure!(
        status.success(),
        "simctl {} failed: {}",
        args[0],
        std::fs::read_to_string(errors.path())?.trim()
    );
    Ok(std::fs::read_to_string(output.path())?.trim().to_owned())
}

fn version(text: &str) -> Result<Vec<u32>> {
    let mut parts: Vec<u32> = text
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .with_context(|| format!("Invalid iOS version {text:?}"))?;
    while parts.last() == Some(&0) {
        parts.pop();
    }
    Ok(parts)
}

fn is_iphone(device: &&DeviceType) -> bool {
    device.name.starts_with("iPhone")
}

fn select<'a>(
    runtimes: &'a [Runtime],
    minimum: &[u32],
    prefer: Option<&str>,
) -> Result<(&'a str, &'a str)> {
    let mut newest: Option<(Vec<u32>, usize, &Runtime)> = None;
    for runtime in runtimes {
        if !runtime.is_available || runtime.platform != "iOS" {
            continue;
        }
        // Xcode can hold two builds of one version; the complete one supports more devices.
        let iphones = runtime
            .supported_device_types
            .iter()
            .filter(is_iphone)
            .count();
        let version = version(&runtime.version)?;
        if iphones > 0
            && version.as_slice() >= minimum
            && newest
                .as_ref()
                .is_none_or(|(best, count, _)| (&version, iphones) > (best, *count))
        {
            newest = Some((version, iphones, runtime));
        }
    }
    let (_, _, runtime) = newest.context("No available iOS Simulator runtime is new enough")?;
    let mut iphones = runtime.supported_device_types.iter().filter(is_iphone);
    let device = iphones
        .clone()
        .find(|device| Some(device.name.as_str()) == prefer)
        .or_else(|| iphones.next())
        .context("The iOS Simulator runtime supports no iPhone")?;
    Ok((&runtime.identifier, &device.identifier))
}

/// A run that was killed outright could not delete its simulator.
fn delete_abandoned(listing: &Listing) {
    for device in listing.devices.values().flatten() {
        let owner = device
            .name
            .strip_prefix(NAME)
            .and_then(|pid| pid.parse().ok())
            .and_then(Pid::from_raw);
        if owner.is_some_and(|pid| test_kill_process(pid).is_err()) {
            drop(Simulator(device.udid.clone()));
        }
    }
}

fn wait(child: &mut Child, signal: &AtomicUsize) -> Result<ExitCode> {
    loop {
        if let Some(status) = child.try_wait()? {
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
            return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
        }
        if signal.swap(0, Ordering::Relaxed) != 0 {
            let _ = kill_process(Pid::from_child(child), Signal::TERM);
        }
        sleep(Duration::from_millis(100));
    }
}

impl WithSimulator {
    pub fn run(self) -> Result<ExitCode> {
        let minimum = self.minimum.as_deref().map(version).transpose()?;
        let signal = Arc::new(AtomicUsize::new(0));
        for kind in [SIGHUP, SIGINT, SIGTERM] {
            signal_hook::flag::register_usize(kind, Arc::clone(&signal), kind as usize)?;
        }

        let listing: Listing = serde_json::from_str(&simctl(&["list", "--json"], QUERY)?)?;
        delete_abandoned(&listing);
        let (runtime, device) = select(
            &listing.runtimes,
            &minimum.unwrap_or_default(),
            self.prefer.as_deref(),
        )?;
        let name = format!("{NAME}{}", std::process::id());
        let simulator = Simulator(simctl(&["create", &name, device, runtime], QUERY)?);
        simctl(&["bootstatus", &simulator.0, "-b"], BOOT)?;
        let interrupted = signal.load(Ordering::Relaxed);
        if interrupted != 0 {
            return Ok(ExitCode::from(128 + u8::try_from(interrupted)?));
        }

        let mut child = Command::new(&self.command[0])
            .args(&self.command[1..])
            .env("SIMULATOR_UDID", &simulator.0)
            .spawn()
            .context("Start the command")?;
        wait(&mut child, &signal)
    }
}
