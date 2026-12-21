use std::collections::BTreeMap;
use std::io::{self, BufReader, Write};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(about = "Reserve and settle an integer budget across concurrent attempts")]
struct Args {
    /// Maximum expenditure in integer units.
    #[arg(long)]
    maximum: u64,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    Reserve { id: u64, upper_bound: u64 },
    Settle { id: u64, usage: Usage },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Usage {
    Reported { charge: u64 },
    NotBilled,
    Unreported,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Spend {
    charged: u64,
    calls: u64,
    unreported_calls: u64,
    stopped_calls: u64,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Outcome {
    Reserved,
    Stopped,
    Settled { charge: u64, estimated: bool },
}

struct Budget {
    maximum: u64,
    attempts: BTreeMap<u64, u64>,
    reserved: u64,
    exhausted: bool,
    spend: Spend,
}

impl Budget {
    fn new(maximum: u64) -> Self {
        Self {
            maximum,
            attempts: BTreeMap::new(),
            reserved: 0,
            exhausted: false,
            spend: Spend {
                charged: 0,
                calls: 0,
                unreported_calls: 0,
                stopped_calls: 0,
            },
        }
    }

    fn reserve(&mut self, id: u64, bound: u64) -> Result<Outcome> {
        ensure!(
            !self.attempts.contains_key(&id),
            "duplicate attempt identifier"
        );
        let proposed = self
            .spend
            .charged
            .checked_add(self.reserved)
            .and_then(|total| total.checked_add(bound));
        if self.exhausted || proposed.is_none_or(|total| total > self.maximum) {
            self.exhausted = true;
            self.spend.stopped_calls += 1;
            return Ok(Outcome::Stopped);
        }
        self.reserved += bound;
        self.attempts.insert(id, bound);
        Ok(Outcome::Reserved)
    }

    fn settle(&mut self, id: u64, usage: Usage) -> Result<Outcome> {
        let bound = self
            .attempts
            .remove(&id)
            .context("settlement has no reservation")?;
        self.reserved -= bound;
        let (charge, estimated) = match usage {
            Usage::Reported { charge } => (charge, false),
            Usage::NotBilled => (0, false),
            Usage::Unreported => {
                self.spend.unreported_calls += 1;
                (bound, true)
            }
        };
        self.spend.charged = self
            .spend
            .charged
            .checked_add(charge)
            .context("expenditure exceeds integer range")?;
        self.spend.calls += 1;
        Ok(Outcome::Settled { charge, estimated })
    }
}

#[derive(Serialize)]
struct Reply {
    #[serde(flatten)]
    outcome: Outcome,
    spend: Spend,
}

fn main() -> Result<()> {
    use std::io::BufRead as _;
    let args = Args::parse();
    let mut budget = Budget::new(args.maximum);
    let mut output = io::stdout().lock();
    for line in BufReader::new(io::stdin().lock()).lines() {
        let request = serde_json::from_str(&line?).context("read budget request")?;
        let outcome = match request {
            Request::Reserve { id, upper_bound } => budget.reserve(id, upper_bound)?,
            Request::Settle { id, usage } => budget.settle(id, usage)?,
        };
        serde_json::to_writer(
            &mut output,
            &Reply {
                outcome,
                spend: budget.spend,
            },
        )?;
        writeln!(output)?;
        output.flush()?;
    }
    if !budget.attempts.is_empty() {
        bail!("budget closed with unsettled attempts");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_reserved_cost_and_stays_stopped_after_refusal() {
        let mut budget = Budget::new(100);
        assert!(matches!(budget.reserve(1, 60).unwrap(), Outcome::Reserved));
        assert!(matches!(budget.reserve(2, 40).unwrap(), Outcome::Reserved));
        assert!(matches!(budget.reserve(3, 1).unwrap(), Outcome::Stopped));
        assert!(matches!(
            budget.settle(2, Usage::Unreported).unwrap(),
            Outcome::Settled {
                charge: 40,
                estimated: true
            }
        ));
        assert!(matches!(
            budget.settle(1, Usage::NotBilled).unwrap(),
            Outcome::Settled {
                charge: 0,
                estimated: false
            }
        ));
        assert!(matches!(budget.reserve(4, 1).unwrap(), Outcome::Stopped));
        assert_eq!(budget.spend.calls, 2);
        assert_eq!(budget.spend.charged, 40);
    }
}
