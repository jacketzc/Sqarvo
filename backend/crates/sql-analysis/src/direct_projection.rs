use sqlparser::{
    ast::{Expr, GroupByExpr, Ident, SelectItem, SetExpr, Statement, TableFactor},
    dialect::PostgreSqlDialect,
    parser::Parser,
};

use crate::Profile;

/// Conservative candidate for a projection whose columns can be checked against native origins.
#[derive(Debug)]
pub struct DirectProjection {
    /// The first component of a two-part name (a PostgreSQL schema).
    pub catalog: Option<String>,
    pub table: String,
    /// None denotes the single unqualified wildcard.
    pub columns: Option<Vec<String>>,
}

impl DirectProjection {
    /// Parse exactly one ordinary SELECT. The driver must independently confirm every origin.
    #[must_use]
    pub fn parse(sql: &str, profile: Profile) -> Option<Self> {
        Self::parse_with(sql, Parser::new(profile.dialect()), |id| {
            Some(id.value.clone())
        })
    }

    /// Parse with PostgreSQL syntax and return exact native source identifiers.
    /// The caller must know that `standard_conforming_strings` is enabled.
    #[must_use]
    pub fn parse_postgresql(sql: &str) -> Option<Self> {
        let parser = Parser::new(&PostgreSqlDialect {}).with_recursion_limit(32);
        Self::parse_with(sql, parser, |id| {
            // PostgreSQL truncates overlong names rather than rejecting them.
            // An editable query must name the exact object independently.
            if id.value.is_empty() || id.value.len() > 63 {
                return None;
            }
            match id.quote_style {
                None if id.value.is_ascii() => Some(id.value.to_ascii_lowercase()),
                Some('"') => Some(id.value.clone()),
                _ => None,
            }
        })
    }

    fn parse_with(
        sql: &str,
        parser: Parser<'_>,
        source_name: impl Fn(&Ident) -> Option<String>,
    ) -> Option<Self> {
        if sql.len() > 65_536 || sql.contains("/*!") || sql.contains("/*M!") || sql.contains("/*m!")
        {
            return None;
        }
        let statements = parser.try_with_sql(sql).ok()?.parse_statements().ok()?;
        let [Statement::Query(query)] = statements.as_slice() else {
            return None;
        };
        let SetExpr::Select(select) = &*query.body else {
            return None;
        };
        if query.with.is_some()
            || query.fetch.is_some()
            || !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !query.pipe_operators.is_empty()
            || select.distinct.is_some()
            || !select.optimizer_hints.is_empty()
            || select.select_modifiers.is_some()
            || select.top.is_some()
            || select.exclude.is_some()
            || select.into.is_some()
            || !select.lateral_views.is_empty()
            || select.prewhere.is_some()
            || select.selection.as_ref().is_some_and(|expr| !simple_predicate(expr))
            || !select.connect_by.is_empty()
            || !matches!(&select.group_by, GroupByExpr::Expressions(exprs, modifiers) if exprs.is_empty() && modifiers.is_empty())
            || !select.cluster_by.is_empty()
            || !select.distribute_by.is_empty()
            || !select.sort_by.is_empty()
            || select.having.is_some()
            || !select.named_window.is_empty()
            || select.qualify.is_some()
            || select.value_table_mode.is_some()
            || query.order_by.as_ref().is_some_and(|order| {
                order.interpolate.is_some()
                    || !matches!(&order.kind, sqlparser::ast::OrderByKind::Expressions(columns)
                    if columns.iter().all(|column| direct_column(&column.expr).is_some() && column.with_fill.is_none()))
            })
            || query.limit_clause.as_ref().is_some_and(|limit| {
                use sqlparser::ast::LimitClause::{LimitOffset, OffsetCommaLimit};
                match limit {
                    LimitOffset { limit, offset, limit_by } => !limit_by.is_empty()
                        || limit.as_ref().is_some_and(|e| !matches!(e, Expr::Value(_)))
                        || offset.as_ref().is_some_and(|o| !matches!(o.value, Expr::Value(_))),
                    OffsetCommaLimit { offset, limit } => !matches!(offset, Expr::Value(_)) || !matches!(limit, Expr::Value(_)),
                }
            })
        {
            return None;
        }
        let [from] = select.from.as_slice() else {
            return None;
        };
        if !from.joins.is_empty() {
            return None;
        }
        let TableFactor::Table {
            name,
            alias,
            args: None,
            with_hints,
            version: None,
            with_ordinality: false,
            partitions,
            json_path: None,
            sample: None,
            index_directives,
            inheritance: None,
        } = &from.relation
        else {
            return None;
        };
        if !with_hints.is_empty()
            || !partitions.is_empty()
            || !index_directives.is_empty()
            || alias
                .as_ref()
                .is_some_and(|alias| !alias.columns.is_empty())
        {
            return None;
        }
        let identifiers = name
            .0
            .iter()
            .map(|part| source_name(part.as_ident()?))
            .collect::<Option<Vec<_>>>()?;
        let (catalog, table) = match identifiers.as_slice() {
            [table] => (None, table.clone()),
            [catalog, table] => (Some(catalog.clone()), table.clone()),
            _ => return None,
        };
        let columns = match select.projection.as_slice() {
            [SelectItem::Wildcard(options)]
                if *options == sqlparser::ast::WildcardAdditionalOptions::default() =>
            {
                None
            }
            items => Some(
                items
                    .iter()
                    .map(|item| match item {
                        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                            source_name(direct_column(expr)?)
                        }
                        _ => None,
                    })
                    .collect::<Option<_>>()?,
            ),
        };
        Some(Self {
            catalog,
            table,
            columns,
        })
    }

    /// Cross-check source identifiers, never display names or aliases.
    #[must_use]
    pub fn matches_columns(&self, origins: &[String]) -> bool {
        !origins.is_empty()
            && self.columns.as_ref().is_none_or(|names| {
                names.len() == origins.len()
                    && names
                        .iter()
                        .zip(origins)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
            })
    }
}

fn direct_column(expr: &Expr) -> Option<&Ident> {
    match expr {
        Expr::Identifier(id) => Some(id),
        Expr::CompoundIdentifier(ids) => ids.last(),
        _ => None,
    }
}

fn simple_predicate(expr: &Expr) -> bool {
    use sqlparser::ast::BinaryOperator::{And, Eq, Gt, GtEq, Lt, LtEq, NotEq, Or};
    match expr {
        Expr::BinaryOp {
            left,
            op: And | Or,
            right,
        } => simple_predicate(left) && simple_predicate(right),
        Expr::BinaryOp {
            left,
            op: Eq | NotEq | Gt | GtEq | Lt | LtEq,
            right,
        } => {
            let operand =
                |item: &Expr| matches!(item, Expr::Value(_)) || direct_column(item).is_some();
            operand(left) && operand(right)
        }
        Expr::Nested(inner) => simple_predicate(inner),
        Expr::IsNull(inner) | Expr::IsNotNull(inner) => direct_column(inner).is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_single_table_projections_qualify() {
        for sql in [
            "SELECT id, name FROM users",
            "SELECT * FROM users",
            "SELECT u.id AS k FROM main.users u WHERE u.id > 1",
        ] {
            assert!(
                DirectProjection::parse(sql, Profile::SQLite).is_some(),
                "{sql}"
            );
        }
        for sql in [
            "SELECT id + 1 AS id, name FROM users",
            "SELECT DISTINCT id FROM users",
            "SELECT id FROM users GROUP BY id",
            "SELECT id FROM users UNION SELECT id FROM other",
            "SELECT id FROM users WHERE id IN (SELECT id FROM other)",
            "SELECT a.id FROM users a JOIN other b ON a.id = b.id",
            "SELECT id FROM users; SELECT id FROM other",
        ] {
            assert!(
                DirectProjection::parse(sql, Profile::SQLite).is_none(),
                "{sql}"
            );
        }
        let alias =
            DirectProjection::parse("SELECT name AS id FROM users", Profile::SQLite).unwrap();
        assert!(!alias.matches_columns(&["id".to_owned()]));
        assert!(alias.matches_columns(&["name".to_owned()]));
    }

    #[test]
    fn postgresql_projection_uses_exact_source_spelling() {
        let source = DirectProjection::parse_postgresql(
            r#"SELECT r.ID AS "Label", r."Id", r."i""d" FROM "Exact.Schema".MyTable AS r"#,
        )
        .unwrap();
        assert_eq!(source.catalog.as_deref(), Some("Exact.Schema"));
        assert_eq!(source.table, "mytable");
        assert_eq!(source.columns.unwrap(), ["id", "Id", "i\"d"]);
        assert!(DirectProjection::parse_postgresql("SELECT id FROM db.schema.t").is_none());
        assert!(DirectProjection::parse_postgresql("SELECT t.* FROM t").is_none());
    }
}
