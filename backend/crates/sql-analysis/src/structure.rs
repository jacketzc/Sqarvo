//! Lexical hints for retiring client-side structure caches. These carry no
//! authority to execute DDL or assert database object identity.
use std::sync::atomic::Ordering;

use super::{AtomicBool, Profile, Refusal, SourceToken, Token, lex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureKind {
    Table,
    View,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructureTarget {
    pub catalog: String,
    pub schema: Option<String>,
    pub name: String,
    pub kind: StructureKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StructureHint {
    None,
    Objects(Vec<StructureTarget>),
    Catalogs(Vec<String>),
}

/// Return hints in statement order, or native GO batch order for SQL Server.
/// Unknown structure changes are covered by catalog. Migration is left to
/// authoritative receipts.
pub fn structure_hints(
    sql: &str,
    profile: Profile,
    catalog: &str,
    cancelled: &AtomicBool,
) -> Result<Vec<StructureHint>, Refusal> {
    let tokens = lex(sql, profile, cancelled)?;
    let mut current = catalog.to_owned();
    if profile != Profile::SqlServer {
        return Ok(statement_hints(&tokens, profile, &mut current));
    }
    let mut hints = Vec::new();
    let mut previous = None;
    for range in super::sql_server::sql_server_batch_ranges(sql, &tokens)? {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Refusal::Cancelled);
        }
        // GO count can repeat a large batch. Its hints can be reused after
        // its input Database has stabilized.
        if previous
            .as_ref()
            .is_some_and(|(last, before)| last == &range && before == &current)
        {
            hints.push(hints.last().cloned().unwrap_or(StructureHint::None));
            continue;
        }
        let start = tokens.partition_point(|token| token.range.start < range.start);
        let end = tokens.partition_point(|token| token.range.start < range.end);
        let before = current.clone();
        let batch = statement_hints(&tokens[start..end], profile, &mut current);
        hints.push(combine_batch_hints(batch));
        previous = Some((range, before));
    }
    Ok(hints)
}

fn statement_hints(
    tokens: &[SourceToken],
    profile: Profile,
    current: &mut String,
) -> Vec<StructureHint> {
    let tokens: Vec<_> = tokens
        .iter()
        .map(|source| &source.token)
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let mut hints = Vec::new();
    for mut statement in tokens.split(|token| matches!(token, Token::SemiColon)) {
        if profile == Profile::SqlServer
            && statement
                .first()
                .and_then(|token| keyword(token))
                .as_deref()
                == Some("USE")
            && let Some(database) = statement
                .get(1)
                .and_then(|token| qualified_identifier(token, profile))
        {
            *current = database;
            statement = &statement[2..];
        }
        let Some(first) = statement.first() else {
            continue;
        };
        let hint =
            match keyword(first).as_deref() {
                Some("USE") if !matches!(profile, Profile::PostgreSql | Profile::SqlServer) => {
                    if let Some(value) = statement.get(1).and_then(|token| identifier(token)) {
                        *current = value;
                    }
                    StructureHint::None
                }
                Some("CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") => {
                    ddl(statement, profile, current)
                }
                Some("IF" | "BEGIN" | "ELSE" | "END" | "WHILE")
                    if profile == Profile::SqlServer =>
                {
                    // A successful native batch need not reveal which branch ran. Invalidate
                    // the mentioned scopes without predicting a branch or an object identity.
                    hints.extend(statement.iter().enumerate().skip(1).filter_map(
                        |(index, token)| {
                            let tail = &statement[index..];
                            match keyword(token).as_deref() {
                                Some("CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") => {
                                    Some(ddl(tail, profile, current))
                                }
                                Some("EXEC" | "EXECUTE") => Some(broad(tail, profile, current)),
                                _ => None,
                            }
                        },
                    ));
                    continue;
                }
                Some("EXEC") if profile == Profile::SqlServer => broad(statement, profile, current),
                Some(
                    "CALL" | "EXECUTE" | "ATTACH" | "DETACH" | "COMMIT" | "ROLLBACK" | "END"
                    | "RELEASE",
                ) => broad(statement, profile, current),
                _ => StructureHint::None,
            };
        hints.push(hint);
    }
    hints
}

fn combine_batch_hints(hints: Vec<StructureHint>) -> StructureHint {
    let mut catalogs = Vec::new();
    let mut objects = Vec::new();
    for hint in hints {
        match hint {
            StructureHint::None => {}
            StructureHint::Objects(targets) => objects.extend(targets),
            StructureHint::Catalogs(targets) => catalogs.extend(targets),
        }
    }
    if !catalogs.is_empty() {
        catalogs.extend(objects.into_iter().map(|object| object.catalog));
        catalogs.sort_unstable();
        catalogs.dedup();
        StructureHint::Catalogs(catalogs)
    } else if !objects.is_empty() {
        StructureHint::Objects(objects)
    } else {
        StructureHint::None
    }
}

fn keyword(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    }
}

fn identifier(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) if !word.value.is_empty() => Some(word.value.clone()),
        _ => None,
    }
}

fn target(
    tokens: &[&Token],
    profile: Profile,
    catalog: &str,
    kind: StructureKind,
) -> Option<(StructureTarget, usize)> {
    if matches!(profile, Profile::PostgreSql | Profile::SqlServer) {
        let first = qualified_identifier(tokens.first()?, profile)?;
        if !matches!(tokens.get(1), Some(Token::Period)) {
            // Without a schema the catalog is known but native name resolution
            // depends on the physical session's search path or default schema.
            return None;
        }
        let second = qualified_identifier(tokens.get(2)?, profile)?;
        if matches!(tokens.get(3), Some(Token::Period)) {
            if profile == Profile::PostgreSql && first != catalog {
                return None;
            }
            let name = qualified_identifier(tokens.get(4)?, profile)?;
            return Some((
                StructureTarget {
                    catalog: first,
                    schema: Some(second),
                    name,
                    kind,
                },
                5,
            ));
        }
        return Some((
            StructureTarget {
                catalog: catalog.to_owned(),
                schema: Some(first),
                name: second,
                kind,
            },
            3,
        ));
    }
    let name = identifier(tokens.first()?)?;
    if matches!(tokens.get(1), Some(Token::Period)) {
        Some((
            StructureTarget {
                catalog: name,
                schema: None,
                name: identifier(tokens.get(2)?)?,
                kind,
            },
            3,
        ))
    } else {
        Some((
            StructureTarget {
                catalog: catalog.to_owned(),
                schema: None,
                name,
                kind,
            },
            1,
        ))
    }
}

fn qualified_identifier(token: &Token, profile: Profile) -> Option<String> {
    let Token::Word(word) = token else {
        return None;
    };
    if word.value.is_empty() {
        return None;
    }
    if let Some(open) = word.quote_style {
        let close = if open == '[' { ']' } else { open };
        return Some(
            word.value
                .replace(&format!("{close}{close}"), &close.to_string()),
        );
    }
    if profile == Profile::PostgreSql {
        return Some(word.value.to_ascii_lowercase());
    }
    Some(word.value.clone())
}

fn broad(tokens: &[&Token], profile: Profile, catalog: &str) -> StructureHint {
    let mut catalogs = vec![catalog.to_owned()];
    if matches!(profile, Profile::PostgreSql | Profile::SqlServer) {
        return StructureHint::Catalogs(catalogs);
    }
    for window in tokens.windows(3) {
        if matches!(window[1], Token::Period)
            && let Some(qualifier) = identifier(window[0])
            && identifier(window[2]).is_some()
            && !catalogs.contains(&qualifier)
        {
            catalogs.push(qualifier);
        }
    }
    StructureHint::Catalogs(catalogs)
}

fn alter_rename_destination(
    source: &StructureTarget,
    tokens: &[&Token],
    profile: Profile,
) -> Option<StructureTarget> {
    if source.schema.is_none() {
        return target(tokens, profile, &source.catalog, source.kind).map(|(target, _)| target);
    }
    if matches!(tokens.get(1), Some(Token::Period)) {
        return None;
    }
    Some(StructureTarget {
        name: qualified_identifier(tokens.first()?, profile)?,
        ..source.clone()
    })
}

fn sqlserver_index_targets(
    tokens: &[&Token],
    catalog: &str,
    multiple: bool,
) -> Option<Vec<StructureTarget>> {
    let on_table = |clause: &[&Token]| {
        let index = clause
            .iter()
            .position(|token| keyword(token).as_deref() == Some("ON"))?;
        target(
            &clause[index + 1..],
            Profile::SqlServer,
            catalog,
            StructureKind::Table,
        )
        .map(|(object, _)| object)
    };
    if !multiple {
        return on_table(tokens).map(|table| vec![table]);
    }
    let mut depth = 0_usize;
    tokens
        .split(|token| match token {
            Token::LParen => {
                depth += 1;
                false
            }
            Token::RParen => {
                depth = depth.saturating_sub(1);
                false
            }
            Token::Comma => depth == 0,
            _ => false,
        })
        .map(on_table)
        .collect()
}

fn ddl(tokens: &[&Token], profile: Profile, catalog: &str) -> StructureHint {
    let fallback = || broad(tokens, profile, catalog);
    let head = |index: usize| tokens.get(index).and_then(|token| keyword(token));
    let mut kind_index = 1;
    if head(1).as_deref() == Some("OR") && head(2).as_deref() == Some("REPLACE") {
        kind_index += 2;
    }
    if profile == Profile::SqlServer {
        while matches!(
            head(kind_index).as_deref(),
            Some("UNIQUE" | "CLUSTERED" | "NONCLUSTERED" | "COLUMNSTORE")
        ) {
            kind_index += 1;
        }
        if head(kind_index).as_deref() == Some("INDEX") {
            return sqlserver_index_targets(
                &tokens[kind_index + 1..],
                catalog,
                head(0).as_deref() == Some("DROP"),
            )
            .map_or_else(fallback, StructureHint::Objects);
        }
    }
    if matches!(head(kind_index).as_deref(), Some("TEMP" | "TEMPORARY")) {
        return StructureHint::None;
    }
    if matches!(
        head(kind_index).as_deref(),
        Some("ALGORITHM" | "DEFINER" | "SQL")
    ) {
        let Some(view) =
            (kind_index..tokens.len()).find(|index| head(*index).as_deref() == Some("VIEW"))
        else {
            return fallback();
        };
        kind_index = view;
    }
    let kind = match head(kind_index).as_deref() {
        Some("TABLE") => StructureKind::Table,
        Some("VIEW") => StructureKind::View,
        _ => return fallback(),
    };
    let mut start = kind_index + 1;
    if head(start).as_deref() == Some("IF") {
        start += if head(start + 1).as_deref() == Some("NOT") {
            3
        } else {
            2
        };
    }
    ddl_targets(tokens, start, profile, catalog, kind).map_or_else(fallback, StructureHint::Objects)
}

fn ddl_targets(
    tokens: &[&Token],
    start: usize,
    profile: Profile,
    catalog: &str,
    kind: StructureKind,
) -> Option<Vec<StructureTarget>> {
    let head = |index: usize| tokens.get(index).and_then(|token| keyword(token));
    let (first, count) = target(tokens.get(start..)?, profile, catalog, kind)?;
    let mut targets = vec![first];
    let mut cursor = start + count;
    match head(0).as_deref() {
        Some("DROP") => {
            while matches!(tokens.get(cursor), Some(Token::Comma)) {
                let (next, count) = target(&tokens[cursor + 1..], profile, catalog, kind)?;
                targets.push(next);
                cursor += count + 1;
            }
        }
        Some("RENAME") => loop {
            if head(cursor).as_deref() != Some("TO") {
                return None;
            }
            let (destination, count) = target(&tokens[cursor + 1..], profile, catalog, kind)?;
            targets.push(destination);
            cursor += count + 1;
            if !matches!(tokens.get(cursor), Some(Token::Comma)) {
                break;
            }
            let (source, count) = target(&tokens[cursor + 1..], profile, catalog, kind)?;
            targets.push(source);
            cursor += count + 1;
        },
        Some("ALTER")
            if head(cursor).as_deref() == Some("RENAME")
                && matches!(head(cursor + 1).as_deref(), Some("TO" | "AS")) =>
        {
            let next = alter_rename_destination(&targets[0], &tokens[cursor + 2..], profile)?;
            targets.push(next);
        }
        Some("ALTER")
            if profile == Profile::PostgreSql
                && head(cursor).as_deref() == Some("SET")
                && head(cursor + 1).as_deref() == Some("SCHEMA") =>
        {
            return None;
        }
        Some("ALTER")
            if (cursor..tokens.len()).any(|index| head(index).as_deref() == Some("RENAME")) =>
        {
            return None;
        }
        _ => {}
    }
    Some(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_server_conditional_ddl_hints_cover_branch_scopes_after_go() {
        let sql = "SELECT 1;\nGO\n\
                   IF 1 = 1 BEGIN CREATE TABLE [Other].[Sales].[New](id int); END\n\
                   ELSE BEGIN DROP TABLE [local].[Archive].[Old]; END;\nGO\n\
                   IF 1 = 1 CREATE UNIQUE NONCLUSTERED INDEX local_index ON [Other].[Sales].[Base] (id);\nGO\n\
                   IF 1 = 1 DROP INDEX i1 ON [Other].[Sales].[Base] WITH (MAXDOP = 1, ONLINE = OFF), i2 ON [local].[Archive].[Second];\nGO\n\
                   IF 0 = 1 BEGIN PRINT 'DROP TABLE dbo.fake'; END;";
        let hints =
            structure_hints(sql, Profile::SqlServer, "local", &AtomicBool::new(false)).unwrap();
        let [
            StructureHint::None,
            StructureHint::Objects(objects),
            StructureHint::Objects(index_targets),
            StructureHint::Objects(dropped_index_targets),
            StructureHint::None,
        ] = &hints[..]
        else {
            panic!("unexpected hints: {hints:?}");
        };
        assert_eq!(
            objects
                .iter()
                .map(|object| (
                    object.catalog.as_str(),
                    object.schema.as_deref(),
                    object.name.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("Other", Some("Sales"), "New"),
                ("local", Some("Archive"), "Old")
            ]
        );
        assert_eq!(
            index_targets
                .iter()
                .map(|object| (
                    object.catalog.as_str(),
                    object.schema.as_deref(),
                    object.name.as_str(),
                ))
                .collect::<Vec<_>>(),
            [("Other", Some("Sales"), "Base")],
        );
        assert_eq!(
            dropped_index_targets
                .iter()
                .map(|object| (
                    object.catalog.as_str(),
                    object.schema.as_deref(),
                    object.name.as_str(),
                ))
                .collect::<Vec<_>>(),
            [
                ("Other", Some("Sales"), "Base"),
                ("local", Some("Archive"), "Second")
            ],
        );
    }

    #[test]
    fn sql_server_hints_follow_native_batches_and_original_use() {
        let sql = "SELECT 'quoted\nGO\ncontent'; SELECT 2;\nGO\n\
                   USE [other.db]\nCREATE TABLE [dbo].[next] (id int);\nGO 2 -- repeated\n\
                   ALTER TABLE dbo.next ADD extra int;";
        let hints =
            structure_hints(sql, Profile::SqlServer, "first", &AtomicBool::new(false)).unwrap();
        let changed = StructureHint::Objects(vec![StructureTarget {
            catalog: "other.db".into(),
            schema: Some("dbo".into()),
            name: "next".into(),
            kind: StructureKind::Table,
        }]);
        assert_eq!(
            hints,
            [
                StructureHint::None,
                changed.clone(),
                changed.clone(),
                changed
            ]
        );
    }

    #[test]
    fn repeat_can_start_in_a_different_database_than_the_first_run() {
        let sql = "DROP TABLE dbo.before; USE peer; DROP TABLE dbo.after;\nGO 2";
        let hints =
            structure_hints(sql, Profile::SqlServer, "first", &AtomicBool::new(false)).unwrap();
        let [
            StructureHint::Objects(first),
            StructureHint::Objects(second),
        ] = hints.as_slice()
        else {
            panic!("expected two SQL Server batches");
        };
        assert_eq!(
            (first[0].catalog.as_str(), first[1].catalog.as_str()),
            ("first", "peer")
        );
        assert_eq!(
            (second[0].catalog.as_str(), second[1].catalog.as_str()),
            ("peer", "peer")
        );
    }

    #[test]
    fn qualified_targets_and_statement_order_preserve_scope() {
        let hints = structure_hints(
            "UPDATE t SET f='DROP TABLE x'; ALTER TABLE t RENAME TO `next.f`; USE peer; DROP VIEW other.v, b",
            Profile::MariaDefault,
            "current",
            &AtomicBool::new(false),
        ).unwrap();
        assert_eq!(
            hints,
            vec![
                StructureHint::None,
                StructureHint::Objects(vec![
                    StructureTarget {
                        catalog: "current".into(),
                        schema: None,
                        name: "t".into(),
                        kind: StructureKind::Table
                    },
                    StructureTarget {
                        catalog: "current".into(),
                        schema: None,
                        name: "next.f".into(),
                        kind: StructureKind::Table
                    },
                ]),
                StructureHint::None,
                StructureHint::Objects(vec![
                    StructureTarget {
                        catalog: "other".into(),
                        schema: None,
                        name: "v".into(),
                        kind: StructureKind::View
                    },
                    StructureTarget {
                        catalog: "peer".into(),
                        schema: None,
                        name: "b".into(),
                        kind: StructureKind::View
                    },
                ]),
            ]
        );
    }

    #[test]
    fn postgres_ddl_hints_keep_schema_inside_the_physical_database() {
        let hints = structure_hints(
            r#"ALTER TABLE Orders."Invo""ice" RENAME TO "Archive"; DROP TABLE invoice; DROP VIEW "different".public.v"#,
            Profile::PostgreSql,
            "online",
            &AtomicBool::new(false),
        )
        .unwrap();
        let StructureHint::Objects(targets) = &hints[0] else {
            panic!("qualified PostgreSQL objects missing");
        };
        assert_eq!(targets.len(), 2);
        for (target, name) in targets.iter().zip(["Invo\"ice", "Archive"]) {
            assert_eq!(target.catalog, "online");
            assert_eq!(target.schema.as_deref(), Some("orders"));
            assert_eq!(target.name, name);
        }
        for hint in &hints[1..] {
            assert_eq!(hint, &StructureHint::Catalogs(vec!["online".to_owned()]));
        }
    }
}

#[cfg(test)]
mod prefixed_tests {
    use super::*;

    #[test]
    fn native_view_modifiers_and_mariadb_multi_rename_keep_explicit_catalogs() {
        let hints = structure_hints(
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY INVOKER VIEW peer.summary AS SELECT 1; RENAME TABLE peer.a TO other.b, other.c TO peer.d",
            Profile::MariaDefault,
            "default_db",
            &AtomicBool::new(false),
        ).unwrap();
        assert_eq!(
            hints.first(),
            Some(&StructureHint::Objects(vec![StructureTarget {
                catalog: "peer".into(),
                schema: None,
                name: "summary".into(),
                kind: StructureKind::View,
            }]))
        );
        let StructureHint::Objects(renames) = &hints[1] else {
            panic!("rename targets missing")
        };
        assert_eq!(
            renames
                .iter()
                .map(|target| (target.catalog.as_str(), target.name.as_str()))
                .collect::<Vec<_>>(),
            [("peer", "a"), ("other", "b"), ("other", "c"), ("peer", "d")]
        );
    }
}
