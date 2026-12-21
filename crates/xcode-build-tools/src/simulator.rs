use std::cmp::Reverse;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::process::Command as Process;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde::Deserialize;
use tempfile::NamedTempFile;
use wait_timeout::ChildExt;

#[derive(Subcommand)]
pub enum Command {
    /// Select one connected iOS device or booted iOS simulator.
    SelectDestination {
        #[arg(long)]
        simulator_only: bool,
        #[arg(long, allow_hyphen_values = true)]
        device: Option<String>,
    },
    /// Select an existing managed simulator or a compatible runtime and device type.
    SelectSimulatorSlot {
        #[arg(long)]
        name: String,
        #[arg(long)]
        minimum: Option<String>,
        #[arg(long)]
        device_type: Option<String>,
        #[arg(long)]
        latest_runtime: bool,
    },
    /// Print the newest simulator test configuration within a products directory.
    LatestTestRun { directory: PathBuf },
    /// Run an Apple tool with a bounded wait.
    WithTimeout {
        #[arg(long)]
        seconds: u64,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<std::ffi::OsString>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PhysicalList {
    result: PhysicalResult,
}

#[derive(Deserialize)]
struct PhysicalResult {
    devices: Vec<PhysicalDevice>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PhysicalDevice {
    identifier: Option<String>,
    hardware_properties: Option<Hardware>,
    connection_properties: Option<Connection>,
    device_properties: Option<Properties>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Hardware {
    platform: String,
    reality: String,
    udid: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Connection {
    transport_type: Option<String>,
    tunnel_state: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Properties {
    name: Option<String>,
}

type SimulatorDevices = serde_json::Map<String, serde_json::Value>;

#[derive(Deserialize)]
struct SimulatorList {
    devices: SimulatorDevices,
    #[serde(default)]
    runtimes: Vec<Runtime>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulator {
    #[serde(default)]
    name: String,
    #[serde(default)]
    udid: String,
    state: Option<String>,
    is_available: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    platform: String,
    version: String,
    is_available: bool,
    #[serde(default)]
    supported_device_types: Vec<DeviceType>,
}

#[derive(Deserialize)]
struct DeviceType {
    identifier: String,
}

struct Destination {
    id: String,
    alternate_id: String,
    name: String,
    transport: String,
}

impl Destination {
    fn matches(&self, requested: &str) -> bool {
        requested.is_empty()
            || [&self.id, &self.alternate_id, &self.name]
                .iter()
                .any(|value| value.to_lowercase() == requested)
    }
}

impl Command {
    pub fn run(self) -> Result<()> {
        match self {
            Self::SelectDestination {
                simulator_only,
                device,
            } => select_destination(simulator_only, &device.unwrap_or_default()),
            Self::SelectSimulatorSlot {
                name,
                minimum,
                device_type,
                latest_runtime,
            } => select_slot(
                &name,
                minimum.as_deref(),
                device_type.as_deref(),
                latest_runtime,
            ),
            Self::LatestTestRun { directory } => latest_test_run(directory),
            Self::WithTimeout { seconds, command } => run_bounded(seconds, &command),
        }
    }
}

fn select_destination(simulator_only: bool, device: &str) -> Result<()> {
    let physical = if simulator_only {
        Vec::new()
    } else {
        let temp = NamedTempFile::new()?;
        let output = Process::new("xcrun")
            .args(["devicectl", "list", "devices", "--json-output"])
            .arg(temp.path())
            .output()?;
        ensure!(
            output.status.success(),
            "Failed to list physical iOS devices: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let listing: PhysicalList = serde_json::from_reader(File::open(temp.path())?)?;
        listing
            .result
            .devices
            .into_iter()
            .filter_map(|device| {
                let hw = device.hardware_properties?;
                let conn = device.connection_properties?;
                let transport = conn.transport_type?.to_lowercase();
                let alternate_id = device.identifier.unwrap_or_default();
                let id = hw
                    .udid
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| alternate_id.clone());
                let name = device
                    .device_properties
                    .and_then(|properties| properties.name)
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| id.clone());
                (hw.platform == "iOS"
                    && hw.reality == "physical"
                    && matches!(transport.as_str(), "wired" | "localnetwork")
                    && !conn
                        .tunnel_state
                        .is_some_and(|state| state.eq_ignore_ascii_case("unavailable"))
                    && !id.is_empty())
                .then_some(Destination {
                    id,
                    alternate_id,
                    name,
                    transport,
                })
            })
            .collect()
    };
    let output = Process::new("xcrun")
        .args(["simctl", "list", "devices", "booted", "--json"])
        .output()?;
    ensure!(
        output.status.success(),
        "Failed to list booted iOS simulators: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let listing: SimulatorList = serde_json::from_slice(&output.stdout)?;
    let mut simulators = Vec::new();
    for (runtime, devices) in listing.devices {
        if !runtime.contains(".iOS-") {
            continue;
        }
        for simulator in serde_json::from_value::<Vec<Simulator>>(devices)? {
            if simulator.is_available.unwrap_or(true)
                && simulator.state.as_deref() == Some("Booted")
                && !simulator.udid.is_empty()
            {
                simulators.push(Destination {
                    name: if simulator.name.is_empty() {
                        simulator.udid.clone()
                    } else {
                        simulator.name
                    },
                    id: simulator.udid,
                    alternate_id: String::new(),
                    transport: "simulator".into(),
                });
            }
        }
    }
    let requested = device.trim().to_lowercase();
    let first: Vec<_> = physical
        .iter()
        .filter(|item| item.matches(&requested))
        .collect();
    let second: Vec<_> = simulators
        .iter()
        .filter(|item| item.matches(&requested))
        .collect();
    match (first.as_slice(), second.as_slice()) {
        ([chosen], _) => println!(
            "device|{}|{}",
            chosen.id,
            chosen.name.replace(['\n', '\r'], " ")
        ),
        ([], [chosen]) => println!(
            "simulator|{}|{}",
            chosen.id,
            chosen.name.replace(['\n', '\r'], " ")
        ),
        _ => {
            for (label, devices) in [
                ("Connected physical iOS devices", &physical),
                ("Booted iOS simulators", &simulators),
            ] {
                if simulator_only && label.starts_with("Connected") {
                    continue;
                }
                eprintln!("{label}:");
                for target in devices {
                    eprintln!("  - {} ({}, {})", target.name, target.id, target.transport);
                }
            }
            bail!(
                "Expected one {} destination{}; found {}",
                if first.is_empty() {
                    "booted simulator"
                } else {
                    "connected physical"
                },
                if requested.is_empty() {
                    String::new()
                } else {
                    format!(" matching {device:?}")
                },
                if first.is_empty() {
                    second.len()
                } else {
                    first.len()
                }
            );
        }
    }
    Ok(())
}

fn version(text: &str) -> Result<Vec<u32>> {
    let mut parts: Vec<u32> = text
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .with_context(|| format!("Invalid runtime version {text:?}"))?;
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    Ok(parts)
}

fn select_slot(
    name: &str,
    minimum: Option<&str>,
    device_type: Option<&str>,
    latest_runtime: bool,
) -> Result<()> {
    let minimum = minimum.map(version).transpose()?.unwrap_or_default();
    let listing: SimulatorList = serde_json::from_reader(io::stdin().lock())?;
    let mut runtimes = Vec::new();
    for runtime in &listing.runtimes {
        if runtime.is_available && runtime.platform == "iOS" {
            let version = version(&runtime.version)?;
            if version >= minimum {
                runtimes.push((runtime, version));
            }
        }
    }
    if latest_runtime && let Some(latest) = runtimes.pop() {
        runtimes.clear();
        runtimes.push(latest);
    }
    let mut reusable = Vec::new();
    let mut stale = Vec::new();
    for (identifier, devices) in listing.devices {
        for simulator in serde_json::from_value::<Vec<Simulator>>(devices)? {
            if simulator.name != name {
                continue;
            }
            ensure!(
                !simulator.udid.is_empty() && !simulator.udid.contains([',', '|', '\n', '\r']),
                "Invalid managed simulator identifier"
            );
            if simulator.is_available == Some(true)
                && runtimes
                    .iter()
                    .any(|(runtime, _)| runtime.identifier == identifier)
            {
                reusable.push(simulator.udid);
            } else {
                stale.push(simulator.udid);
            }
        }
    }
    let (chosen, device_type, runtime) = if let Some((id, extras)) = reusable.split_first() {
        stale.splice(0..0, extras.iter().cloned());
        (id.as_str(), "", "")
    } else {
        let best = runtimes
            .iter()
            .filter_map(|(runtime, version)| {
                let mut iphones = runtime.supported_device_types.iter().filter(|device| {
                    device_type.map_or_else(
                        || device.identifier.contains(".iPhone-"),
                        |id| device.identifier == id,
                    )
                });
                let first = iphones.next()?;
                Some((
                    1 + iphones.count(),
                    version,
                    runtime.identifier.as_str(),
                    first.identifier.as_str(),
                ))
            })
            .max();
        best.map_or(("", "", ""), |(_, _, runtime, device)| {
            ("", device, runtime)
        })
    };
    println!("{chosen}|{device_type}|{runtime}|{}", stale.join(","));
    Ok(())
}

fn latest_test_run(directory: PathBuf) -> Result<()> {
    let mut candidates = Vec::new();
    for entry in
        fs::read_dir(&directory).with_context(|| format!("Read {}", directory.display()))?
    {
        let entry = entry?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if !name.starts_with('.') && name.ends_with(".xctestrun") && entry.path().is_file() {
            candidates.push((
                !name.contains("iphonesimulator"),
                Reverse(entry.metadata()?.modified()?),
                entry.path(),
            ));
        }
    }
    let (_, _, newest) = candidates
        .into_iter()
        .min()
        .with_context(|| format!("Missing .xctestrun bundle under {}", directory.display()))?;
    println!("{}", newest.display());
    Ok(())
}

fn run_bounded(seconds: u64, command: &[std::ffi::OsString]) -> Result<()> {
    use std::os::unix::process::ExitStatusExt;

    let mut process = Process::new(&command[0]).args(&command[1..]).spawn()?;
    if let Some(status) = process.wait_timeout(Duration::from_secs(seconds))? {
        std::process::exit(
            status
                .code()
                .unwrap_or(128 + status.signal().unwrap_or_default()),
        );
    }
    let _ = Process::new("/bin/kill")
        .args(["-TERM", &process.id().to_string()])
        .status();
    if process.wait_timeout(Duration::from_secs(3))?.is_none() {
        process.kill()?;
        process.wait()?;
    }
    eprintln!("Timed out after {seconds}s: {command:?}");
    std::process::exit(124);
}
