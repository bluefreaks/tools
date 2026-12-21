use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use diffy::Line;
use diffy::patch_set::{FileOperation, ParseOptions, PatchSet};
use serde::Serialize;

fn git(repo: &Path, args: &[&str], paths: &[String]) -> Result<Vec<u8>> {
    ensure!(paths.iter().all(|path| !path.is_empty()), "empty Git path");
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "--no-replace-objects",
            "--no-lazy-fetch",
            "--literal-pathspecs",
        ])
        .args(args)
        .arg("--")
        .args(paths)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("could not run Git")?;
    const MAX_OUTPUT: u64 = 256 * 1024 * 1024;
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()
        .context("Git output pipe is missing")?
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut output);
    let exceeds_limit = output.len() as u64 > MAX_OUTPUT;
    if read.is_err() || exceeds_limit {
        let _ = child.kill();
    }
    let status = child.wait()?;
    read.context("could not read Git output")?;
    ensure!(!exceeds_limit, "Git output exceeds 256 MiB");
    ensure!(status.success(), "git {} failed ({status})", args[0]);
    Ok(output)
}

fn validate_oid(oid: &str) -> Result<()> {
    ensure!(
        matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')),
        "expected a complete Git object ID"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct Entry {
    path: String,
    bytes: Option<u64>,
}

pub fn inventory(
    repo: &Path,
    revision: &str,
    recursive: bool,
    paths: &[String],
) -> Result<Vec<Entry>> {
    validate_oid(revision)?;
    let mut args = vec![
        "ls-tree",
        "-t",
        "-z",
        "--full-tree",
        "--format=%(objectmode) %(objectsize)%x09%(path)",
    ];
    if recursive {
        args.push("-r");
    }
    args.push(revision);
    let output = git(repo, &args, paths)?;
    if output.is_empty() {
        return Ok(Vec::new());
    }
    output
        .strip_suffix(&[0])
        .context("unterminated git ls-tree output")?
        .split(|byte| *byte == 0)
        .map(|row| {
            let row = String::from_utf8_lossy(row);
            let (metadata, path) = row.split_once('\t').context("invalid git ls-tree row")?;
            let (mode, bytes) = metadata
                .split_once(' ')
                .context("invalid git ls-tree metadata")?;
            let bytes = match mode {
                "100644" | "100755" => Some(bytes.parse().context("invalid Git blob size")?),
                "040000" | "120000" | "160000" => None,
                _ => bail!("unexpected git ls-tree object mode"),
            };
            Ok(Entry {
                path: path.to_owned(),
                bytes,
            })
        })
        .collect()
}

#[derive(Serialize)]
pub struct Range {
    start: usize,
    count: usize,
}

#[derive(Default, Serialize)]
pub struct FilePatch {
    before: Vec<Range>,
    after: Vec<Range>,
    added: Vec<String>,
    removed: Vec<String>,
}

pub fn patch(
    repo: &Path,
    before: &str,
    after: &str,
    context: u32,
    edits: bool,
    paths: &[String],
) -> Result<BTreeMap<String, FilePatch>> {
    validate_oid(before)?;
    validate_oid(after)?;
    let output = git(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &format!("--unified={context}"),
            before,
            after,
        ],
        paths,
    )?;
    let mut files = BTreeMap::<String, FilePatch>::new();
    if output.is_empty() {
        return Ok(files);
    }
    for patch in PatchSet::parse_bytes(&output, ParseOptions::gitdiff()) {
        let patch = patch.context("could not parse Git patch")?;
        let path = match patch.operation().strip_prefix(1) {
            FileOperation::Create(path) | FileOperation::Delete(path) => path,
            FileOperation::Modify { original, modified } => {
                ensure!(original == modified, "unexpected Git patch path mismatch");
                modified
            }
            _ => bail!("unexpected rename or copy in Git patch"),
        };
        let file = files
            .entry(String::from_utf8_lossy(&path).into_owned())
            .or_default();
        if let Some(text) = patch.patch().as_text() {
            for hunk in text.hunks() {
                file.before.push(Range {
                    start: hunk.old_range().start(),
                    count: hunk.old_range().len(),
                });
                file.after.push(Range {
                    start: hunk.new_range().start(),
                    count: hunk.new_range().len(),
                });
                if edits {
                    for line in hunk.lines() {
                        let (edit, target) = match line {
                            Line::Insert(text) => (text, &mut file.added),
                            Line::Delete(text) => (text, &mut file.removed),
                            Line::Context(_) => continue,
                        };
                        let edit = edit.strip_suffix(b"\n").unwrap_or(edit);
                        target.push(String::from_utf8_lossy(edit).into_owned());
                    }
                }
            }
        }
    }
    Ok(files)
}

pub fn blame(
    repo: &Path,
    revision: &str,
    lines: &[usize],
    path: String,
) -> Result<BTreeMap<usize, String>> {
    validate_oid(revision)?;
    ensure!(
        lines.iter().all(|line| *line > 0),
        "source lines are one-based"
    );
    let mut lines = lines.to_vec();
    lines.sort_unstable();
    lines.dedup();
    let ranges: Vec<_> = lines
        .iter()
        .map(|line| format!("-L{line},{line}"))
        .collect();
    let mut args = vec!["blame", "--porcelain"];
    args.extend(ranges.iter().map(String::as_str));
    args.push(revision);
    let output = git(repo, &args, &[path])?;
    let mut indexed = BTreeMap::new();
    for row in String::from_utf8_lossy(&output).lines() {
        if row.starts_with('\t') {
            continue;
        }
        let mut fields = row.split_ascii_whitespace();
        let Some(commit) = fields.next().filter(|id| validate_oid(id).is_ok()) else {
            continue;
        };
        let line = fields.nth(1).context("invalid Git blame header")?.parse()?;
        ensure!(
            indexed.insert(line, commit.to_owned()).is_none(),
            "duplicate Git blame header"
        );
    }
    ensure!(
        indexed.keys().copied().eq(lines),
        "Git blame did not cover requested lines"
    );
    Ok(indexed)
}
