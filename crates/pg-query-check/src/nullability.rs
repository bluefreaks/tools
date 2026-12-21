use std::collections::{BTreeMap, HashMap, HashSet};

use pg_query::{NodeEnum as Ast, protobuf as pg};
use tokio_postgres::Column;

use crate::catalog::{Catalog, identifier, node, parse_statement, string_literal};

type NamedColumns = BTreeMap<String, bool>;
type Ctes = BTreeMap<String, NamedColumns>;

#[derive(Default)]
pub struct Analysis {
    pub star: bool,
    pub columns: Vec<Output>,
}

#[derive(Default)]
pub struct Output {
    pub name: String,
    pub nullable: bool,
    pub literal: Option<String>,
}

#[derive(Default)]
struct Scope {
    ctes: Ctes,
    aliases: BTreeMap<String, String>,
    derived: Ctes,
    optional: HashSet<String>,
    unnest: HashSet<String>,
    non_null: HashSet<String>,
    grouped: bool,
    in_view: bool,
}

pub struct Analyzer<'a> {
    catalog: &'a Catalog,
    views: HashMap<u32, NamedColumns>,
}

impl<'a> Analyzer<'a> {
    pub fn new(catalog: &'a Catalog) -> Self {
        let mut analyzer = Self {
            catalog,
            views: HashMap::new(),
        };
        for (&oid, relation) in &catalog.relations {
            let Some(definition) = &relation.definition else {
                continue;
            };
            if let Ok(statement) = parse_statement(definition) {
                let output = analyzer.statement(&statement, &[], &Ctes::new(), true);
                analyzer.views.insert(oid, named(output, &[]));
            }
        }
        analyzer
    }

    pub fn analyze(&self, statement: &Ast, columns: &[Column]) -> Analysis {
        self.statement(statement, columns, &Ctes::new(), false)
    }

    fn statement(
        &self,
        statement: &Ast,
        columns: &[Column],
        parent: &Ctes,
        in_view: bool,
    ) -> Analysis {
        let (with, from, predicate, returning, relation, forced_optional) = match statement {
            Ast::SelectStmt(select) => return self.select(select, columns, parent, in_view),
            Ast::InsertStmt(stmt) => (
                &stmt.with_clause,
                &[][..],
                None,
                &stmt.returning_clause,
                &stmt.relation,
                Some("old"),
            ),
            Ast::DeleteStmt(stmt) => (
                &stmt.with_clause,
                stmt.using_clause.as_slice(),
                stmt.where_clause.as_deref(),
                &stmt.returning_clause,
                &stmt.relation,
                Some("new"),
            ),
            Ast::UpdateStmt(stmt) => (
                &stmt.with_clause,
                stmt.from_clause.as_slice(),
                stmt.where_clause.as_deref(),
                &stmt.returning_clause,
                &stmt.relation,
                None,
            ),
            Ast::MergeStmt(stmt) => (
                &stmt.with_clause,
                &[][..],
                None,
                &stmt.returning_clause,
                &stmt.relation,
                None,
            ),
            _ => return Analysis::default(),
        };
        let Some(returning) = returning else {
            return Analysis::default();
        };
        let mut scope = self.scope(with.as_ref(), from, predicate, parent, in_view);
        if let Some(optional) = forced_optional {
            scope.optional.insert(optional.to_owned());
            for option in &returning.options {
                if let Some(Ast::ReturningOption(option)) = option.node.as_ref()
                    && ((optional == "old"
                        && option.option() == pg::ReturningOptionKind::ReturningOptionOld)
                        || (optional == "new"
                            && option.option() == pg::ReturningOptionKind::ReturningOptionNew))
                {
                    scope.optional.insert(option.value.to_lowercase());
                }
            }
        }
        if let Ast::UpdateStmt(stmt) = statement {
            for target in &stmt.target_list {
                let Some(Ast::ResTarget(target)) = target.node.as_ref() else {
                    continue;
                };
                let expr = node(target.val.as_deref());
                if expr.is_some() && !is_parameter(expr) && !self.nullable(expr, None, &scope) {
                    let name = target.name.to_lowercase();
                    if let Some(relation) = relation {
                        scope
                            .non_null
                            .insert(format!("{}.{name}", relation_alias(relation)));
                    }
                    scope.non_null.insert(name);
                }
            }
        }
        self.targets(&returning.exprs, columns, &scope)
    }

    fn select(
        &self,
        select: &pg::SelectStmt,
        columns: &[Column],
        parent: &Ctes,
        in_view: bool,
    ) -> Analysis {
        let mut scope = self.scope(
            select.with_clause.as_ref(),
            &select.from_clause,
            select.where_clause.as_deref(),
            parent,
            in_view,
        );
        if let (Some(left), Some(right)) = (&select.larg, &select.rarg) {
            let mut left = self.select(left, columns, &scope.ctes, in_view);
            let right = self.select(right, columns, &scope.ctes, in_view);
            left.star |= right.star;
            for (left, right) in left.columns.iter_mut().zip(right.columns) {
                left.nullable |= right.nullable;
                if left.literal != right.literal {
                    left.literal = None;
                }
            }
            return left;
        }
        scope.grouped = !select.group_clause.is_empty() || select.having_clause.is_some();
        self.targets(&select.target_list, columns, &scope)
    }

    fn targets(&self, targets: &[pg::Node], columns: &[Column], scope: &Scope) -> Analysis {
        let mut analysis = Analysis::default();
        for (index, target) in targets.iter().enumerate() {
            let Some(Ast::ResTarget(target)) = target.node.as_ref() else {
                continue;
            };
            let expr = node(target.val.as_deref());
            let reference = column_parts(expr);
            if matches!(expr, Some(Ast::ColumnRef(reference)) if reference.fields.iter().any(|part| matches!(part.node, Some(Ast::AStar(_)))))
            {
                analysis.star = true;
            }
            analysis.columns.push(Output {
                name: if target.name.is_empty() {
                    reference.map_or(String::new(), |(_, name)| name.to_lowercase())
                } else {
                    target.name.to_lowercase()
                },
                nullable: self.nullable(expr, columns.get(index), scope),
                literal: string_literal(expr).map(str::to_owned),
            });
        }
        for column in columns.iter().skip(targets.len()) {
            analysis.columns.push(Output {
                nullable: column_key(column).is_some() && self.catalog_nullable(column),
                ..Output::default()
            });
        }
        analysis
    }

    fn scope(
        &self,
        with: Option<&pg::WithClause>,
        from: &[pg::Node],
        predicate: Option<&pg::Node>,
        parent: &Ctes,
        in_view: bool,
    ) -> Scope {
        let mut scope = Scope {
            ctes: parent.clone(),
            in_view,
            ..Scope::default()
        };
        if let Some(with) = with {
            for item in &with.ctes {
                if let Some(Ast::CommonTableExpr(cte)) = item.node.as_ref()
                    && let Some(query) = node(cte.ctequery.as_deref())
                {
                    let output = self.statement(query, &[], &scope.ctes, in_view);
                    scope.ctes.insert(
                        cte.ctename.to_lowercase(),
                        named(output, &cte.aliascolnames),
                    );
                }
            }
        }
        find_non_null(node(predicate), &mut scope.non_null);
        for relation in from {
            self.from(relation.node.as_ref(), &mut scope);
        }
        scope
    }

    fn from(&self, relation: Option<&Ast>, scope: &mut Scope) -> Vec<String> {
        match relation {
            Some(Ast::RangeVar(relation)) => {
                let alias = relation_alias(relation);
                scope
                    .aliases
                    .insert(alias.clone(), relation.relname.to_lowercase());
                vec![alias]
            }
            Some(Ast::RangeSubselect(subquery)) => {
                if let (Some(alias), Some(query)) =
                    (&subquery.alias, node(subquery.subquery.as_deref()))
                {
                    let name = alias.aliasname.to_lowercase();
                    let output = self.statement(query, &[], &scope.ctes, scope.in_view);
                    scope
                        .derived
                        .insert(name.clone(), named(output, &alias.colnames));
                    return vec![name];
                }
                Vec::new()
            }
            Some(Ast::RangeFunction(function)) => {
                if let Some(alias) = &function.alias {
                    let name = alias.aliasname.to_lowercase();
                    if function.functions.iter().any(|entry| {
                        matches!(entry.node.as_ref(), Some(Ast::List(list))
                            if list.items.iter().any(|item| matches!(item.node.as_ref(),
                                Some(Ast::FuncCall(call)) if function_name(call) == "unnest")))
                    }) {
                        scope.unnest.insert(name.clone());
                    }
                    return vec![name];
                }
                Vec::new()
            }
            Some(Ast::JoinExpr(join)) => {
                let left = self.from(node(join.larg.as_deref()), scope);
                let right = self.from(node(join.rarg.as_deref()), scope);
                let join_type = join.jointype();
                if matches!(join_type, pg::JoinType::JoinLeft | pg::JoinType::JoinFull) {
                    scope.optional.extend(right.iter().cloned());
                }
                if matches!(join_type, pg::JoinType::JoinRight | pg::JoinType::JoinFull) {
                    scope.optional.extend(left.iter().cloned());
                }
                if join_type == pg::JoinType::JoinInner {
                    find_non_null(node(join.quals.as_deref()), &mut scope.non_null);
                    for column in join.using_clause.iter().filter_map(identifier) {
                        let column = column.to_lowercase();
                        for alias in left.iter().chain(&right) {
                            scope.non_null.insert(format!("{alias}.{column}"));
                        }
                        scope.non_null.insert(column);
                    }
                }
                left.into_iter().chain(right).collect()
            }
            _ => Vec::new(),
        }
    }

    fn column_nullable(&self, expr: &Ast, wire: Option<&Column>, scope: &Scope) -> bool {
        let Some((qualifier, name)) = column_parts(Some(expr)) else {
            return scope.in_view;
        };
        let qualifier = qualifier.map(str::to_lowercase);
        let name = name.to_lowercase();
        if scope.non_null.contains(&name)
            || qualifier
                .as_ref()
                .is_some_and(|alias| scope.non_null.contains(&format!("{alias}.{name}")))
        {
            return false;
        }
        if let Some(alias) = &qualifier {
            if scope.optional.contains(alias) || scope.unnest.contains(alias) {
                return true;
            }
            if let Some(value) = derived_column(scope, alias, &name) {
                return value;
            }
        } else if let Some((alias, value)) = scope
            .derived
            .keys()
            .chain(scope.aliases.keys())
            .find_map(|alias| derived_column(scope, alias, &name).map(|value| (alias, value)))
        {
            return scope.optional.contains(alias) || value;
        }
        if let Some(wire) = wire
            && let Some((oid, _)) = column_key(wire)
        {
            if qualifier.is_none()
                && self.catalog.relations.get(&oid).is_some_and(|relation| {
                    scope.optional.iter().any(|alias| {
                        scope
                            .aliases
                            .get(alias)
                            .is_some_and(|rel| rel.eq_ignore_ascii_case(&relation.name))
                    })
                })
            {
                return true;
            }
            return self.catalog_nullable(wire);
        }
        if scope.in_view {
            if let Some(oid) = qualifier.as_ref().and_then(|alias| {
                let name = scope.aliases.get(alias).unwrap_or(alias);
                self.catalog.relations.iter().find_map(|(oid, relation)| {
                    relation.name.eq_ignore_ascii_case(name).then_some(*oid)
                })
            }) {
                return self
                    .catalog
                    .columns
                    .iter()
                    .find_map(|(&(table, _), (column, not_null))| {
                        (table == oid && column.eq_ignore_ascii_case(&name)).then_some(!not_null)
                    })
                    .unwrap_or(true);
            }
            return true;
        }
        false
    }

    fn catalog_nullable(&self, wire: &Column) -> bool {
        let Some(key) = column_key(wire) else {
            return true;
        };
        let Some((column, not_null)) = self.catalog.columns.get(&key) else {
            return true;
        };
        !not_null
            && self
                .views
                .get(&key.0)
                .and_then(|columns| columns.get(&column.to_lowercase()))
                .copied()
                .unwrap_or(true)
    }

    fn nullable(&self, expr: Option<&Ast>, wire: Option<&Column>, scope: &Scope) -> bool {
        let Some(expr) = expr else {
            return scope.in_view;
        };
        let nullable = |node_to_check| self.nullable(node(node_to_check), None, scope);
        match expr {
            Ast::AConst(value) => value.isnull,
            Ast::TypeCast(cast) => self.nullable(node(cast.arg.as_deref()), wire, scope),
            Ast::ColumnRef(_) => self.column_nullable(expr, wire, scope),
            Ast::CoalesceExpr(value) => value.args.iter().all(|arg| nullable(Some(arg))),
            Ast::SubLink(link) => {
                match link.sub_link_type() {
                    pg::SubLinkType::ExistsSublink | pg::SubLinkType::ArraySublink => false,
                    pg::SubLinkType::ExprSublink => !is_count_subquery(node(link.subselect.as_deref())),
                    _ => true,
                }
            }
            Ast::CaseExpr(case) => case.defresult.is_none() || nullable(case.defresult.as_deref())
                || case.args.iter().any(|arg| matches!(arg.node.as_ref(), Some(Ast::CaseWhen(when)) if nullable(when.result.as_deref()))),
            Ast::AExpr(operator) => match operator.kind() {
                pg::AExprKind::AexprNullif => true,
                pg::AExprKind::AexprDistinct | pg::AExprKind::AexprNotDistinct => false,
                _ => matches!(operator.name.first().and_then(identifier), Some("->" | "->>" | "#>" | "#>>"))
                    || operator.lexpr.as_deref().is_some_and(|node| nullable(Some(node)))
                    || operator.rexpr.as_deref().is_some_and(|node| nullable(Some(node))),
            },
            Ast::BoolExpr(boolean) => boolean.args.iter().any(|arg| nullable(Some(arg))),
            Ast::FuncCall(call) => {
                match function_name(call) {
                    "array_agg" | "json_agg" | "jsonb_agg" => !scope.grouped || call.agg_filter.is_some(),
                    "bool_and" | "bool_or" | "max" | "min" | "sum" =>
                        !scope.grouped || call.agg_filter.is_some()
                            || !matches!(call.args.as_slice(), [arg] if !nullable(Some(arg))),
                    "avg" | "bit_and" | "bit_or" | "every" | "json_object_agg" | "jsonb_object_agg" | "string_agg" => true,
                    "clock_timestamp" | "concat" | "concat_ws" | "count" | "current_database"
                    | "current_schema" | "current_user" | "dense_rank" | "exists" | "gen_random_uuid"
                    | "json_build_object" | "jsonb_build_object" | "now" | "rank" | "row_number"
                    | "statement_timestamp" | "transaction_timestamp" | "uuidv7" => false,
                    name => {
                        let mut parts = call.funcname.iter().filter_map(identifier).rev();
                        parts.next();
                        parts.next().is_some_and(|schema| self.catalog.strict_functions.contains(&(schema.to_owned(), name.to_owned())))
                            && call.args.iter().any(|arg| nullable(Some(arg)))
                    }
                }
            }
            _ => false,
        }
    }
}

pub fn column_key(column: &Column) -> Option<(u32, i16)> {
    let attribute = column.column_id()?;
    (attribute > 0).then_some((column.table_oid()?, attribute))
}

fn relation_alias(relation: &pg::RangeVar) -> String {
    relation
        .alias
        .as_ref()
        .map_or(&relation.relname, |alias| &alias.aliasname)
        .to_lowercase()
}

fn named(output: Analysis, aliases: &[pg::Node]) -> NamedColumns {
    output
        .columns
        .into_iter()
        .enumerate()
        .filter_map(|(index, output)| {
            let name = aliases
                .get(index)
                .and_then(identifier)
                .map_or(output.name, str::to_lowercase);
            (!name.is_empty()).then_some((name, output.nullable))
        })
        .collect()
}

fn function_name(function: &pg::FuncCall) -> &str {
    function.funcname.last().and_then(identifier).unwrap_or("")
}

fn column_parts(expr: Option<&Ast>) -> Option<(Option<&str>, &str)> {
    let Ast::ColumnRef(reference) = expr? else {
        return None;
    };
    let mut names = reference.fields.iter().rev().filter_map(identifier);
    Some((names.clone().nth(1), names.next()?))
}

fn derived_column(scope: &Scope, alias: &str, column: &str) -> Option<bool> {
    scope
        .derived
        .get(alias)
        .and_then(|columns| columns.get(column))
        .or_else(|| {
            scope
                .ctes
                .get(scope.aliases.get(alias).map_or(alias, String::as_str))
                .and_then(|columns| columns.get(column))
        })
        .copied()
}

fn is_parameter(expr: Option<&Ast>) -> bool {
    match expr {
        Some(Ast::ParamRef(_)) => true,
        Some(Ast::TypeCast(cast)) => is_parameter(node(cast.arg.as_deref())),
        _ => false,
    }
}

fn is_count_subquery(expr: Option<&Ast>) -> bool {
    let Some(Ast::SelectStmt(select)) = expr else {
        return false;
    };
    if !select.group_clause.is_empty()
        || select.having_clause.is_some()
        || select.limit_count.is_some()
    {
        return false;
    }
    let [target] = select.target_list.as_slice() else {
        return false;
    };
    let Some(Ast::ResTarget(target)) = target.node.as_ref() else {
        return false;
    };
    let mut expr = node(target.val.as_deref());
    if let Some(Ast::TypeCast(cast)) = expr {
        expr = node(cast.arg.as_deref());
    }
    matches!(expr, Some(Ast::FuncCall(call)) if function_name(call) == "count")
}

fn find_non_null(expr: Option<&Ast>, columns: &mut HashSet<String>) {
    match expr {
        Some(Ast::BoolExpr(boolean)) if boolean.boolop() == pg::BoolExprType::AndExpr => {
            for arg in &boolean.args {
                find_non_null(arg.node.as_ref(), columns);
            }
        }
        Some(Ast::NullTest(test)) if test.nulltesttype() == pg::NullTestType::IsNotNull => {
            add_not_null(node(test.arg.as_deref()), columns);
        }
        Some(Ast::AExpr(operator)) => match operator.kind() {
            pg::AExprKind::AexprIn | pg::AExprKind::AexprOpAny => {
                add_not_null(node(operator.lexpr.as_deref()), columns)
            }
            pg::AExprKind::AexprOp | pg::AExprKind::AexprLike | pg::AExprKind::AexprIlike
                if matches!(
                    operator.name.first().and_then(identifier),
                    Some(
                        "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "~~" | "~~*" | "!~~" | "!~~*"
                    )
                ) =>
            {
                add_not_null(node(operator.lexpr.as_deref()), columns);
                add_not_null(node(operator.rexpr.as_deref()), columns);
            }
            _ => {}
        },
        _ => {}
    }
}

fn add_not_null(expr: Option<&Ast>, columns: &mut HashSet<String>) {
    if let Some(Ast::TypeCast(cast)) = expr {
        add_not_null(node(cast.arg.as_deref()), columns);
    } else if let Some((qualifier, name)) = column_parts(expr) {
        columns.insert(qualifier.map_or_else(
            || name.to_lowercase(),
            |alias| format!("{alias}.{name}").to_lowercase(),
        ));
    }
}
