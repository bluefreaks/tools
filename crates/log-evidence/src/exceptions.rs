use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use anyhow::{Context, Result};
use regex::Regex;

const MAX_DETAILS: usize = 80;

#[derive(Default)]
struct Occurrence {
    line: usize,
    count: usize,
    details: Vec<String>,
}

pub fn report(log: &Path, cursor: &Path, mark: bool, running: bool, label: &str) -> Result<()> {
    let mut input = BufReader::new(File::open(log).context("open exception log")?);
    let current = if mark {
        0
    } else {
        match fs::read_to_string(cursor) {
            Ok(count) => count
                .trim()
                .parse::<usize>()
                .context("invalid exception log cursor")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        }
    };
    let timestamp = Regex::new(r"^[0-9]{2}-[0-9]{2} [0-9:.]+").unwrap();
    let prefix = Regex::new(r"^[0-9-]+ [0-9:.]+ +[0-9]+ +[0-9]+ ").unwrap();
    let header = Regex::new(r" flutter *: .*(EXCEPTION CAUGHT|Another exception was thrown|Unhandled Exception)| E flutter | E DartVM | E AndroidRuntime| F libc ").unwrap();
    let flutter = Regex::new(r" flutter *: ").unwrap();
    let frame = Regex::new(r" E flutter *: (#[0-9]+ |$)").unwrap();
    let mut lines = 0;
    let mut first = String::new();
    let mut last = String::new();
    let mut total = 0;
    let mut entries = HashMap::<String, Occurrence>::new();
    let mut order = Vec::new();
    let mut active = None;
    let mut context = 0usize;
    let mut frames = 0usize;
    let mut line_buffer = Vec::new();
    loop {
        line_buffer.clear();
        input.read_until(b'\n', &mut line_buffer)?;
        if line_buffer.last() != Some(&b'\n') {
            break;
        }
        lines += 1;
        if mark || lines <= current {
            continue;
        }
        let line = String::from_utf8_lossy(&line_buffer[..line_buffer.len() - 1]);
        if let Some(stamp) = timestamp.find(&line) {
            last = stamp.as_str().to_string();
            if first.is_empty() {
                first.clone_from(&last);
            }
        }
        if frame.is_match(&line) {
            if frames > 0 {
                frames -= 1;
                add_detail(&mut entries, &active, &flutter, &line);
            }
        } else if header.is_match(&line) {
            let key = prefix.replace(&line, "").into_owned();
            let entry = entries.entry(key.clone()).or_default();
            active = None;
            frames = 0;
            context = 0;
            if entry.count == 0 {
                order.push(key.clone());
                entry.line = lines;
                context = if key.contains("EXCEPTION CAUGHT") {
                    3
                } else {
                    0
                };
                frames = if key.contains("Unhandled Exception") {
                    6
                } else {
                    0
                };
                active = Some(key);
            }
            entry.count += 1;
            total += 1;
        } else if context > 0 && flutter.is_match(&line) {
            context -= 1;
            add_detail(&mut entries, &active, &flutter, &line);
        }
    }
    if mark {
        let parent = cursor
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        writeln!(temporary, "{lines}")?;
        temporary.persist(cursor)?;
        println!("{label}: marked line {lines} of {}", log.display());
        return Ok(());
    }
    let capture = if running { "running" } else { "stopped" };
    let from = current
        .checked_add(1)
        .context("exception cursor overflow")?;
    println!(
        "{label}: {} lines {from}-{lines}, {first} to {last}, capture {capture}, {total} errors, {} distinct",
        log.display(),
        order.len()
    );
    let mut printed = 0;
    for key in order {
        let entry = &entries[&key];
        let short = clipped(&key);
        if entry.count == 1 {
            println!("{}: {short}", entry.line);
        } else {
            println!("{}: {short} (x{})", entry.line, entry.count);
        }
        printed += 1;
        for detail in entry.details.iter().take(MAX_DETAILS - printed) {
            println!("    {detail}");
            printed += 1;
        }
        if printed == MAX_DETAILS {
            break;
        }
    }
    Ok(())
}

fn clipped(value: &str) -> &str {
    &value[..value.floor_char_boundary(value.len().min(300))]
}

fn add_detail(
    entries: &mut HashMap<String, Occurrence>,
    active: &Option<String>,
    flutter: &Regex,
    line: &str,
) {
    if let Some(entry) = active.as_ref().and_then(|key| entries.get_mut(key)) {
        let message = flutter
            .find_iter(line)
            .last()
            .map_or(line, |found| &line[found.end()..]);
        entry.details.push(clipped(message).to_string());
    }
}
