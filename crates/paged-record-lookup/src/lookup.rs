use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{Config, Query, expected, instant, request::Transport};

#[derive(Deserialize)]
pub(crate) struct Page {
    endpoint: String,
    parameters: Vec<(String, String)>,
    category_parameter: Option<String>,
    records: String,
    token: String,
    shape: String,
    max_pages: usize,
}

#[derive(Deserialize)]
pub(crate) struct Field {
    name: String,
    parent: Option<String>,
    record: Option<String>,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    any_true: Vec<String>,
}

pub(crate) fn scan(
    config: &Config,
    query: &Query,
    transport: &Transport,
) -> Result<(usize, bool, Vec<Value>)> {
    ensure!(
        config.parallelism > 0 && query.limit > 0,
        "parallelism and result limit must be positive"
    );
    let mut parents = Map::new();
    let parent_truncated = pages(config, query, transport, &config.parents, None, |batch| {
        for item in batch {
            let id = required_text(&item, &config.parent_key)?;
            parents.insert(id.to_owned(), item);
        }
        Ok(true)
    })?;
    let parents = parents.into_iter().collect::<Vec<_>>();
    let next = AtomicUsize::new(0);
    let truncated = AtomicBool::new(parent_truncated);
    let stopped = AtomicBool::new(false);
    let matches = Mutex::new(Vec::new());

    thread::scope(|scope| -> Result<()> {
        let workers = (0..parents.len().min(config.parallelism))
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    while !stopped.load(Ordering::Relaxed) {
                        let Some((id, parent)) = parents.get(next.fetch_add(1, Ordering::Relaxed))
                        else {
                            break;
                        };
                        let mut found = 0;
                        let result = pages(
                            config,
                            query,
                            transport,
                            &config.records,
                            Some(id),
                            |batch| {
                                if stopped.load(Ordering::Relaxed) {
                                    return Ok(false);
                                }
                                let mut accepted = Vec::new();
                                for record in batch {
                                    let matched = config
                                        .match_paths
                                        .iter()
                                        .filter_map(|path| {
                                            record.pointer(path).and_then(Value::as_str)
                                        })
                                        .map(str::to_lowercase)
                                        .find(|id| query.ids.contains(id));
                                    if let Some(key) = matched {
                                        let output = matched_record(config, parent, &record, key)?;
                                        accepted.push((
                                            required_text(&record, &config.timestamp_path)?
                                                .to_owned(),
                                            output,
                                        ));
                                        found += 1;
                                        if found == query.limit {
                                            break;
                                        }
                                    }
                                }
                                matches
                                    .lock()
                                    .map_err(|_| anyhow!("lookup worker failed"))?
                                    .extend(accepted);
                                Ok(found < query.limit)
                            },
                        );
                        match result {
                            Ok(true) => truncated.store(true, Ordering::Relaxed),
                            Ok(false) => {}
                            Err(error) => {
                                stopped.store(true, Ordering::Relaxed);
                                return Err(error);
                            }
                        }
                    }
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker
                .join()
                .map_err(|_| anyhow!("lookup worker failed"))??;
        }
        Ok(())
    })?;
    let matches = matches
        .into_inner()
        .map_err(|_| anyhow!("lookup worker failed"))?;
    let mut sorted = if matches.len() > 1 {
        matches
            .into_iter()
            .map(|(timestamp, item)| Ok((Some(instant(&timestamp)?), item)))
            .collect::<Result<Vec<_>>>()?
    } else {
        matches.into_iter().map(|(_, item)| (None, item)).collect()
    };
    sorted.sort_by(|(left, _), (right, _)| right.cmp(left));
    Ok((
        parents.len(),
        truncated.into_inner(),
        sorted
            .into_iter()
            .take(query.limit)
            .map(|(_, item)| item)
            .collect(),
    ))
}

fn pages(
    config: &Config,
    query: &Query,
    transport: &Transport,
    page: &Page,
    parent: Option<&str>,
    mut visit: impl FnMut(Vec<Value>) -> Result<bool>,
) -> Result<bool> {
    ensure!(page.max_pages > 0, "page cap must be positive");
    let mut parameters = query.dates.clone();
    parameters.extend(page.parameters.clone());
    if let Some(key) = &page.category_parameter {
        parameters.extend(
            query
                .categories
                .iter()
                .map(|value| (key.clone(), value.clone())),
        );
    }
    if let Some(parent) = parent {
        parameters.push((config.parent_parameter.clone(), parent.to_owned()));
    }
    let mut token = None;
    for _ in 0..page.max_pages {
        if let Some(token) = token.take() {
            parameters.push((config.request.token_parameter.clone(), token));
        }
        let data = transport.get(&page.endpoint, &parameters)?;
        if parameters
            .last()
            .is_some_and(|(key, _)| key == &config.request.token_parameter)
        {
            parameters.pop();
        }
        ensure!(data.is_object(), "Expected object");
        let list = data
            .pointer(&page.records)
            .map(|value| project(config, &page.shape, value, &page.records))
            .transpose()?
            .unwrap_or_else(|| Value::Array(Vec::new()));
        token = data
            .pointer(&page.token)
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("string", &page.token))
            })
            .transpose()?
            .filter(|token| !token.is_empty());
        let Value::Array(list) = list else {
            return Err(invalid("array", &page.records));
        };
        if !visit(list)? || token.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn required_text<'a>(record: &'a Value, path: &str) -> Result<&'a str> {
    record
        .pointer(path)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Missing key\n  at {}", path_message(path)))
}

fn matched_record(config: &Config, parent: &Value, record: &Value, key: String) -> Result<Value> {
    let mut output = Map::new();
    for field in &config.fields {
        let mut value = field
            .parent
            .as_deref()
            .and_then(|path| parent.pointer(path))
            .or_else(|| {
                field
                    .record
                    .as_deref()
                    .and_then(|path| record.pointer(path))
            })
            .unwrap_or(&field.default)
            .clone();
        if !field.any_true.is_empty() {
            let entries = value
                .as_array_mut()
                .context("flag filter requires an array")?;
            entries.retain(|entry| {
                field
                    .any_true
                    .iter()
                    .any(|path| entry.pointer(path) == Some(&Value::Bool(true)))
            });
        }
        output.insert(field.name.clone(), value);
    }
    output.insert(config.output.matched_key.clone(), Value::String(key));
    Ok(Value::Object(output))
}

fn project(config: &Config, shape: &str, value: &Value, path: &str) -> Result<Value> {
    if let Some(item_shape) = shape.strip_prefix("[]") {
        let items = value.as_array().ok_or_else(|| invalid("array", path))?;
        return items
            .iter()
            .enumerate()
            .map(|(index, item)| project(config, item_shape, item, &format!("{path}/{index}")))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array);
    }
    let valid = match shape {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "string-map" => {
            let items = value.as_object().ok_or_else(|| invalid("object", path))?;
            for (key, value) in items {
                if !value.is_string() {
                    return Err(invalid("string", &format!("{path}/{}", pointer_part(key))));
                }
            }
            true
        }
        "category" => {
            if !value
                .as_str()
                .is_some_and(|name| config.categories.iter().any(|candidate| candidate == name))
            {
                return Err(anyhow!(
                    "{}\n  at {}",
                    expected(&config.categories),
                    path_message(path)
                ));
            }
            true
        }
        shape => {
            let fields = config
                .shapes
                .get(shape)
                .with_context(|| format!("unknown record shape {shape}"))?;
            let object = value.as_object().ok_or_else(|| invalid("object", path))?;
            let mut projected = Map::new();
            for (key, shape) in fields {
                let shape = shape.as_str().context("field shape must be a string")?;
                let optional = shape.strip_prefix('?');
                let child_path = format!("{path}/{}", pointer_part(key));
                if let Some(child) = object.get(key) {
                    projected.insert(
                        key.clone(),
                        project(config, optional.unwrap_or(shape), child, &child_path)?,
                    );
                } else {
                    ensure!(
                        optional.is_some(),
                        "Missing key\n  at {}",
                        path_message(&child_path)
                    );
                }
            }
            return Ok(Value::Object(projected));
        }
    };
    if !valid {
        return Err(invalid(shape, path));
    }
    Ok(value.clone())
}

fn invalid(kind: &str, path: &str) -> anyhow::Error {
    anyhow!("Expected {kind}\n  at {}", path_message(path))
}

fn pointer_part(part: &str) -> String {
    part.replace('~', "~0").replace('/', "~1")
}

fn path_message(path: &str) -> String {
    path.split('/')
        .skip(1)
        .map(|part| {
            if part.parse::<usize>().is_ok() {
                format!("[{part}]")
            } else {
                format!(
                    "[{}]",
                    serde_json::to_string(&part.replace("~1", "/").replace("~0", "~"))
                        .expect("string serializes")
                )
            }
        })
        .collect()
}
