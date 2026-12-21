mod policy;
mod publication;
mod repository;

use anyhow::{Context, Result, bail, ensure};
use chrono::{FixedOffset, NaiveDate, Utc};
use clap::{Parser, Subcommand};
use policy::{Document, Edition, History, Policy, Version, date};
use repository::{archive, at, field, git, publish, read, restored, tree};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::LazyLock,
};

static ARCHIVED: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"-[0-9]{4}\.[0-9]{1,2}\.[0-9]+\.md$").unwrap());
static IDENTIFIER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*$").unwrap());

#[derive(Parser)]
#[command(
    version,
    about = "Validate, publish and export versioned Markdown documents"
)]
struct Args {
    #[arg(long)]
    policy: PathBuf,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Validate current and archived editions, then write the TypeScript export
    Generate,
    /// Validate against an immutable Git baseline
    Check {
        #[arg(long)]
        base: String,
    },
    /// Record revisions for documents changed since the Git baseline
    Bump {
        #[arg(long)]
        base: String,
        #[arg(long, value_name = "DOCUMENT=CLASS")]
        change: Vec<String>,
        #[arg(long)]
        effective: Option<String>,
        #[arg(long)]
        notice_on: Option<String>,
    },
}

#[derive(Debug, PartialEq)]
struct Revision {
    version: String,
    effective: String,
}

struct CurrentFile {
    path: PathBuf,
    text: String,
    baseline: Option<String>,
}

impl CurrentFile {
    fn changed(&self) -> Result<bool> {
        let redact = |text: &str| -> Result<String> {
            let mut result = text.to_owned();
            result.replace_range(field(&self.path, text, "version")?, "");
            Ok(result)
        };
        Ok(match &self.baseline {
            None => true,
            Some(prior) => redact(prior)? != redact(&self.text)?,
        })
    }
}

fn revision(doc: &Document, path: &Path, text: &str) -> Result<Revision> {
    let version = text[field(path, text, "version")?].to_owned();
    doc.validate_version(&version)
        .with_context(|| path.display().to_string())?;
    let effective = text[field(path, text, "effectiveDate")?].to_owned();
    date(&effective).with_context(|| path.display().to_string())?;
    Ok(Revision { version, effective })
}

fn matches_edition(revision: Revision, edition: &Edition) -> bool {
    revision.version == edition.version && revision.effective == edition.effective_on
}

fn document_path(policy: &Policy, locale: &str, name: &str) -> PathBuf {
    policy.directory.join(locale).join(format!("{name}.md"))
}

fn current_files(policy: &Policy, name: &str, tree: &str) -> Result<Vec<CurrentFile>> {
    policy
        .locales
        .iter()
        .map(|locale| {
            let path = document_path(policy, locale, name);
            Ok(CurrentFile {
                text: read(&path)?,
                baseline: at(tree, &path)?,
                path,
            })
        })
        .collect()
}

fn validate_current(
    policy: &Policy,
    today: NaiveDate,
    load: impl Fn(&Path) -> Result<String>,
) -> Result<History> {
    let history = History::parse(&load(&policy.history)?, policy)?;
    let today = today.to_string();
    for (name, doc) in &policy.documents {
        let editions = history.get(name)?;
        ensure!(
            editions.iter().any(|e| e.effective_on <= today),
            "{name}: missing active edition"
        );
        let latest = editions.last().context("missing latest edition")?;
        for locale in &policy.locales {
            let path = document_path(policy, locale, name);
            ensure!(
                matches_edition(revision(doc, &path, &load(&path)?)?, latest),
                "{}: update the revision history with document-revisions bump",
                path.display()
            );
            for pair in editions
                .windows(2)
                .filter(|pair| pair[1].effective_on > today)
            {
                let path = archive(&path, &pair[0].version)?;
                ensure!(
                    matches_edition(revision(doc, &path, &load(&path)?)?, &pair[0]),
                    "{}: invalid previous edition",
                    path.display()
                );
            }
        }
    }
    Ok(history)
}

fn export(policy: &Policy, history: &History) -> Result<String> {
    ensure!(
        IDENTIFIER.is_match(&policy.variable),
        "invalid TypeScript identifier"
    );
    ensure!(
        !policy.header.contains(['\r', '\n']),
        "expected single-line source header"
    );
    let mut source = format!(
        "// {}\nexport const {} = {{\n",
        policy.header, policy.variable
    );
    for name in &policy.export {
        let key = if IDENTIFIER.is_match(name) {
            name.clone()
        } else {
            serde_json::to_string(name)?
        };
        writeln!(source, "  {key}: [")?;
        for edition in history.get(name)? {
            let agreement = edition
                .agreement_version
                .context("export needs agreement versions")?;
            writeln!(
                source,
                "    {{\n      agreementVersion: {},\n      effectiveOn: {},\n      version: {},\n    }},",
                serde_json::to_string(&agreement)?,
                serde_json::to_string(&edition.effective_on)?,
                serde_json::to_string(&edition.version)?
            )?;
        }
        source.push_str("  ],\n");
    }
    source.push_str("} as const;\n");
    Ok(source)
}

fn check_archives(policy: &Policy, tree: &str) -> Result<()> {
    let directory = policy
        .directory
        .to_str()
        .context("non-UTF-8 document directory")?;
    let changed = git(
        &[
            "--literal-pathspecs",
            "diff",
            "-z",
            "--name-only",
            "--no-renames",
            "--diff-filter=MDT",
            tree,
            "--",
            directory,
        ],
        None,
    )?;
    if let Some(name) = changed
        .split_terminator('\0')
        .find(|name| ARCHIVED.is_match(name))
    {
        bail!("{name}: already published archive changed");
    }
    let mut versions = BTreeMap::new();
    for locale in &policy.locales {
        let folder = policy.directory.join(locale);
        for entry in std::fs::read_dir(&folder).with_context(|| folder.display().to_string())? {
            let path = entry?.path();
            let Some(name) = path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| ARCHIVED.is_match(s))
            else {
                continue;
            };
            let Some(doc) = policy
                .documents
                .iter()
                .find(|(id, _)| name.starts_with(&format!("{id}-")))
                .map(|(_, doc)| doc)
            else {
                continue;
            };
            let rev = revision(doc, &path, &read(&path)?)?;
            if let Some(first) = versions.insert(
                name.to_owned(),
                Revision {
                    version: rev.version.clone(),
                    effective: rev.effective.clone(),
                },
            ) {
                ensure!(
                    first == rev,
                    "{name}: locales need the same version and effectiveDate"
                );
            }
        }
    }
    Ok(())
}

fn check(policy: &Policy, today: NaiveDate, base: &str) -> Result<()> {
    let history = validate_current(policy, today, read)?;
    let tree = tree(base)?;
    let baseline = at(&tree, &policy.history)?
        .map(|text| History::parse(&text, policy))
        .transpose()?;
    check_archives(policy, &tree)?;
    for (name, doc) in &policy.documents {
        let files = current_files(policy, name, &tree)?;
        if let Some(baseline) = &baseline {
            let mut old = baseline.get(name)?;
            if old.is_empty() && doc.allow_unrecorded_baseline {
                let first = files.first().context("missing locale")?;
                if let Some(text) = &first.baseline {
                    let revision = revision(doc, &first.path, text)?;
                    old.push(Edition {
                        version: revision.version,
                        effective_on: revision.effective,
                        impact: None,
                        agreement_version: None,
                    });
                }
            }
            let editions = history.get(name)?;
            ensure!(
                editions.starts_with(&old),
                "{name}: already published history changed"
            );
            for edition in &editions[old.len()..] {
                ensure!(
                    edition.impact.is_some(),
                    "{name}: revision {} needs a change classification",
                    edition.version
                );
            }
            if let Some(previous) = old.last().filter(|_| editions.len() > old.len()) {
                for file in &files {
                    let snapshot = archive(&file.path, &previous.version)?;
                    match std::fs::read_to_string(&snapshot) {
                        Ok(text) => ensure!(
                            Some(&text) == file.baseline.as_ref(),
                            "{}: archived text differs from the published edition",
                            snapshot.display()
                        ),
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        Err(e) => return Err(e).with_context(|| snapshot.display().to_string()),
                    }
                }
            }
        }
        for file in files {
            let Some(prior) = file.baseline.filter(|prior| prior != &file.text) else {
                continue;
            };
            let published = Version::parse(&revision(doc, &file.path, &prior)?.version)?;
            let current = Version::parse(&revision(doc, &file.path, &file.text)?.version)?;
            ensure!(
                current > published
                    || (current < published
                        && restored(&tree_revision(base)?, &file.path, &file.text)?),
                "{}: changed since {} without a version above {published}. Run document-revisions bump.",
                file.path.display(),
                base.chars().take(10).collect::<String>()
            );
        }
    }
    println!("Document versions are valid against {base}");
    Ok(())
}

fn tree_revision(base: &str) -> Result<String> {
    Ok(git(
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
        None,
    )?
    .trim()
    .to_owned())
}

fn execute(args: Args) -> Result<()> {
    let policy: Policy =
        serde_json::from_str(&read(&args.policy)?).context("invalid revision policy")?;
    let offset = policy
        .offset_minutes
        .checked_mul(60)
        .and_then(FixedOffset::east_opt)
        .context("invalid calendar offset")?;
    let today = Utc::now().with_timezone(&offset).date_naive();
    let entries = policy.locales.iter().chain(policy.documents.keys());
    for value in entries {
        ensure!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid path component {value:?}"
        );
    }
    ensure!(
        !policy.locales.is_empty() && !policy.documents.is_empty(),
        "policy needs locales and documents"
    );
    let _lock = repository::lock(&policy.lock)?;
    match args.action {
        Action::Generate => {
            let history = validate_current(&policy, today, read)?;
            publish(vec![(policy.output.clone(), export(&policy, &history)?)])?;
            println!("Generated document versions: {}", policy.output.display());
        }
        Action::Check { base } => check(&policy, today, &base)?,
        Action::Bump {
            base,
            change,
            effective,
            notice_on,
        } => publication::bump(&policy, today, &base, change, effective, notice_on)?,
    }
    Ok(())
}

fn main() -> Result<()> {
    execute(Args::parse())
}
