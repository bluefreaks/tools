use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use jiff::Timestamp;
use regex::Regex;

use crate::git::{Upstream, git};

#[derive(Default)]
struct Item {
    due: Option<Timestamp>,
    since: Option<String>,
    paths: Vec<String>,
    patterns: Vec<Regex>,
}

fn parse(text: &str) -> Result<Item> {
    let header = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---"))
        .context("no header between --- lines")?
        .0;
    let mut item = Item::default();
    for line in header.lines().filter(|line| !line.trim().is_empty()) {
        let (key, value) = line.split_once(':').context("expected key: value")?;
        let value = value.trim();
        match key.trim() {
            "due" => item.due = Some(value.parse().context("due needs a time with an offset")?),
            "since" => item.since = Some(value.to_owned()),
            "path" => item.paths.push(value.trim_end_matches('/').to_owned()),
            "match" => item.patterns.push(Regex::new(value)?),
            key => bail!("unknown key {key}"),
        }
    }
    let watches = !item.paths.is_empty() || !item.patterns.is_empty();
    ensure!(
        item.since.is_some() == watches,
        "since and path or match belong together"
    );
    ensure!(
        item.due.is_some() || watches,
        "nothing would wake this item"
    );
    Ok(item)
}

impl Item {
    fn watches(&self, file: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.is_match(file))
            || self.paths.iter().any(|path| {
                file.strip_prefix(path.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    }
}

/// Lines describing each item that needs work now, longest overdue first.
pub fn run(repo: &Path, upstream: &Upstream, items: &Path) -> Result<Vec<String>> {
    let now = Timestamp::now();
    let mut names = fs::read_dir(items)
        .with_context(|| format!("read {}", items.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    names.retain(|path| path.extension().is_some_and(|extension| extension == "md"));
    names.sort();

    let mut tip = None;
    let mut changes: HashMap<String, Vec<String>> = HashMap::new();
    let mut found = Vec::new();
    for path in names {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        // An item that cannot be read wakes its owner, because skipping it would lose it.
        let item = match fs::read_to_string(&path)
            .map_err(Into::into)
            .and_then(|text| parse(&text))
        {
            Ok(item) => item,
            Err(error) => {
                found.push((Timestamp::MIN, format!("{name}\tinvalid: {error:#}")));
                continue;
            }
        };
        if let Some(due) = item.due.filter(|due| *due <= now) {
            found.push((due, format!("{name}\tdue {due}")));
            continue;
        }
        let Some(since) = &item.since else { continue };
        let tip = match &tip {
            Some(tip) => tip,
            None => tip.insert(upstream.fetch(repo)?),
        };
        if !changes.contains_key(since) {
            let range = format!("{since}..{tip}");
            match git(
                repo,
                &[
                    "-c",
                    "core.quotePath=false",
                    "diff",
                    "--name-only",
                    "--no-renames",
                    &range,
                    "--",
                ],
            ) {
                Ok(files) => {
                    changes.insert(since.clone(), files.lines().map(str::to_owned).collect());
                }
                Err(_) => {
                    found.push((
                        Timestamp::MIN,
                        format!("{name}\tinvalid: unknown commit {since}"),
                    ));
                    continue;
                }
            }
        }
        let matched: Vec<_> = changes[since]
            .iter()
            .filter(|file| item.watches(file))
            .collect();
        if let Some(first) = matched.first() {
            let line = format!(
                "{name}\tchanged {since}..{tip}: {} file(s), such as {first}",
                matched.len()
            );
            found.push((now, line));
        }
    }
    found.sort_by_key(|(when, _)| *when);
    Ok(found.into_iter().map(|(_, line)| line).collect())
}
