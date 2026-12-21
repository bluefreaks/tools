use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

pub type Entries<T> = IndexMap<String, T>;
pub type TypeRefs = Entries<String>;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum Definition {
    Enum(EnumDefinition),
    Int(IntDefinition),
    Id(IdDefinition),
    Union(UnionDefinition),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumDefinition {
    #[serde(rename = "enum")]
    pub values: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntDefinition {
    pub int: Bounds,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub min: i64,
    pub max: i64,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdDefinition {
    pub identifier: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnionDefinition {
    pub union: Entries<TypeRefs>,
}

impl Definition {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Int(_) => Kind::Int,
            _ => Kind::String,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shared {
    types: Entries<Definition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Domain {
    pub events: Entries<Event>,
    pub types: Entries<Definition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    description: String,
    pub parameters: TypeRefs,
    #[serde(default, deserialize_with = "present")]
    pub retired: Option<Retirement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    last_sending_build: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameters {
    pub contract_version: i64,
    pub default_parameters: TypeRefs,
    pub parameters: Entries<Parameter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub description: String,
    pub ga4_dimension: bool,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Int,
    String,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Int => "int",
            Self::String => "string",
        })
    }
}

pub struct Catalog {
    pub domains: BTreeMap<String, Domain>,
    pub parameters: Parameters,
    pub shared: Entries<Definition>,
    pub extra_enum: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub reserved_event_names: BTreeSet<String>,
    pub reserved_parameter_names: BTreeSet<String>,
    pub reserved_prefixes: Vec<String>,
    pub max_event_names: usize,
    pub max_event_scoped_dimensions: usize,
    pub max_parameters_per_event: usize,
    pub max_name_length: usize,
    pub max_value_length: usize,
    pub max_generated_lines: usize,
    pub extra_enum_key: String,
    pub dart_import: String,
    pub dart_type_prefix: String,
    pub dart_event_suffix: String,
    pub dart_base_type: String,
    pub dart_id_factory: String,
    pub dart_identifiers: Entries<Identifier>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identifier {
    pub dart_type: String,
    pub mint_on_event_suffix: Option<String>,
    pub default_only: bool,
    pub constructor: Option<String>,
}

impl Catalog {
    pub fn read(
        names: impl IntoIterator<Item = String>,
        mut read: impl FnMut(&str) -> Result<String>,
        policy: &Policy,
    ) -> Result<Self> {
        let parameter_text = read("parameters.json")?;
        let mut parameters: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&parameter_text).context("parse parameters.json")?;
        let extra_enum = parameters
            .remove(&policy.extra_enum_key)
            .and_then(|value| value.as_str().map(ToOwned::to_owned))
            .with_context(|| format!("parameters.json must declare {}", policy.extra_enum_key))?;
        let parameters: Parameters = serde_json::from_value(serde_json::Value::Object(parameters))
            .context("parse parameters.json")?;
        ensure!(
            parameters.contract_version > 0,
            "contract_version must be positive"
        );
        ensure!(
            parameters.contract_version.unsigned_abs() <= MAX_SAFE_INTEGER,
            "contract_version exceeds the interoperable integer range"
        );
        for (name, parameter) in &parameters.parameters {
            ensure!(
                !parameter.description.is_empty(),
                "parameter {name} has an empty description"
            );
        }
        let Shared { types: shared } =
            serde_json::from_str(&read("types.json")?).context("parse types.json")?;
        let mut domains = BTreeMap::new();
        let build_pattern = regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$")?;
        for name in names {
            let Some(domain_name) = name.strip_suffix(".json") else {
                continue;
            };
            if matches!(domain_name, "parameters" | "types") {
                continue;
            }
            let domain: Domain =
                serde_json::from_str(&read(&name)?).with_context(|| format!("parse {name}"))?;
            for (event_name, event) in &domain.events {
                ensure!(
                    !event.description.is_empty(),
                    "{event_name} has an empty description"
                );
                if let Some(retirement) = &event.retired {
                    ensure!(
                        build_pattern.is_match(&retirement.last_sending_build),
                        "{event_name} has an invalid retirement build"
                    );
                }
            }
            for (type_name, definition) in &domain.types {
                check_definition(policy, type_name, definition)?;
            }
            domains.insert(domain_name.to_owned(), domain);
        }
        for (type_name, definition) in &shared {
            check_definition(policy, type_name, definition)?;
        }
        Ok(Self {
            domains,
            parameters,
            shared,
            extra_enum,
        })
    }

    pub fn directory(path: &Path, policy: &Policy) -> Result<Self> {
        let mut names = Vec::new();
        for entry in fs::read_dir(path).with_context(|| format!("read {}", path.display()))? {
            let name = entry?.file_name().into_string().map_err(|_| {
                anyhow::anyhow!("non-UTF-8 catalog file name under {}", path.display())
            })?;
            names.push(name);
        }
        names.sort_unstable();
        Self::read(
            names,
            |name| {
                let file = path.join(name);
                fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))
            },
            policy,
        )
    }
}

fn check_definition(policy: &Policy, name: &str, definition: &Definition) -> Result<()> {
    match definition {
        Definition::Enum(definition) if definition.values.is_empty() => {
            bail!("type {name} has no enum values")
        }
        Definition::Id(definition) => {
            ensure!(
                policy.dart_identifiers.contains_key(&definition.identifier),
                "type {name} declares unknown identifier {}",
                definition.identifier
            );
        }
        Definition::Int(definition) => {
            ensure!(
                definition.int.min.unsigned_abs() <= MAX_SAFE_INTEGER
                    && definition.int.max.unsigned_abs() <= MAX_SAFE_INTEGER,
                "type {name} has non-interoperable bounds"
            );
        }
        _ => {}
    }
    Ok(())
}

pub struct Git<'a>(pub &'a Path);

impl Git<'_> {
    pub fn run(&self, args: &[String], accept_no_match: bool) -> Result<String> {
        let result = Command::new("git")
            .args(args)
            .current_dir(self.0)
            .output()?;
        ensure!(
            result.status.success() || (accept_no_match && result.status.code() == Some(1)),
            "git {} failed ({}): {}",
            args[0],
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(String::from_utf8(result.stdout)?)
    }

    pub fn base(
        &self,
        rev: &str,
        prefixes: &[PathBuf],
        policy: &Policy,
    ) -> Result<Option<Catalog>> {
        let commit = self.run(
            &[
                "rev-parse".into(),
                "--verify".into(),
                "--quiet".into(),
                "--end-of-options".into(),
                format!("{rev}^{{commit}}"),
            ],
            true,
        )?;
        let commit = commit.trim();
        ensure!(
            !commit.is_empty(),
            "breaking-change base {rev} is not available"
        );
        for prefix in prefixes {
            let prefix = format!("{}/", prefix.display());
            let entries = self.run(
                &[
                    "ls-tree".into(),
                    "-rz".into(),
                    "--name-only".into(),
                    commit.into(),
                    "--".into(),
                    prefix.clone(),
                ],
                false,
            )?;
            if entries.is_empty() {
                continue;
            }
            let names = entries
                .split_terminator('\0')
                .filter_map(|entry| entry.strip_prefix(&prefix))
                .filter(|name| !name.contains('/'))
                .map(str::to_owned);
            return Catalog::read(
                names,
                |name| {
                    self.run(
                        &[
                            "cat-file".into(),
                            "blob".into(),
                            format!("{commit}:{prefix}{name}"),
                        ],
                        false,
                    )
                },
                policy,
            )
            .map(Some);
        }
        Ok(None)
    }
}
