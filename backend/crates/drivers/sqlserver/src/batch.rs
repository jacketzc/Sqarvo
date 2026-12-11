//! T-SQL 脚本的客户端 `GO` 分隔语义。

use std::fmt;
use std::num::NonZeroU32;
use std::ops::Range;

/// 在同一物理会话上提交的原生 T-SQL 批。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Batch<'a> {
    /// 原始脚本文本中的片段，保留批内的语句和语句分隔符。
    pub sql: &'a str,
    /// 此批需要单独提交的次数。
    pub repetitions: NonZeroU32,
}

/// 脚本在开始执行前可检出的客户端错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchError {
    /// `GO` 的次数超出正 `u32` 范围或格式无效。
    InvalidCount {
        /// 分隔符在脚本中的行号（从 1 开始）。
        line: usize,
    },
    /// 脚本实际需要提交的批次数超出调用方给定的预算。
    ExecutionLimit {
        /// 允许提交的次数，包括重复批。
        limit: NonZeroU32,
    },
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCount { line } => write!(f, "Invalid GO repeat count on line {line}"),
            Self::ExecutionLimit { limit } => {
                write!(f, "SQL script exceeds the batch limit of {limit}")
            }
        }
    }
}

impl std::error::Error for BatchError {}

/// 按独占行的 `GO [count]` 预检脚本，返回借用原文的批及其提交次数。
///
/// SQL 的解析交给服务器。这里只识别用于确定批边界的引号、方括号和注释。
/// 预算包含 `GO` 的重复次数，在发送任意一批前即可发现无效次数或超限。
pub fn parse_batches(
    script: &str,
    execution_limit: NonZeroU32,
) -> Result<Vec<Batch<'_>>, BatchError> {
    let mut batches = Vec::new();
    let mut remaining = execution_limit.get();
    let mut scanner = Scanner::default();
    let mut line_start = 0;
    let mut batch_start = 0;
    let mut has_sql = false;

    let line_ends = script
        .match_indices(['\r', '\n'])
        .filter(|&(index, eol)| eol == "\n" || script.as_bytes().get(index + 1) != Some(&b'\n'))
        .map(|(index, _)| index + 1)
        .chain(std::iter::once(script.len()));
    for (index, line_end) in line_ends.enumerate() {
        let line = &script[line_start..line_end];
        let start_state = scanner;
        let mut offset = 0;
        let first = scanner.next_token(line, &mut offset);
        if let Some(go) = first.as_ref().filter(|token| {
            !matches!(start_state, Scanner::Quoted(_))
                && line[(*token).clone()].eq_ignore_ascii_case("GO")
        }) {
            let count = scanner.next_token(line, &mut offset);
            let end = count.as_ref().map_or(go.end, |token| token.end);
            let repeat = match count {
                None => Some(NonZeroU32::MIN),
                Some(token) if looks_like_count(&line[token.clone()]) => {
                    let raw = &line[token];
                    if !raw.bytes().all(|byte| byte.is_ascii_digit())
                        || scanner.next_token(line, &mut offset).is_some()
                    {
                        return Err(BatchError::InvalidCount { line: index + 1 });
                    }
                    Some(
                        raw.parse()
                            .ok()
                            .and_then(NonZeroU32::new)
                            .ok_or(BatchError::InvalidCount { line: index + 1 })?,
                    )
                }
                Some(_) => None,
            };
            if let Some(repetitions) = repeat {
                // Keep the side of a block comment that crosses the separator's line with its batch.
                let batch_end = if matches!(start_state, Scanner::BlockComment(_)) {
                    line_start + go.start
                } else {
                    line_start
                };
                if has_sql {
                    append(
                        &mut batches,
                        Batch {
                            sql: &script[batch_start..batch_end],
                            repetitions,
                        },
                        &mut remaining,
                        execution_limit,
                    )?;
                }
                batch_start = line_start
                    + if matches!(scanner, Scanner::BlockComment(_)) {
                        end
                    } else {
                        line.len()
                    };
                has_sql = false;
            } else {
                has_sql = true;
            }
        } else {
            has_sql |= first.is_some();
        }

        // Scan the remainder even on ordinary SQL lines so the next line uses the right context.
        while scanner.next_token(line, &mut offset).is_some() {}
        line_start = line_end;
    }

    if has_sql || scanner != Scanner::Plain {
        append(
            &mut batches,
            Batch {
                sql: &script[batch_start..],
                repetitions: NonZeroU32::MIN,
            },
            &mut remaining,
            execution_limit,
        )?;
    }
    Ok(batches)
}

fn looks_like_count(token: &str) -> bool {
    matches!(token.as_bytes().first(), Some(b'0'..=b'9' | b'+' | b'-'))
}

fn append<'a>(
    batches: &mut Vec<Batch<'a>>,
    batch: Batch<'a>,
    remaining: &mut u32,
    limit: NonZeroU32,
) -> Result<(), BatchError> {
    *remaining = remaining
        .checked_sub(batch.repetitions.get())
        .ok_or(BatchError::ExecutionLimit { limit })?;
    batches.push(batch);
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Scanner {
    #[default]
    Plain,
    Quoted(u8),
    BlockComment(usize),
}

impl Scanner {
    fn next_token(&mut self, line: &str, offset: &mut usize) -> Option<Range<usize>> {
        let bytes = line.as_bytes();
        while *offset < bytes.len() {
            let rest = &bytes[*offset..];
            match *self {
                Self::BlockComment(depth) => match rest {
                    [b'/', b'*', ..] => {
                        *self = Self::BlockComment(depth + 1);
                        *offset += 2;
                    }
                    [b'*', b'/', ..] => {
                        *self = if depth == 1 {
                            Self::Plain
                        } else {
                            Self::BlockComment(depth - 1)
                        };
                        *offset += 2;
                    }
                    _ => *offset += 1,
                },
                Self::Quoted(delimiter) => {
                    let start = *offset;
                    return Some(self.quoted_token(bytes, offset, delimiter, start));
                }
                Self::Plain => match rest {
                    [b'-', b'-', ..] => *offset = bytes.len(),
                    [b'/', b'*', ..] => {
                        *self = Self::BlockComment(1);
                        *offset += 2;
                    }
                    [byte, ..] if byte.is_ascii_whitespace() => *offset += 1,
                    [open @ (b'\'' | b'"' | b'['), ..] => {
                        let start = *offset;
                        *offset += 1;
                        let close = if *open == b'[' { b']' } else { *open };
                        return Some(self.quoted_token(bytes, offset, close, start));
                    }
                    _ => {
                        let start = *offset;
                        *offset += 1;
                        while *offset < bytes.len() {
                            let tail = &bytes[*offset..];
                            if matches!(
                                tail,
                                [b'-', b'-', ..] | [b'/', b'*', ..] | [b'\'' | b'"' | b'[', ..]
                            ) || tail[0].is_ascii_whitespace()
                            {
                                break;
                            }
                            *offset += 1;
                        }
                        return Some(start..*offset);
                    }
                },
            }
        }
        None
    }

    fn quoted_token(
        &mut self,
        bytes: &[u8],
        offset: &mut usize,
        close: u8,
        start: usize,
    ) -> Range<usize> {
        *self = Self::Quoted(close);
        while let Some(&byte) = bytes.get(*offset) {
            *offset += 1;
            if byte == close {
                if bytes.get(*offset) == Some(&close) {
                    *offset += 1;
                } else {
                    *self = Self::Plain;
                    break;
                }
            }
        }
        start..*offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: NonZeroU32 = NonZeroU32::new(4).unwrap();

    #[test]
    fn splits_only_go_lines_and_retains_native_batch_text() {
        let sql = "DECLARE @n int = 1;\r\nSELECT @n;\r\n gO 2 -- repeat\r\nSELECT 2 AS [GO];";
        let batches = parse_batches(sql, LIMIT).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].sql, "DECLARE @n int = 1;\r\nSELECT @n;\r\n");
        assert_eq!(batches[0].repetitions.get(), 2);
        assert_eq!(batches[1].sql, "SELECT 2 AS [GO];");
    }

    #[test]
    fn accepts_cr_only_lines() {
        let batches = parse_batches("SELECT 1\rGO -- separator\rSELECT 2", LIMIT).unwrap();
        assert_eq!(
            batches.iter().map(|batch| batch.sql).collect::<Vec<_>>(),
            ["SELECT 1\r", "SELECT 2"]
        );
    }

    #[test]
    fn ignores_go_inside_multiline_literals_identifiers_and_nested_comments() {
        let batch = "SELECT N'甲''\nGO 999\n乙', \"a\"\"\nGO\nb\", [a]]\nGO\nb];\n/* outer\n/* inner */\nGO\n*/\n-- GO\n";
        let sql = format!("{batch}GO /* separator */\nSELECT 2");
        let batches = parse_batches(&sql, LIMIT).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].sql, batch);
        assert_eq!(batches[1].sql, "SELECT 2");
    }

    #[test]
    fn preserves_both_comments_crossing_a_separator_line() {
        let sql = "SELECT 1 /* left\n*/ GO /* count */ 2 /* right\n*/ SELECT 2\nGO";
        let batches = parse_batches(sql, LIMIT).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].sql, "SELECT 1 /* left\n*/ ");
        assert_eq!(batches[0].repetitions.get(), 2);
        assert_eq!(batches[1].sql, " /* right\n*/ SELECT 2\n");
    }

    #[test]
    fn forwards_native_sql_and_ignores_empty_batches() {
        let sql =
            "-- no statement\nGO\nSELECT\n go AS value FROM example;\nGO\n/* only a comment */";
        let batches = parse_batches(sql, LIMIT).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].sql, "SELECT\n go AS value FROM example;\n");
        let malformed_sql = "SELECT N'unclosed\nGO";
        assert_eq!(
            parse_batches(malformed_sql, LIMIT).unwrap()[0].sql,
            malformed_sql
        );
    }

    #[test]
    fn rejects_invalid_or_unbounded_repetition_before_any_batch_is_sent() {
        for count in ["0", "-1", "1.5", "4294967296", "2 extra"] {
            let script = format!("SELECT 1\nGO\nSELECT 2\nGO {count}");
            assert_eq!(
                parse_batches(&script, LIMIT),
                Err(BatchError::InvalidCount { line: 4 })
            );
        }
        assert_eq!(
            parse_batches("SELECT 1\nGO 2\nSELECT 2\nGO 3", LIMIT),
            Err(BatchError::ExecutionLimit { limit: LIMIT })
        );
        assert_eq!(parse_batches("SELECT 1\nGO 4", LIMIT).unwrap().len(), 1);
    }
}
