mod play;
mod promote;

use std::{
    fs,
    path::PathBuf,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use play::{DEFAULT_ORIGIN, Play, Release, decimal_version};

#[derive(Parser)]
#[command(about = "Verify and deliver Google Play release edits")]
struct Cli {
    /// HTTPS Android Publisher origin (loopback HTTP is allowed for tests).
    #[arg(long, global = true, default_value = DEFAULT_ORIGIN)]
    api_origin: String,
    /// Name of the environment variable with the Play OAuth access token.
    #[arg(long, global = true, default_value = "GOOGLE_PLAY_ACCESS_TOKEN")]
    token_env: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Verify or upload a bundle and release it to each selected track.
    Publish {
        #[command(flatten)]
        release: ReleaseArgs,
        #[arg(long)]
        bundle: PathBuf,
        #[arg(long)]
        sha256: String,
        #[arg(long, required = true)]
        track: Vec<String>,
    },
    /// Stage, submit, halt or complete rollout for an already uploaded bundle.
    Promote {
        #[command(flatten)]
        release: ReleaseArgs,
        #[arg(long)]
        track: String,
        #[arg(long, value_enum)]
        mode: Mode,
        #[arg(long, default_value = "1.0")]
        rollout_fraction: String,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args)]
struct ReleaseArgs {
    #[arg(long)]
    package_name: String,
    #[arg(long, value_parser = parse_version)]
    version_code: String,
    #[arg(long)]
    release_name: String,
    #[arg(long, requires = "release_notes_file")]
    locale: Option<String>,
    #[arg(long, requires = "locale")]
    release_notes_file: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Stage,
    Submit,
    Halt,
    Release,
}

fn parse_version(version: &str) -> Result<String, String> {
    if decimal_version(version) {
        Ok(version.into())
    } else {
        Err("expected a positive decimal version code".into())
    }
}

fn fraction(value: &str) -> Result<f64> {
    let decimal = value.split_once('.');
    let whole = decimal.map_or(value, |(whole, _)| whole);
    let decimal_valid = decimal.is_none_or(|(_, digits)| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    });
    let number = value
        .parse::<f64>()
        .with_context(|| format!("invalid rollout fraction: {value}"))?;
    ensure!(
        (whole == "1" || (decimal.is_some() && (whole == "0" || whole.is_empty())))
            && decimal_valid
            && number > 0.0
            && number <= 1.0
            && (whole != "1"
                || decimal.is_none_or(|(_, digits)| digits.bytes().all(|b| b == b'0'))),
        "invalid rollout fraction: {value}"
    );
    Ok(number)
}

fn note(args: &ReleaseArgs, required: bool) -> Result<Option<Value>> {
    ensure!(!args.release_name.is_empty(), "missing release name");
    ensure!(!args.package_name.is_empty(), "missing package name");
    let Some(path) = &args.release_notes_file else {
        ensure!(!required, "missing release notes file");
        return Ok(None);
    };
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let text = text.trim_end_matches('\n');
    ensure!(!text.is_empty(), "empty release notes");
    let locale = args.locale.as_deref().context("missing locale")?;
    ensure!(!locale.is_empty(), "missing locale");
    Ok(Some(json!([{ "language": locale, "text": text }])))
}

fn new_release(
    args: &ReleaseArgs,
    status: &str,
    notes: Option<Value>,
    rollout: Option<f64>,
) -> Release {
    let mut metadata = serde_json::Map::new();
    if let Some(notes) = notes {
        metadata.insert("releaseNotes".into(), notes);
    }
    if let Some(rollout) = rollout {
        metadata.insert("userFraction".into(), json!(rollout));
    }
    Release {
        name: Some(args.release_name.clone()),
        status: Some(status.into()),
        version_codes: Some(vec![args.version_code.clone()]),
        metadata,
    }
}

fn poll(timeout: Duration, delay: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(delay);
    }
}

fn verify_digest(
    observed: Option<&str>,
    expected: &str,
    origin: &str,
    version: &str,
) -> Result<()> {
    ensure!(
        observed.is_some_and(|sha| sha.eq_ignore_ascii_case(expected)),
        "{origin} SHA mismatch for {version}"
    );
    Ok(())
}

fn is_served(play: &Play, id: &str, track: &str, release: &ReleaseArgs) -> Result<bool> {
    let releases = play.track(id, track)?.releases.unwrap_or_default();
    let Some(found) = releases
        .iter()
        .find(|item| item.contains(&release.version_code) && item.status_is("completed"))
    else {
        return Ok(false);
    };
    ensure!(
        found.name.as_deref() == Some(&release.release_name),
        "Play {track} name mismatch"
    );
    Ok(true)
}

/// Reads the live state after a commit whose answer was lost. A new edit starts as a copy of it.
fn is_committed(play: &Play, tracks: &[&String], release: &ReleaseArgs) -> Result<bool> {
    let id = play.create_edit()?;
    let served = tracks.iter().try_fold(true, |all, track| {
        Ok(all && is_served(play, &id, track, release)?)
    });
    play.remove_edit(&id);
    served
}

fn publish(
    play: &Play,
    release: &ReleaseArgs,
    bytes: &[u8],
    digest: &str,
    tracks: &[String],
    notes: Value,
) -> Result<Value> {
    let version = &release.version_code;
    let id = play.create_edit()?;
    let result = (|| -> Result<Vec<&String>> {
        let mut pending = Vec::new();
        for track in tracks {
            if !is_served(play, &id, track, release)? {
                pending.push(track);
            }
        }
        play.retry(|| {
            if let Some(existing) = play.bundle(&id, version)? {
                return verify_digest(existing.sha256.as_deref(), digest, "existing", version);
            }
            ensure!(!pending.is_empty(), "adopted versionCode {version} missing");
            let upload = play.upload(&id, bytes)?;
            ensure!(
                upload
                    .version_code
                    .is_some_and(|code| code.to_string() == *version),
                "versionCode mismatch"
            );
            verify_digest(upload.sha256.as_deref(), digest, "uploaded", version)
        })?;
        if pending.is_empty() {
            play.remove_edit(&id);
            return Ok(pending);
        }
        let prepared = new_release(release, "completed", Some(notes), None);
        for track in &pending {
            let updated = play.update_track(&id, track, std::slice::from_ref(&prepared))?;
            require_updated(updated, track, release, "completed")?;
        }
        play.commit(&id, false, || {
            poll(play.commit_poll, play.poll_delay, || {
                is_committed(play, &pending, release).unwrap_or(false)
            })
        })?;
        Ok(pending)
    })();
    let pending = result.inspect_err(|_| play.remove_edit(&id))?;
    let receipts: Vec<_> = tracks
        .iter()
        .map(|track| {
            let published = pending.contains(&track);
            json!({ "outcome": if published { "published" } else { "adopted" }, "track": track })
        })
        .collect();
    Ok(json!({ "bundleSha256": digest, "tracks": receipts }))
}

fn require_updated(
    updated: play::Track,
    track: &str,
    release: &ReleaseArgs,
    status: &str,
) -> Result<()> {
    let found = updated
        .releases
        .iter()
        .flatten()
        .find(|item| item.contains(&release.version_code));
    ensure!(
        updated.track.as_deref() == Some(track)
            && found.is_some_and(|item| item.status_is(status)
                && item.name.as_deref() == Some(&release.release_name)),
        "Play {track} mismatch: expected {} {status}, got {}",
        release.version_code,
        found
            .and_then(|item| item.status.as_deref())
            .unwrap_or("missing")
    );
    Ok(())
}

struct Promotion<'a> {
    play: &'a Play,
    release: &'a ReleaseArgs,
    track: &'a str,
    mode: Mode,
    fraction: f64,
    dry_run: bool,
    notes: Option<Value>,
}

fn run(cli: Cli) -> Result<Value> {
    match cli.command {
        Command::Publish {
            release,
            bundle,
            sha256,
            track,
        } => {
            let notes = note(&release, true)?.context("missing release notes")?;
            ensure!(
                track
                    .iter()
                    .enumerate()
                    .all(|(i, value)| { !value.is_empty() && !track[..i].contains(value) }),
                "publication tracks must be distinct and nonempty"
            );
            let bytes = fs::read(&bundle).with_context(|| format!("read {}", bundle.display()))?;
            let digest = hex::encode(Sha256::digest(&bytes));
            verify_digest(
                Some(&sha256),
                &digest,
                "local artifact",
                &release.version_code,
            )?;
            let play = Play::new(cli.api_origin, &release.package_name, &cli.token_env)?;
            publish(&play, &release, &bytes, &digest, &track, notes)
        }
        Command::Promote {
            release,
            track,
            mode,
            rollout_fraction,
            dry_run,
        } => {
            let notes = note(&release, matches!(mode, Mode::Stage | Mode::Submit))?;
            let fraction = fraction(&rollout_fraction)?;
            ensure!(!track.is_empty(), "missing track");
            let play = Play::new(cli.api_origin, &release.package_name, &cli.token_env)?;
            Promotion {
                play: &play,
                release: &release,
                track: &track,
                mode,
                fraction,
                dry_run,
                notes,
            }
            .run()
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(receipt) => {
            println!("{receipt}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
