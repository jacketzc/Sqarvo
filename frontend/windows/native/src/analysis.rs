//! ABI v1 mappings. Rust enum layouts and parser objects never cross the boundary.
use super::{DIALECT, INVALID, INVALID_CARET, NO_COMPLETION, SPAN, SqlRange};
use serde_json::{Value, json};
use sqarvo_sql_analysis::{LocalTerms, Profile, Scope, completion};
use std::{ops::Range, sync::atomic::AtomicBool};

const PROFILES: [Profile; 9] = [
    Profile::Ansi,
    Profile::SQLite,
    Profile::PostgreSql,
    Profile::SqlServer,
    Profile::MariaDefault,
    Profile::MariaUnknown,
    Profile::MariaSession {
        ansi_quotes: true,
        backslash_escapes: true,
    },
    Profile::MariaSession {
        ansi_quotes: false,
        backslash_escapes: false,
    },
    Profile::MariaSession {
        ansi_quotes: true,
        backslash_escapes: false,
    },
];

pub(super) fn profile(id: u32) -> Result<Profile, i32> {
    PROFILES.get(id as usize).copied().ok_or(INVALID)
}

fn profile_id(p: Profile) -> Result<u32, i32> {
    PROFILES
        .iter()
        .position(|&v| v == p)
        .map(|i| i as u32)
        .ok_or(DIALECT)
}

pub(super) fn driver_profile(driver: &str) -> Result<u32, i32> {
    let p = Profile::from_driver(Some(driver));
    // The shared editor defaults unknown drivers to ANSI. Require an explicit
    // choice here so that a misspelled driver cannot change execution scope.
    if p == Profile::Ansi && driver != "ansi" {
        return Err(DIALECT);
    }
    profile_id(p)
}

pub(super) fn maria_profile(mode: &str) -> Result<u32, i32> {
    profile_id(Profile::from_maria_mode(mode).map_err(super::status)?)
}

/// Track UTF-8 bytes, UTF-16 units and scalars at the same character boundary.
pub(super) fn convert(text: &str, from: usize, to: usize, offset: usize) -> Result<usize, i32> {
    if from > 2 || to > 2 {
        return Err(INVALID);
    }
    let mut position = [0; 3];
    for scalar in text.chars() {
        if position[from] >= offset {
            break;
        }
        position[0] += scalar.len_utf8();
        position[1] += scalar.len_utf16();
        position[2] += 1;
    }
    (position[from] == offset)
        .then_some(position[to])
        .ok_or(INVALID)
}

pub(super) fn utf16_range(sql: &str, range: Range<usize>) -> Result<SqlRange, i32> {
    Ok(SqlRange {
        start: sql.get(..range.start).ok_or(SPAN)?.encode_utf16().count(),
        length: sql.get(range).ok_or(SPAN)?.encode_utf16().count(),
    })
}

fn terms_json(terms: LocalTerms) -> Value {
    match terms {
        LocalTerms::None => json!({"kind":"none"}),
        LocalTerms::Statement => json!({"kind":"statement"}),
        LocalTerms::Projection { first, wildcard } => {
            json!({"kind":"projection","first":first,"wildcard":wildcard})
        }
        LocalTerms::Expression => json!({"kind":"expression"}),
        LocalTerms::AggregateExpression => json!({"kind":"aggregateExpression"}),
        LocalTerms::Function {
            aggregates,
            wildcard_argument,
        } => {
            json!({"kind":"function","aggregates":aggregates,"wildcardArgument":wildcard_argument})
        }
        LocalTerms::Clauses(items) => json!({"kind":"clauses","items":items}),
    }
}

fn scope_json(scope: Scope) -> Result<Value, i32> {
    Ok(match scope {
        Scope::Local => json!({"kind":"local"}),
        Scope::Objects(catalog) => json!({"kind":"objects","catalog":catalog}),
        Scope::Fields {
            relations,
            dotted,
            profile,
        } => {
            let relations: Vec<_> = relations
                .into_iter()
                .map(|r| json!({"catalog":r.catalog,"name":r.name,"alias":r.alias}))
                .collect();
            json!({"kind":"fields","dotted":dotted,"profile":profile_id(profile)?,"relations":relations})
        }
    })
}

pub(super) fn completion_json(
    sql: &str,
    p: Profile,
    caret: usize,
    explicit: u32,
) -> Result<String, i32> {
    if explicit > 1 {
        return Err(INVALID);
    }
    let scalar = convert(sql, 1, 2, caret).map_err(|_| INVALID_CARET)?;
    let c =
        completion(sql, scalar, explicit == 1, p, &AtomicBool::new(false)).ok_or(NO_COMPLETION)?;
    let span = utf16_range(sql, c.range)?;
    Ok(json!({
        "start": span.start, "length": span.length, "prefix": c.prefix,
        "quote": c.quote.map_or(0, u32::from),
        "leadingSpace": c.leading_space, "adjacentWord": c.adjacent_word,
        "local": terms_json(c.local), "scope": scope_json(c.scope)?,
    })
    .to_string())
}

pub(super) fn identifier(name: &str, p: Profile, quote: u32) -> Result<String, i32> {
    if name.is_empty() || name.contains('\0') {
        return Err(INVALID);
    }
    let quote = match char::from_u32(quote) {
        Some('\0') => None,
        Some(c @ ('"' | '`' | '[')) => Some(c),
        _ => return Err(INVALID),
    };
    Ok(sqarvo_sql_analysis::completion_identifier(name, p, quote))
}
