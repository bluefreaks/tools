use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Input {
    expected_labels: Vec<String>,
    predicted_labels: Vec<String>,
    observations: Vec<(String, String)>,
}

fn indexed(labels: &[String]) -> Result<BTreeMap<&str, usize>> {
    let indexed: BTreeMap<_, _> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| (label.as_str(), index))
        .collect();
    ensure!(
        indexed.len() == labels.len(),
        "labels must be unique within each axis"
    );
    Ok(indexed)
}

impl Input {
    pub fn count(&self) -> Result<Vec<Vec<u64>>> {
        let expected = indexed(&self.expected_labels)?;
        let predicted = indexed(&self.predicted_labels)?;
        let mut matrix = vec![vec![0; predicted.len()]; expected.len()];
        for (label, prediction) in &self.observations {
            match (
                expected.get(label.as_str()),
                predicted.get(prediction.as_str()),
            ) {
                (Some(&row), Some(&column)) => matrix[row][column] += 1,
                _ => anyhow::bail!("observation has a label outside the declared axes"),
            }
        }
        Ok(matrix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_declared_order_and_zeros() {
        let input: Input = serde_json::from_str(
            r#"{"expectedLabels":["b","a"],"predictedLabels":["a","b","abstain"],"observations":[["a","abstain"],["b","a"],["a","abstain"]]}"#,
        )
        .unwrap();
        assert_eq!(input.count().unwrap(), [[1, 0, 0], [0, 0, 2]]);
    }
}
