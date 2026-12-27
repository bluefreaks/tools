//! Compares the states a row type declares with the rows PostgreSQL can return.

use std::collections::BTreeMap;

use crate::{
    check::Field,
    nullability::Output,
    proof::{Formula, Model, Solver, Source, Var},
};

pub struct Selected<'a> {
    pub property: String,
    pub output: &'a Output,
}

const ALL: &[Source] = &[Source::Shape, Source::Check, Source::Query];

type Variant = BTreeMap<String, Field>;

fn filled(var: Var) -> Formula {
    Formula::IsNull(var).negate()
}

fn literal(var: Var, value: &str) -> Formula {
    Formula::In(var, vec![value.to_owned()]).holds()
}

fn admits(field: &Field, var: Var) -> Formula {
    if field.is_null() {
        return Formula::IsNull(var);
    }
    let value = field
        .literals()
        .map(|literals| Formula::In(var, literals.to_vec()).holds());
    match (value, field.allows_null) {
        (None, true) => Formula::Const(true),
        (None, false) => filled(var),
        (Some(value), true) => Formula::Or(vec![Formula::IsNull(var), value]),
        (Some(value), false) => Formula::And(vec![filled(var), value]),
    }
}

/// Rows that no variant allows, then nullable fields whose state already decides them.
pub fn issues(
    variants: &[Variant],
    selected: &[Selected<'_>],
    model: &Model,
) -> Vec<(&'static str, String)> {
    let mut model = model.clone();
    model.names.iter_mut().for_each(String::clear);
    let differs = |property: &str| {
        let mut fields = variants.iter().map(|variant| variant.get(property));
        let first = fields.next();
        fields.any(|field| Some(field) != first)
    };
    let columns: Vec<(&str, Var)> = selected
        .iter()
        .map(|column| {
            let output = column.output;
            let var = output
                .origin
                .map_or_else(|| model.var(&column.property), |slot| slot.var);
            model.names[var] = if differs(&column.property) {
                column.property.clone()
            } else {
                String::new()
            };
            if let Some(value) = &output.literal {
                model.conditions.push((Source::Shape, literal(var, value)));
            }
            (column.property.as_str(), var)
        })
        .collect();
    // The runtime check of closed literals already rejects every other value.
    for &(property, var) in &columns {
        let fields: Vec<_> = variants
            .iter()
            .filter_map(|variant| variant.get(property))
            .filter(|field| !field.is_null())
            .collect();
        let literals: Option<Vec<_>> = fields.iter().map(|field| field.literals()).collect();
        if let Some(literals) = literals.filter(|literals| !literals.is_empty()) {
            let known = literals.concat();
            let listed = Formula::Or(vec![Formula::IsNull(var), Formula::In(var, known).holds()]);
            model.conditions.push((Source::Shape, listed));
        }
    }

    // What the syntax suggests is enough to accept a row type, but not to reject one.
    let proven = model.clone();
    for (column, &(_, var)) in selected.iter().zip(&columns) {
        if !column.output.nullable {
            model.conditions.push((Source::Shape, filled(var)));
        }
    }

    let shared: Vec<_> = columns
        .iter()
        .filter_map(|&(property, var)| Some((property, var, variants.first()?.get(property)?)))
        .filter(|(property, ..)| !differs(property))
        .collect();
    let states: Vec<_> = variants
        .iter()
        .map(|variant| {
            Formula::And(
                columns
                    .iter()
                    .filter(|(property, _)| differs(property))
                    .filter_map(|&(property, var)| Some(admits(variant.get(property)?, var)))
                    .collect(),
            )
        })
        .collect();
    let mut found = Vec::new();

    let solver = Solver::new(&model, ALL, &[]);
    for &(property, var, field) in &shared {
        if field.is_null() && solver.example(&[&filled(var)]).is_some() {
            found.push((
                "NULLABILITY_MISMATCH",
                format!("Column \"{property}\" can hold a value in PostgreSQL, but Row type declares only null"),
            ));
        } else if !field.allows_null && solver.example(&[&Formula::IsNull(var)]).is_some() {
            found.push((
                "NULLABILITY_MISMATCH",
                format!(
                    "Column \"{property}\" can be NULL in PostgreSQL, but Row type does not allow null"
                ),
            ));
        }
    }
    let excluded: Vec<_> = states.iter().map(|state| state.clone().negate()).collect();
    let goals: Vec<_> = excluded.iter().collect();
    if variants.len() > 1
        && let Some(example) = Solver::new(&model, ALL, &goals).example(&goals)
    {
        found.push((
            "UNCOVERED_ROW",
            format!(
                "PostgreSQL can return a row that no variant of the Row type allows: {}",
                example.join(", ")
            ),
        ));
    }

    let connected: BTreeMap<_, _> = columns
        .iter()
        .map(|&(_, var)| (var, proven.connected(var)))
        .collect();
    let mut asked: BTreeMap<(&str, String), Option<String>> = BTreeMap::new();
    for variant in variants {
        for &(property, var) in &columns {
            let Some(field) = variant.get(property) else {
                continue;
            };
            if !field.allows_null || field.is_null() || field.kind == "unknown" {
                continue;
            }
            // A variant repeats the facts that do not bear on this column. Ask about the rest once.
            let connected = &connected[&var];
            let facts: Vec<_> = columns
                .iter()
                .filter(|(_, other)| connected.contains(other))
                .filter_map(|&(name, other)| Some((name, other, variant.get(name)?)))
                .collect();
            let reason = asked
                .entry((property, format!("{facts:?}")))
                .or_insert_with(|| decided(&proven, var, &facts, variants.len() == 1));
            if let Some(reason) = reason.take() {
                found.push((
                    "STATE_DECIDES_NULL",
                    format!(
                        "Column \"{property}\" is declared nullable, but {reason}. Declare one variant per state, each with only the columns that state fills; do not guard, default, or widen the null"
                    ),
                ));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// How the CHECK constraints, and not the column types alone, decide whether a column is NULL.
fn decided(
    model: &Model,
    var: Var,
    facts: &[(&str, Var, &Field)],
    is_only_variant: bool,
) -> Option<String> {
    let state = &Formula::And(
        facts
            .iter()
            .map(|&(_, other, field)| admits(field, other))
            .collect(),
    );
    let (absent, present) = (&Formula::IsNull(var), &filled(var));
    let stored = Solver::new(model, &[Source::Shape, Source::Check], &[state]);
    let unchecked = Solver::new(model, &[Source::Shape], &[state]);
    // Independent facts combine into every pairing, including ones no row has.
    stored.example(&[state])?;
    if stored.example(&[state, present]).is_none() && unchecked.example(&[state, present]).is_some()
    {
        return Some("the constraints never fill it here".to_owned());
    }
    if stored.example(&[state, absent]).is_none() {
        return unchecked
            .example(&[state, absent])
            .map(|_| "the constraints always fill it here".to_owned());
    }
    let by_state = facts
        .iter()
        .filter(|&&(_, other, _)| other != var)
        .find_map(|&(name, other, field)| {
            field.literals()?.iter().find_map(|value| {
                let here = &literal(other, value);
                // A union splits by one fact at a time. What only two facts decide together would
                // need every pairing written out.
                let alone = is_only_variant || stored.example(&[here, absent]).is_none();
                (alone
                    && stored.example(&[state, here, absent]).is_none()
                    && stored.example(&[state, here]).is_some()
                    && unchecked.example(&[state, here, absent]).is_some())
                .then(|| format!("it is never NULL when {name} = '{value}'"))
            })
        });
    // Several variants mean the type is shared with queries that return the other ones.
    by_state.or_else(|| {
        let selected = Solver::new(model, ALL, &[state]);
        let unselected = Solver::new(model, &[Source::Shape, Source::Query], &[state]);
        (is_only_variant
            && selected.example(&[state, absent]).is_none()
            && unselected.example(&[state, absent]).is_some())
        .then(|| "the state this query selects always fills it".to_owned())
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::predicate::Slot;

    /// `items` with a CHECK that a shipped item, and no other, has `shipped_at`; `note` is optional.
    fn found(variants: serde_json::Value) -> Vec<&'static str> {
        let mut model = Model::default();
        let names = ["status", "shippedAt", "note"];
        let vars = names.map(|name| model.var(name));
        let shipped = literal(vars[0], "shipped");
        let agrees = Formula::Same(Box::new(shipped), Box::new(filled(vars[1])));
        model.conditions.push((Source::Shape, filled(vars[0])));
        model.conditions.push((Source::Check, agrees.not_false()));
        let outputs = vars.map(|var| Output {
            name: String::new(),
            literal: None,
            nullable: var != vars[0],
            origin: Some(Slot { var, text: true }),
            fields: BTreeMap::new(),
        });
        let selected: Vec<_> = names
            .iter()
            .zip(&outputs)
            .map(|(name, output)| Selected {
                property: (*name).to_owned(),
                output,
            })
            .collect();
        let variants: Vec<Variant> = serde_json::from_value(variants).unwrap();
        issues(&variants, &selected, &model)
            .into_iter()
            .map(|(code, _)| code)
            .collect()
    }

    fn field(kind: &str, allows_null: bool, literals: Option<&[&str]>) -> serde_json::Value {
        json!({
            "allowsNull": allows_null, "arrayElement": null, "closedLiterals": literals,
            "display": kind, "kind": kind,
        })
    }

    fn status(literals: &[&str]) -> serde_json::Value {
        field("string", false, Some(literals))
    }

    #[test]
    fn accepts_one_variant_per_state() {
        let found = found(json!([
            { "status": status(&["shipped"]), "shippedAt": field("date", false, None), "note": field("string", true, None) },
            { "status": status(&["draft", "packed"]), "note": field("string", true, None) },
        ]));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn rejects_a_null_that_the_state_decides() {
        let found = found(json!([
            { "status": status(&["draft", "shipped"]), "shippedAt": field("date", true, None), "note": field("string", true, None) },
        ]));
        assert_eq!(found, ["STATE_DECIDES_NULL"]);
    }

    #[test]
    fn rejects_variants_that_miss_a_row() {
        let found = found(json!([
            { "status": status(&["shipped"]), "shippedAt": field("date", false, None), "note": field("string", false, None) },
            { "status": status(&["draft"]), "shippedAt": field("null", true, None), "note": field("string", true, None) },
        ]));
        assert_eq!(found, ["UNCOVERED_ROW"]);
    }

    #[test]
    fn rejects_a_value_the_state_does_not_fill() {
        let found = found(json!([
            { "status": status(&["draft", "shipped"]), "shippedAt": field("date", false, None), "note": field("string", true, None) },
        ]));
        assert_eq!(found, ["NULLABILITY_MISMATCH"]);
    }
}
