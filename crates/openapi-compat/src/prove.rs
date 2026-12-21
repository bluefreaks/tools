use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;
use serde_json::{Value, json};

use crate::constraints::{num, number_bounds, string_bounds, string_value, upper};
use crate::model::{Verdict, contains, either, entries, every, first_rejection, has, text, values};
use crate::schema::{
    ANY, COMPONENT, Mode, STRING, Schema, canonical, equal, field_values, resolve, subtype,
    value_type,
};

pub struct Prover<'a> {
    mode: Mode,
    source: &'a Value,
    target: &'a Value,
    active: HashMap<(usize, usize), usize>,
    min_back: usize,
    settled: HashSet<(usize, usize)>,
}

impl<'a> Prover<'a> {
    pub fn new(mode: Mode, source: &'a Value, target: &'a Value) -> Self {
        Self {
            mode,
            source,
            target,
            active: HashMap::new(),
            min_back: usize::MAX,
            settled: HashSet::new(),
        }
    }

    pub fn check(&mut self, a: &Value, b: &Value, at: &str) -> Verdict {
        let left = resolve(self.source, a);
        let right = resolve(self.target, b);
        let key = (
            left as *const Value as usize,
            right as *const Value as usize,
        );
        let stable = a["$ref"].as_str().is_some_and(|r| r.starts_with(COMPONENT))
            && !std::ptr::eq(left, a)
            && b["$ref"].as_str().is_some_and(|r| r.starts_with(COMPONENT))
            && !std::ptr::eq(right, b);
        if stable && self.settled.contains(&key) {
            return Verdict::Proven;
        }
        if let Some(depth) = self.active.get(&key) {
            self.min_back = self.min_back.min(*depth);
            return Verdict::Proven;
        }
        let depth = self.active.len();
        if depth >= 128 {
            return Verdict::unknown(at, "schema comparison depth");
        }
        let parent_back = self.min_back;
        self.min_back = usize::MAX;
        self.active.insert(key, depth);
        let result = self.includes(left, right, at);
        let inner_back = self.min_back;
        self.min_back = parent_back.min(inner_back);
        self.active.remove(&key);
        if stable && result.proven() && inner_back >= depth {
            self.settled.insert(key);
        }
        result
    }

    fn permits(&mut self, val: &Value, target: &Value, at: &str) -> Verdict {
        self.permits_at_depth(val, target, at, 0)
    }

    fn permits_at_depth(&self, val: &Value, target: &Value, at: &str, depth: usize) -> Verdict {
        if depth >= 128 {
            return Verdict::unknown(at, "schema comparison depth");
        }
        match canonical(self.target, target) {
            Schema::Any => Verdict::Proven,
            Schema::Unsupported(reason) => Verdict::unknown(at, reason),
            Schema::Values(values) if values.iter().any(|other| equal(other, val)) => {
                Verdict::Proven
            }
            Schema::Values(_) => Verdict::reject(at, val.to_string()),
            Schema::Nullable(inner) if !val.is_null() => {
                self.permits_at_depth(val, &inner, at, depth + 1)
            }
            Schema::Nullable(_) => Verdict::Proven,
            Schema::Union { members, .. } => {
                let mut unknown = false;
                for member in &members {
                    let result = self.permits_at_depth(val, member, at, depth + 1);
                    if result.proven() {
                        return result;
                    }
                    unknown |= !result.refuted();
                }
                if unknown {
                    Verdict::unknown(at, "union")
                } else {
                    Verdict::reject(at, "union")
                }
            }
            Schema::Typed { kind, node } => {
                let actual = value_type(val);
                if !subtype(actual, kind) {
                    return Verdict::reject(at, format!("not {kind}"));
                }
                if let Some(num) = val.as_f64() {
                    return number_bounds(
                        &json!({"maximum":num,"minimum":num}),
                        &node,
                        at,
                        actual == "integer",
                    );
                }
                if let Some(string) = val.as_str() {
                    return string_value(string, &node, at, self.mode);
                }
                if val.is_null() || val.is_boolean() {
                    Verdict::Proven
                } else {
                    Verdict::unknown(at, kind)
                }
            }
        }
    }

    fn includes(&mut self, a: &Value, b: &Value, at: &str) -> Verdict {
        let left = canonical(self.source, a);
        let right = canonical(self.target, b);
        match (left, right) {
            (Schema::Unsupported(reason), _) | (_, Schema::Unsupported(reason)) => {
                Verdict::unknown(at, reason)
            }
            (_, Schema::Any) => Verdict::Proven,
            (Schema::Any, right) => match right {
                Schema::Nullable(inner) => self.check(a, &inner, at),
                Schema::Union {
                    members,
                    discriminator,
                } if self.mode == Mode::Server || discriminator.is_null() => {
                    if members
                        .iter()
                        .any(|member| self.check(a, member, at).proven())
                    {
                        Verdict::Proven
                    } else {
                        Verdict::reject(at, "unconstrained")
                    }
                }
                _ => Verdict::reject(at, "unconstrained"),
            },
            (Schema::Values(values), _) => every(values, |value| self.permits(value, b, at)),
            (Schema::Nullable(inner), _) => self
                .permits(&Value::Null, b, at)
                .then(|| self.check(&inner, b, at)),
            (Schema::Union { members, .. }, _) => {
                every(members.iter().enumerate(), |(i, member)| {
                    self.check(member, b, &format!("{at}/{i}"))
                })
            }
            (Schema::Typed { kind: "null", .. }, Schema::Nullable(_)) => {
                self.permits(&Value::Null, b, at)
            }
            (Schema::Typed { .. }, Schema::Nullable(inner)) => self.check(a, &inner, at),
            (
                Schema::Typed { kind, node },
                Schema::Union {
                    members,
                    discriminator,
                },
            ) => self.includes_union(a, kind, node, &members, discriminator, at),
            (
                Schema::Typed {
                    kind: left,
                    node: a,
                },
                Schema::Typed {
                    kind: right,
                    node: b,
                },
            ) => self.typed(left, &a, right, &b, at),
            (Schema::Typed { kind, .. }, Schema::Values(_)) => Verdict::reject(at, kind),
        }
    }

    fn disjoint(&self, a: &Value, b: &Value) -> bool {
        let (
            Schema::Typed {
                kind: left,
                node: ln,
            },
            Schema::Typed {
                kind: right,
                node: rn,
            },
        ) = (canonical(self.source, a), canonical(self.target, b))
        else {
            return false;
        };
        if !subtype(left, right) && !subtype(right, left) {
            return true;
        }
        left == "object"
            && values(&rn["required"])
                .iter()
                .filter_map(Value::as_str)
                .any(|key| {
                    if !has(&ln["properties"], key) {
                        return ln["additionalProperties"] == false;
                    }
                    match (
                        field_values(self.source, a, key),
                        field_values(self.target, b, key),
                    ) {
                        (Some(left), Some(right)) => {
                            !left.iter().any(|a| right.iter().any(|b| equal(a, b)))
                        }
                        _ => false,
                    }
                })
    }

    fn includes_union(
        &mut self,
        a: &Value,
        kind: &str,
        mut node: Value,
        members: &[Value],
        disc: &Value,
        at: &str,
    ) -> Verdict {
        if self.mode == Mode::Server {
            let Some((i, member)) = members
                .iter()
                .enumerate()
                .find(|(_, m)| !self.disjoint(a, m))
            else {
                return Verdict::reject(at, "union");
            };
            let path = format!("{at}/{i}");
            let verdict = self.check(a, member, &path);
            return if verdict.proven() {
                verdict
            } else {
                Verdict::unknown(path, format!("overlap ({})", verdict.reason()))
            };
        }
        if members.is_empty() {
            return Verdict::reject(at, "empty union");
        }
        if disc.is_null() {
            return if members
                .iter()
                .any(|member| self.check(a, member, at).proven())
            {
                Verdict::Proven
            } else {
                Verdict::unknown(at, "union")
            };
        }
        let key = text(disc, "propertyName");
        let Some(tags) = (kind == "object")
            .then(|| field_values(self.source, a, key))
            .flatten()
        else {
            return Verdict::reject(format!("{at}/{key}"), key);
        };
        every(&tags, |tag| {
            let label = tag.as_str().unwrap_or(key);
            let Some(target) = tag.as_str().and_then(|tag| disc["mapping"][tag].as_str()) else {
                return Verdict::reject(format!("{at}/{key}"), label);
            };
            let narrowed = if tags.len() == 1 {
                a
            } else {
                node["properties"][key] = json!({"const":tag,"type":"string"});
                &node
            };
            self.check(narrowed, &json!({"$ref":target}), &format!("{at}/{tag}"))
        })
    }

    fn typed(&mut self, left: &str, a: &Value, right: &str, b: &Value, at: &str) -> Verdict {
        if !subtype(left, right) {
            return Verdict::reject(at, format!("{left}->{right}"));
        }
        match right {
            "string" => string_bounds(a, b, at, self.mode),
            "number" | "integer" => number_bounds(a, b, at, left == "integer"),
            "array" => {
                let verdict = first_rejection(
                    [
                        (
                            num(a, "minItems", 0.0) < num(b, "minItems", 0.0),
                            "minItems",
                        ),
                        (upper(a, "maxItems") > upper(b, "maxItems"), "maxItems"),
                        (
                            b["uniqueItems"] == true && a["uniqueItems"] != true,
                            "unique",
                        ),
                    ],
                    at,
                );
                if upper(a, "maxItems") <= 0.0 {
                    return verdict;
                }
                verdict.then(|| {
                    self.check(
                        either(a, "items", &ANY),
                        either(b, "items", &ANY),
                        &format!("{at}/items"),
                    )
                })
            }
            "object" => self.object(a, b, at),
            _ => Verdict::Proven,
        }
    }

    fn object(&mut self, a: &Value, b: &Value, at: &str) -> Verdict {
        for key in values(&b["required"]).iter().filter_map(Value::as_str) {
            if !contains(&a["required"], key) {
                return Verdict::reject(format!("{at}/{key}"), "required");
            }
        }
        if upper(a, "maxProperties") > upper(b, "maxProperties") {
            return Verdict::reject(at, "maxProperties");
        }
        let names = b.get("propertyNames").map_or(Verdict::Proven, |next| {
            self.check(
                either(a, "propertyNames", &STRING),
                next,
                &format!("{at}/propertyNames"),
            )
        });
        let ap_a = &a["additionalProperties"];
        let ap_b = &b["additionalProperties"];
        let strict = *ap_b == false && self.mode == Mode::Server;
        let ap = &a["properties"];
        let bp = &b["properties"];
        let keys: IndexSet<_> = entries(ap)
            .chain(entries(bp))
            .map(|(key, _)| key.as_str())
            .collect();
        let result = names.then(|| {
            every(keys, |key| {
                let path = format!("{at}/{key}");
                match (ap.get(key), bp.get(key)) {
                    (Some(a), Some(b)) => self.check(a, b, &path),
                    (Some(_), None) if strict => Verdict::reject(path, "property"),
                    (Some(a), None) if ap_b.is_object() => self.check(a, ap_b, &path),
                    (None, Some(b)) if ap_a.is_object() => self.check(ap_a, b, &path),
                    (None, Some(_)) if *ap_a != false => Verdict::unknown(path, "extra"),
                    _ => Verdict::Proven,
                }
            })
        });
        if result.refuted() || *ap_a == false {
            return result;
        }
        let path = format!("{at}/additionalProperties");
        if strict {
            return Verdict::reject(at, "additionalProperties");
        }
        result.then(|| {
            if !ap_b.is_object() {
                Verdict::Proven
            } else if !ap_a.is_object() {
                Verdict::unknown(path, "additionalProperties")
            } else {
                self.check(ap_a, ap_b, &path)
            }
        })
    }
}
