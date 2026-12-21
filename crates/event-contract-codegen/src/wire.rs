use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::catalog::{Catalog, Definition, Entries, Kind, Policy, TypeRefs};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Condition<'a> {
    pub parameter: &'a str,
    pub value: &'a str,
}

pub struct Parameter<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub condition: Option<Condition<'a>>,
    pub type_name: &'a str,
    pub values: Option<Vec<&'a str>>,
}

pub struct Event<'a> {
    pub parameters: Vec<Parameter<'a>>,
    pub retired: bool,
}

pub struct Type<'a> {
    pub definition: &'a Definition,
    pub owner: Option<&'a str>,
}

pub struct Contract<'a> {
    pub defaults: Vec<Parameter<'a>>,
    pub events: BTreeMap<&'a str, Event<'a>>,
    pub types: BTreeMap<&'a str, Type<'a>>,
}

fn resolve_type<'a>(
    types: &BTreeMap<&'a str, Type<'a>>,
    name: &str,
    owner: Option<&str>,
    context: &str,
    problems: &mut Vec<String>,
) -> Option<&'a Definition> {
    let Some(resolved) = types.get(name) else {
        problems.push(format!("{context} references unknown type {name}."));
        return None;
    };
    if let Some(other) = resolved.owner
        && Some(other) != owner
    {
        problems.push(format!(
            "{context} references {other}.json's type {name}; move it to the shared types."
        ));
    }
    Some(resolved.definition)
}

fn values(definition: &Definition) -> Option<Vec<&str>> {
    match definition {
        Definition::Enum(definition) => {
            Some(definition.values.iter().map(String::as_str).collect())
        }
        Definition::Union(definition) => {
            Some(definition.union.keys().map(String::as_str).collect())
        }
        _ => None,
    }
}

fn parameters<'a>(
    types: &BTreeMap<&'a str, Type<'a>>,
    references: &'a TypeRefs,
    owner: Option<&str>,
    context: &str,
    problems: &mut Vec<String>,
) -> Vec<Parameter<'a>> {
    let mut parameters = Vec::new();
    for (name, type_name) in references {
        let Some(definition) = resolve_type(
            types,
            type_name,
            owner,
            &format!("{context}.{name}"),
            problems,
        ) else {
            continue;
        };
        parameters.push(Parameter {
            kind: definition.kind(),
            name,
            type_name,
            condition: None,
            values: values(definition),
        });
        let Definition::Union(definition) = definition else {
            continue;
        };
        for (variant, fields) in &definition.union {
            for (field, field_type) in fields {
                let Some(field_definition) = resolve_type(
                    types,
                    field_type,
                    types[type_name.as_str()].owner,
                    &format!("{type_name}.{variant}.{field}"),
                    problems,
                ) else {
                    continue;
                };
                parameters.push(Parameter {
                    kind: field_definition.kind(),
                    name: field,
                    type_name: field_type,
                    condition: Some(Condition {
                        parameter: name,
                        value: variant,
                    }),
                    values: match field_definition {
                        Definition::Enum(_) => values(field_definition),
                        _ => None,
                    },
                });
            }
        }
    }
    parameters.sort_by_key(|entry| entry.name);
    parameters
}

fn add_types<'a>(
    types: &mut BTreeMap<&'a str, Type<'a>>,
    definitions: &'a Entries<Definition>,
    owner: Option<&'a str>,
    problems: &mut Vec<String>,
) {
    for (name, definition) in definitions {
        if let Some(previous) = types.insert(name, Type { definition, owner }) {
            problems.push(format!(
                "Type {name} is declared by both {} and {}.",
                previous.owner.unwrap_or("types.json"),
                owner.unwrap_or("types.json")
            ));
        }
    }
}

impl<'a> Contract<'a> {
    pub fn resolve(catalog: &'a Catalog, problems: &mut Vec<String>) -> Self {
        let mut types = BTreeMap::new();
        add_types(&mut types, &catalog.shared, None, problems);
        for (domain, source) in &catalog.domains {
            add_types(&mut types, &source.types, Some(domain), problems);
        }
        let mut events = BTreeMap::new();
        for (domain, source) in &catalog.domains {
            for (name, event) in &source.events {
                let wire = Event {
                    parameters: parameters(&types, &event.parameters, Some(domain), name, problems),
                    retired: event.retired.is_some(),
                };
                if events.insert(name.as_str(), wire).is_some() {
                    problems.push(format!(
                        "Event {name} is declared in more than one domain file."
                    ));
                }
            }
        }
        let defaults = parameters(
            &types,
            &catalog.parameters.default_parameters,
            None,
            "default_parameters",
            problems,
        );
        Self {
            defaults,
            events,
            types,
        }
    }

    pub fn live_events(&self) -> impl Iterator<Item = &'a str> {
        self.events
            .iter()
            .filter_map(|(&name, event)| (!event.retired).then_some(name))
    }

    pub fn live_types(&self, catalog: &'a Catalog) -> BTreeSet<&'a str> {
        std::iter::once(catalog.extra_enum.as_str())
            .chain(
                catalog
                    .parameters
                    .default_parameters
                    .values()
                    .map(String::as_str),
            )
            .chain(
                self.events
                    .values()
                    .filter(|event| !event.retired)
                    .flat_map(|event| event.parameters.iter().map(|parameter| parameter.type_name)),
            )
            .collect()
    }
}

fn check_name(name: &str, item: &str, policy: &Policy, problems: &mut Vec<String>) {
    if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        problems.push(format!("{item} {name} must match ^[a-z][a-z0-9_]*$."));
    }
    if name.encode_utf16().count() > policy.max_name_length {
        problems.push(format!(
            "{item} {name} exceeds {} characters.",
            policy.max_name_length
        ));
    }
    if let Some(prefix) = policy
        .reserved_prefixes
        .iter()
        .find(|prefix| name.starts_with(*prefix))
    {
        problems.push(format!("{item} {name} uses the reserved prefix {prefix}."));
    }
}

pub fn check_domains(catalog: &Catalog, policy: &Policy, problems: &mut Vec<String>) {
    for name in catalog.domains.keys() {
        check_name(name, "Domain file", policy, problems);
    }
    for name in ["events", "types"] {
        if catalog.domains.contains_key(name) {
            problems.push(format!(
                "Domain file {name} collides with generated library output."
            ));
        }
    }
}

pub fn validate(
    catalog: &Catalog,
    contract: &Contract<'_>,
    policy: &Policy,
    problems: &mut Vec<String>,
) {
    let registry = &catalog.parameters.parameters;
    let defaults = &contract.defaults;
    let mut used_parameters = BTreeSet::new();
    let mut used_types = BTreeSet::from([catalog.extra_enum.as_str()]);
    if !matches!(
        contract
            .types
            .get(catalog.extra_enum.as_str())
            .map(|entry| entry.definition),
        Some(Definition::Enum(_))
    ) {
        problems.push(format!(
            "{} {} must name an enum type.",
            policy.extra_enum_key, catalog.extra_enum
        ));
    }
    if contract.events.len() > policy.max_event_names {
        problems.push(format!(
            "The catalog exceeds {} events.",
            policy.max_event_names
        ));
    }
    for (owner, parameters, is_default) in std::iter::once(("default_parameters", defaults, true))
        .chain(
            contract
                .events
                .iter()
                .map(|(&name, event)| (name, &event.parameters, false)),
        )
    {
        if !is_default {
            check_name(owner, "Event", policy, problems);
            if policy.reserved_event_names.contains(owner) {
                problems.push(format!("Event {owner} is reserved."));
            }
            let count = defaults
                .iter()
                .chain(parameters)
                .map(|p| p.name)
                .collect::<BTreeSet<_>>()
                .len();
            if count > policy.max_parameters_per_event {
                problems.push(format!(
                    "Event {owner} sends {count} parameters including defaults; the limit is {}.",
                    policy.max_parameters_per_event
                ));
            }
        }
        for parameter in parameters {
            let name = parameter.name;
            let kind = parameter.kind;
            used_parameters.insert(name);
            used_types.insert(parameter.type_name);
            match registry.get(name) {
                None => problems.push(format!(
                    "{owner}.{name} is not declared in parameters.json."
                )),
                Some(registered) if registered.kind != kind => problems.push(format!(
                    "{owner}.{name} is {kind}, but parameters.json declares {}.",
                    registered.kind
                )),
                _ => {}
            }
            for value in parameter.values.as_deref().unwrap_or_default() {
                if !value
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    || !value.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                    || value.encode_utf16().count() > policy.max_value_length
                {
                    problems.push(format!(
                        "{owner}.{name} value {value} is not a valid wire value."
                    ));
                }
            }
            let definition = contract.types[parameter.type_name].definition;
            if !is_default {
                if let Definition::Id(id) = definition
                    && policy.dart_identifiers[&id.identifier].default_only
                {
                    problems.push(format!(
                        "{owner}.{name}: event identifiers are default parameters only."
                    ));
                }
                if parameter.condition.is_some()
                    && matches!(definition, Definition::Union(_) | Definition::Id(_))
                {
                    problems.push(format!(
                        "{owner}.{name}: union variants carry only enum and int fields."
                    ));
                }
            } else if matches!(definition, Definition::Union(_)) {
                problems.push(format!("{owner}.{name}: defaults cannot contain unions."));
            }
        }
    }
    for (&name, entry) in &contract.types {
        check_name(name, "Type", policy, problems);
        match entry.definition {
            Definition::Int(definition) if definition.int.min > definition.int.max => {
                problems.push(format!("Type {name} has min greater than max."));
            }
            Definition::Enum(definition)
                if definition.values.iter().collect::<BTreeSet<_>>().len()
                    != definition.values.len() =>
            {
                problems.push(format!("Type {name} repeats an enum value."));
            }
            _ => {}
        }
        if !used_types.contains(name) {
            problems.push(format!("Type {name} is declared but no event uses it."));
        }
    }
    for (name, parameter) in registry {
        check_name(name, "Parameter", policy, problems);
        if policy.reserved_parameter_names.contains(name) {
            problems.push(format!("Parameter {name} is reserved."));
        }
        if !used_parameters.contains(name.as_str()) {
            problems.push(format!(
                "Parameter {name} is declared in parameters.json but no event uses it."
            ));
        }
        if parameter.ga4_dimension
            && catalog
                .parameters
                .default_parameters
                .get(name)
                .and_then(|name| contract.types.get(name.as_str()))
                .is_some_and(|entry| matches!(entry.definition, Definition::Id(_)))
        {
            problems.push(format!(
                "Parameter {name} is an identifier and cannot be a dimension."
            ));
        }
    }
    let count = registry
        .values()
        .filter(|entry| entry.ga4_dimension)
        .count();
    if count > policy.max_event_scoped_dimensions {
        problems.push(format!(
            "parameters.json registers {count} event-scoped dimensions; the limit is {}.",
            policy.max_event_scoped_dimensions
        ));
    }
}

fn breaking_change(previous: &[Parameter<'_>], next: &[Parameter<'_>]) -> Option<String> {
    let next_by_name: BTreeMap<_, _> = next.iter().map(|param| (param.name, param)).collect();
    for old in previous {
        let name = old.name;
        let Some(current) = next_by_name.get(name) else {
            return Some(format!("removes {name}"));
        };
        if current.kind != old.kind {
            return Some(format!(
                "changes {name} from {} to {}",
                old.kind, current.kind
            ));
        }
        if current.condition != old.condition {
            return Some(format!("changes when {name} is present"));
        }
        let current_values = current.values.as_deref().unwrap_or_default();
        let missing: Vec<_> = old
            .values
            .iter()
            .flatten()
            .copied()
            .filter(|value| !current_values.contains(value))
            .collect();
        if !missing.is_empty() {
            return Some(format!("removes {name} values {}", missing.join(", ")));
        }
    }
    let previous_names: BTreeSet<_> = previous.iter().map(|param| param.name).collect();
    let added: Vec<_> = next
        .iter()
        .filter_map(|param| {
            (!previous_names.contains(param.name) && param.condition.is_none())
                .then_some(param.name)
        })
        .collect();
    (!added.is_empty()).then(|| format!("adds {}", added.join(", ")))
}

pub fn check_compatibility(
    previous: &Catalog,
    current: &Catalog,
    contract: &Contract<'_>,
    base_ref: &str,
    problems: &mut Vec<String>,
) {
    let baseline = Contract::resolve(previous, &mut Vec::new());
    for (name, event) in baseline.events {
        if let Some(next) = contract.events.get(name)
            && let Some(reason) = breaking_change(&event.parameters, &next.parameters)
        {
            problems.push(format!("Event {name} {reason} compared with {base_ref}; ship the new shape under a new event name."));
        }
    }
    for (name, parameter) in &previous.parameters.parameters {
        if current
            .parameters
            .parameters
            .get(name)
            .is_some_and(|next| next.kind != parameter.kind)
        {
            problems.push(format!(
                "Parameter {name} changes kind compared with {base_ref}; pick a new parameter name."
            ));
        }
    }
}

pub fn check_problems(problems: &[String]) -> Result<()> {
    if !problems.is_empty() {
        bail!("Event contract check failed:\n- {}", problems.join("\n- "));
    }
    Ok(())
}
