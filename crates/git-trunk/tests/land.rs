use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::Duration;

use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        git(path, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        git(path, &["clone", "-q", "remote.git", "repo"]);
        let repo = path.join("repo");
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["checkout", "-q", "-B", "main"]);
        fs::write(repo.join("shared"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// A worktree based on the current upstream with one committed file.
    fn change(&self, name: &str, file: &str, text: &str) -> PathBuf {
        let tree = self.path(name);
        let repo = self.path("repo");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                tree.to_str().unwrap(),
                "origin/main",
            ],
        );
        fs::write(tree.join(file), text).unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", name]);
        tree
    }

    fn start(&self, change: &Path, verify: &str) -> Child {
        self.command(change, &["--", "sh", "-euc", verify])
            .spawn()
            .unwrap()
    }

    fn command(&self, change: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_git-trunk"));
        command
            .current_dir(change)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("ROOT", self.root.path())
            .args(["land", "--tree"])
            .arg(self.path("land"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Starts the first change, then the others once its verification is running.
    fn start_all(&self, names: [&str; 4], verify: &str) -> Vec<Child> {
        let changes = names.map(|name| self.change(name, name, name));
        let mut children = vec![self.start(&changes[0], verify)];
        while self.runs() == 0 {
            assert!(children[0].try_wait().unwrap().is_none(), "ended early");
            sleep(Duration::from_millis(20));
        }
        children.extend(changes[1..].iter().map(|change| self.start(change, verify)));
        children
    }

    fn land(&self, change: &Path, verify: &str) -> Output {
        self.start(change, verify).wait_with_output().unwrap()
    }

    fn upstream_files(&self) -> Vec<String> {
        git(
            &self.path("remote.git"),
            &["ls-tree", "--name-only", "main"],
        )
        .lines()
        .map(str::to_owned)
        .collect()
    }

    fn runs(&self) -> usize {
        fs::read_to_string(self.path("runs")).map_or(0, |log| log.lines().count())
    }
}

/// Logs each run. The first one lasts until four changes wait, so the rest form one batch.
const GATHER: &str = r#"
    echo run >> "$ROOT/runs"
    if [ "$(wc -l < "$ROOT/runs")" -eq 1 ]; then
        while [ "$(ls "$ROOT/repo/.git/git-trunk/origin-main" | wc -l)" -lt 4 ]; do sleep 0.05; done
    fi
"#;

#[test]
fn waiting_changes_share_one_verification() {
    let fixture = Fixture::new();
    for child in fixture.start_all(["a", "b", "c", "d"], GATHER) {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let commit = String::from_utf8(output.stdout).unwrap();
        git(
            &fixture.path("remote.git"),
            &["merge-base", "--is-ancestor", commit.trim(), "main"],
        );
    }
    assert_eq!(fixture.upstream_files(), ["a", "b", "c", "d", "shared"]);
    assert_eq!(fixture.runs(), 2);
}

#[test]
fn a_failing_change_does_not_block_the_others() {
    let fixture = Fixture::new();
    let verify = format!("{GATHER}\n test ! -e bad");
    let names = ["a", "bad", "c", "d"];
    for (name, child) in names.into_iter().zip(fixture.start_all(names, &verify)) {
        let status = child.wait_with_output().unwrap().status;
        assert_eq!(
            status.code(),
            Some(if name == "bad" { 4 } else { 0 }),
            "{name}"
        );
    }
    assert_eq!(fixture.upstream_files(), ["a", "c", "d", "shared"]);
}

#[test]
fn a_conflict_is_reported_and_leaves_the_change_untouched() {
    let fixture = Fixture::new();
    let first = fixture.change("first", "shared", "one\n");
    let second = fixture.change("second", "shared", "two\n");
    let tip = git(&second, &["rev-parse", "HEAD"]);
    assert!(fixture.land(&first, "true").status.success());
    assert_eq!(fixture.land(&second, "true").status.code(), Some(3));
    assert_eq!(git(&second, &["rev-parse", "HEAD"]), tip);
    assert_eq!(git(&second, &["status", "--porcelain"]), "");
}

#[test]
fn a_passing_recheck_replaces_another_verification_when_upstream_moved() {
    // (recheck, verifications)
    for (recheck, runs) in [(None, 2), (Some("exit 1"), 2), (Some("test -e other"), 1)] {
        let fixture = Fixture::new();
        let other = fixture.change("other", "other", "other");
        let change = fixture.change("change", "change", "change");
        let verify = format!(
            "echo run >> \"$ROOT/runs\"; if [ ! -e other ]; then git -C '{}' push -q origin HEAD:main; fi",
            other.display()
        );
        let mut args = Vec::new();
        args.extend(
            recheck
                .map(|command| ["--recheck", command])
                .into_iter()
                .flatten(),
        );
        args.extend(["--", "sh", "-euc", &verify]);
        let output = fixture.command(&change, &args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fixture.upstream_files(), ["change", "other", "shared"]);
        assert_eq!(fixture.runs(), runs, "{recheck:?}");
    }
}

#[test]
fn a_conflict_that_appears_during_verification_is_reported() {
    let fixture = Fixture::new();
    let other = fixture.change("other", "shared", "one\n");
    let change = fixture.change("change", "shared", "two\n");
    let verify = format!("git -C '{}' push -q origin HEAD:main", other.display());
    assert_eq!(fixture.land(&change, &verify).status.code(), Some(3));
    assert_eq!(
        git(&fixture.path("remote.git"), &["show", "main:shared"]),
        "one"
    );
}

#[test]
fn an_abandoned_change_is_not_landed() {
    let fixture = Fixture::new();
    let queue = fixture.path("repo/.git/git-trunk/origin-main");
    let gone = fixture.change("gone", "gone", "gone");
    fs::create_dir_all(&queue).unwrap();
    fs::write(queue.join("0-1"), git(&gone, &["rev-parse", "HEAD"])).unwrap();
    let change = fixture.change("change", "change", "change");
    assert!(fixture.land(&change, "true").status.success());
    assert_eq!(fixture.upstream_files(), ["change", "shared"]);
    assert_eq!(fs::read_dir(&queue).unwrap().count(), 0);
}

#[test]
fn uncommitted_changes_are_refused() {
    let fixture = Fixture::new();
    let change = fixture.change("change", "change", "change");
    fs::write(change.join("draft"), "draft").unwrap();
    assert_eq!(fixture.land(&change, "true").status.code(), Some(2));
    assert_eq!(fixture.upstream_files(), ["shared"]);
}

#[test]
fn a_commit_lands_without_its_own_worktree() {
    let fixture = Fixture::new();
    let change = fixture.change("change", "change", "change");
    let tip = git(&change, &["rev-parse", "HEAD"]);
    let repo = fixture.path("repo");
    git(&repo, &["worktree", "remove", change.to_str().unwrap()]);
    fs::write(repo.join("draft"), "draft").unwrap();
    let output = fixture
        .command(&repo, &["--commit", &tip, "--", "test", "-e", "change"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fixture.upstream_files(), ["change", "shared"]);
    assert!(repo.join("draft").exists());
}
