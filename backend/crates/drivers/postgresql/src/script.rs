//! PostgreSQL statement boundaries from the existing dialect tokenizer.

use sqarvo_common::{Error, ErrorCode, Result};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::error::unsupported;

const MAX_STATEMENTS: usize = 128;

pub(crate) fn segments(sql: &str) -> Result<Option<Vec<&str>>> {
    let Ok(tokens) = Tokenizer::new(&PostgreSqlDialect {}, sql)
        .with_unescape(false)
        .tokenize_with_location()
    else {
        // Let the server diagnose native SQL that the auxiliary tokenizer
        // cannot recognize. The extended protocol accepts one statement.
        return Ok(None);
    };
    let mut starts = vec![0];
    starts.extend(sql.match_indices('\n').map(|(offset, _)| offset + 1));
    let mut output = Vec::new();
    let mut start = 0;
    let mut contains_statement = false;
    let mut begin = false;
    for token in tokens {
        match token.token {
            Token::Whitespace(_) => {}
            Token::SemiColon => {
                if contains_statement {
                    let location = token.span.start;
                    let line =
                        usize::try_from(location.line.saturating_sub(1)).unwrap_or(usize::MAX);
                    let column =
                        usize::try_from(location.column.saturating_sub(1)).unwrap_or(usize::MAX);
                    let line_start = *starts.get(line).ok_or_else(invalid_boundary)?;
                    let (offset, ch) = sql[line_start..]
                        .char_indices()
                        .nth(column)
                        .ok_or_else(invalid_boundary)?;
                    let end = line_start + offset;
                    if ch != ';' || end < start {
                        return Err(invalid_boundary());
                    }
                    output.push(&sql[start..end]);
                    start = end + 1;
                    contains_statement = false;
                    if output.len() > MAX_STATEMENTS {
                        return Err(invalid_boundary());
                    }
                }
                begin = false;
            }
            Token::Word(word) if word.quote_style.is_none() => {
                if begin && word.value.eq_ignore_ascii_case("ATOMIC") {
                    // SQL-language routine bodies can contain unquoted,
                    // nested statements. Leave the full statement to PostgreSQL.
                    return Ok(None);
                }
                if !contains_statement && word.value.eq_ignore_ascii_case("COPY") {
                    return Err(unsupported(
                        "PostgreSQL COPY requires a separate copy protocol operation",
                    ));
                }
                begin = word.value.eq_ignore_ascii_case("BEGIN");
                contains_statement = true;
            }
            _ => {
                begin = false;
                contains_statement = true;
            }
        }
    }
    if contains_statement {
        output.push(&sql[start..]);
    }
    if output.len() > MAX_STATEMENTS {
        return Err(invalid_boundary());
    }
    Ok(Some(output))
}

fn invalid_boundary() -> Error {
    Error::invalid_argument(
        ErrorCode::QUERY_SCRIPT_TOO_LARGE,
        "PostgreSQL script exceeds its statement limit or has an invalid boundary",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_dollar_quotes_comments_and_unicode() {
        let sql = "SELECT '甲;';\n/* comment; */ SELECT $$乙;$$; -- a comment;\nSELECT E'\\'';";
        let statements = segments(sql).unwrap().unwrap();
        assert_eq!(
            statements,
            [
                "SELECT '甲;'",
                "\n/* comment; */ SELECT $$乙;$$",
                " -- a comment;\nSELECT E'\\''"
            ]
        );
    }

    #[test]
    fn sql_standard_routine_bodies_use_native_parsing() {
        assert!(
            segments("CREATE FUNCTION f() RETURNS int LANGUAGE SQL BEGIN ATOMIC SELECT 1; END;")
                .unwrap()
                .is_none()
        );
    }
}
