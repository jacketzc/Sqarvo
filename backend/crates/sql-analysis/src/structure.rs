//! Lexical hints for retiring client-side structure caches. These carry no
//! authority to execute DDL or assert database object identity.
use super::{AtomicBool, Profile, Refusal, Token, lex};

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

/// Return hints in statement order. Unknown or compound syntax is covered by
/// its catalog. Migration is deliberately left to authoritative receipts.
pub fn structure_hints(
    sql: &str,
    profile: Profile,
    catalog: &str,
    cancelled: &AtomicBool,
) -> Result<Vec<StructureHint>, Refusal> {
    let tokens = lex(sql, profile, cancelled)?;
    let tokens: Vec<_> = tokens
        .iter()
        .map(|source| &source.token)
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let mut current = catalog.to_owned();
    let mut hints = Vec::new();
    for statement in tokens.split(|token| matches!(token, Token::SemiColon)) {
        let Some(first) = statement.first() else {
            continue;
        };
        let hint = match keyword(first).as_deref() {
            Some("USE") if profile != Profile::PostgreSql => {
                if let Some(value) = statement.get(1).and_then(|token| identifier(token)) {
                    current = value;
                }
                StructureHint::None
            }
            Some("CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") => {
                ddl(statement, profile, &current)
            }
            Some(
                "CALL" | "EXECUTE" | "ATTACH" | "DETACH" | "COMMIT" | "ROLLBACK" | "END"
                | "RELEASE",
            ) => broad(statement, profile, &current),
            _ => StructureHint::None,
        };
        hints.push(hint);
    }
    Ok(hints)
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

fn ddl(tokens: &[&Token], profile: Profile, catalog: &str) -> StructureHint {
    let fallback = || broad(tokens, profile, catalog);
    let head = |index: usize| tokens.get(index).and_then(|token| keyword(token));
    let mut kind_index = 1;
    if head(1).as_deref() == Some("OR") && head(2).as_deref() == Some("REPLACE") {
        kind_index += 2;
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
    let Some((first, count)) = target(
        tokens.get(start..).unwrap_or_default(),
        profile,
        catalog,
        kind,
    ) else {
        return fallback();
    };
    let mut targets = vec![first];
    let mut cursor = start + count;
    match head(0).as_deref() {
        Some("DROP") => {
            while matches!(tokens.get(cursor), Some(Token::Comma)) {
                let Some((next, count)) = target(&tokens[cursor + 1..], profile, catalog, kind)
                else {
                    return fallback();
                };
                targets.push(next);
                cursor += count + 1;
            }
        }
        Some("RENAME") => loop {
            if head(cursor).as_deref() != Some("TO") {
                return fallback();
            }
            let Some((destination, count)) = target(&tokens[cursor + 1..], profile, catalog, kind)
            else {
                return fallback();
            };
            targets.push(destination);
            cursor += count + 1;
            if !matches!(tokens.get(cursor), Some(Token::Comma)) {
                break;
            }
            let Some((source, count)) = target(&tokens[cursor + 1..], profile, catalog, kind)
            else {
                return fallback();
            };
            targets.push(source);
            cursor += count + 1;
        },
        Some("ALTER")
            if head(cursor).as_deref() == Some("RENAME")
                && matches!(head(cursor + 1).as_deref(), Some("TO" | "AS")) =>
        {
            let Some(next) = alter_rename_destination(&targets[0], &tokens[cursor + 2..], profile)
            else {
                return fallback();
            };
            targets.push(next);
        }
        Some("ALTER")
            if profile == Profile::PostgreSql
                && head(cursor).as_deref() == Some("SET")
                && head(cursor + 1).as_deref() == Some("SCHEMA") =>
        {
            return fallback();
        }
        Some("ALTER")
            if (cursor..tokens.len()).any(|index| head(index).as_deref() == Some("RENAME")) =>
        {
            return fallback();
        }
        _ => {}
    }
    StructureHint::Objects(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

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
