use super::{current_files, export, matches_edition, revision, validate_current};
use crate::{
    policy::{Edition, History, Impact, Policy, Version, date},
    repository::{archive, field, publish, read, tree},
};
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use std::{collections::BTreeMap, io::ErrorKind};

pub fn bump(
    policy: &Policy,
    today: NaiveDate,
    base: &str,
    changes: Vec<String>,
    effective: Option<String>,
    notice: Option<String>,
) -> Result<()> {
    let tree = tree(base)?;
    let mut classes = BTreeMap::new();
    let mut has_notice = false;
    for item in &changes {
        let (doc, class) = item.split_once('=').context("expected DOCUMENT=CLASS")?;
        let rule = policy
            .documents
            .get(doc)
            .and_then(|doc| doc.changes.get(class))
            .with_context(|| format!("{doc}: {class} does not apply"))?;
        has_notice |= rule.notice_days.is_some();
        ensure!(
            classes.insert(doc, (class, rule)).is_none(),
            "{doc}: choose exactly one change classification"
        );
    }
    ensure!(
        notice.is_none() || has_notice,
        "--notice-on requires a substantive change"
    );
    ensure!(
        !has_notice || (notice.is_some() && effective.is_some()),
        "use --notice-on and --effective for substantive changes"
    );
    if let Some(notice) = &notice {
        date(notice)?;
    }
    let effective = effective.as_deref().map(date).transpose()?.unwrap_or(today);
    ensure!(effective >= today, "--effective must be {today} or later");
    let mut history = History::parse(&read(&policy.history)?, policy)?;
    let mut writes = Vec::new();
    let mut messages = Vec::new();
    for (name, doc) in &policy.documents {
        let files = current_files(policy, name, &tree)?;
        let mut changed = false;
        for file in &files {
            changed |= file.changed()?;
        }
        if !changed {
            continue;
        }
        let (class, rule) = classes
            .remove(name.as_str())
            .with_context(|| format!("{name}: choose a change classification"))?;
        let impact = Impact {
            change: class.to_owned(),
            notice_on: notice.clone().filter(|_| rule.notice_days.is_some()),
        };
        let renews = doc
            .renews(&impact, effective)
            .with_context(|| name.clone())?;
        let first = files.first().context("missing locale")?;
        let published = first
            .baseline
            .as_ref()
            .map(|text| {
                let rev = revision(doc, &first.path, text)?;
                Version::parse(&rev.version)
            })
            .transpose()?;
        let version = Version::next(published, today)?.to_string();
        doc.validate_version(&version)?;
        let mut editions = history.get(name)?;
        if editions.last().is_some_and(|last| last.version == version) {
            editions.pop();
        }
        let previous = editions
            .last()
            .with_context(|| format!("{name}: missing published edition"))?;
        let effective_text = effective.to_string();
        ensure!(
            previous.effective_on <= effective_text,
            "{name}: revisions must take effect in publication order"
        );
        for file in files {
            let prior = file.baseline.with_context(|| {
                format!(
                    "{}: expected published version {}",
                    file.path.display(),
                    previous.version
                )
            })?;
            ensure!(
                matches_edition(revision(doc, &file.path, &prior)?, previous),
                "{}: expected published version {}",
                file.path.display(),
                previous.version
            );
            if effective > today {
                let snapshot = archive(&file.path, &previous.version)?;
                match std::fs::read_to_string(&snapshot) {
                    Ok(text) => ensure!(
                        text == prior,
                        "{}: archived text differs from the published edition",
                        snapshot.display()
                    ),
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e).with_context(|| snapshot.display().to_string()),
                }
                writes.push((snapshot, prior));
            }
            let mut text = file.text;
            revision(doc, &file.path, &text)?;
            text.replace_range(field(&file.path, &text, "version")?, &version);
            text.replace_range(field(&file.path, &text, "effectiveDate")?, &effective_text);
            writes.push((file.path, text));
        }
        let agreement_version = previous.agreement_version.as_ref().map(|prior| {
            if renews {
                version.clone()
            } else {
                prior.clone()
            }
        });
        editions.push(Edition {
            version: version.clone(),
            effective_on: effective_text,
            impact: Some(impact),
            agreement_version,
        });
        history.set(name, &editions)?;
        messages.push(format!(
            "{name}: {version} ({class}, effective {effective})"
        ));
    }
    if let Some((name, (class, _))) = classes.first_key_value() {
        bail!("{class} requires a changed document: {name}");
    }
    if writes.is_empty() {
        return Ok(());
    }
    writes.push((policy.history.clone(), history.render()?));
    let validated = validate_current(policy, today, |path| {
        if let Some((_, text)) = writes.iter().find(|(target, _)| target == path) {
            Ok(text.clone())
        } else {
            read(path)
        }
    })?;
    writes.push((policy.output.clone(), export(policy, &validated)?));
    publish(writes)?;
    for line in messages {
        println!("{line}");
    }
    println!("Generated document versions: {}", policy.output.display());
    Ok(())
}
