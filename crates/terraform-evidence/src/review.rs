use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::sources::sha;

#[derive(Clone)]
struct Addresses(BTreeSet<String>);

fn addresses(text: &str) -> Result<Addresses> {
    if text.is_empty() {
        return Ok(Addresses(BTreeSet::new()));
    }
    Ok(Addresses(
        serde_json::from_str(text).context("expected addresses as a JSON array")?,
    ))
}

impl Addresses {
    /// The addresses that also appear in `changed`.
    fn within(&self, changed: &BTreeSet<String>) -> Vec<String> {
        self.0.intersection(changed).cloned().collect()
    }
}

#[derive(Args)]
pub struct Options {
    /// Policy executable that reads the plan as JSON on stdin and prints its review
    #[arg(long)]
    review_program: Option<PathBuf>,
    #[arg(long, allow_hyphen_values = true)]
    review_arg: Vec<OsString>,
    /// Commit trailer that carries the digest of an approved change
    #[arg(long, value_name = "KEY", requires = "approval_range")]
    approval_trailer: Option<String>,
    /// Commits whose trailers approve this plan, as BASE..HEAD; empty for none
    #[arg(long, value_name = "RANGE")]
    approval_range: Option<String>,
    /// Addresses a prerequisite environment still holds; a plan that changes one of them is held too
    #[arg(
        long,
        value_name = "ADDRESSES",
        default_value = "",
        value_parser = addresses
    )]
    prerequisite_held: Addresses,
    /// Digests that already wait for approval on the shared branch, which a preview does not report
    #[arg(
        long,
        value_name = "DIGESTS",
        default_value = "",
        value_delimiter = ' '
    )]
    already_held: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    complete: bool,
    held: Vec<Finding>,
    blocks_delivery: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    address: String,
    reason: String,
    effect: String,
    undo: String,
    digest: String,
}

/// What a held plan leaves unapplied, as stored in the deployment record.
#[derive(Serialize, Deserialize)]
pub struct Pending {
    pub addresses: BTreeSet<String>,
    pub blocks_delivery: bool,
    #[serde(default)]
    pub digests: BTreeSet<String>,
}

/// Trailer values in a commit range, one per digest.
pub fn approvals(key: &str, range: &str) -> Result<BTreeSet<String>> {
    let (base, head) = range
        .split_once("..")
        .context("expected an approval range of BASE..HEAD")?;
    sha(base)?;
    sha(head)?;
    let output = super::command_output(
        Command::new("git").args([
            "log",
            &format!("--format=%(trailers:key={key},valueonly)"),
            range,
            "--",
        ]),
        "git log",
    )?;
    Ok(String::from_utf8(output.stdout)?
        .split_whitespace()
        .map(str::to_owned)
        .collect())
}

/// The resources each resource and root output reads, with variables, locals and module outputs
/// followed to the resources behind them.
fn dependencies(dot: &str) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let edge = Regex::new(r#"^\s*"\[root\] ([^"]+)" -> "\[root\] ([^"]+)"$"#)?;
    let resource = Regex::new(r"^(?:module\.[\w-]+\.)*[a-z][a-z0-9]*_[a-z0-9_]*\.[\w-]+$")?;
    let root_output = Regex::new(r"^output\.[\w-]+$")?;
    let mut reads: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for captures in dot.lines().filter_map(|line| edge.captures(line)) {
        let (_, [from, to]) = captures.extract();
        if from.ends_with("(close)") || to.ends_with("(close)") {
            continue;
        }
        let to = to.trim_end_matches(" (expand)");
        reads.entry(to).or_default();
        reads
            .entry(from.trim_end_matches(" (expand)"))
            .or_default()
            .insert(to);
    }
    let mut result = BTreeMap::new();
    for node in reads
        .keys()
        .filter(|node| resource.is_match(node) || root_output.is_match(node))
    {
        let mut found = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut queue: Vec<&str> = reads[node].iter().copied().collect();
        while let Some(next) = queue.pop() {
            if !seen.insert(next) {
                continue;
            }
            if resource.is_match(next) {
                found.insert(next.to_owned());
            } else {
                queue.extend(&reads[next]);
            }
        }
        result.insert((*node).to_owned(), found);
    }
    ensure!(!result.is_empty(), "terraform graph has no resources");
    Ok(result)
}

impl Options {
    /// Reviews a plan and returns what it leaves unapplied, or `None` when all of it may be applied.
    pub fn review(
        &self,
        raw: &[u8],
        graph: &[u8],
        changed: BTreeSet<String>,
        environment: &str,
        summary: &std::path::Path,
    ) -> Result<Option<Pending>> {
        let program = self
            .review_program
            .as_ref()
            .context("missing --review-program")?;
        let mut plan: Value = serde_json::from_slice(raw).context("invalid terraform plan JSON")?;
        plan["dependencies"] = json!(dependencies(std::str::from_utf8(graph)?)?);
        let mut input = tempfile::tempfile()?;
        serde_json::to_writer(&mut input, &plan)?;
        input.flush()?;
        input.seek(SeekFrom::Start(0))?;
        let output = super::command_output(
            Command::new(program)
                .args(&self.review_arg)
                .stdin(Stdio::from(input)),
            "Terraform plan review",
        )?;
        let review: Review =
            serde_json::from_slice(&output.stdout).context("invalid Terraform plan review")?;
        ensure!(
            review.complete,
            "Terraform did not produce a complete plan for {environment}"
        );
        let approved = match (&self.approval_trailer, &self.approval_range) {
            (Some(key), Some(range)) if !range.is_empty() => approvals(key, range)?,
            _ => BTreeSet::new(),
        };
        let (approved, held): (Vec<_>, Vec<_>) = review
            .held
            .into_iter()
            .partition(|finding| approved.contains(&finding.digest));
        for finding in &approved {
            println!(
                "::notice::{environment}: approved {} ({})",
                finding.address, finding.digest
            );
        }
        let (waiting, held): (Vec<_>, Vec<_>) = held
            .into_iter()
            .partition(|finding| self.already_held.contains(&finding.digest));
        for finding in &waiting {
            println!(
                "::notice::{environment}: already held on the shared branch {} ({})",
                finding.address, finding.digest
            );
        }
        let earlier = self.prerequisite_held.within(&changed);
        for address in &earlier {
            println!("::notice::{environment} waits: an earlier environment still holds {address}");
        }
        if held.is_empty() && earlier.is_empty() {
            return Ok(None);
        }
        let mut text = String::new();
        if !held.is_empty() {
            text = format!("### Held for approval ({environment})\n");
        }
        for finding in &held {
            let trailer = self
                .approval_trailer
                .as_ref()
                .map_or_else(String::new, |key| format!(" | {key}: {}", finding.digest));
            println!(
                "::error title=Held for approval ({environment})::{}: {} | {} | {}{trailer}",
                finding.address, finding.reason, finding.effect, finding.undo
            );
            use std::fmt::Write as _;
            write!(
                text,
                "\n- `{}`: {}\n  - {}\n  - {}\n  - `{}`",
                finding.address,
                finding.reason,
                finding.effect,
                finding.undo,
                trailer.trim_start_matches(" | ")
            )?;
        }
        super::plan::append(summary, &text)?;
        Ok(Some(Pending {
            addresses: changed,
            blocks_delivery: review.blocks_delivery,
            digests: held.into_iter().map(|finding| finding.digest).collect(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::dependencies;

    #[test]
    fn follows_values_to_the_resources_behind_them() {
        let graph = dependencies(
            r#"digraph {
        "[root] output.inputs" -> "[root] local.inputs (expand)"
        "[root] local.inputs (expand)" -> "[root] module.app.output.bucket (expand)"
        "[root] module.app.output.bucket (expand)" -> "[root] module.app.google_storage_bucket.files (expand)"
        "[root] module.app.google_storage_bucket.files (expand)" -> "[root] module.app.var.name (expand)"
        "[root] module.app.var.name (expand)" -> "[root] google_project_service.shared (expand)"
        "[root] module.app (close)" -> "[root] google_dns_record_set.apart (expand)"
}"#,
        )
        .unwrap();
        assert_eq!(
            graph["output.inputs"].iter().collect::<Vec<_>>(),
            ["module.app.google_storage_bucket.files"]
        );
        assert_eq!(
            graph["module.app.google_storage_bucket.files"]
                .iter()
                .collect::<Vec<_>>(),
            ["google_project_service.shared"]
        );
    }
}
