use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};

pub fn count_tags(root: &Path, prefix: &str) -> Result<Vec<(String, u64)>> {
    ensure!(
        !prefix.contains(['*', '[', '?']),
        "tag prefix must be literal"
    );
    let pattern = format!("refs/tags/{prefix}*");
    let list = Command::new("git")
        .arg("-C").arg(root)
        .args(["for-each-ref", "--format=%(if)%(*objectname)%(then)%(*objectname)%(else)%(objectname)%(end) %(refname:short)", &pattern])
        .output().context("list tags")?;
    ensure!(
        list.status.success(),
        "git for-each-ref: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let refs = String::from_utf8(list.stdout)?;
    let rows: Vec<_> = refs
        .lines()
        .map(|line| line.split_once(' ').context("invalid tag record"))
        .collect::<Result<_>>()?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let mut tags: Vec<_> = rows.iter().map(|(_, tag)| (tag.to_string(), 0)).collect();
    let block_count = tags.len().div_ceil(64);
    let mut reachable = HashMap::<String, Vec<u64>>::new();
    for (index, (sha, _)) in rows.into_iter().enumerate() {
        let bits = reachable
            .entry(sha.to_owned())
            .or_insert_with(|| vec![0; block_count]);
        bits[index / 64] |= 1 << (index % 64);
    }

    let mut graph = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "rev-list",
            "--parents",
            "--topo-order",
            &format!("--glob={pattern}"),
        ])
        .stdout(Stdio::piped())
        .spawn()
        .context("read tag commit graph")?;
    let stdout = graph.stdout.take().context("missing commit graph pipe")?;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        let mut ids = line.split_whitespace();
        let commit = ids.next().context("empty commit graph record")?;
        let Some(bits) = reachable.remove(commit) else {
            continue;
        };
        for parent in ids {
            let parent_bits = reachable
                .entry(parent.to_owned())
                .or_insert_with(|| vec![0; block_count]);
            for (acc, seen) in parent_bits.iter_mut().zip(&bits) {
                *acc |= seen;
            }
        }
        for (block, mut bits) in bits.into_iter().enumerate() {
            while bits != 0 {
                let index = block * 64 + bits.trailing_zeros() as usize;
                tags[index].1 += 1;
                bits &= bits - 1;
            }
        }
    }
    ensure!(graph.wait()?.success(), "git rev-list failed");
    Ok(tags)
}
