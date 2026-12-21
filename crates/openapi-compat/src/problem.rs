use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::document::{Response, error_response, exact_error, payload};
use crate::model::{Verdict, entries, every};
use crate::prove::Prover;
use crate::schema::{COMPONENT, STRING, Schema, canonical, component, field_values, object};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Profile {
    pub media_type: String,
    base_schema: String,
    status_field: String,
    code_field: String,
    pub handlers: IndexMap<u16, Handler>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Handler {
    codes: Vec<String>,
    #[serde(default)]
    fields: Vec<String>,
}

type Variants = IndexMap<String, Value>;

#[derive(Default)]
pub struct Cache {
    variants: HashMap<(usize, usize), Option<Rc<Variants>>>,
    base_proofs: HashSet<String>,
}

impl Cache {
    fn read_variants(
        &mut self,
        profile: &Profile,
        doc: &Value,
        content: &Value,
    ) -> Option<Rc<Variants>> {
        let key = (
            doc as *const Value as usize,
            content as *const Value as usize,
        );
        self.variants
            .entry(key)
            .or_insert_with(|| variants(profile, doc, content).map(Rc::new))
            .clone()
    }

    fn check_base(
        &mut self,
        node: &Value,
        base: &Value,
        at: &str,
        prover: &mut Prover<'_>,
    ) -> Verdict {
        let reference = node["$ref"].as_str();
        if reference.is_some_and(|target| self.base_proofs.contains(target)) {
            return Verdict::Proven;
        }
        let result = prover.check(node, base, at);
        if let Some(target) = reference
            && result.proven()
        {
            self.base_proofs.insert(target.to_owned());
        }
        result
    }
}

fn variants(profile: &Profile, doc: &Value, content: &Value) -> Option<IndexMap<String, Value>> {
    let (media, node) = payload(content)?;
    if !media.eq_ignore_ascii_case(&profile.media_type) {
        return None;
    }
    let Schema::Union {
        members,
        discriminator,
    } = canonical(doc, node)
    else {
        return None;
    };
    let mapping = discriminator["mapping"].as_object()?;
    if discriminator["propertyName"] != profile.code_field || mapping.len() != members.len() {
        return None;
    }
    let mut result = IndexMap::new();
    for member in members {
        let tags = field_values(doc, &member, &profile.code_field)?;
        let [tag] = &tags[..] else {
            return None;
        };
        let tag = tag.as_str()?;
        let reference = member["$ref"].as_str()?;
        let component_name = reference.strip_prefix(COMPONENT)?;
        if component_name.is_empty()
            || component_name.contains('/')
            || component(doc, reference).is_none()
            || mapping.get(tag)?.as_str()? != reference
            || result.contains_key(tag)
        {
            return None;
        }
        result.insert(tag.to_owned(), member);
    }
    Some(result)
}

fn available_status(profile: &Profile, doc: &Value, node: &Value) -> Option<Vec<u16>> {
    field_values(doc, node, &profile.status_field)?
        .iter()
        .map(|value| {
            let number = value.as_f64()?;
            ((400.0..=599.0).contains(&number) && number.fract() == 0.0).then_some(number as u16)
        })
        .collect()
}

pub fn check(
    cache: &mut Cache,
    profile: &Profile,
    [(client, a), (server, b)]: [(&Value, &Value); 2],
    status: u16,
    at: &str,
    prover: &mut Prover<'_>,
) -> Verdict {
    let Some((candidate_media, _)) = payload(b) else {
        return Verdict::reject(at, "body");
    };
    if payload(a).is_none_or(|(media, _)| media != candidate_media) {
        return Verdict::reject(at, "content-type");
    }
    let before = cache.read_variants(profile, client, a);
    let after = cache.read_variants(profile, server, b);
    let base = component(client, &profile.base_schema).and_then(|base| object(client, base));
    let (Some(before), Some(after), Some(mut base)) = (before, after, base) else {
        return Verdict::unknown(at, "Problem discrimination");
    };
    base["properties"][&profile.code_field] = STRING.clone();
    let handler = profile.handlers.get(&status);
    every(after.iter(), |(code, node)| {
        let path = format!("{at}/{code}");
        let handled = handler.is_some_and(|handler| handler.codes.contains(code));
        if handled
            && available_status(profile, server, node)
                .is_some_and(|statuses| !statuses.contains(&status))
        {
            return Verdict::reject(
                format!("{path}/{}", profile.status_field),
                format!("{code}@{status}"),
            );
        }
        cache.check_base(node, &base, &path, prover)
    })
    .then(|| {
        every(
            handler.into_iter().flat_map(|handler| &handler.codes),
            |code| {
                let Some(prev) = before.get(code) else {
                    return Verdict::Proven;
                };
                let path = format!("{at}/{code}");
                let Some(next) = after.get(code) else {
                    return Verdict::reject(path, "removed");
                };
                let (Some(prev), Some(next_object)) = (object(client, prev), object(server, next))
                else {
                    return Verdict::unknown(path, "Problem");
                };
                let fields: &[String] = handler.map_or(&[], |handler| &handler.fields);
                let used = |key: &str| {
                    key == profile.status_field
                        || key == profile.code_field
                        || fields.iter().any(|field| field == key)
                };
                let properties: serde_json::Map<_, _> = entries(&prev["properties"])
                    .filter(|(key, _)| used(key))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                let required: Vec<_> = crate::model::values(&prev["required"])
                    .iter()
                    .filter(|value| value.as_str().is_some_and(used))
                    .collect();
                let expected = json!({"type":"object","properties":properties,"required":required});
                prover.check(next, &expected, &path).then(|| {
                    every(fields, |field| {
                        if prev["properties"].get(field).is_some()
                            && next_object["properties"].get(field).is_none()
                        {
                            Verdict::reject(format!("{path}/{field}"), "ext")
                        } else {
                            Verdict::Proven
                        }
                    })
                })
            },
        )
    })
}

pub fn moved(
    cache: &mut Cache,
    profile: &Profile,
    client: &Value,
    server: &Value,
    before: &IndexMap<&str, Response<'_>>,
    after: &IndexMap<&str, Response<'_>>,
    at: &str,
) -> Verdict {
    let mut previous = IndexMap::<&str, Vec<u16>>::new();
    for (status, handler) in &profile.handlers {
        let Some(res) = error_response(before, *status) else {
            continue;
        };
        let Some(by_code) = cache.read_variants(profile, client, &res.value["content"]) else {
            continue;
        };
        for code in &handler.codes {
            if by_code.contains_key(code) {
                previous.entry(code).or_default().push(*status);
            }
        }
    }
    if previous.is_empty() {
        return Verdict::Proven;
    }
    for (key, res) in after {
        let exact = exact_error(key);
        if exact.is_none() && !["4XX", "5XX", "default"].contains(key) {
            continue;
        }
        let Some(by_code) = cache.read_variants(profile, server, &res.value["content"]) else {
            continue;
        };
        for (code, node) in by_code.iter() {
            let Some(prev) = previous.get(code.as_str()) else {
                continue;
            };
            let stated = available_status(profile, server, node);
            let candidates = match exact {
                Some(status) if stated.as_ref().is_none_or(|sts| sts.contains(&status)) => {
                    vec![status]
                }
                Some(_) => vec![],
                None => stated
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|status| {
                        (*key == "default" || key.as_bytes()[0] == b'0' + (*status / 100) as u8)
                            && error_response(after, *status)
                                .is_some_and(|hit| std::ptr::eq(hit, res))
                    })
                    .collect(),
            };
            for status in candidates {
                let Some(prior) = prev.iter().find(|prior| **prior != status) else {
                    continue;
                };
                let old_allows = error_response(before, status)
                    .and_then(|res| cache.read_variants(profile, client, &res.value["content"]))
                    .and_then(|old| {
                        old.get(code).map(|node| {
                            available_status(profile, client, node)
                                .is_none_or(|sts| sts.contains(&status))
                        })
                    })
                    .unwrap_or(false);
                if !old_allows {
                    return Verdict::reject(
                        format!("{at} ({prior})/{code}"),
                        format!("{code} {prior}->{status}"),
                    );
                }
            }
        }
    }
    Verdict::Proven
}
