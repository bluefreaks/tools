use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Constraint {
    Ascending {
        input: String,
        fields: Vec<String>,
    },
    MonotonicWarp {
        input: String,
        shift: String,
        #[serde(rename = "halfWidth")]
        half_width: String,
    },
    UniqueMembers {
        input: String,
        array: String,
        member: String,
        required: String,
    },
}

pub fn validate_schema(path: &Path, value: &Value) -> Result<()> {
    let text = crate::read(path)?;
    let schema: Value = serde_json::from_str(&text).context("invalid JSON schema")?;
    let mut schemas = boon::Schemas::new();
    let mut compiler = boon::Compiler::new();
    let location = "https://example.invalid/input-schema";
    compiler
        .add_resource(location, schema)
        .map_err(|error| anyhow::anyhow!("{error:#}"))?;
    let compiled = compiler
        .compile(location, &mut schemas)
        .map_err(|error| anyhow::anyhow!("{error:#}"))?;
    schemas
        .validate(value, compiled)
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn number(value: &Value, field: &str) -> Result<f64> {
    value
        .pointer(field)
        .and_then(Value::as_f64)
        .with_context(|| format!("missing numeric field {field}"))
}

impl Constraint {
    pub fn validate(&self, inputs: &std::collections::BTreeMap<String, Value>) -> Result<()> {
        match self {
            Self::Ascending { input, fields } => {
                let value = inputs.get(input).context("unknown validation input")?;
                let fields = fields
                    .iter()
                    .map(|field| number(value, field))
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    fields.windows(2).all(|pair| pair[0] < pair[1]),
                    "{input}: values must be strictly ascending"
                );
            }
            Self::MonotonicWarp {
                input,
                shift,
                half_width,
            } => {
                let value = inputs.get(input).context("unknown validation input")?;
                let max_slope = (number(value, shift)?.abs() * std::f64::consts::PI)
                    / (2.0 * number(value, half_width)?);
                ensure!(
                    max_slope < 1.0,
                    "{input}: warp is non-monotonic (maximum slope {max_slope:.3})"
                );
            }
            Self::UniqueMembers {
                input,
                array,
                member,
                required,
            } => {
                let value = inputs.get(input).context("unknown validation input")?;
                let items = value
                    .pointer(array)
                    .and_then(Value::as_array)
                    .context("missing array")?;
                let keys = items
                    .iter()
                    .map(|item| {
                        item.pointer(member)
                            .and_then(Value::as_str)
                            .context("missing string member")
                    })
                    .collect::<Result<BTreeSet<_>>>()?;
                ensure!(
                    keys.len() == items.len() && keys.contains(required.as_str()),
                    "{input}: {array} must have unique {member} values and include {required:?}"
                );
            }
        }
        Ok(())
    }
}
