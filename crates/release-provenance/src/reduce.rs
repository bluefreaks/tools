use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Item {
    category: String,
    id: String,
}

#[derive(Deserialize)]
struct Claim {
    item: Item,
    destinations: Vec<String>,
}

#[derive(Deserialize)]
struct Revision {
    revision: String,
    hidden: bool,
    review_required: Vec<Item>,
    undoes: Vec<String>,
    claims: Vec<Claim>,
    revert: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Event {
    item: Item,
    revision: String,
    destinations: Vec<String>,
    sources: Vec<String>,
    hidden: bool,
    #[serde(default)]
    reverted: bool,
}

#[derive(Deserialize)]
pub struct Input {
    revisions: Vec<Revision>,
    order: Vec<String>,
    verified: Vec<Event>,
    destinations: Vec<String>,
}

#[derive(Serialize)]
pub struct Output {
    events: Vec<Event>,
    hidden: Vec<String>,
    active: Vec<Event>,
    reverted: Vec<Event>,
    by_source: Vec<(String, Vec<Event>)>,
}

fn merge(
    grouped: &mut IndexMap<Item, Event>,
    event: Event,
    revision: &str,
    hidden: &HashSet<&str>,
) {
    let merged = grouped.entry(event.item.clone()).or_insert_with(|| Event {
        revision: revision.to_owned(),
        item: event.item.clone(),
        destinations: Vec::new(),
        sources: Vec::new(),
        hidden: hidden.contains(revision),
        reverted: false,
    });
    union(&mut merged.destinations, event.destinations);
    merged.hidden |= event.hidden
        || event
            .sources
            .iter()
            .any(|source| hidden.contains(source.as_str()));
    union(&mut merged.sources, event.sources);
    merged.reverted |= event.reverted;
}

fn union(list: &mut Vec<String>, incoming: Vec<String>) {
    for entry in incoming {
        if !list.contains(&entry) {
            list.push(entry);
        }
    }
}

fn for_revision(
    entry: &Revision,
    direct: Option<&Vec<Event>>,
    originals: Vec<Event>,
    hidden: &HashSet<&str>,
) -> Vec<Event> {
    let revision = &entry.revision;
    let mut grouped = IndexMap::new();
    for link in direct.into_iter().flatten() {
        merge(&mut grouped, link.clone(), revision, hidden);
    }
    for mut original in originals {
        original.reverted = !original.reverted;
        original.sources = vec![revision.clone()];
        merge(&mut grouped, original, revision, hidden);
    }
    for claim in &entry.claims {
        if claim.destinations.is_empty() || grouped.contains_key(&claim.item) {
            continue;
        }
        merge(
            &mut grouped,
            Event {
                item: claim.item.clone(),
                revision: revision.clone(),
                destinations: claim.destinations.clone(),
                sources: vec![revision.clone()],
                hidden: entry.hidden,
                reverted: entry.revert,
            },
            revision,
            hidden,
        );
    }
    grouped.into_values().collect()
}

fn project(
    events: Vec<Event>,
    hidden: HashSet<&str>,
    revisions: &HashMap<&str, &Revision>,
    destinations: &[String],
) -> Output {
    let mut latest = IndexMap::new();
    for (index, event) in events.iter().enumerate() {
        for destination in &event.destinations {
            if destinations.contains(destination) {
                latest.insert((&event.item, destination), index);
            }
        }
    }
    let mut active = Vec::new();
    let mut reverted = Vec::new();
    let mut by_source = IndexMap::<String, Vec<Event>>::new();
    for index in latest.values().copied().collect::<IndexSet<_>>() {
        let mut event = events[index].clone();
        event.destinations.retain(|destination| {
            !destinations.contains(destination)
                || latest.get(&(&event.item, destination)) == Some(&index)
        });
        if event.reverted {
            reverted.push(event);
        } else {
            if !event.hidden {
                for source in &event.sources {
                    if revisions.contains_key(source.as_str()) && !hidden.contains(source.as_str())
                    {
                        by_source
                            .entry(source.clone())
                            .or_default()
                            .push(event.clone());
                    }
                }
            }
            active.push(event);
        }
    }
    let mut hidden: Vec<_> = hidden.into_iter().map(str::to_owned).collect();
    hidden.sort_unstable();
    Output {
        events,
        hidden,
        active,
        reverted,
        by_source: by_source.into_iter().collect(),
    }
}

pub fn run(input: Input) -> Result<Output> {
    let history: HashMap<_, _> = input
        .revisions
        .iter()
        .map(|entry| (entry.revision.as_str(), entry))
        .collect();
    ensure!(history.len() == input.revisions.len(), "duplicate revision");
    let mut direct = HashMap::<_, Vec<Event>>::new();
    let mut components = HashMap::<_, Vec<Event>>::new();
    let mut approved = HashSet::new();
    for link in &input.verified {
        direct
            .entry(link.revision.as_str())
            .or_default()
            .push(link.clone());
        for source in &link.sources {
            if !link.hidden {
                approved.insert((source.as_str(), &link.item));
            }
            if source != &link.revision {
                components
                    .entry(source.as_str())
                    .or_default()
                    .push(link.clone());
            }
        }
    }
    let mut hidden: HashSet<_> = input
        .revisions
        .iter()
        .filter(|entry| {
            entry.hidden
                || entry
                    .review_required
                    .iter()
                    .any(|item| !approved.contains(&(entry.revision.as_str(), item)))
        })
        .map(|entry| entry.revision.as_str())
        .collect();
    for link in &input.verified {
        if link.hidden || link.sources.iter().any(|sha| hidden.contains(sha.as_str())) {
            hidden.extend(
                link.sources
                    .iter()
                    .map(String::as_str)
                    .filter(|sha| history.contains_key(sha)),
            );
        }
    }

    let mut resolved = HashMap::<&str, Vec<Event>>::new();
    let mut visited = HashSet::new();
    let mut output = Vec::new();
    for revision in &input.order {
        let mut pending = vec![(revision.as_str(), false)];
        while let Some((revision, ready)) = pending.pop() {
            if resolved.contains_key(revision) {
                continue;
            }
            let entry = history
                .get(revision)
                .with_context(|| format!("unknown revision {revision}"))?;
            if ready {
                let mut originals = Vec::new();
                for prior in &entry.undoes {
                    originals.extend(resolved[prior.as_str()].iter().cloned());
                    originals.extend(
                        components
                            .get(prior.as_str())
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                }
                if entry
                    .undoes
                    .iter()
                    .any(|prior| hidden.contains(prior.as_str()))
                    || originals.iter().any(|event| event.hidden)
                {
                    hidden.insert(revision);
                }
                resolved.insert(
                    revision,
                    for_revision(entry, direct.get(revision), originals, &hidden),
                );
                visited.remove(revision);
            } else {
                ensure!(
                    visited.insert(revision),
                    "cyclic revert evidence at {revision}"
                );
                pending.push((revision, true));
                pending.extend(
                    entry
                        .undoes
                        .iter()
                        .rev()
                        .map(|prior| (prior.as_str(), false)),
                );
            }
        }
        output.extend(resolved[revision.as_str()].iter().cloned());
    }
    Ok(project(output, hidden, &history, &input.destinations))
}
