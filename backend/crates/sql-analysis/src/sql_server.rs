use std::{ops::Range, sync::atomic::AtomicBool};

use sqlparser::tokenizer::Token;

use crate::{MAX_STATEMENTS, Profile, Refusal, SourceToken, lex};

/// Split an explicit T-SQL script at client-side `GO [count]` separators.
/// Semicolons, comments and quoted content remain in their original batch.
pub fn sql_server_batches(sql: &str, cancel: &AtomicBool) -> Result<Vec<Range<usize>>, Refusal> {
    let tokens = lex(sql, Profile::SqlServer, cancel)?;
    sql_server_batch_ranges(sql, &tokens)
}

pub(super) fn sql_server_batch_ranges(
    sql: &str,
    tokens: &[SourceToken],
) -> Result<Vec<Range<usize>>, Refusal> {
    let mut batches = Vec::new();
    let mut remaining = tokens;
    let mut line_start = 0;
    let mut batch_start = 0;
    let mut has_sql = false;
    let mut previous: Option<&SourceToken> = None;
    for line in sql.split_inclusive('\n') {
        let line_end = line_start + line.len();
        let end_token = remaining.partition_point(|token| token.range.start < line_end);
        let line_tokens = &remaining[..end_token];
        let mut significant = line_tokens
            .iter()
            .filter(|item| !matches!(item.token, Token::Whitespace(_)));

        if let Some(first) = significant.next() {
            let count = significant.next();
            let leading = previous.filter(|token| token.range.end > line_start);
            let is_separator = leading
                .is_none_or(|item| matches!(item.token, Token::Whitespace(_)))
                && matches!(&first.token, Token::Word(word)
                    if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("GO"));
            if is_separator {
                if significant.next().is_some() {
                    return Err(Refusal::Syntax);
                }
                let repetitions = match count {
                    None => 1,
                    Some(item) => {
                        let count = &sql[item.range.clone()];
                        if !count.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(Refusal::Syntax);
                        }
                        count.parse::<usize>().map_err(|_| Refusal::Size)?
                    }
                };
                if repetitions == 0 {
                    return Err(Refusal::Syntax);
                }
                if repetitions > MAX_STATEMENTS - batches.len() {
                    return Err(Refusal::Size);
                }
                if has_sql {
                    // A leading block comment may close on the separator line.
                    let batch_end = leading.map_or(line_start, |item| item.range.end);
                    batches.extend(std::iter::repeat_n(batch_start..batch_end, repetitions));
                }
                // Retain the opening delimiter of a comment that spans the
                // separator line and the next batch.
                batch_start = line_tokens
                    .last()
                    .filter(|item| item.range.end > line_end)
                    .map_or(line_end, |item| item.range.start);
                has_sql = false;
            } else {
                has_sql = true;
            }
        }
        previous = line_tokens.last().or(previous);
        remaining = &remaining[end_token..];
        line_start = line_end;
    }
    if has_sql {
        if batches.len() == MAX_STATEMENTS {
            return Err(Refusal::Size);
        }
        batches.push(batch_start..sql.len());
    }
    if batches.is_empty() {
        return Err(Refusal::NoStatement);
    }
    Ok(batches)
}
