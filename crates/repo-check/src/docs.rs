use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use fancy_regex::Regex;
use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

use crate::{config, report};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    overview: PathBuf,
    #[arg(long)]
    glossary: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    overview: OverviewPolicy,
    glossary: GlossaryPolicy,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverviewPolicy {
    headings: Vec<String>,
    max_lines: usize,
    max_graphemes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlossaryPolicy {
    section_title: String,
    table_header: String,
    banned_sections: HashSet<String>,
    confirmed_terms: HashSet<String>,
    sentence_ending: String,
    meaning_max_graphemes: usize,
    prohibited_meaning: String,
    prohibited_punctuation: String,
    allowed_after_table: String,
}

type Diagnostics<'a> = &'a mut dyn FnMut(usize, String);

fn lines(text: &str) -> Vec<&str> {
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn len(text: &str) -> usize {
    text.graphemes(true).count()
}

fn overview(
    text: &str,
    policy: &OverviewPolicy,
    backticks: &Regex,
    add: Diagnostics<'_>,
) -> Result<()> {
    let lines = lines(text);
    if lines.len() > policy.max_lines {
        add(
            lines.len(),
            format!("[product-line-cap] {} > {}", lines.len(), policy.max_lines),
        );
    }
    if len(text.trim()) > policy.max_graphemes {
        add(1, format!("[product-char-cap] > {}", policy.max_graphemes));
    }
    let deeper = Regex::new(r"^#{3,}\s")?;
    let mut titles = 0;
    let mut headings = Vec::new();
    for (index, line) in lines.into_iter().enumerate() {
        if line.starts_with("# ") {
            titles += 1;
        } else if let Some(title) = line.strip_prefix("## ") {
            headings.push((index + 1, title.trim()));
        } else if deeper.is_match(line)? {
            add(index + 1, format!("[product-headings] {line}"));
        }
        if backticks.is_match(line)? {
            add(index + 1, "[product-no-code-backticks]".to_owned());
        }
    }
    if titles != 1
        || !headings
            .iter()
            .map(|(_, title)| *title)
            .eq(policy.headings.iter().map(String::as_str))
    {
        add(
            headings.first().map_or(1, |(line, _)| *line),
            format!("[product-headings] need {}", policy.headings.join(",")),
        );
    }
    Ok(())
}

struct Glossary {
    policy: GlossaryPolicy,
    title: Regex,
    prohibited: Regex,
    punctuation: Regex,
    after: Regex,
    divider: Regex,
    backticks: Regex,
    cell_split: Regex,
}

impl Glossary {
    fn new(policy: GlossaryPolicy, backticks: Regex) -> Result<Self> {
        Ok(Self {
            title: Regex::new(&policy.section_title)?,
            prohibited: Regex::new(&policy.prohibited_meaning)?,
            punctuation: Regex::new(&policy.prohibited_punctuation)?,
            after: Regex::new(&policy.allowed_after_table)?,
            divider: Regex::new(r"^:?-{3,}:?$")?,
            cell_split: Regex::new(r"(?<!\\)\|")?,
            backticks,
            policy,
        })
    }

    fn cells(&self, line: &str) -> Result<Vec<String>> {
        let body = line.strip_prefix('|').unwrap_or(line);
        let body = body
            .strip_suffix('|')
            .filter(|text| !text.ends_with('\\'))
            .unwrap_or(body);
        self.cell_split
            .split(body)
            .map(|cell| Ok(cell?.trim().replace(r"\|", "|")))
            .collect()
    }

    fn row(
        &self,
        raw: &str,
        line: usize,
        seen: &mut HashSet<String>,
        add: Diagnostics<'_>,
    ) -> Result<()> {
        let cells = self.cells(raw)?;
        if cells.len() != 4 || cells.iter().any(String::is_empty) {
            add(
                line,
                "[glossary-section-shape] need 4 non-empty cols".to_owned(),
            );
            return Ok(());
        }
        let (term, meaning) = (&cells[0], &cells[3]);
        if !seen.insert(term.clone()) {
            add(line, format!("[glossary-section-shape] dup 「{term}」"));
        }
        if !self.policy.confirmed_terms.contains(term) {
            add(line, format!("[glossary-unconfirmed-term] 「{term}」"));
        }
        let final_punctuation = &self.policy.sentence_ending;
        if !meaning.ends_with(final_punctuation)
            || meaning.matches(final_punctuation).count() != 1
            || self.punctuation.is_match(meaning)?
        {
            add(line, format!("[glossary-meaning-one-sentence] 「{term}」"));
        }
        if len(meaning) > self.policy.meaning_max_graphemes {
            add(line, format!("[glossary-meaning-max-chars] 「{term}」"));
        }
        if self.backticks.is_match(meaning)? {
            add(line, format!("[glossary-meaning-no-backticks] 「{term}」"));
        }
        if self.prohibited.is_match(meaning)? {
            add(
                line,
                format!("[glossary-meaning-no-policy-creep] 「{term}」"),
            );
        }
        Ok(())
    }

    fn section(
        &self,
        line: usize,
        title: &str,
        body: &[(usize, &str)],
        add: Diagnostics<'_>,
    ) -> Result<()> {
        if self.policy.banned_sections.contains(title) || !self.title.is_match(title)? {
            add(line, format!("[glossary-no-meta-section] {title}"));
            return Ok(());
        }
        enum Phase {
            Lead,
            Table,
            After,
        }
        let mut phase = Phase::Lead;
        let mut lead = 0;
        let mut header = false;
        let mut separator = false;
        let mut seen = HashSet::new();
        for &(index, raw) in body {
            let row = raw.trim();
            if row.is_empty() {
                if matches!(phase, Phase::Table) {
                    phase = Phase::After;
                }
                continue;
            }
            match (&phase, row.starts_with('|')) {
                (Phase::Lead, true) => {
                    if row != self.policy.table_header {
                        add(index, "[glossary-section-shape] bad header".to_owned());
                    }
                    header = true;
                    phase = Phase::Table;
                }
                (Phase::Lead, false) => {
                    lead += 1;
                    if lead > 1 {
                        add(
                            index,
                            format!("[glossary-section-shape] >1 lead in \"{title}\""),
                        );
                    }
                }
                (Phase::Table, true) if separator => self.row(row, index, &mut seen, add)?,
                (Phase::Table, true) => {
                    let cells = self.cells(row)?;
                    let mut valid = cells.len() == 4;
                    for cell in cells {
                        valid &= self.divider.is_match(&cell)?;
                    }
                    if !valid {
                        add(index, "[glossary-section-shape] bad separator".to_owned());
                    }
                    separator = true;
                }
                _ => {
                    phase = Phase::After;
                    if !self.after.is_match(row)? {
                        add(
                            index,
                            "[glossary-section-shape] non-ban after table".to_owned(),
                        );
                    }
                }
            }
        }
        if !header || !separator || seen.is_empty() {
            add(line, "[glossary-section-shape] empty".to_owned());
        }
        Ok(())
    }

    fn document(&self, text: &str, add: Diagnostics<'_>) -> Result<()> {
        let deeper = Regex::new(r"^#{3,}\s")?;
        let mut sections = Vec::<(_, _, Vec<_>)>::new();
        for (index, line) in lines(text).into_iter().enumerate() {
            if let Some(title) = line.strip_prefix("## ") {
                sections.push((index + 1, title.trim(), Vec::new()));
            } else if deeper.is_match(line)? {
                add(index + 1, format!("[glossary-no-meta-section] {line}"));
            } else if let Some((_, _, body)) = sections.last_mut() {
                body.push((index + 1, line));
            }
        }
        if sections.is_empty() {
            add(1, "[glossary-section-shape] no sections".to_owned());
        }
        for (line, title, body) in sections {
            self.section(line, title, &body, add)?;
        }
        Ok(())
    }
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

pub fn run(args: Args) -> Result<bool> {
    let policy: Policy = config(&args.config)?;
    let backticks = Regex::new(r"`[^`]+`")?;
    let mut errors = Vec::new();
    overview(
        &read(&args.overview)?,
        &policy.overview,
        &backticks,
        &mut |line, message| {
            errors.push(format!("{}:{line}: {message}", args.overview.display()));
        },
    )?;
    Glossary::new(policy.glossary, backticks)?.document(
        &read(&args.glossary)?,
        &mut |line, message| {
            errors.push(format!("{}:{line}: {message}", args.glossary.display()));
        },
    )?;
    Ok(report(errors, "product-docs: ok"))
}
