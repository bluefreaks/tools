use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A checkout whose upstream has since changed `app/a.txt`. Returns the commit before that.
fn fixture() -> (TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    git(path, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(path, &["clone", "-q", "remote.git", "writer"]);
    let writer = path.join("writer");
    git(&writer, &["checkout", "-q", "-B", "main"]);
    git(&writer, &["commit", "-qm", "base", "--allow-empty"]);
    git(&writer, &["push", "-q", "origin", "main"]);
    git(path, &["clone", "-q", "remote.git", "repo"]);
    let since = git(&writer, &["rev-parse", "HEAD"]);
    fs::create_dir(writer.join("app")).unwrap();
    fs::write(writer.join("app/a.txt"), "a").unwrap();
    git(&writer, &["add", "."]);
    git(&writer, &["commit", "-qm", "change"]);
    git(&writer, &["push", "-q", "origin", "main"]);
    fs::create_dir(path.join("items")).unwrap();
    (root, since)
}

fn due(root: &Path) -> (Option<i32>, Vec<String>) {
    let output = Command::new(env!("CARGO_BIN_EXE_git-trunk"))
        .current_dir(root)
        .args(["due", "--repo", "repo", "items"])
        .output()
        .unwrap();
    let names = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.split('\t').next().unwrap().to_owned())
        .collect();
    (output.status.code(), names)
}

fn item(root: &Path, name: &str, header: &str) {
    let text = format!("---\n{header}\n---\n\nbody\n");
    fs::write(root.join("items").join(name).with_extension("md"), text).unwrap();
}

#[test]
fn only_items_that_need_work_are_listed_oldest_first() {
    let (root, since) = fixture();
    let root = root.path();
    item(root, "later", "due: 2999-01-01T00:00:00+09:00");
    item(root, "sibling", &format!("since: {since}\npath: app/a"));
    item(root, "unmatched", &format!("since: {since}\nmatch: ^web/"));
    assert_eq!(due(root), (Some(1), vec![]));

    item(root, "recent", "due: 2026-02-01T00:00:00+09:00");
    item(root, "old", "due: 2026-01-01T00:00:00+09:00");
    item(root, "directory", &format!("since: {since}\npath: app/"));
    item(root, "regex", &format!("since: {since}\nmatch: [.]txt$"));
    assert_eq!(
        due(root),
        (
            Some(0),
            ["old", "recent", "directory", "regex"]
                .map(str::to_owned)
                .into()
        )
    );
}

#[test]
fn a_handled_change_is_quiet_until_the_next_one() {
    let (root, _) = fixture();
    let root = root.path();
    let tip = git(&root.join("remote.git"), &["rev-parse", "main"]);
    item(root, "watch", &format!("since: {tip}\nmatch: ."));
    assert_eq!(due(root), (Some(1), vec![]));
}

#[test]
fn an_unreadable_item_wakes_its_owner() {
    let (root, _) = fixture();
    let root = root.path();
    item(root, "no-trigger", "");
    item(root, "typo", "deu: 2999-01-01T00:00:00+09:00");
    item(root, "no-offset", "due: 2999-01-01");
    item(
        root,
        "gone",
        "since: 1234567890123456789012345678901234567890\npath: app",
    );
    let (code, mut names) = due(root);
    names.sort();
    assert_eq!(code, Some(0));
    assert_eq!(names, ["gone", "no-offset", "no-trigger", "typo"]);
}

#[test]
fn a_missing_directory_is_an_error() {
    let (root, _) = fixture();
    fs::remove_dir(root.path().join("items")).unwrap();
    assert_eq!(due(root.path()).0, Some(2));
}
