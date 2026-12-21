use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    id: String,
    category: String,
    group: String,
    bytes: u64,
}

#[derive(Serialize)]
pub struct Allocation {
    batches: Vec<Vec<usize>>,
    omitted: Vec<usize>,
}

#[derive(Clone, Copy)]
struct Capacity {
    bytes: u64,
    per_category: usize,
}

#[derive(Default)]
struct Batch<'a> {
    indices: Vec<usize>,
    counts: HashMap<&'a str, usize>,
    bytes: u64,
}

impl<'a> Batch<'a> {
    fn try_add(&mut self, index: usize, entry: &'a Entry, capacity: Capacity) -> bool {
        let count = self.counts.entry(entry.category.as_str()).or_default();
        if entry.bytes > capacity.bytes - self.bytes || *count == capacity.per_category {
            return false;
        }
        self.bytes += entry.bytes;
        *count += 1;
        self.indices.push(index);
        true
    }

    fn try_merge(&mut self, other: &Self, capacity: Capacity) -> bool {
        if other.bytes > capacity.bytes - self.bytes
            || other.counts.iter().any(|(category, count)| {
                *count > capacity.per_category - self.counts.get(category).copied().unwrap_or(0)
            })
        {
            return false;
        }
        self.bytes += other.bytes;
        self.indices.extend(&other.indices);
        for (category, count) in &other.counts {
            *self.counts.entry(category).or_default() += count;
        }
        true
    }
}

fn grouped(entries: &[Entry], capacity: Capacity) -> Vec<Vec<usize>> {
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (index, entry) in entries.iter().enumerate() {
        groups.entry(&entry.group).or_default().push(index);
    }
    let mut batches = Vec::new();
    let mut current = Batch::default();
    let flush = |current: &mut Batch<'_>, batches: &mut Vec<Vec<usize>>| {
        if !current.indices.is_empty() {
            let mut indices = std::mem::take(current).indices;
            indices.sort_by_key(|&index| entries[index].id.as_str());
            batches.push(indices);
        }
    };
    for mut group in groups.into_values() {
        group.sort_by_key(|&index| entries[index].id.as_str());
        let mut whole = Batch::default();
        if group
            .iter()
            .all(|&i| whole.try_add(i, &entries[i], capacity))
        {
            if !current.try_merge(&whole, capacity) {
                flush(&mut current, &mut batches);
                current = whole;
            }
            continue;
        }
        flush(&mut current, &mut batches);
        for index in group {
            if !current.try_add(index, &entries[index], capacity) {
                flush(&mut current, &mut batches);
                current.try_add(index, &entries[index], capacity);
            }
        }
    }
    flush(&mut current, &mut batches);
    batches
}

fn prioritized(entries: &[Entry], capacity: Capacity, limit: usize) -> Allocation {
    let mut remaining: Vec<_> = (0..entries.len()).collect();
    let mut batches = Vec::new();
    for _ in 0..limit {
        if remaining.is_empty() {
            break;
        }
        let mut batch = Batch::default();
        remaining.retain(|&index| !batch.try_add(index, &entries[index], capacity));
        batches.push(batch.indices);
    }
    Allocation {
        batches,
        omitted: remaining,
    }
}

pub fn allocate(
    entries: Vec<Entry>,
    bytes: u64,
    per_category: usize,
    limit: Option<usize>,
) -> Result<Allocation> {
    ensure!(per_category > 0, "category capacity must be positive");
    ensure!(
        entries.iter().all(|entry| entry.bytes <= bytes),
        "record exceeds batch byte capacity"
    );
    let capacity = Capacity {
        bytes,
        per_category,
    };
    Ok(match limit {
        Some(limit) => prioritized(&entries, capacity, limit),
        None => Allocation {
            batches: grouped(&entries, capacity),
            omitted: Vec::new(),
        },
    })
}
