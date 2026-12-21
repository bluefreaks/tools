mod matrix;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(about = "Compute grouped metrics for binary predictions with abstentions")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Count observations in the supplied expected and predicted label order.
    Matrix,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Label {
    Positive,
    Negative,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Prediction {
    Positive,
    Negative,
    Abstain,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Sample {
    id: String,
    group: Vec<String>,
    label: Label,
    prediction: Prediction,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    true_positive: u64,
    false_positive: u64,
    true_negative: u64,
    false_negative: u64,
    abstained_positive: u64,
    abstained_negative: u64,
}

impl Counts {
    fn add(&mut self, label: Label, prediction: Prediction) {
        let count = match (label, prediction) {
            (Label::Positive, Prediction::Positive) => &mut self.true_positive,
            (Label::Negative, Prediction::Positive) => &mut self.false_positive,
            (Label::Negative, Prediction::Negative) => &mut self.true_negative,
            (Label::Positive, Prediction::Negative) => &mut self.false_negative,
            (Label::Positive, Prediction::Abstain) => &mut self.abstained_positive,
            (Label::Negative, Prediction::Abstain) => &mut self.abstained_negative,
        };
        *count += 1;
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cell {
    group: Vec<String>,
    #[serde(flatten)]
    counts: Counts,
    precision: Option<f64>,
    wilson_lower95: Option<f64>,
    recall: Option<f64>,
}

impl Cell {
    fn new(group: Vec<String>, counts: Counts) -> Self {
        let predicted_positive = counts.true_positive + counts.false_positive;
        let labeled_positive =
            counts.true_positive + counts.false_negative + counts.abstained_positive;
        let precision = ratio(counts.true_positive, predicted_positive);
        let wilson_lower95 = precision.map(|p| {
            let n = predicted_positive as f64;
            (p + 3.8416 / (2.0 * n) - 1.96 * ((p * (1.0 - p) + 3.8416 / (4.0 * n)) / n).sqrt())
                / (1.0 + 3.8416 / n)
        });
        Self {
            group,
            precision,
            wilson_lower95,
            recall: ratio(counts.true_positive, labeled_positive),
            counts,
        }
    }
}

fn ratio(count: u64, total: u64) -> Option<f64> {
    (total != 0).then(|| count as f64 / total as f64)
}

fn evaluate(samples: Vec<Sample>) -> Result<Vec<Cell>> {
    let mut seen = BTreeSet::new();
    let mut groups: BTreeMap<_, Counts> = BTreeMap::new();
    for sample in samples {
        ensure!(!sample.id.is_empty(), "missing sample identity");
        ensure!(
            seen.insert(sample.id),
            "duplicate evaluation sample identity"
        );
        groups
            .entry(sample.group)
            .or_default()
            .add(sample.label, sample.prediction);
    }
    Ok(groups
        .into_iter()
        .map(|(group, counts)| Cell::new(group, counts))
        .collect())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let input = BufReader::new(io::stdin().lock());
    let output = io::stdout().lock();
    match args.command {
        None => {
            let predictions = serde_json::from_reader(input).context("read predictions")?;
            serde_json::to_writer(output, &evaluate(predictions)?)?;
        }
        Some(Command::Matrix) => {
            let matrix: matrix::Input =
                serde_json::from_reader(input).context("read matrix observations")?;
            serde_json::to_writer(output, &matrix.count()?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abstaining_changes_recall_and_preserves_precision() {
        let mut counts = Counts::default();
        counts.add(Label::Positive, Prediction::Positive);
        counts.add(Label::Positive, Prediction::Abstain);
        counts.add(Label::Negative, Prediction::Negative);
        let cell = Cell::new(vec![], counts);
        assert_eq!(cell.precision, Some(1.0));
        assert_eq!(cell.recall, Some(0.5));
        assert!((cell.wilson_lower95.unwrap() - 0.20654329147389294).abs() < 1e-12);
    }
}
