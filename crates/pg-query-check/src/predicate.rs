//! Reads SQL conditions as formulas about which columns are NULL and which literals they hold.
//! Whatever it cannot read becomes `Unknown`, which proves nothing.

use std::collections::HashSet;

use pg_query::{NodeEnum as Ast, protobuf as pg};

use crate::{
    catalog::{identifier, node, string_literal},
    proof::{Formula, Var},
};

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub var: Var,
    /// Two different literals are two different values. Not so for, say, timestamps.
    pub text: bool,
}

pub struct Reader<'a> {
    pub column: &'a dyn Fn(Option<&str>, &str) -> Option<Slot>,
    pub strict_functions: &'a HashSet<(String, String)>,
}

pub fn column_parts(expr: Option<&Ast>) -> Option<(Option<&str>, &str)> {
    let Ast::ColumnRef(reference) = expr? else {
        return None;
    };
    let mut names = reference.fields.iter().rev().filter_map(identifier);
    Some((names.clone().nth(1), names.next()?))
}

fn uncast(expr: Option<&Ast>) -> Option<&Ast> {
    match expr {
        Some(Ast::TypeCast(cast)) => uncast(node(cast.arg.as_deref())),
        other => other,
    }
}

fn boolean(expr: Option<&Ast>) -> Option<bool> {
    match uncast(expr)? {
        Ast::AConst(constant) => match constant.val.as_ref()? {
            pg::a_const::Val::Boolval(value) => Some(value.boolval),
            _ => None,
        },
        _ => None,
    }
}

fn integer(expr: Option<&Ast>) -> Option<usize> {
    match expr? {
        Ast::AConst(constant) => match constant.val.as_ref()? {
            pg::a_const::Val::Ival(value) => value.ival.try_into().ok(),
            _ => None,
        },
        _ => None,
    }
}

fn is_condition(expr: Option<&Ast>) -> bool {
    match expr {
        Some(Ast::BoolExpr(_) | Ast::NullTest(_) | Ast::BooleanTest(_)) => true,
        Some(Ast::AExpr(expr)) => match expr.kind() {
            pg::AExprKind::AexprOp => matches!(
                expr.name.first().and_then(identifier),
                Some("=" | "<>" | "<" | ">" | "<=" | ">=" | "~" | "!~")
            ),
            pg::AExprKind::AexprNullif => false,
            _ => true,
        },
        other => boolean(other).is_some(),
    }
}

fn members(expr: Option<&Ast>) -> Option<Vec<String>> {
    let items = match uncast(expr)? {
        Ast::AArrayExpr(array) => &array.elements,
        Ast::List(list) => &list.items,
        _ => return None,
    };
    items
        .iter()
        .map(|item| string_literal(item.node.as_ref()).map(str::to_owned))
        .collect()
}

impl Reader<'_> {
    fn slot(&self, expr: Option<&Ast>) -> Option<Slot> {
        let (qualifier, name) = column_parts(uncast(expr))?;
        (self.column)(
            qualifier.map(str::to_lowercase).as_deref(),
            &name.to_lowercase(),
        )
    }

    pub fn read(&self, expr: Option<&Ast>) -> Formula {
        let Some(expr) = expr else {
            return Formula::Unknown;
        };
        if let Some(value) = boolean(Some(expr)) {
            return Formula::Const(value);
        }
        let all = |parts: &[pg::Node]| {
            parts
                .iter()
                .map(|part| self.read(part.node.as_ref()))
                .collect()
        };
        match expr {
            Ast::ColumnRef(_) => self
                .slot(Some(expr))
                .map_or(Formula::Unknown, |slot| Formula::Truth(slot.var)),
            Ast::BoolExpr(boolean) => match boolean.boolop() {
                pg::BoolExprType::AndExpr => Formula::And(all(&boolean.args)),
                pg::BoolExprType::OrExpr => Formula::Or(all(&boolean.args)),
                pg::BoolExprType::NotExpr => {
                    boolean.args.first().map_or(Formula::Unknown, |part| {
                        self.read(part.node.as_ref()).negate()
                    })
                }
                pg::BoolExprType::Undefined => Formula::Unknown,
            },
            Ast::NullTest(test) => {
                let Some(slot) = self.slot(node(test.arg.as_deref())) else {
                    return Formula::Unknown;
                };
                match test.nulltesttype() {
                    pg::NullTestType::IsNull => Formula::IsNull(slot.var),
                    pg::NullTestType::IsNotNull => Formula::IsNull(slot.var).negate(),
                    pg::NullTestType::Undefined => Formula::Unknown,
                }
            }
            Ast::BooleanTest(test) => {
                let part = self.read(node(test.arg.as_deref()));
                match test.booltesttype() {
                    pg::BoolTestType::IsTrue => part.holds(),
                    pg::BoolTestType::IsNotTrue => part.holds().negate(),
                    pg::BoolTestType::IsFalse => part.not_false().negate(),
                    pg::BoolTestType::IsNotFalse => part.not_false(),
                    _ => Formula::Unknown,
                }
            }
            Ast::CaseExpr(case) => self.case(case, |result| self.read(result)),
            Ast::AExpr(expr) => self.operator(expr),
            _ => Formula::Unknown,
        }
    }

    fn case(&self, case: &pg::CaseExpr, read: impl Fn(Option<&Ast>) -> Formula) -> Formula {
        let mut result = read(node(case.defresult.as_deref()));
        for arm in case.args.iter().rev() {
            let Some(Ast::CaseWhen(arm)) = arm.node.as_ref() else {
                return Formula::Unknown;
            };
            let when = if case.arg.is_some() {
                self.equals(node(case.arg.as_deref()), node(arm.expr.as_deref()))
            } else {
                self.read(node(arm.expr.as_deref()))
            }
            .holds();
            let then = read(node(arm.result.as_deref()));
            result = Formula::Or(vec![
                Formula::And(vec![when.clone(), then]),
                Formula::And(vec![when.negate(), result]),
            ]);
        }
        result
    }

    fn operator(&self, expr: &pg::AExpr) -> Formula {
        if let Some(Ast::CaseExpr(case)) = node(expr.rexpr.as_deref()) {
            return self.case(case, |result| {
                let Some(result) = result else {
                    return Formula::Unknown;
                };
                let mut arm = expr.clone();
                arm.rexpr = Some(Box::new(pg::Node {
                    node: Some(result.clone()),
                }));
                self.operator(&arm)
            });
        }
        let left = node(expr.lexpr.as_deref());
        let right = node(expr.rexpr.as_deref());
        let name = expr.name.first().and_then(identifier);
        if let Some(formula) = self.compared_count(expr, name) {
            return formula;
        }
        match (expr.kind(), name) {
            (pg::AExprKind::AexprOp, Some("=")) => self.equals(left, right),
            (pg::AExprKind::AexprOp, Some("<>" | "!=")) => self.equals(left, right).negate(),
            (pg::AExprKind::AexprIn | pg::AExprKind::AexprOpAny, Some("=")) => {
                self.listed(left, right)
            }
            (pg::AExprKind::AexprIn | pg::AExprKind::AexprOpAll, Some("<>")) => {
                self.listed(left, right).negate()
            }
            (pg::AExprKind::AexprDistinct | pg::AExprKind::AexprNotDistinct, _) => {
                let literal = string_literal(right).is_some() || boolean(right).is_some();
                if !literal || self.slot(left).is_none_or(|slot| !slot.text) {
                    return Formula::Unknown;
                }
                let same = self.equals(left, right).holds();
                if expr.kind() == pg::AExprKind::AexprDistinct {
                    same.negate()
                } else {
                    same
                }
            }
            (pg::AExprKind::AexprOp | pg::AExprKind::AexprLike | pg::AExprKind::AexprIlike, _) => {
                self.strict([left, right])
            }
            _ => Formula::Unknown,
        }
    }

    fn listed(&self, left: Option<&Ast>, right: Option<&Ast>) -> Formula {
        match (self.slot(left), members(right)) {
            (Some(slot), Some(literals)) if slot.text => Formula::In(slot.var, literals),
            _ => self.strict([left, None]),
        }
    }

    fn equals(&self, left: Option<&Ast>, right: Option<&Ast>) -> Formula {
        for (column, value) in [(left, right), (right, left)] {
            if let (Some(slot), Some(literal)) = (self.slot(column), string_literal(value))
                && slot.text
            {
                return Formula::In(slot.var, vec![literal.to_owned()]);
            }
        }
        if is_condition(left) || is_condition(right) {
            return Formula::Same(Box::new(self.read(left)), Box::new(self.read(right)));
        }
        self.strict([left, right])
    }

    /// `num_nonnulls` or `num_nulls` compared with whole numbers.
    fn compared_count(&self, expr: &pg::AExpr, operator: Option<&str>) -> Option<Formula> {
        match (expr.kind(), operator?) {
            (pg::AExprKind::AexprOp, _)
            | (pg::AExprKind::AexprIn, _)
            | (pg::AExprKind::AexprOpAny, "=")
            | (pg::AExprKind::AexprOpAll, "<>") => {}
            _ => return None,
        }
        let (vars, counts_nulls) = self.counted(node(expr.lexpr.as_deref()))?;
        let right = node(expr.rexpr.as_deref());
        let numbers = match uncast(right)? {
            Ast::AArrayExpr(array) => &array.elements,
            Ast::List(list) => &list.items,
            _ if integer(right).is_some() => &Vec::new(),
            _ => return None,
        };
        let numbers: Vec<usize> = match integer(right) {
            Some(number) => vec![number],
            None => numbers
                .iter()
                .map(|item| integer(item.node.as_ref()))
                .collect::<Option<_>>()?,
        };
        let holds = |count: usize| {
            let mut found = numbers.iter();
            Some(match operator? {
                "=" => found.any(|&number| count == number),
                "<>" => found.all(|&number| count != number),
                "<" => found.any(|&number| count < number),
                "<=" => found.any(|&number| count <= number),
                ">" => found.any(|&number| count > number),
                ">=" => found.any(|&number| count >= number),
                _ => return None,
            })
        };
        let mut allowed = Vec::new();
        for filled in 0..=vars.len() {
            if holds(if counts_nulls {
                vars.len() - filled
            } else {
                filled
            })? {
                allowed.push(Formula::Filled(vars.clone(), filled));
            }
        }
        Some(Formula::Or(allowed))
    }

    fn counted(&self, expr: Option<&Ast>) -> Option<(Vec<Var>, bool)> {
        let Ast::FuncCall(call) = expr? else {
            return None;
        };
        let counts_nulls = match call.funcname.last().and_then(identifier)? {
            "num_nonnulls" => false,
            "num_nulls" => true,
            _ => return None,
        };
        let vars = call
            .args
            .iter()
            .map(|arg| self.slot(arg.node.as_ref()).map(|slot| slot.var))
            .collect::<Option<_>>()?;
        Some((vars, counts_nulls))
    }

    fn strict(&self, operands: [Option<&Ast>; 2]) -> Formula {
        let mut vars = Vec::new();
        for operand in operands {
            self.operands(operand, &mut vars);
        }
        Formula::Strict(vars)
    }

    /// Columns that make the whole expression NULL when they are.
    fn operands(&self, expr: Option<&Ast>, vars: &mut Vec<Var>) {
        match uncast(expr) {
            Some(column @ Ast::ColumnRef(_)) => {
                vars.extend(self.slot(Some(column)).map(|slot| slot.var));
            }
            Some(Ast::AExpr(expr)) if expr.kind() == pg::AExprKind::AexprOp => {
                self.operands(node(expr.lexpr.as_deref()), vars);
                self.operands(node(expr.rexpr.as_deref()), vars);
            }
            Some(Ast::FuncCall(call)) => {
                let mut names = call.funcname.iter().rev().filter_map(identifier);
                let Some(name) = names.next() else { return };
                let schema = names.next().unwrap_or("pg_catalog");
                if self
                    .strict_functions
                    .contains(&(schema.to_owned(), name.to_owned()))
                {
                    for arg in &call.args {
                        self.operands(arg.node.as_ref(), vars);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::{Model, Solver, Source};

    /// The rows of (a, b) a CHECK allows, as which of the two are filled.
    fn allowed(check: &str) -> Vec<(bool, bool)> {
        let parsed = crate::catalog::parse_statement(&format!("select {check}")).unwrap();
        let Ast::SelectStmt(select) = parsed else {
            panic!("not a select");
        };
        let Some(Ast::ResTarget(target)) = &select.target_list[0].node else {
            panic!("not a target");
        };
        let mut model = Model::default();
        let vars = [model.var("a"), model.var("b")];
        let column = |_: Option<&str>, name: &str| {
            let var = vars[["a", "b"].iter().position(|known| *known == name)?];
            Some(Slot { var, text: true })
        };
        let reader = Reader {
            column: &column,
            strict_functions: &HashSet::new(),
        };
        let formula = reader.read(node(target.val.as_deref())).not_false();
        model.conditions.push((Source::Check, formula));
        let filled = |var: Var, wanted: bool| {
            let absent = Formula::IsNull(var);
            if wanted { absent.negate() } else { absent }
        };
        [(false, false), (false, true), (true, false), (true, true)]
            .into_iter()
            .filter(|&(a, b)| {
                let goals = [filled(vars[0], a), filled(vars[1], b)];
                let goals: Vec<_> = goals.iter().collect();
                Solver::new(&model, &[Source::Check], &goals)
                    .example(&goals)
                    .is_some()
            })
            .collect()
    }

    #[test]
    fn reads_checks_on_which_columns_are_filled() {
        let (none, second, first, both) =
            ((false, false), (false, true), (true, false), (true, true));
        assert_eq!(
            allowed("num_nonnulls(a, b) = any (array[0, 2])"),
            [none, both]
        );
        assert_eq!(allowed("num_nulls(a, b) >= 1"), [none, second, first]);
        assert_eq!(allowed("(a is null) = (b is null)"), [none, both]);
        assert_eq!(
            allowed("case a when 'x' then b is not null else b is null end"),
            [none, first, both]
        );
        assert_eq!(
            allowed("num_nonnulls(a, b) = case a when 'x' then 2 else 0 end"),
            [none, both]
        );
        assert_eq!(
            allowed("num_nonnulls(a, b) = length(a)"),
            [none, second, first, both]
        );
        // A comparison with NULL is unknown, which a CHECK lets pass.
        assert_eq!(allowed("a is null or b = 'x'"), [none, second, first, both]);
    }
}
