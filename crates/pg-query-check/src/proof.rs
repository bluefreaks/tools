//! Decides which rows the constraints of a query allow.
//!
//! A column is only ever NULL, one of the literals that the query and its constraints mention, or
//! some other value. That is enough to prove which columns a state fills, and keeps the search
//! finite.

use std::collections::BTreeSet;

pub type Var = usize;

const TRUE: u8 = 1;
const FALSE: u8 = 2;
const NULL: u8 = 4;

const ABSENT: u128 = 1;
const OTHER: u128 = 2;
const RESERVED: usize = 2;

/// Give up instead of searching on. A search that gives up counts as "possible", so it can only
/// reject a row type, never accept a wrong one.
const MAX_STEPS: usize = 2_000;

#[derive(Clone, Debug)]
pub enum Formula {
    Const(bool),
    Unknown,
    /// NULL when any of its operands is, otherwise either answer.
    Strict(Vec<Var>),
    IsNull(Var),
    In(Var, Vec<String>),
    Truth(Var),
    Not(Box<Formula>),
    And(Vec<Formula>),
    Or(Vec<Formula>),
    Same(Box<Formula>, Box<Formula>),
    /// `num_nonnulls(..) = count`
    Filled(Vec<Var>, usize),
    IsTrue(Box<Formula>),
    NotFalse(Box<Formula>),
}

impl Formula {
    pub fn negate(self) -> Self {
        Self::Not(Box::new(self))
    }

    pub fn holds(self) -> Self {
        Self::IsTrue(Box::new(self))
    }

    pub fn not_false(self) -> Self {
        Self::NotFalse(Box::new(self))
    }

    pub fn map_vars(&self, to: &impl Fn(Var) -> Option<Var>) -> Self {
        let all = |parts: &[Self]| parts.iter().map(|part| part.map_vars(to)).collect();
        let boxed = |part: &Self| Box::new(part.map_vars(to));
        match self {
            Self::Const(value) => Self::Const(*value),
            Self::Unknown => Self::Unknown,
            Self::Strict(vars) => vars
                .iter()
                .map(|&var| to(var))
                .collect::<Option<_>>()
                .map_or(Self::Unknown, Self::Strict),
            Self::Filled(vars, count) => vars
                .iter()
                .map(|&var| to(var))
                .collect::<Option<_>>()
                .map_or(Self::Unknown, |vars| Self::Filled(vars, *count)),
            Self::IsNull(var) => to(*var).map_or(Self::Unknown, Self::IsNull),
            Self::Truth(var) => to(*var).map_or(Self::Unknown, Self::Truth),
            Self::In(var, literals) => {
                to(*var).map_or(Self::Unknown, |var| Self::In(var, literals.clone()))
            }
            Self::Not(part) => Self::Not(boxed(part)),
            Self::IsTrue(part) => Self::IsTrue(boxed(part)),
            Self::NotFalse(part) => Self::NotFalse(boxed(part)),
            Self::And(parts) => Self::And(all(parts)),
            Self::Or(parts) => Self::Or(all(parts)),
            Self::Same(left, right) => Self::Same(boxed(left), boxed(right)),
        }
    }

    fn vars(&self, found: &mut BTreeSet<Var>) {
        match self {
            Self::Const(_) | Self::Unknown => {}
            Self::Strict(vars) | Self::Filled(vars, _) => found.extend(vars),
            Self::IsNull(var) | Self::Truth(var) | Self::In(var, _) => {
                found.insert(*var);
            }
            Self::Not(part) | Self::IsTrue(part) | Self::NotFalse(part) => part.vars(found),
            Self::And(parts) | Self::Or(parts) => parts.iter().for_each(|part| part.vars(found)),
            Self::Same(left, right) => {
                left.vars(found);
                right.vars(found);
            }
        }
    }

    fn literals(&self, known: &mut [Vec<String>]) {
        let mut add = |var: Var, literal: &str| {
            if !known[var].iter().any(|value| value == literal) {
                known[var].push(literal.to_owned());
            }
        };
        match self {
            Self::Truth(var) => {
                add(*var, "true");
                add(*var, "false");
            }
            Self::In(var, literals) => literals.iter().for_each(|literal| add(*var, literal)),
            Self::Not(part) | Self::IsTrue(part) | Self::NotFalse(part) => part.literals(known),
            Self::And(parts) | Self::Or(parts) => {
                parts.iter().for_each(|part| part.literals(known));
            }
            Self::Same(left, right) => {
                left.literals(known);
                right.literals(known);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// NOT NULL columns and the shape of outer joins.
    Shape,
    /// CHECK constraints.
    Check,
    /// WHERE, ON, SET and VALUES.
    Query,
}

/// The rows a query can return, as conditions that all hold.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub names: Vec<String>,
    pub conditions: Vec<(Source, Formula)>,
}

impl Model {
    pub fn var(&mut self, name: impl Into<String>) -> Var {
        self.names.push(name.into());
        self.names.len() - 1
    }

    /// Adds the rows of a subquery and returns the offset of its columns.
    pub fn embed(&mut self, other: &Self) -> usize {
        let offset = self.names.len();
        self.names.extend(other.names.iter().cloned());
        self.conditions.extend(
            other.conditions.iter().map(|(source, condition)| {
                (*source, condition.map_vars(&|var| Some(var + offset)))
            }),
        );
        offset
    }

    /// The columns that conditions connect to this one, directly or through others.
    pub fn connected(&self, var: Var) -> BTreeSet<Var> {
        let conditions: Vec<_> = self
            .conditions
            .iter()
            .map(|(_, condition)| {
                let mut touched = BTreeSet::new();
                condition.vars(&mut touched);
                touched
            })
            .collect();
        let mut connected = BTreeSet::from([var]);
        loop {
            let known = connected.len();
            for touched in &conditions {
                if !connected.is_disjoint(touched) {
                    connected.extend(touched);
                }
            }
            if connected.len() == known {
                return connected;
            }
        }
    }

    pub fn position(&self) -> (Var, usize) {
        (self.names.len(), self.conditions.len())
    }

    /// Marks what was added between two positions as the side an outer join may leave out.
    pub fn make_optional(&mut self, from: (Var, usize), to: (Var, usize)) -> Var {
        let side = self.var("");
        for (_, condition) in &mut self.conditions[from.1..to.1] {
            let inner = std::mem::replace(condition, Formula::Unknown);
            *condition = Formula::Or(vec![Formula::IsNull(side), inner]);
        }
        self.conditions.extend((from.0..to.0).map(|var| {
            let gone = Formula::Or(vec![Formula::IsNull(side).negate(), Formula::IsNull(var)]);
            (Source::Shape, gone)
        }));
        side
    }
}

pub struct Solver<'a> {
    model: &'a Model,
    conditions: Vec<&'a Formula>,
    literals: Vec<Vec<String>>,
    touching: Vec<Vec<usize>>,
}

type Domains = Vec<u128>;

impl<'a> Solver<'a> {
    /// `goals` are all formulas that will be passed to [`Solver::example`].
    pub fn new(model: &'a Model, sources: &[Source], goals: &[&Formula]) -> Self {
        let mut literals = vec![Vec::new(); model.names.len()];
        let conditions: Vec<_> = model
            .conditions
            .iter()
            .filter(|(source, _)| sources.contains(source))
            .map(|(_, condition)| condition)
            .collect();
        for formula in conditions.iter().chain(goals) {
            formula.literals(&mut literals);
        }
        let mut touching = vec![Vec::new(); model.names.len()];
        for (index, condition) in conditions.iter().enumerate() {
            let mut vars = BTreeSet::new();
            condition.vars(&mut vars);
            for var in vars {
                touching[var].push(index);
            }
        }
        Self {
            model,
            conditions,
            literals,
            touching,
        }
    }

    /// A row on which every goal holds, or `None` when the constraints rule it out.
    pub fn example<'g>(&self, goals: &[&'g Formula]) -> Option<Vec<String>>
    where
        'a: 'g,
    {
        let mut domains: Domains = self
            .literals
            .iter()
            .map(|literals| {
                // Literals that do not fit are treated as "some other value".
                (1_u128 << (literals.len() + RESERVED).min(127)) - 1
            })
            .collect();
        let mut touched = BTreeSet::new();
        for goal in goals {
            goal.vars(&mut touched);
        }
        let mut active: Vec<usize> = Vec::new();
        for &index in touched.iter().flat_map(|&var| &self.touching[var]) {
            if !active.contains(&index) {
                active.push(index);
            }
        }
        let mut steps = 0;
        let pending: Vec<&'g Formula> = goals
            .iter()
            .copied()
            .chain(active.iter().map(|&index| self.conditions[index]))
            .collect();
        if !self.search(&pending, &mut domains, &mut active, &mut steps) {
            return None;
        }
        Some(
            touched
                .into_iter()
                .filter(|&var| !self.model.names[var].is_empty())
                .filter_map(|var| {
                    let value = domains[var];
                    let listed: Vec<_> = self.literals[var]
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| value & (1 << (index + RESERVED)) != 0)
                        .map(|(_, literal)| format!("'{literal}'"))
                        .collect();
                    let shown = match value {
                        ABSENT => "NULL".to_owned(),
                        _ if value & (ABSENT | OTHER) == 0 => listed.join(" or "),
                        _ if value & ABSENT == 0 => "a value".to_owned(),
                        _ => return None,
                    };
                    Some(format!("{} = {shown}", self.model.names[var]))
                })
                .collect(),
        )
    }

    fn search<'g>(
        &self,
        pending: &[&'g Formula],
        domains: &mut Domains,
        active: &mut Vec<usize>,
        steps: &mut usize,
    ) -> bool
    where
        'a: 'g,
    {
        *steps += 1;
        let mut split: Option<(Var, u128)> = None;
        let mut fewest = usize::MAX;
        let mut open = Vec::new();
        let mut undecided = Vec::with_capacity(pending.len());
        for &formula in pending {
            let answers = self.answers(formula, domains);
            if answers & TRUE == 0 {
                return false;
            }
            if answers == TRUE {
                continue;
            }
            open.clear();
            self.open_choices(formula, domains, &mut open);
            // Without a choice left, the formula depends on something this model cannot see.
            let Some(&first) = open.first() else { continue };
            undecided.push(formula);
            if open.len() < fewest {
                fewest = open.len();
                split = Some(first);
            }
        }
        let Some((var, side)) = split else {
            return true;
        };
        if *steps > MAX_STEPS {
            return true;
        }
        let known = active.len();
        for &index in &self.touching[var] {
            if !active.contains(&index) {
                active.push(index);
                undecided.push(self.conditions[index]);
            }
        }
        let domain = domains[var];
        for side in [domain & side, domain & !side] {
            domains[var] = side;
            if self.search(&undecided, domains, active, steps) {
                return true;
            }
        }
        domains[var] = domain;
        active.truncate(known);
        false
    }

    /// Ways to halve a column's values that would change what a formula answers.
    fn open_choices(&self, formula: &Formula, domains: &Domains, open: &mut Vec<(Var, u128)>) {
        let mut choice = |var: Var, side: u128| {
            if domains[var] & side != 0 && domains[var] & !side != 0 && !open.contains(&(var, side))
            {
                open.push((var, side));
            }
        };
        match formula {
            Formula::Const(_) | Formula::Unknown => {}
            Formula::IsNull(var) => choice(*var, ABSENT),
            Formula::Strict(vars) | Formula::Filled(vars, _) => {
                vars.iter().for_each(|&var| choice(var, ABSENT));
            }
            Formula::Truth(var) => {
                choice(*var, ABSENT);
                choice(*var, self.mask(*var, "true"));
            }
            Formula::In(var, literals) => {
                choice(*var, self.listed(*var, literals));
                choice(*var, ABSENT);
            }
            Formula::Not(part) | Formula::IsTrue(part) | Formula::NotFalse(part) => {
                self.open_choices(part, domains, open);
            }
            Formula::And(parts) | Formula::Or(parts) => {
                for part in parts {
                    if !self.answers(part, domains).is_power_of_two() {
                        self.open_choices(part, domains, open);
                    }
                }
            }
            Formula::Same(left, right) => {
                self.open_choices(left, domains, open);
                self.open_choices(right, domains, open);
            }
        }
    }

    fn listed(&self, var: Var, literals: &[String]) -> u128 {
        literals
            .iter()
            .fold(0, |all, literal| all | self.mask(var, literal))
    }

    fn mask(&self, var: Var, literal: &str) -> u128 {
        self.literals[var]
            .iter()
            .position(|value| value == literal)
            .filter(|index| index + RESERVED < 127)
            .map_or(0, |index| 1 << (index + RESERVED))
    }

    fn answers(&self, formula: &Formula, domains: &Domains) -> u8 {
        let when = |possible: bool, answer: u8| if possible { answer } else { 0 };
        match formula {
            Formula::Const(value) => {
                if *value {
                    TRUE
                } else {
                    FALSE
                }
            }
            Formula::Unknown => TRUE | FALSE | NULL,
            Formula::Strict(vars) => {
                when(vars.iter().any(|&var| domains[var] & ABSENT != 0), NULL)
                    | when(vars.iter().all(|&var| domains[var] != ABSENT), TRUE | FALSE)
            }
            Formula::IsNull(var) => {
                when(domains[*var] & ABSENT != 0, TRUE) | when(domains[*var] & !ABSENT != 0, FALSE)
            }
            Formula::Truth(var) => {
                let domain = domains[*var];
                let (yes, no) = (self.mask(*var, "true"), self.mask(*var, "false"));
                when(domain & ABSENT != 0, NULL)
                    | when(domain & yes != 0, TRUE)
                    | when(domain & no != 0, FALSE)
            }
            Formula::In(var, literals) => {
                let domain = domains[*var];
                let listed = self.listed(*var, literals);
                let unfit = literals.iter().any(|literal| self.mask(*var, literal) == 0);
                when(domain & ABSENT != 0, NULL)
                    | when(domain & listed != 0 || (unfit && domain & OTHER != 0), TRUE)
                    | when(domain & !listed & !ABSENT != 0, FALSE)
            }
            Formula::Not(part) => {
                let part = self.answers(part, domains);
                (part & NULL) | when(part & TRUE != 0, FALSE) | when(part & FALSE != 0, TRUE)
            }
            Formula::IsTrue(part) => {
                let part = self.answers(part, domains);
                (part & TRUE) | when(part & (FALSE | NULL) != 0, FALSE)
            }
            Formula::NotFalse(part) => {
                let part = self.answers(part, domains);
                (part & FALSE) | when(part & (TRUE | NULL) != 0, TRUE)
            }
            Formula::And(parts) => {
                let parts: Vec<_> = parts
                    .iter()
                    .map(|part| self.answers(part, domains))
                    .collect();
                when(parts.iter().all(|part| part & TRUE != 0), TRUE)
                    | when(parts.iter().any(|part| part & FALSE != 0), FALSE)
                    | when(
                        parts.iter().all(|part| part & (TRUE | NULL) != 0)
                            && parts.iter().any(|part| part & NULL != 0),
                        NULL,
                    )
            }
            Formula::Or(parts) => {
                let parts: Vec<_> = parts
                    .iter()
                    .map(|part| self.answers(part, domains))
                    .collect();
                when(parts.iter().any(|part| part & TRUE != 0), TRUE)
                    | when(parts.iter().all(|part| part & FALSE != 0), FALSE)
                    | when(
                        parts.iter().all(|part| part & (FALSE | NULL) != 0)
                            && parts.iter().any(|part| part & NULL != 0),
                        NULL,
                    )
            }
            Formula::Same(left, right) => {
                let (left, right) = (self.answers(left, domains), self.answers(right, domains));
                when((left | right) & NULL != 0, NULL)
                    | when(left & right & (TRUE | FALSE) != 0, TRUE)
                    | when(
                        (left & TRUE != 0 && right & FALSE != 0)
                            || (left & FALSE != 0 && right & TRUE != 0),
                        FALSE,
                    )
            }
            Formula::Filled(vars, count) => {
                let least = vars
                    .iter()
                    .filter(|&&var| domains[var] & ABSENT == 0)
                    .count();
                let most = vars.iter().filter(|&&var| domains[var] != ABSENT).count();
                when((least..=most).contains(count), TRUE)
                    | when(least != *count || most != *count, FALSE)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VARS: usize = 4;
    const LITERALS: [&str; 2] = ["a", "b"];

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 >> 33).unwrap() % limit
        }

        fn formula(&mut self, depth: usize) -> Formula {
            let var = self.below(VARS);
            let inner = depth.saturating_sub(1);
            match self.below(if depth == 0 { 3 } else { 9 }) {
                0 => Formula::IsNull(var),
                1 => Formula::In(var, vec![LITERALS[self.below(2)].to_owned()]),
                2 => Formula::Filled(vec![var, (var + 1) % VARS], self.below(3)),
                3 => self.formula(inner).negate(),
                4 => self.formula(inner).holds(),
                5 => self.formula(inner).not_false(),
                6 => Formula::And(vec![self.formula(inner), self.formula(inner)]),
                7 => Formula::Or(vec![self.formula(inner), self.formula(inner)]),
                _ => Formula::Same(Box::new(self.formula(inner)), Box::new(self.formula(inner))),
            }
        }
    }

    /// SQL's three-valued logic for one row, written without the solver's sets.
    fn evaluate(formula: &Formula, row: &[Option<&str>]) -> Option<bool> {
        match formula {
            Formula::IsNull(var) => Some(row[*var].is_none()),
            Formula::In(var, literals) => {
                row[*var].map(|value| literals.iter().any(|l| l == value))
            }
            Formula::Filled(vars, count) => {
                Some(vars.iter().filter(|&&var| row[var].is_some()).count() == *count)
            }
            Formula::Not(part) => evaluate(part, row).map(|value| !value),
            Formula::IsTrue(part) => Some(evaluate(part, row) == Some(true)),
            Formula::NotFalse(part) => Some(evaluate(part, row) != Some(false)),
            Formula::And(parts) => {
                let parts: Vec<_> = parts.iter().map(|part| evaluate(part, row)).collect();
                if parts.contains(&Some(false)) {
                    Some(false)
                } else if parts.contains(&None) {
                    None
                } else {
                    Some(true)
                }
            }
            Formula::Or(parts) => {
                let parts: Vec<_> = parts.iter().map(|part| evaluate(part, row)).collect();
                if parts.contains(&Some(true)) {
                    Some(true)
                } else if parts.contains(&None) {
                    None
                } else {
                    Some(false)
                }
            }
            Formula::Same(left, right) => Some(evaluate(left, row)? == evaluate(right, row)?),
            _ => unreachable!("not generated"),
        }
    }

    #[test]
    fn agrees_with_trying_every_row() {
        let values = [None, Some("other"), Some("a"), Some("b")];
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        let mut ruled_out = 0;
        for _ in 0..4_000 {
            let mut model = Model::default();
            for name in ["w", "x", "y", "z"] {
                model.var(name);
            }
            for _ in 0..3 {
                let check = random.formula(2).not_false();
                model.conditions.push((Source::Check, check));
            }
            let goal = random.formula(2).holds();
            let possible = (0..values.len().pow(4)).any(|code| {
                let row: Vec<_> = (0..4)
                    .map(|at| values[code / values.len().pow(at) % 4])
                    .collect();
                evaluate(&goal, &row) == Some(true)
                    && model
                        .conditions
                        .iter()
                        .all(|(_, check)| evaluate(check, &row) == Some(true))
            });
            let found = Solver::new(&model, &[Source::Check], &[&goal])
                .example(&[&goal])
                .is_some();
            // Constraints that no goal touches are not searched, so only this direction is exact.
            assert!(
                found || !possible,
                "missed a possible row: {goal:?} {model:?}"
            );
            ruled_out += usize::from(!found);
        }
        assert!(ruled_out > 100);
    }

    #[test]
    fn a_state_fills_its_column() {
        let mut model = Model::default();
        let (status, at) = (model.var("status"), model.var("published_at"));
        let published = Formula::In(status, vec!["published".to_owned()]);
        let filled = Formula::IsNull(at).negate();
        model.conditions.push((
            Source::Check,
            Formula::Same(Box::new(published.clone()), Box::new(filled)).not_false(),
        ));
        model
            .conditions
            .push((Source::Shape, Formula::IsNull(status).negate()));
        let absent = Formula::IsNull(at);
        let solver = Solver::new(&model, &[Source::Shape, Source::Check], &[&published]);
        assert!(solver.example(&[&published, &absent]).is_none());
        assert!(solver.example(&[&absent]).is_some());
        // An outer join may leave the whole row out, whatever its constraints say.
        let end = model.position();
        model.make_optional((0, 0), end);
        let solver = Solver::new(&model, &[Source::Shape, Source::Check], &[]);
        assert!(solver.example(&[&Formula::IsNull(status)]).is_some());
    }
}
