use std::collections::{BTreeMap, HashMap, HashSet};

use pg_query::{NodeEnum as Ast, protobuf as pg};
use tokio_postgres::Column;

use crate::{
    catalog::{Catalog, identifier, node, parse_statement, string_literal},
    predicate::{Reader, Slot, column_parts},
    proof::{Formula, Model, Source, Var},
};

type NamedColumns = BTreeMap<String, bool>;
type Ctes = BTreeMap<String, Subquery>;
/// Columns whose values come unchanged from one row.
/// A field of a column that holds a whole row is named "column.field".
type Rows = BTreeMap<String, Slot>;

#[derive(Clone, Default)]
struct Subquery {
    columns: NamedColumns,
    model: Model,
    rows: Rows,
}

#[derive(Default)]
pub struct Analysis {
    pub star: bool,
    pub columns: Vec<Output>,
    pub model: Model,
    /// Columns that a star selects.
    starred: Rows,
}

#[derive(Default)]
pub struct Output {
    pub name: String,
    pub nullable: bool,
    pub literal: Option<String>,
    pub origin: Option<Slot>,
    /// The columns of the row this output holds.
    pub fields: Rows,
}

#[derive(Default)]
struct Scope {
    ctes: Ctes,
    aliases: BTreeMap<String, String>,
    derived: Ctes,
    optional: HashSet<String>,
    unnest: HashSet<String>,
    non_null: HashSet<String>,
    rows: BTreeMap<String, Rows>,
    model: Model,
    grouped: bool,
    in_view: bool,
}

pub struct Analyzer<'a> {
    catalog: &'a Catalog,
    views: HashMap<u32, Subquery>,
    functions: HashMap<(String, String), Subquery>,
}

impl<'a> Analyzer<'a> {
    pub fn new(catalog: &'a Catalog) -> Self {
        let mut analyzer = Self {
            catalog,
            views: HashMap::new(),
            functions: HashMap::new(),
        };
        // A view can only read views that existed before it.
        for (&oid, relation) in &catalog.relations {
            let Some(definition) = &relation.definition else {
                continue;
            };
            if let Ok(statement) = parse_statement(definition) {
                let output = analyzer.statement(&statement, &[], &Ctes::new(), true);
                analyzer.views.insert(oid, named(output, &[]));
            }
        }
        for function in &catalog.functions {
            let body = function.body.trim();
            let Some(body) = body
                .strip_prefix("BEGIN ATOMIC")
                .and_then(|body| body.strip_suffix("END"))
            else {
                continue;
            };
            if let Ok(statement) = parse_statement(body) {
                let output = analyzer.statement(&statement, &[], &Ctes::new(), true);
                analyzer.functions.insert(
                    (function.schema.clone(), function.name.clone()),
                    named(output, &function.columns),
                );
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
        self.written_row(statement, relation.as_ref(), &mut scope);
        self.targets(&returning.exprs, columns, &scope)
    }

    /// Describes the row that RETURNING reads.
    fn written_row(&self, statement: &Ast, relation: Option<&pg::RangeVar>, scope: &mut Scope) {
        let Some(relation) = relation else { return };
        let alias = relation_alias(relation);
        let rows = self.table_rows(relation, &mut scope.model);
        let assigned = assignments(statement);
        let kept = rows
            .iter()
            .filter(|(name, _)| !assigned.iter().any(|(target, _)| target == *name))
            .map(|(name, slot)| (name.clone(), *slot))
            .collect();
        scope.rows.insert(alias.clone(), kept);
        let predicate = match statement {
            Ast::UpdateStmt(stmt) => stmt.where_clause.as_deref(),
            Ast::DeleteStmt(stmt) => stmt.where_clause.as_deref(),
            _ => None,
        };
        if let Some(predicate) = node(predicate) {
            let filter = self.read(Some(predicate), scope);
            scope.model.conditions.push((Source::Query, filter));
        }
        for (name, value) in assigned {
            let qualified = format!("{alias}.{name}");
            scope.non_null.remove(&name);
            scope.non_null.remove(&qualified);
            let Some(value) = value else { continue };
            if let Some(slot) = rows.get(&name) {
                if matches!(value, Ast::AConst(constant) if constant.isnull) {
                    scope
                        .model
                        .conditions
                        .push((Source::Query, Formula::IsNull(slot.var)));
                } else if let Some(literal) = string_literal(Some(value))
                    && slot.text
                {
                    let literal = Formula::In(slot.var, vec![literal.to_owned()]);
                    scope
                        .model
                        .conditions
                        .push((Source::Query, literal.holds()));
                }
            }
            if !is_parameter(Some(value)) && !self.nullable(Some(value), None, scope) {
                scope.non_null.insert(name);
                scope.non_null.insert(qualified);
            }
        }
        scope.rows.insert(alias, rows);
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
        if let Some(predicate) = node(select.where_clause.as_deref()) {
            let filter = self.read(Some(predicate), &scope);
            scope.model.conditions.push((Source::Query, filter));
        }
        if let (Some(left), Some(right)) = (&select.larg, &select.rarg) {
            let mut left = self.select(left, columns, &scope.ctes, in_view);
            let right = self.select(right, columns, &scope.ctes, in_view);
            left.star |= right.star;
            left.model = Model::default();
            left.starred.clear();
            for (left, right) in left.columns.iter_mut().zip(right.columns) {
                left.nullable |= right.nullable;
                left.origin = None;
                left.fields.clear();
                if left.literal != right.literal {
                    left.literal = None;
                }
            }
            return left;
        }
        scope.grouped = !select.group_clause.is_empty() || select.having_clause.is_some();
        let mut analysis = self.targets(&select.target_list, columns, &scope);
        let grouping_sets = select
            .group_clause
            .iter()
            .any(|key| matches!(key.node, Some(Ast::GroupingSet(_))));
        if grouping_sets {
            analysis.starred.clear();
            for output in &mut analysis.columns {
                output.origin = None;
                output.fields.clear();
            }
        }
        analysis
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
            analysis.starred.extend(starred(expr, scope));
            analysis.columns.push(Output {
                name: if target.name.is_empty() {
                    reference.map_or(String::new(), |(_, name)| name.to_lowercase())
                } else {
                    target.name.to_lowercase()
                },
                nullable: self.nullable(expr, columns.get(index), scope),
                literal: string_literal(expr).map(str::to_owned),
                origin: column_origin(expr, scope),
                fields: whole_row(expr, scope),
            });
        }
        for column in columns.iter().skip(targets.len()) {
            analysis.columns.push(Output {
                nullable: column_key(column).is_some() && self.catalog_nullable(column),
                ..Output::default()
            });
        }
        analysis.model.clone_from(&scope.model);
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
                        named(output, &names(&cte.aliascolnames)),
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
                let cte = relation
                    .schemaname
                    .is_empty()
                    .then(|| scope.ctes.get(&relation.relname.to_lowercase()).cloned())
                    .flatten();
                let rows = match cte {
                    Some(cte) => embed(&mut scope.model, &cte),
                    None => self.table_rows(relation, &mut scope.model),
                };
                scope.rows.insert(alias.clone(), rows);
                vec![alias]
            }
            Some(Ast::RangeSubselect(subquery)) => {
                if let (Some(alias), Some(query)) =
                    (&subquery.alias, node(subquery.subquery.as_deref()))
                {
                    let name = alias.aliasname.to_lowercase();
                    let output = self.statement(query, &[], &scope.ctes, scope.in_view);
                    let subquery = named(output, &names(&alias.colnames));
                    let rows = embed(&mut scope.model, &subquery);
                    scope.rows.insert(name.clone(), rows);
                    scope.derived.insert(name.clone(), subquery);
                    return vec![name];
                }
                Vec::new()
            }
            Some(Ast::RangeFunction(function)) => {
                if let Some(name) = range_function_name(function) {
                    if function.functions.iter().any(|entry| {
                        matches!(entry.node.as_ref(), Some(Ast::List(list))
                            if list.items.iter().any(|item| matches!(item.node.as_ref(),
                                Some(Ast::FuncCall(call)) if function_name(call) == "unnest")))
                    }) {
                        scope.unnest.insert(name.clone());
                    }
                    if let Some(rows) = self.function_rows(function, &mut scope.model) {
                        scope.rows.insert(name.clone(), rows);
                    }
                    return vec![name];
                }
                Vec::new()
            }
            Some(Ast::JoinExpr(join)) => {
                let start = scope.model.position();
                let left = self.from(node(join.larg.as_deref()), scope);
                let middle = scope.model.position();
                let right = self.from(node(join.rarg.as_deref()), scope);
                let join_type = join.jointype();
                self.join(
                    join_type,
                    node(join.quals.as_deref()),
                    [start, middle],
                    scope,
                );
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

    fn read(&self, expr: Option<&Ast>, scope: &Scope) -> Formula {
        Reader {
            column: &|qualifier, name| resolve(scope, qualifier, name),
            strict_functions: &self.catalog.strict_functions,
        }
        .read(expr)
        .holds()
    }

    fn table_rows(&self, relation: &pg::RangeVar, model: &mut Model) -> Rows {
        let relations = &self.catalog.relations;
        let Some((&oid, _)) = relations
            .iter()
            .find(|(_, known)| known.name == relation.relname)
        else {
            return Rows::new();
        };
        if let Some(view) = self.views.get(&oid) {
            return embed(model, view);
        }
        if relations[&oid].definition.is_some() {
            return Rows::new();
        }
        let mut rows = Rows::new();
        let mut vars = BTreeMap::new();
        for (&key, (name, not_null)) in &self.catalog.columns {
            if key.0 != oid {
                continue;
            }
            let var = model.var(name);
            vars.insert(Var::from(key.1.unsigned_abs()), var);
            if *not_null {
                let present = Formula::IsNull(var).negate();
                model.conditions.push((Source::Shape, present));
            }
            rows.insert(
                name.to_lowercase(),
                Slot {
                    var,
                    text: self.catalog.text_columns.contains(&key),
                },
            );
        }
        for constraint in self.catalog.constraints.get(&oid).into_iter().flatten() {
            let constraint = constraint.map_vars(&|var| vars.get(&var).copied());
            model.conditions.push((Source::Check, constraint));
        }
        rows
    }

    fn function_rows(&self, relation: &pg::RangeFunction, model: &mut Model) -> Option<Rows> {
        let [entry] = relation.functions.as_slice() else {
            return None;
        };
        let Ast::List(entry) = entry.node.as_ref()? else {
            return None;
        };
        let Ast::FuncCall(call) = entry.items.first()?.node.as_ref()? else {
            return None;
        };
        if relation
            .alias
            .as_ref()
            .is_some_and(|alias| !alias.colnames.is_empty())
        {
            return None;
        }
        let mut path = call.funcname.iter().rev().filter_map(identifier);
        let name = path.next()?.to_owned();
        let function = self.functions.get(&(path.next()?.to_owned(), name))?;
        Some(embed(model, function))
    }

    fn join(
        &self,
        kind: pg::JoinType,
        condition: Option<&Ast>,
        [start, middle]: [(Var, usize); 2],
        scope: &mut Scope,
    ) {
        let end = scope.model.position();
        let on = condition.map(|condition| (Source::Query, self.read(Some(condition), scope)));
        match kind {
            pg::JoinType::JoinInner => scope.model.conditions.extend(on),
            pg::JoinType::JoinLeft => {
                let side = scope.model.make_optional(middle, end);
                scope.model.conditions.extend(
                    on.map(|(source, on)| (source, Formula::Or(vec![Formula::IsNull(side), on]))),
                );
            }
            pg::JoinType::JoinRight => {
                let side = scope.model.make_optional(start, middle);
                scope.model.conditions.extend(
                    on.map(|(source, on)| (source, Formula::Or(vec![Formula::IsNull(side), on]))),
                );
            }
            _ => {
                scope.model.make_optional(start, middle);
                scope.model.make_optional(middle, end);
            }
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
                .and_then(|view| view.columns.get(&column.to_lowercase()))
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

/// Columns a statement writes, with the value when every returned row gets it.
fn assignments(statement: &Ast) -> Vec<(String, Option<&Ast>)> {
    let target = |target: &pg::Node| match target.node.as_ref() {
        Some(Ast::ResTarget(target)) => Some(target.name.to_lowercase()),
        _ => None,
    };
    match statement {
        Ast::UpdateStmt(stmt) => stmt
            .target_list
            .iter()
            .filter_map(|item| match item.node.as_ref() {
                Some(Ast::ResTarget(assigned)) => {
                    let value = node(assigned.val.as_deref())
                        .filter(|value| !matches!(value, Ast::MultiAssignRef(_)));
                    Some((assigned.name.to_lowercase(), value))
                }
                _ => None,
            })
            .collect(),
        Ast::InsertStmt(stmt) if stmt.on_conflict_clause.is_none() => {
            let Some(Ast::SelectStmt(source)) = node(stmt.select_stmt.as_deref()) else {
                return Vec::new();
            };
            let values: Vec<_> = match source.values_lists.as_slice() {
                [] if source.larg.is_none() => source
                    .target_list
                    .iter()
                    .map(|item| match item.node.as_ref() {
                        Some(Ast::ResTarget(item)) => node(item.val.as_deref()),
                        _ => None,
                    })
                    .collect(),
                [row] => match row.node.as_ref() {
                    Some(Ast::List(row)) => {
                        row.items.iter().map(|item| item.node.as_ref()).collect()
                    }
                    _ => return Vec::new(),
                },
                _ => return Vec::new(),
            };
            let constant = |value: &&Ast| {
                matches!(value, Ast::AConst(_)) || string_literal(Some(value)).is_some()
            };
            stmt.cols
                .iter()
                .filter_map(target)
                .zip(values)
                .map(|(name, value)| (name, value.filter(constant)))
                .collect()
        }
        _ => Vec::new(),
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

/// A function without an alias goes by its own name.
fn range_function_name(function: &pg::RangeFunction) -> Option<String> {
    if let Some(alias) = &function.alias {
        return Some(alias.aliasname.to_lowercase());
    }
    let [entry] = function.functions.as_slice() else {
        return None;
    };
    let Ast::List(entry) = entry.node.as_ref()? else {
        return None;
    };
    match entry.items.first()?.node.as_ref()? {
        Ast::FuncCall(call) => Some(function_name(call).to_lowercase()),
        _ => None,
    }
}

fn names(aliases: &[pg::Node]) -> Vec<String> {
    aliases
        .iter()
        .filter_map(identifier)
        .map(str::to_lowercase)
        .collect()
}

fn named(output: Analysis, aliases: &[String]) -> Subquery {
    // Names are given by position, which a star hides.
    let starred = if aliases.is_empty() {
        output.starred
    } else {
        Rows::new()
    };
    let mut subquery = Subquery {
        model: output.model,
        rows: starred,
        ..Subquery::default()
    };
    for (index, output) in output.columns.into_iter().enumerate() {
        let name = aliases.get(index).cloned().unwrap_or(output.name);
        if name.is_empty() {
            continue;
        }
        if let Some(origin) = output.origin {
            subquery.rows.insert(name.clone(), origin);
        }
        for (field, slot) in output.fields {
            subquery.rows.insert(format!("{name}.{field}"), slot);
        }
        subquery.columns.insert(name, output.nullable);
    }
    subquery
}

fn embed(model: &mut Model, subquery: &Subquery) -> Rows {
    let offset = model.embed(&subquery.model);
    subquery
        .rows
        .iter()
        .map(|(name, slot)| {
            (
                name.clone(),
                Slot {
                    var: slot.var + offset,
                    ..*slot
                },
            )
        })
        .collect()
}

fn resolve(scope: &Scope, qualifier: Option<&str>, name: &str) -> Option<Slot> {
    if let Some(alias) = qualifier {
        return scope.rows.get(alias)?.get(name).copied();
    }
    let mut found = scope.rows.values().filter_map(|rows| rows.get(name));
    let slot = found.next()?;
    found.next().is_none().then_some(*slot)
}

fn column_origin(expr: Option<&Ast>, scope: &Scope) -> Option<Slot> {
    let mut expr = expr;
    while let Some(Ast::TypeCast(cast)) = expr {
        expr = node(cast.arg.as_deref());
    }
    let (qualifier, name) = column_parts(expr)?;
    resolve(
        scope,
        qualifier.map(str::to_lowercase).as_deref(),
        &name.to_lowercase(),
    )
}

fn fields(rows: &Rows, column: &str) -> Rows {
    rows.iter()
        .filter_map(|(name, slot)| {
            let field = name.strip_prefix(column)?.strip_prefix('.')?;
            Some((field.to_owned(), *slot))
        })
        .collect()
}

fn is_star(part: &pg::Node) -> bool {
    matches!(part.node, Some(Ast::AStar(_)))
}

/// The columns that `*`, `alias.*` or `(alias.column).*` selects.
fn starred(expr: Option<&Ast>, scope: &Scope) -> Rows {
    match expr {
        Some(Ast::ColumnRef(reference)) if reference.fields.last().is_some_and(is_star) => {
            if let [alias, _] = reference.fields.as_slice() {
                return identifier(alias)
                    .and_then(|alias| scope.rows.get(&alias.to_lowercase()))
                    .cloned()
                    .unwrap_or_default();
            }
            let mut found = Rows::new();
            let mut repeated = HashSet::new();
            for (name, slot) in scope.rows.values().flatten() {
                if found.insert(name.clone(), *slot).is_some() {
                    repeated.insert(name);
                }
            }
            found.retain(|name, _| !repeated.contains(name));
            found
        }
        Some(Ast::AIndirection(path)) if path.indirection.last().is_some_and(is_star) => {
            if path.indirection.len() == 1 {
                whole_row(node(path.arg.as_deref()), scope)
            } else {
                Rows::new()
            }
        }
        _ => Rows::new(),
    }
}

/// The columns of the row that one expression holds: `alias`, `alias.*::table` or a column that
/// holds such a row.
fn whole_row(expr: Option<&Ast>, scope: &Scope) -> Rows {
    match expr {
        Some(Ast::TypeCast(cast)) => {
            let part = node(cast.arg.as_deref());
            let row = starred(part, scope);
            if row.is_empty() {
                whole_row(part, scope)
            } else {
                row
            }
        }
        Some(Ast::ColumnRef(_)) => match column_parts(expr) {
            Some((Some(alias), column)) => scope
                .rows
                .get(&alias.to_lowercase())
                .map(|rows| fields(rows, &column.to_lowercase()))
                .unwrap_or_default(),
            Some((None, name)) => {
                let name = name.to_lowercase();
                let row = scope.rows.get(&name).cloned().unwrap_or_default();
                if resolve(scope, None, &name).is_some() {
                    Rows::new()
                } else {
                    row
                }
            }
            None => Rows::new(),
        },
        _ => Rows::new(),
    }
}

fn function_name(function: &pg::FuncCall) -> &str {
    function.funcname.last().and_then(identifier).unwrap_or("")
}

fn derived_column(scope: &Scope, alias: &str, column: &str) -> Option<bool> {
    scope
        .derived
        .get(alias)
        .and_then(|subquery| subquery.columns.get(column))
        .or_else(|| {
            scope
                .ctes
                .get(scope.aliases.get(alias).map_or(alias, String::as_str))
                .and_then(|subquery| subquery.columns.get(column))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::{Function, Relation},
        proof::Solver,
    };

    /// `orders(status not null, shipped_at)`, where only a shipped order has `shipped_at`.
    fn catalog() -> Catalog {
        let mut catalog = Catalog::default();
        let relation = |name: &str, definition: Option<&str>| Relation {
            name: name.to_owned(),
            definition: definition.map(str::to_owned),
        };
        catalog.relations.insert(1, relation("orders", None));
        catalog.relations.insert(
            2,
            relation(
                "order_rows",
                Some("select o.*::app.orders as held from app.orders o"),
            ),
        );
        catalog.columns.insert((1, 1), ("status".into(), true));
        catalog.columns.insert((1, 2), ("shipped_at".into(), false));
        catalog.text_columns.insert((1, 1));
        let shipped = Formula::In(1, vec!["shipped".into()]).holds();
        let filled = Formula::IsNull(2).negate();
        let rule = Formula::Same(Box::new(shipped), Box::new(filled)).not_false();
        catalog.constraints.insert(1, vec![rule]);
        catalog.functions.push(Function {
            schema: "app".into(),
            name: "order_page".into(),
            columns: vec!["state".into(), "sent_at".into()],
            body: "BEGIN ATOMIC\n select o.status, o.shipped_at from app.orders o;\nEND".into(),
        });
        catalog
    }

    /// Whether the query can return a shipped order without its time.
    fn loses_the_rule(sql: &str) -> bool {
        let catalog = catalog();
        let analysis = Analyzer::new(&catalog).analyze(&parse_statement(sql).unwrap(), &[]);
        let slot = |index: usize| analysis.columns[index].origin.expect("a table column").var;
        let shipped = Formula::In(slot(0), vec!["shipped".into()]).holds();
        let absent = Formula::IsNull(slot(1));
        Solver::new(
            &analysis.model,
            &[Source::Shape, Source::Check, Source::Query],
            &[],
        )
        .example(&[&shipped, &absent])
        .is_some()
    }

    #[test]
    fn follows_columns_to_the_table_that_constrains_them() {
        for sql in [
            "select status, shipped_at from app.orders",
            "select p.status, p.shipped_at from (select o.* from app.orders o) p",
            "select p.status, p.shipped_at from (select * from app.orders) p",
            "select e.status, e.shipped_at from (select (r.held).* from app.order_rows r) e",
            "select state, sent_at from app.order_page()",
            "select p.state, p.sent_at from app.order_page() p",
        ] {
            assert!(!loses_the_rule(sql), "{sql}");
        }
    }

    #[test]
    fn does_not_relate_columns_of_different_rows() {
        assert!(loses_the_rule(
            "select a.status, b.shipped_at from app.orders a, app.orders b"
        ));
    }
}
