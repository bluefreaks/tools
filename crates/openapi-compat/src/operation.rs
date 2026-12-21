use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use indexmap::IndexSet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::document::{Resolved, Response, error_response, exact_error, index, multiple, payload};
use crate::model::{Finding, Verdict, either, entries, every, has, values};
use crate::prove::Prover;
use crate::schema::{ANY, Mode, Schema, canonical};
use crate::{problem, projection};

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decoder {
    #[serde(default)]
    pub excluded_tags: Vec<String>,
    #[serde(default)]
    pub response_filters: HashMap<String, Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Profile {
    #[serde(default)]
    pub problem: Option<problem::Profile>,
    #[serde(default)]
    pub projections: Vec<projection::Filter>,
}

#[derive(Default)]
pub struct Selection<'a> {
    pub operation: Option<&'a str>,
    pub ids_extension: Option<&'a str>,
    pub same_source: bool,
}

pub fn validate(doc: &Value) -> Result<()> {
    ensure!(
        doc["paths"].is_object() && entries(&doc["paths"]).all(|(_, item)| item.is_object()),
        "expected an OpenAPI paths object containing path items"
    );
    Ok(())
}

pub fn compare(
    client: &Value,
    server: &Value,
    decoder: &Decoder,
    profile: &Profile,
    selection: Selection<'_>,
) -> Result<Vec<Finding>> {
    validate(client).context("client contract")?;
    validate(server).context("server contract")?;
    let ids = if let Some(extension) = selection.ids_extension {
        let raw = values(&client[extension]);
        let ids: HashSet<_> = raw.iter().filter_map(Value::as_str).collect();
        ensure!(
            !ids.is_empty() && ids.len() == raw.len(),
            "invalid or empty operation ids in {extension}"
        );
        Some(ids)
    } else {
        None
    };
    let expected = index(client, &decoder.excluded_tags, ids.as_ref());
    if let Some(ids) = ids {
        let matched: HashSet<_> = expected
            .values()
            .flat_map(|entry| &entry.ids)
            .copied()
            .collect();
        ensure!(
            matched == ids,
            "client contract is missing selected operation ids"
        );
    }
    if selection.ids_extension.is_some()
        && selection.same_source
        && client == server
        && selection.operation.is_none()
    {
        return Ok(expected
            .into_values()
            .map(|entry| Finding {
                operation: entry.label,
                verdict: Verdict::Proven,
            })
            .collect());
    }
    let actual = index(server, &[], None);
    let mut request = Prover::new(Mode::Server, client, server);
    let mut response = Prover::new(Mode::Decoder, server, client);
    let mut problems = problem::Cache::default();
    let mut report = Vec::new();
    for (key, before) in &expected {
        if selection
            .operation
            .is_some_and(|label| label != before.label)
        {
            continue;
        }
        let after = actual.get(key);
        let collision = if before.paths.len() > 1 {
            Some(&before.paths)
        } else {
            after
                .filter(|entry| entry.paths.len() > 1)
                .map(|entry| &entry.paths)
        };
        let verdict = if let Some(paths) = collision {
            Verdict::unknown(&before.label, format!("colliding: {}", paths.join(", ")))
        } else if let Some(after) = after {
            match (Resolved::new(client, before), Resolved::new(server, after)) {
                (Ok(old), Ok(new)) => {
                    let mut context = Comparison {
                        client,
                        server,
                        old,
                        new,
                        decoder,
                        at: &before.label,
                        request: &mut request,
                        response: &mut response,
                        profile,
                        problems: &mut problems,
                    };
                    context.check()
                }
                (Err(verdict), _) | (_, Err(verdict)) => verdict,
            }
        } else {
            Verdict::reject(&before.label, "operation removed")
        };
        report.push(Finding {
            operation: before.label.clone(),
            verdict,
        });
    }
    ensure!(
        selection.operation.is_none() || !report.is_empty(),
        "requested operation not in client contract"
    );
    Ok(report)
}

fn security_facts(scheme: &Value) -> Value {
    if scheme["type"] != "oauth2" {
        return json!([
            scheme["type"],
            scheme["name"],
            scheme["in"],
            scheme["scheme"].as_str().map(str::to_lowercase),
            scheme["openIdConnectUrl"]
        ]);
    }
    let flows: Vec<_> = [
        "authorizationCode",
        "clientCredentials",
        "implicit",
        "password",
    ]
    .into_iter()
    .map(|name| {
        scheme["flows"].get(name).map(|flow| {
            json!([
                flow["authorizationUrl"],
                flow["refreshUrl"],
                flow["tokenUrl"]
            ])
        })
    })
    .collect();
    json!(["oauth2", flows])
}

struct Comparison<'a, 'p> {
    client: &'a Value,
    server: &'a Value,
    old: Resolved<'a>,
    new: Resolved<'a>,
    decoder: &'a Decoder,
    at: &'p str,
    request: &'p mut Prover<'a>,
    response: &'p mut Prover<'a>,
    profile: &'a Profile,
    problems: &'p mut problem::Cache,
}

impl Comparison<'_, '_> {
    fn check(&mut self) -> Verdict {
        self.parameters()
            .then(|| self.security())
            .then(|| self.request_body())
            .then(|| self.conditional())
            .then(|| self.success())
            .then(|| self.errors())
    }

    fn parameters(&mut self) -> Verdict {
        let old = self.old.parameters();
        let new = self.new.parameters();
        every(&new, |(key, param)| {
            let at = format!("{} {key}", self.at);
            let required = param["required"] == true;
            match old.get(key) {
                None if required => Verdict::reject(at, "new param"),
                None => Verdict::Proven,
                Some(previous) if required && previous["required"] != true => {
                    Verdict::reject(at, "param required")
                }
                Some(previous) => self.request.check(
                    either(previous, "schema", &ANY),
                    either(param, "schema", &ANY),
                    &at,
                ),
            }
        })
        .then(|| {
            every(&old, |(key, param)| {
                if new.contains_key(key) || (param["in"] == "query" && param["required"] != true) {
                    Verdict::Proven
                } else {
                    Verdict::unknown(format!("{} {key}", self.at), "removed")
                }
            })
        })
    }

    fn security(&self) -> Verdict {
        let at = format!("{} security", self.at);
        let old = values(either(
            self.old.operation,
            "security",
            &self.client["security"],
        ));
        let new = values(either(
            self.new.operation,
            "security",
            &self.server["security"],
        ));
        if new.is_empty()
            || new
                .iter()
                .any(|requirement| requirement.as_object().is_some_and(|map| map.is_empty()))
        {
            return Verdict::Proven;
        }
        if old.is_empty() {
            return Verdict::reject(at, "auth added");
        }
        every(old, |before| {
            let matching = new.iter().find(|after| {
                entries(after).all(|(name, scope)| {
                    before.get(name).is_some_and(|previous| {
                        values(scope).iter().all(|s| values(previous).contains(s))
                    })
                })
            });
            let Some(rule) = matching else {
                return Verdict::reject(&at, "auth changed");
            };
            every(entries(rule), |(name, _)| {
                let reason = format!("scheme {name}");
                let path = format!("{at}/{name}");
                let old = self.client["components"]["securitySchemes"].get(name);
                let new = self.server["components"]["securitySchemes"].get(name);
                let (Some(old), Some(new)) = (old, new) else {
                    return Verdict::unknown(path, reason);
                };
                if security_facts(old) == security_facts(new) {
                    Verdict::Proven
                } else {
                    Verdict::reject(path, reason)
                }
            })
        })
    }

    fn request_body(&mut self) -> Verdict {
        let at = format!("{} request", self.at);
        let (old, new) = (self.old.body, self.new.body);
        if new["required"] == true && old["required"] != true {
            return Verdict::reject(at, "body required");
        }
        if multiple(&old["content"]) || multiple(&new["content"]) {
            return Verdict::unknown(at, "media types");
        }
        let (before, after) = (payload(&old["content"]), payload(&new["content"]));
        before.map_or(Verdict::Proven, |before| {
            self.compare_payload(before, after, &at, true)
        })
    }

    fn compare_payload(
        &mut self,
        before: (&str, &Value),
        after: Option<(&str, &Value)>,
        at: &str,
        request: bool,
    ) -> Verdict {
        let Some(after) = after else {
            return if request {
                Verdict::unknown(at, "body removed")
            } else {
                Verdict::reject(at, "body")
            };
        };
        if before.0 != after.0 {
            return Verdict::reject(at, "content-type");
        }
        let media = before
            .0
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media.ends_with("/json") || media.ends_with("+json") {
            if request {
                return self.request.check(before.1, after.1, at);
            }
            let narrowed = projection::narrow(
                &self.profile.projections,
                self.decoder,
                self.at,
                self.new.operation,
                projection::Query {
                    params: &self.old.params,
                    document: self.client,
                },
                projection::Query {
                    params: &self.new.params,
                    document: self.server,
                },
                after.1,
            );
            return self
                .response
                .check(narrowed.as_ref().unwrap_or(after.1), before.1, at);
        }
        let a = canonical(self.client, before.1);
        let b = canonical(self.server, after.1);
        if matches!((&a, &b), (Schema::Any, Schema::Any)) || (binary(&a) && binary(&b)) {
            Verdict::Proven
        } else {
            Verdict::unknown(at, before.0)
        }
    }

    fn conditional(&mut self) -> Verdict {
        let at = format!("{} (304)", self.at);
        match (self.old.responses.get("304"), self.new.responses.get("304")) {
            (None, None) => Verdict::Proven,
            (None, Some(_)) => Verdict::reject(&at, "undeclared 304"),
            (Some(_), None) => Verdict::reject(&at, "304 removed"),
            (Some(a), Some(b)) => headers(self.response, &at, a, b),
        }
    }

    fn success(&mut self) -> Verdict {
        let at = format!("{} response", self.at);
        let before = self
            .old
            .responses
            .keys()
            .copied()
            .filter(|key| key.starts_with('2'));
        let mut after: Vec<_> = self
            .new
            .responses
            .keys()
            .copied()
            .filter(|key| key.starts_with('2'))
            .collect();
        after.sort_unstable();
        if self.old.responses.contains_key("101") && !self.new.responses.contains_key("101") {
            return Verdict::reject(at, "101 removed");
        }
        if before
            .clone()
            .any(|key| multiple(&self.old.responses[key].value["content"]))
            || after
                .iter()
                .any(|key| multiple(&self.new.responses[key].value["content"]))
        {
            return Verdict::unknown(at, "media types");
        }
        if after.is_empty() && before.count() > 0 {
            return Verdict::reject(at, "2xx removed");
        }
        every(after, |key| {
            let path = format!("{at} ({key})");
            let (Some(old), Some(new)) = (self.old.responses.get(key), self.new.responses.get(key))
            else {
                return Verdict::reject(path, "undeclared 2xx");
            };
            let a = old.value;
            let b = new.value;
            payload(&a["content"])
                .map_or(Verdict::Proven, |before| {
                    self.compare_payload(before, payload(&b["content"]), &path, false)
                })
                .then(|| {
                    headers(
                        self.response,
                        &path,
                        &self.old.responses[key],
                        &self.new.responses[key],
                    )
                })
        })
    }

    fn errors(&mut self) -> Verdict {
        let before = &self.old.responses;
        let after = &self.new.responses;
        let profile = self.profile.problem.as_ref();
        let moved = profile.map_or(Verdict::Proven, |profile| {
            problem::moved(
                self.problems,
                profile,
                self.client,
                self.server,
                before,
                after,
                self.at,
            )
        });
        let mut status: IndexSet<u16> = profile
            .into_iter()
            .flat_map(|profile| profile.handlers.keys().copied())
            .collect();
        status.extend(
            before
                .keys()
                .chain(after.keys())
                .filter_map(|key| exact_error(key)),
        );
        for (fallback, end) in [("4XX", 499), ("5XX", 599)] {
            if [before, after]
                .iter()
                .any(|values| values.contains_key(fallback) || values.contains_key("default"))
                && let Some(value) = (end - 99..=end).rev().find(|value| !status.contains(value))
            {
                status.insert(value);
            }
        }
        moved.then(|| {
            every(status, |status| {
                let (Some(old), Some(new)) = (
                    error_response(&self.old.responses, status),
                    error_response(&self.new.responses, status),
                ) else {
                    return Verdict::Proven;
                };
                let at = format!("{} ({status})", self.at);
                let a = &old.value["content"];
                let b = &new.value["content"];
                if multiple(a) || multiple(b) {
                    return Verdict::unknown(at, "media types");
                }
                let shape = payload(a).map_or(Verdict::Proven, |payload_before| {
                    if let Some(profile) = profile.filter(|profile| {
                        payload_before.0.eq_ignore_ascii_case(&profile.media_type)
                    }) {
                        problem::check(
                            self.problems,
                            profile,
                            [(self.client, a), (self.server, b)],
                            status,
                            &at,
                            self.response,
                        )
                    } else {
                        self.compare_payload(payload_before, payload(b), &at, false)
                    }
                });
                shape.then(|| {
                    headers(
                        self.response,
                        &at,
                        error_response(&self.old.responses, status).unwrap(),
                        error_response(&self.new.responses, status).unwrap(),
                    )
                })
            })
        })
    }
}

fn binary(schema: &Schema<'_>) -> bool {
    matches!(schema, Schema::Typed { kind: "string", node } if node["format"] == "binary"
        && !["minLength","maxLength","pattern"].iter().any(|key| has(node,key)))
}

fn headers(
    prover: &mut Prover<'_>,
    at: &str,
    before: &Response<'_>,
    after: &Response<'_>,
) -> Verdict {
    every(&before.headers, |(name, prev)| {
        if prev["required"] != true {
            return Verdict::Proven;
        }
        let path = format!("{at} header {name}");
        let new = after
            .headers
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v);
        let Some(new) = new.filter(|value| value["required"] == true) else {
            return Verdict::reject(path, "header missing");
        };
        if has(prev, "content") || has(new, "content") {
            return Verdict::unknown(path, "header content");
        }
        prover.check(
            either(new, "schema", &ANY),
            either(prev, "schema", &ANY),
            &path,
        )
    })
}
