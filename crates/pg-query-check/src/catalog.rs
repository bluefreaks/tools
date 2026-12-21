use std::collections::{HashMap, HashSet};

use anyhow::Result;
use pg_query::{NodeEnum as Ast, protobuf as pg};
use tokio_postgres::{Client, types::ToSql};

pub type ColumnKey = (u32, i16);

#[derive(Debug)]
pub struct Relation {
    pub name: String,
    pub definition: Option<String>,
}

#[derive(Debug)]
pub struct CheckEnum {
    pub key: String,
    pub values: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub relations: HashMap<u32, Relation>,
    pub columns: HashMap<ColumnKey, (String, bool)>,
    pub check_enums: HashMap<ColumnKey, CheckEnum>,
    pub strict_functions: HashSet<(String, String)>,
}

pub fn parse_statement(sql: &str) -> Result<Ast> {
    let mut parsed = pg_query::parse(sql, 0)?.protobuf.stmts;
    anyhow::ensure!(parsed.len() == 1, "expected exactly one SQL statement");
    parsed
        .pop()
        .and_then(|raw| raw.stmt?.node)
        .ok_or_else(|| anyhow::anyhow!("statement has no SQL AST"))
}

pub fn node(node: Option<&pg::Node>) -> Option<&Ast> {
    node?.node.as_ref()
}

pub fn identifier(node: &pg::Node) -> Option<&str> {
    match node.node.as_ref()? {
        Ast::String(value) => Some(&value.sval),
        _ => None,
    }
}

pub fn string_literal(expr: Option<&Ast>) -> Option<&str> {
    match expr? {
        Ast::TypeCast(cast) => string_literal(node(cast.arg.as_deref())),
        Ast::AConst(constant) => match constant.val.as_ref()? {
            pg::a_const::Val::Sval(value) => Some(&value.sval),
            _ => None,
        },
        _ => None,
    }
}

fn enum_values(expr: Option<&Ast>, column: &str) -> Option<Vec<String>> {
    match expr? {
        Ast::AExpr(expr)
            if expr.kind() == pg::AExprKind::AexprOpAny
                && expr.name.first().and_then(identifier) == Some("=")
                && is_column(node(expr.lexpr.as_deref()), column) =>
        {
            let mut rhs = node(expr.rexpr.as_deref());
            while let Some(Ast::TypeCast(cast)) = rhs {
                rhs = node(cast.arg.as_deref());
            }
            let Ast::AArrayExpr(array) = rhs? else {
                return None;
            };
            let mut values: Vec<_> = array
                .elements
                .iter()
                .map(|value| string_literal(value.node.as_ref()).map(str::to_owned))
                .collect::<Option<_>>()?;
            values.sort_unstable();
            values.dedup();
            (!values.is_empty()).then_some(values)
        }
        Ast::BoolExpr(expr) if expr.boolop() == pg::BoolExprType::OrExpr => {
            if let [left, right] = expr.args.as_slice() {
                for (guard, constraint) in [(left, right), (right, left)] {
                    if let Some(Ast::NullTest(test)) = guard.node.as_ref()
                        && test.nulltesttype() == pg::NullTestType::IsNull
                        && is_column(node(test.arg.as_deref()), column)
                    {
                        return enum_values(constraint.node.as_ref(), column);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn is_column(expr: Option<&Ast>, column: &str) -> bool {
    matches!(expr, Some(Ast::ColumnRef(reference)) if reference.fields.last().and_then(identifier) == Some(column))
}

fn parse_enum(definition: &str, column: &str) -> Option<Vec<String>> {
    let expr = definition
        .trim()
        .strip_prefix("CHECK (")?
        .strip_suffix(')')?;
    let Ast::SelectStmt(select) = parse_statement(&format!("SELECT {expr}")).ok()? else {
        return None;
    };
    let [target] = select.target_list.as_slice() else {
        return None;
    };
    let Ast::ResTarget(target) = target.node.as_ref()? else {
        return None;
    };
    enum_values(node(target.val.as_deref()), column)
}

impl Catalog {
    pub async fn load(client: &Client, schema: &str) -> Result<Self> {
        let parameters: &[&(dyn ToSql + Sync)] = &[&schema];
        let (relations, columns, checks, procedures) = tokio::try_join!(
            client.query(
                "select c.oid, c.relname::text,
                     case when c.relkind = 'v' then pg_get_viewdef(c.oid) end
                 from pg_class c join pg_namespace n on n.oid = c.relnamespace
                 where n.nspname::text = $1",
                 parameters,
            ),
            client.query(
                "select a.attrelid, a.attnum, a.attname::text, a.attnotnull
                 from pg_attribute a
                 join pg_class c on c.oid = a.attrelid
                 join pg_namespace n on n.oid = c.relnamespace
                 where (n.nspname = 'pg_catalog' or n.nspname::text = $1)
                     and a.attnum > 0 and not a.attisdropped",
                 parameters,
            ),
            client.query(
                "select c.oid, a.attnum, c.relname::text, a.attname::text, pg_get_constraintdef(con.oid)
                 from pg_constraint con
                 join pg_class c on c.oid = con.conrelid
                 join pg_namespace n on n.oid = c.relnamespace
                 join pg_attribute a on a.attrelid = con.conrelid and a.attnum = con.conkey[1]
                 where n.nspname::text = $1 and con.contype = 'c'
                     and cardinality(con.conkey) = 1
                 order by c.relname, a.attname, con.oid",
                 parameters,
            ),
            client.query(
                "select n.nspname::text, p.proname::text
                 from pg_proc p join pg_namespace n on n.oid = p.pronamespace
                 where n.nspname::text = $1 and p.prokind = 'f' and p.proisstrict",
                 parameters,
            ),
        )?;

        let mut catalog = Self::default();
        for row in relations {
            catalog.relations.insert(
                row.try_get(0)?,
                Relation {
                    name: row.try_get(1)?,
                    definition: row.try_get(2)?,
                },
            );
        }
        for row in columns {
            catalog.columns.insert(
                (row.try_get(0)?, row.try_get(1)?),
                (row.try_get(2)?, row.try_get(3)?),
            );
        }
        for row in checks {
            let relation: &str = row.try_get(2)?;
            let column: &str = row.try_get(3)?;
            let definition: &str = row.try_get(4)?;
            if let Some(values) = parse_enum(definition, column) {
                let key = format!("{relation}.{column}");
                let entry = catalog
                    .check_enums
                    .entry((row.try_get(0)?, row.try_get(1)?))
                    .or_insert_with(|| CheckEnum {
                        key,
                        values: values.clone(),
                    });
                entry.values.retain(|value| values.contains(value));
            }
        }
        for row in procedures {
            catalog
                .strict_functions
                .insert((row.try_get(0)?, row.try_get(1)?));
        }
        Ok(catalog)
    }
}
