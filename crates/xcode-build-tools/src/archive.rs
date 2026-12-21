use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::Value;

#[derive(Args)]
pub struct VerifyFirebaseArchive {
    #[arg(long)]
    info: PathBuf,
    #[arg(long)]
    firebase: PathBuf,
    #[arg(long)]
    version: String,
    #[arg(long)]
    build_number: String,
}

impl VerifyFirebaseArchive {
    pub fn run(self) -> Result<()> {
        let info: Value = plist::from_file(&self.info)
            .with_context(|| format!("Read {}", self.info.display()))?;
        let firebase: Value = plist::from_file(&self.firebase)
            .with_context(|| format!("Read {}", self.firebase.display()))?;
        let matches_config = |key: &str, firebase_key: &str| {
            info[key]
                .as_str()
                .is_some_and(|value| !value.is_empty() && firebase[firebase_key] == value)
        };
        ensure!(
            matches_config("CFBundleIdentifier", "BUNDLE_ID"),
            "Archive bundle identifier does not match Firebase config"
        );
        ensure!(
            info["CFBundleShortVersionString"] == self.version
                && info["CFBundleVersion"] == self.build_number,
            "Archive version or build number does not match expected {} ({})",
            self.version,
            self.build_number
        );
        ensure!(
            matches_config("GIDClientID", "CLIENT_ID"),
            "Archive Google client ID does not match Firebase config"
        );
        let url_types = info["CFBundleURLTypes"]
            .as_array()
            .context("Expected CFBundleURLTypes array in archive Info.plist")?;
        let scheme = url_types
            .iter()
            .find(|url_type| url_type["CFBundleURLName"] == "google-sign-in")
            .and_then(|url_type| url_type["CFBundleURLSchemes"][0].as_str());
        ensure!(
            scheme
                .is_some_and(|value| !value.is_empty() && firebase["REVERSED_CLIENT_ID"] == value),
            "Archive Google Sign-In URL scheme does not match Firebase config"
        );
        Ok(())
    }
}
