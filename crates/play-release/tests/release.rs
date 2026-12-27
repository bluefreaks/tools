use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const HOLD_REFUSED: &str = "Changes are sent for review automatically. The query parameter changesNotSentForReview must not be set.";
const REVIEW_REFUSED: &str = "Changes cannot be sent for review automatically. Please set the query parameter changesNotSentForReview to true. Once committed, the changes in this edit can be sent for review from the Google Play Console UI.";

struct Track {
    listing_refused: bool,
    bundles: Vec<Value>,
    live: Vec<Value>,
    edit: Vec<Value>,
    rejected: bool,
}

impl Track {
    fn update(&mut self, releases: Vec<Value>) -> Result<(), &'static str> {
        let count = |status| releases.iter().filter(|r| r["status"] == status).count();
        if count("completed") > 1 {
            return Err("Only one completed release is allowed.");
        }
        if releases
            .iter()
            .any(|r| r["status"] == "halted" && r["userFraction"].is_null())
        {
            return Err("HALTED release must have fraction");
        }
        if count("inProgress") > 0 && self.live.iter().all(|r| r["status"] == "draft") {
            return Err("The first release on a track cannot be staged");
        }
        self.edit = releases;
        Ok(())
    }

    fn commit(&mut self, query: &str) -> Result<(), &'static str> {
        assert!(query.contains("changesInReviewBehavior=ERROR_IF_IN_REVIEW"));
        match (self.rejected, query.contains("changesNotSentForReview=")) {
            (false, true) => Err(HOLD_REFUSED),
            (true, false) => Err(REVIEW_REFUSED),
            _ => {
                self.live.clone_from(&self.edit);
                Ok(())
            }
        }
    }

    fn respond(&mut self, method: &str, target: &str, body: &[u8]) -> Result<Value, &'static str> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let resource = path.rsplit_once("/applications/example%2Eapp").unwrap().1;
        match (method, resource) {
            ("GET", "/tracks/production/releases") if self.listing_refused => {
                Err("Listing releases quota exceeded.")
            }
            ("GET", "/tracks/production/releases") => {
                let served = self.live.iter().filter(|r| r["status"] != "draft");
                Ok(json!({ "releases": served.map(|r| json!({
                    "releaseLifecycleState": "RELEASE_LIFECYCLE_STATE_PUBLISHED",
                    "releaseName": r["name"],
                    "activeArtifacts": [{ "versionCode": version(r) }],
                })).collect::<Vec<_>>() }))
            }
            ("POST", "/edits") => {
                self.edit.clone_from(&self.live);
                Ok(json!({ "id": "7" }))
            }
            ("DELETE", "/edits/7") => Ok(json!({})),
            ("GET", "/edits/7/bundles") => Ok(json!({ "bundles": self.bundles })),
            ("POST", "/edits/7/bundles") => {
                let bundle =
                    json!({ "versionCode": 44, "sha256": hex::encode(Sha256::digest(body)) });
                self.bundles.push(bundle.clone());
                Ok(bundle)
            }
            ("GET", "/edits/7/tracks/production") => {
                Ok(json!({ "track": "production", "releases": self.edit }))
            }
            ("PUT", "/edits/7/tracks/production") => {
                let body: Value = serde_json::from_slice(body).unwrap();
                self.update(body["releases"].as_array().unwrap().clone())?;
                Ok(json!({ "track": "production", "releases": self.edit }))
            }
            ("POST", "/edits/7:commit") => {
                self.commit(query)?;
                Ok(json!({ "id": "7" }))
            }
            _ => panic!("unexpected {method} {target}"),
        }
    }
}

fn version(release: &Value) -> i64 {
    release["versionCodes"][0]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

fn serve(stream: TcpStream, track: &Mutex<Track>) {
    let mut reader = BufReader::new(stream);
    let mut head = reader
        .by_ref()
        .lines()
        .map(Result::unwrap)
        .take_while(|line| !line.is_empty());
    let start = head.next().unwrap();
    let length = head
        .filter_map(|line| {
            let line = line.to_ascii_lowercase();
            Some(
                line.strip_prefix("content-length:")?
                    .trim()
                    .parse()
                    .unwrap(),
            )
        })
        .last()
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let mut start = start.split(' ');
    let (method, target) = (start.next().unwrap(), start.next().unwrap());
    let (status, body) = match track.lock().unwrap().respond(method, target, &body) {
        Ok(body) => ("200 OK", body),
        Err(message) => (
            "400 Bad Request",
            json!({ "error": { "code": 400, "message": message, "status": "INVALID_ARGUMENT" } }),
        ),
    };
    let body = body.to_string();
    write!(
        reader.get_mut(),
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

struct Play {
    origin: String,
    notes: PathBuf,
    track: Arc<Mutex<Track>>,
}

impl Play {
    fn new(releases: &[(&str, &str, Option<f64>)]) -> Self {
        let live = releases
            .iter()
            .map(|(version, status, fraction)| {
                let mut release = json!({
                    "name": format!("1.0 ({version})"),
                    "status": status,
                    "versionCodes": [version],
                });
                if let Some(fraction) = fraction {
                    release["userFraction"] = json!(fraction);
                }
                release
            })
            .collect();
        let track = Arc::new(Mutex::new(Track {
            listing_refused: false,
            bundles: [41, 42, 43]
                .map(|code| json!({ "versionCode": code }))
                .into(),
            live,
            edit: Vec::new(),
            rejected: false,
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let notes =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("notes-{}.txt", address.port()));
        fs::write(&notes, "Fixes").unwrap();
        let served = Arc::clone(&track);
        thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &served);
            }
        });
        Self {
            origin: format!("http://{address}"),
            notes,
            track,
        }
    }

    fn promote(&self, version: &str, mode: &str, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_play-release"))
            .env("GOOGLE_PLAY_ACCESS_TOKEN", "token")
            .args(["--api-origin", &self.origin, "promote"])
            .args(["--package-name", "example.app", "--track", "production"])
            .args(["--version-code", version, "--mode", mode])
            .args(["--release-name", &format!("1.0 ({version})")])
            .args(["--locale", "ja-JP", "--release-notes-file"])
            .arg(&self.notes)
            .args(extra)
            .output()
            .unwrap()
    }

    fn accepts(&self, version: &str, mode: &str, extra: &[&str]) -> Value {
        let output = self.promote(version, mode, extra);
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn refuses(&self, version: &str, mode: &str, extra: &[&str]) -> String {
        let before = self.live();
        let output = self.promote(version, mode, extra);
        assert_eq!(output.status.code(), Some(1), "{mode}");
        assert_eq!(self.live(), before, "{mode}");
        String::from_utf8(output.stderr).unwrap()
    }

    fn live(&self) -> Vec<(i64, String, Option<f64>)> {
        let track = self.track.lock().unwrap();
        let mut releases: Vec<_> = track
            .live
            .iter()
            .map(|release| {
                (
                    version(release),
                    release["status"].as_str().unwrap().to_string(),
                    release["userFraction"].as_f64(),
                )
            })
            .collect();
        releases.sort_by_key(|(version, ..)| *version);
        releases
    }
}

fn release(version: i64, status: &str, fraction: Option<f64>) -> (i64, String, Option<f64>) {
    (version, status.into(), fraction)
}

#[test]
fn stage_adds_a_draft_without_changing_what_is_served() {
    let play = Play::new(&[("41", "completed", None), ("42", "inProgress", Some(0.1))]);
    assert_eq!(play.accepts("43", "stage", &[])["outcome"], "staged");
    assert_eq!(
        play.live(),
        [
            release(41, "completed", None),
            release(42, "inProgress", Some(0.1)),
            release(43, "draft", None),
        ]
    );
}

#[test]
fn an_unresolved_rejection_allows_only_a_held_draft() {
    let play = Play::new(&[("41", "completed", None), ("42", "inProgress", Some(0.1))]);
    play.track.lock().unwrap().rejected = true;
    for (version, mode) in [("43", "submit"), ("42", "halt"), ("42", "release")] {
        let message = play.refuses(version, mode, &[]);
        assert!(message.contains("rejected"), "{mode}: {message}");
        assert!(message.contains("Publishing overview"), "{mode}: {message}");
    }

    let staged = play.accepts("43", "stage", &[]);
    assert_eq!(staged["changesNotSentForReview"], true);
    assert!(play.live().contains(&release(43, "draft", None)));
}

#[test]
fn the_first_release_on_a_track_must_reach_everyone() {
    let play = Play::new(&[]);
    for (mode, extra) in [
        ("stage", &["--rollout-fraction", "0.1"][..]),
        ("submit", &["--rollout-fraction", "0.1"]),
        ("submit", &["--rollout-fraction", "0.1", "--dry-run"]),
    ] {
        let message = play.refuses("41", mode, extra);
        assert!(message.contains("--rollout-fraction 1.0"), "{message}");
    }
    play.accepts("41", "submit", &["--rollout-fraction", "1.0"]);
    assert_eq!(play.live(), [release(41, "completed", None)]);
}

#[test]
fn a_staged_rollout_can_be_halted_resumed_raised_and_completed() {
    let play = Play::new(&[("41", "completed", None), ("42", "inProgress", Some(0.1))]);
    let rollout = |status, fraction| {
        [
            release(41, "completed", None),
            release(42, status, Some(fraction)),
        ]
    };

    let planned = play.accepts("42", "halt", &["--dry-run"]);
    assert_eq!(planned["outcome"], "planned");
    assert_eq!(play.live(), rollout("inProgress", 0.1));

    assert_eq!(play.accepts("42", "halt", &[])["outcome"], "halted");
    assert_eq!(play.live(), rollout("halted", 0.1));
    let repeated = play.accepts("42", "halt", &[]);
    assert_eq!(repeated["outcome"], "already-halted");
    play.refuses("42", "release", &[]);

    play.accepts("42", "submit", &["--rollout-fraction", "0.1"]);
    assert_eq!(play.live(), rollout("inProgress", 0.1));
    play.accepts("42", "submit", &["--rollout-fraction", "0.5"]);
    assert_eq!(play.live(), rollout("inProgress", 0.5));

    play.accepts("42", "release", &[]);
    assert_eq!(play.live(), [release(42, "completed", None)]);
    play.refuses("42", "halt", &[]);
}

#[test]
fn a_release_needs_no_release_listing() {
    let play = Play::new(&[("41", "completed", None)]);
    play.track.lock().unwrap().listing_refused = true;

    let bundle = play.notes.with_extension("aab");
    fs::write(&bundle, "bundle").unwrap();
    let publish = |digest: &str| {
        Command::new(env!("CARGO_BIN_EXE_play-release"))
            .env("GOOGLE_PLAY_ACCESS_TOKEN", "token")
            .args(["--api-origin", &play.origin, "publish"])
            .args(["--package-name", "example.app", "--track", "production"])
            .args(["--version-code", "44", "--release-name", "1.0 (44)"])
            .args(["--locale", "ja-JP", "--release-notes-file"])
            .arg(&play.notes)
            .args(["--sha256", digest, "--bundle"])
            .arg(&bundle)
            .output()
            .unwrap()
    };
    let digest = hex::encode(Sha256::digest("bundle"));
    for outcome in ["published", "adopted"] {
        let output = publish(&digest);
        assert!(output.status.success(), "{output:?}");
        let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(receipt["tracks"][0]["outcome"], outcome);
        assert_eq!(play.live(), [release(44, "completed", None)]);
    }
    fs::write(&bundle, "another bundle").unwrap();
    let other = publish(&hex::encode(Sha256::digest("another bundle")));
    assert_eq!(other.status.code(), Some(1));

    play.accepts("42", "submit", &["--dry-run"]);
    play.accepts("42", "submit", &["--rollout-fraction", "0.1"]);
    play.accepts("42", "halt", &[]);
    play.accepts("42", "submit", &["--rollout-fraction", "0.5"]);
    play.accepts("42", "release", &[]);
    play.accepts("43", "stage", &[]);
}

#[test]
fn a_repeated_submission_reports_the_review_state() {
    let play = Play::new(&[("41", "completed", None)]);
    let repeated = play.accepts("41", "submit", &[]);
    assert_eq!(repeated["outcome"], "already-submitted");
    assert_eq!(
        repeated["releaseLifecycleState"],
        "RELEASE_LIFECYCLE_STATE_PUBLISHED"
    );
    play.track.lock().unwrap().listing_refused = true;
    let message = play.refuses("41", "submit", &[]);
    assert!(message.contains("quota"), "{message}");
}
