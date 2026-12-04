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
            Some("USE") => {
                if let Some(value) = statement.get(1).and_then(|token| identifier(token)) {
                    current = value;
                }
                StructureHint::None
            }
            Some("CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") => ddl(statement, &current),
            Some(
                "CALL" | "EXECUTE" | "ATTACH" | "DETACH" | "COMMIT" | "ROLLBACK" | "END"
                | "RELEASE",
            ) => broad(statement, &current),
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
    catalog: &str,
    kind: StructureKind,
) -> Option<(StructureTarget, usize)> {
    let name = identifier(tokens.first()?)?;
    if matches!(tokens.get(1), Some(Token::Period)) {
        Some((
            StructureTarget {
                catalog: name,
                name: identifier(tokens.get(2)?)?,
                kind,
            },
            3,
        ))
    } else {
        Some((
            StructureTarget {
                catalog: catalog.to_owned(),
                name,
                kind,
            },
            1,
        ))
    }
}

fn broad(tokens: &[&Token], catalog: &str) -> StructureHint {
    let mut catalogs = vec![catalog.to_owned()];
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

fn ddl(tokens: &[&Token], catalog: &str) -> StructureHint {
    let fallback = || broad(tokens, catalog);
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
    let Some((first, count)) = target(tokens.get(start..).unwrap_or_default(), catalog, kind)
    else {
        return fallback();
    };
    let mut targets = vec![first];
    let mut cursor = start + count;
    match head(0).as_deref() {
        Some("DROP") => {
            while matches!(tokens.get(cursor), Some(Token::Comma)) {
                let Some((next, count)) = target(&tokens[cursor + 1..], catalog, kind) else {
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
            let Some((destination, count)) = target(&tokens[cursor + 1..], catalog, kind) else {
                return fallback();
            };
            targets.push(destination);
            cursor += count + 1;
            if !matches!(tokens.get(cursor), Some(Token::Comma)) {
                break;
            }
            let Some((source, count)) = target(&tokens[cursor + 1..], catalog, kind) else {
                return fallback();
            };
            targets.push(source);
            cursor += count + 1;
        },
        Some("ALTER")
            if head(cursor).as_deref() == Some("RENAME")
                && matches!(head(cursor + 1).as_deref(), Some("TO" | "AS")) =>
        {
            let Some((next, _)) = target(&tokens[cursor + 2..], &targets[0].catalog, kind) else {
                return fallback();
            };
            targets.push(next);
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
                        name: "t".into(),
                        kind: StructureKind::Table
                    },
                    StructureTarget {
                        catalog: "current".into(),
                        name: "next.f".into(),
                        kind: StructureKind::Table
                    },
                ]),
                StructureHint::None,
                StructureHint::Objects(vec![
                    StructureTarget {
                        catalog: "other".into(),
                        name: "v".into(),
                        kind: StructureKind::View
                    },
                    StructureTarget {
                        catalog: "peer".into(),
                        name: "b".into(),
                        kind: StructureKind::View
                    },
                ]),
            ]
        );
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
