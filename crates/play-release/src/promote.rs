use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Mode, Promotion, Release, new_release, require_updated};

impl Promotion<'_> {
    pub(super) fn run(self) -> Result<Value> {
        let play = self.play;
        let id = play.create_edit()?;
        let result = (|| {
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

    fn receipt(&self, outcome: &str, status: &str) -> Value {
        json!({
            "dryRun": self.dry_run,
            "mode": self.mode,
            "outcome": outcome,
            "status": status,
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
            return Ok(self.receipt(&format!("already-{status}"), status));
        }
        ensure!(
            release.status_is("inProgress"),
            "Expected an active rollout on {} for {}, found {}",
            self.track,
            self.release.version_code,
            release.status.as_deref().unwrap_or("missing")
        );
        let receipt = self.receipt(if self.dry_run { "planned" } else { status }, status);
        if self.dry_run {
            self.play.remove_edit(id);
            return Ok(receipt);
        }
        release
            .name
            .get_or_insert_with(|| self.release.release_name.clone());
        if let Some(notes) = &self.notes {
            release
                .metadata
                .insert("releaseNotes".into(), notes.clone());
        }
        release.status = Some(status.into());
        if status == "completed" {
            release.metadata.remove("userFraction");
            releases.retain(|item| {
                !item.status_is("completed") || item.contains(&self.release.version_code)
            });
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
        let version = &self.release.version_code;
        let current = releases.iter().find(|item| item.contains(version));
        if let Some(item) = current {
            if self.mode == Mode::Stage {
                ensure!(
                    item.status_is("draft"),
                    "Cannot turn an existing release of {version} into a draft"
                );
                if item.name.as_ref() == Some(&self.release.release_name)
                    && item.metadata.get("releaseNotes") == self.notes.as_ref()
                {
                    self.play.remove_edit(id);
                    return Ok(self.receipt("already-staged", desired));
                }
            } else if item.status_is(desired)
                && item.metadata.get("userFraction").and_then(Value::as_f64) == fraction
                && let Some(existing) = self
                    .play
                    .summaries(self.track)?
                    .into_iter()
                    .find(|s| s.contains(version) && s.submitted())
            {
                self.play.remove_edit(id);
                let mut receipt = self.receipt("already-submitted", desired);
                receipt["releaseLifecycleState"] = json!(existing.release_lifecycle_state);
                return Ok(receipt);
            }
        } else {
            ensure!(
                self.play.retry(|| self.play.bundle(id, version))?.is_some(),
                "versionCode {version} has not been uploaded to Google Play yet"
            );
        }
        ensure!(
            self.fraction >= 1.0
                || releases.iter().any(|item| {
                    item.status_is("completed") && !item.contains(&self.release.version_code)
                }),
            "The {} track has no earlier completed release, and Google Play does not allow a staged rollout for the first release on a track. Use --rollout-fraction 1.0",
            self.track
        );
        let mut payload = new_release(self.release, desired, self.notes.clone(), fraction);
        if let Some(item) = current {
            payload.version_codes.clone_from(&item.version_codes);
        }
        if self.dry_run {
            self.play.remove_edit(id);
            let mut receipt = self.receipt("planned", desired);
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
        let mut receipt = self.receipt(
            if self.mode == Mode::Stage {
                "staged"
            } else {
                "submitted"
            },
            desired,
        );
        if held {
            receipt["changesNotSentForReview"] = json!(true);
        }
        if let Some(fraction) = fraction {
            receipt["userFraction"] = json!(fraction);
        }
        Ok(receipt)
    }
}
