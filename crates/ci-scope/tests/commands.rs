use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

const TOOL: &str = "github:example/tools";

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Select checks for a move from v1.0.0 to v2.0.0, whose release manifest is `after`.
fn select(mode: &str, after: Option<&str>) -> serde_json::Value {
    let temp = TempDir::new().unwrap();
    let (root, bin) = (temp.path().join("repo"), temp.path().join("bin"));
    fs::create_dir(&root).unwrap();
    fs::create_dir(&bin).unwrap();
    script(
        &bin.join("mise"),
        r#"case $1 in tasks) echo '[]' ;; *) echo '{"tasks":[]}' ;; esac"#,
    );
    let after = after.map_or("exit 1".into(), |json| format!("echo '{json}'"));
    script(
        &bin.join("gh"),
        &format!(
            r#"[ "$1 $2 $4 $5" = "release download --repo example/tools" ] || exit 9
case $3 in v1.0.0) echo '{{"lint":"a","deploy":"a","sign":"a"}}' ;; *) {after} ;; esac"#
        ),
    );
    fs::write(
        root.join("policy.json"),
        serde_json::json!({
            "task_selector": "check:*",
            "full_output": "all",
            "full_paths": [],
            "tool_config_paths": ["mise.toml", "mise.lock"],
            "command_manifests": { TOOL: "commands.json" },
            "tool_tags": {
                TOOL: "full",
                format!("{TOOL}/lint"): ["lint"],
                format!("{TOOL}/sign"): [],
            },
            "outputs": { "lint": ["lint"], "test": ["test"] },
            "full_outputs": {},
            "native": {
                "shared_paths": [],
                "tool_config_paths": ["mise.toml"],
                "shared_tools": [TOOL],
                "platforms": {
                    "ios": { "paths": [], "tools": [format!("{TOOL}/sign")] },
                    "android": { "paths": [], "tools": [] }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    git(&root, &["init", "-q"]);
    let mut commits = Vec::new();
    for version in ["1.0.0", "2.0.0"] {
        fs::write(
            root.join("mise.toml"),
            format!("[tools]\n\"{TOOL}\" = \"{version}\"\n"),
        )
        .unwrap();
        fs::write(
            root.join("mise.lock"),
            format!("[[tools.\"{TOOL}\"]]\nversion = \"{version}\"\n"),
        )
        .unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", version]);
        commits.push(git(&root, &["rev-parse", "HEAD"]));
    }
    let output = Command::new(env!("CARGO_BIN_EXE_ci-scope"))
        .args([mode, "--config"])
        .arg(root.join("policy.json"))
        .arg("--root")
        .arg(&root)
        .args(["--base", &commits[0], "--head", &commits[1], "--json"])
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn flags(all: bool, lint: bool, test: bool) -> serde_json::Value {
    serde_json::json!({ "all": all, "lint": lint, "test": test })
}

#[test]
fn selects_only_the_checks_of_the_changed_command() {
    let changed = Some(r#"{"lint":"b","deploy":"a","sign":"a"}"#);
    assert_eq!(select("workflow", changed), flags(false, true, false));
    assert_eq!(
        select("native", changed),
        serde_json::json!({ "ios": false, "android": false })
    );
    let changed = Some(r#"{"lint":"a","deploy":"a","sign":"b"}"#);
    assert_eq!(select("workflow", changed), flags(false, false, false));
    assert_eq!(
        select("native", changed),
        serde_json::json!({ "ios": true, "android": false })
    );
}

#[test]
fn selects_everything_when_a_changed_command_has_no_tags() {
    for changed in [
        r#"{"lint":"a","deploy":"b","sign":"a"}"#,
        r#"{"lint":"a","sign":"a"}"#,
        r#"{"lint":"a","deploy":"a","sign":"a","new":"a"}"#,
    ] {
        assert_eq!(select("workflow", Some(changed)), flags(true, true, true));
        assert_eq!(
            select("native", Some(changed)),
            serde_json::json!({ "ios": true, "android": true })
        );
    }
}

#[test]
fn selects_everything_when_a_manifest_is_unavailable_or_invalid() {
    for manifest in [None, Some("not json")] {
        assert_eq!(select("workflow", manifest), flags(true, true, true));
        assert_eq!(
            select("native", manifest),
            serde_json::json!({ "ios": true, "android": true })
        );
    }
}
