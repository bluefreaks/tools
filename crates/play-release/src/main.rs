mod play;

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

use play::{DEFAULT_ORIGIN, Play, Release, Summary, decimal_version};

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

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Mode {
    Stage,
    Submit,
    Halt,
    Release,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Submit => "submit",
            Self::Halt => "halt",
            Self::Release => "release",
        }
    }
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

fn summary_for(play: &Play, track: &str, version: &str) -> Result<Option<Summary>> {
    Ok(play
        .summaries(track)?
        .into_iter()
        .find(|s| s.contains(version)))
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

impl Promotion<'_> {
    fn run(self) -> Result<Value> {
        let play = self.play;
        let ver = &self.release.version_code;
        let id = play.create_edit()?;
        let result = (|| {
            ensure!(
                play.retry(|| play.bundle(&id, ver))?.is_some(),
                "versionCode {ver} has not been uploaded to Google Play yet"
            );
            let track = play.track(&id, self.track)?;
            let mut releases = track.releases.unwrap_or_default();
            match self.mode {
                Mode::Stage | Mode::Submit => self.stage_or_submit(&id, &mut releases),
                Mode::Halt => self.end_rollout(&id, &mut releases, "halted"),
                Mode::Release => self.end_rollout(&id, &mut releases, "completed"),
            }
        })();
        if result.is_err() {
            play.remove_edit(&id);
        }
        result
    }

    fn receipt(&self, outcome: &str) -> Value {
        json!({
            "dryRun": self.dry_run,
            "mode": self.mode.as_str(),
            "outcome": outcome,
            "track": self.track,
            "versionCode": self.release.version_code,
        })
    }

    fn end_rollout(&self, id: &str, releases: &mut Vec<Release>, status: &str) -> Result<Value> {
        let release = releases
            .iter_mut()
            .find(|item| item.contains(&self.release.version_code))
            .with_context(|| {
                format!(
                    "versionCode {} is not present on the {} track",
                    self.release.version_code, self.track
                )
            })?;
        if release.status_is(status) {
            self.play.remove_edit(id);
            let mut receipt = self.receipt(&format!("already-{status}"));
            receipt["status"] = json!(status);
            return Ok(receipt);
        }
        ensure!(
            release.status_is("inProgress"),
            "Expected an active rollout on {} for {}, found {}",
            self.track,
            self.release.version_code,
            release.status.as_deref().unwrap_or("missing")
        );
        let mut receipt = self.receipt(if self.dry_run { "planned" } else { status });
        receipt["status"] = json!(status);
        if self.dry_run {
            self.play.remove_edit(id);
            return Ok(receipt);
        }
        if status == "completed" {
            releases.retain(|item| !item.status_is("completed"));
        }
        for release in releases
            .iter_mut()
            .filter(|item| item.contains(&self.release.version_code))
        {
            if release.name.is_none() {
                release.name = Some(self.release.release_name.clone());
            }
            if let Some(notes) = &self.notes {
                release
                    .metadata
                    .insert("releaseNotes".into(), notes.clone());
            }
            if status == "completed" {
                release.metadata.remove("userFraction");
            }
            release.status = Some(status.into());
            release.version_codes = Some(vec![self.release.version_code.clone()]);
        }
        self.play.update_track(id, self.track, releases)?;
        self.play.commit(id, false, || false)?;
        Ok(receipt)
    }

    fn stage_or_submit(&self, id: &str, releases: &mut Vec<Release>) -> Result<Value> {
        let desired = if self.mode == Mode::Stage {
            "draft"
        } else if self.fraction < 1.0 {
            "inProgress"
        } else {
            "completed"
        };
        let fraction = (desired == "inProgress").then_some(self.fraction);
        let exists = releases.iter().any(|item| {
            item.contains(&self.release.version_code)
                && item.status_is(desired)
                && item.metadata.get("userFraction").and_then(Value::as_f64) == fraction
        });
        if self.mode == Mode::Submit
            && exists
            && let Some(existing) = summary_for(self.play, self.track, &self.release.version_code)?
                .filter(|s| s.lifecycle_is("IN_REVIEW") || s.lifecycle_is("PUBLISHED"))
        {
            self.play.remove_edit(id);
            let mut receipt = self.receipt("already-submitted");
            receipt["status"] = json!(desired);
            receipt["releaseLifecycleState"] = json!(existing.release_lifecycle_state);
            return Ok(receipt);
        }
        ensure!(
            self.fraction >= 1.0
                || releases.iter().any(|item| {
                    item.status_is("completed") && !item.contains(&self.release.version_code)
                }),
            "The {} track has no earlier completed release, and Google Play does not allow a staged rollout for the first release on a track. Use --rollout-fraction 1.0",
            self.track
        );
        let payload = new_release(self.release, desired, self.notes.clone(), fraction);
        if self.dry_run {
            self.play.remove_edit(id);
            let mut receipt = self.receipt("planned");
            receipt["plannedRelease"] = json!(payload);
            return Ok(receipt);
        }
        releases.retain(|item| {
            !item.contains(&self.release.version_code)
                && match desired {
                    "draft" => !item.status_is("draft"),
                    "inProgress" => item.status_is("completed"),
                    _ => false,
                }
        });
        releases.push(payload);
        let updated = self.play.update_track(id, self.track, releases)?;
        require_updated(updated, self.track, self.release, desired)?;
        let held = self.play.commit(id, desired == "draft", || false)?;
        let mut receipt = self.receipt(if self.mode == Mode::Stage {
            "staged"
        } else {
            "submitted"
        });
        receipt["status"] = json!(desired);
        if held {
            receipt["changesNotSentForReview"] = json!(true);
        }
        if let Some(fraction) = fraction {
            receipt["userFraction"] = json!(fraction);
        }
        Ok(receipt)
    }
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
