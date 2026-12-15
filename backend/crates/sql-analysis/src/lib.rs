//! Bounded SQL editing analysis. Byte ranges refer to the original UTF-8 source.
mod ddl;
mod direct_projection;
mod sql_server;
pub mod structure;
pub use ddl::format_ddl_for_display;
pub use direct_projection::DirectProjection;
pub use sql_server::sql_server_batches;

use sqlparser::{
    ast::{CreateViewAlgorithm, CreateViewSecurity, Statement},
    dialect::{AnsiDialect, Dialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect},
    keywords::Keyword,
    parser::Parser,
    tokenizer::{Location, Token, Tokenizer, Whitespace},
};
use std::{
    any::TypeId,
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// Editor dialect and session-mode certainty.
pub enum Profile {
    Ansi,
    SQLite,
    PostgreSql,
    SqlServer,
    MariaDefault,
    MariaUnknown,
    /// MariaDB source lexing with a known nondefault quote or escape rule.
    MariaSession {
        ansi_quotes: bool,
        backslash_escapes: bool,
    },
}

impl Profile {
    pub fn from_driver(driver: Option<&str>) -> Self {
        match driver {
            Some("sqlite") => Self::SQLite,
            Some("mariadb" | "mysql") => Self::MariaUnknown,
            Some("postgresql") => Self::PostgreSql,
            Some("sqlserver") => Self::SqlServer,
            _ => Self::Ansi,
        }
    }

    fn supports_immediate_from_completion(self) -> bool {
        matches!(
            self,
            Self::PostgreSql | Self::MariaDefault | Self::MariaUnknown | Self::MariaSession { .. }
        )
    }

    /// Map the mode observed on the target MariaDB session to supported source rules.
    /// Unknown and compatibility grammar modes require an explicit execution scope.
    pub fn from_maria_mode(mode: &str) -> Result<Self, Refusal> {
        let mut ansi_quotes = false;
        let mut backslash_escapes = true;
        for flag in mode.split(',').filter(|flag| !flag.is_empty()) {
            match flag {
                "ANSI_QUOTES" => ansi_quotes = true,
                "NO_BACKSLASH_ESCAPES" => backslash_escapes = false,
                "ALLOW_INVALID_DATES"
                | "ERROR_FOR_DIVISION_BY_ZERO"
                | "NO_AUTO_CREATE_USER"
                | "NO_AUTO_VALUE_ON_ZERO"
                | "NO_DIR_IN_CREATE"
                | "NO_ENGINE_SUBSTITUTION"
                | "NO_FIELD_OPTIONS"
                | "NO_KEY_OPTIONS"
                | "NO_TABLE_OPTIONS"
                | "NO_UNSIGNED_SUBTRACTION"
                | "NO_ZERO_DATE"
                | "NO_ZERO_IN_DATE"
                | "ONLY_FULL_GROUP_BY"
                | "PAD_CHAR_TO_FULL_LENGTH"
                | "REAL_AS_FLOAT"
                | "STRICT_ALL_TABLES"
                | "STRICT_TRANS_TABLES"
                | "TIME_ROUND_FRACTIONAL"
                | "TRADITIONAL" => {}
                _ => return Err(Refusal::Dialect),
            }
        }
        Ok(if ansi_quotes || !backslash_escapes {
            Self::MariaSession {
                ansi_quotes,
                backslash_escapes,
            }
        } else {
            Self::MariaDefault
        })
    }

    fn is_maria(self) -> bool {
        matches!(
            self,
            Self::MariaDefault | Self::MariaUnknown | Self::MariaSession { .. }
        )
    }

    fn has_maria_mode(self) -> bool {
        matches!(self, Self::MariaDefault | Self::MariaSession { .. })
    }

    fn dialect(self) -> &'static dyn Dialect {
        match self {
            Self::Ansi => &AnsiDialect {},
            Self::SQLite => &SQLiteDialect {},
            Self::PostgreSql => &PostgreSqlDialect {},
            Self::SqlServer => &MsSqlDialect {},
            _ => &MySqlDialect {},
        }
    }
}

/// The parser keeps MySQL grammar. Tokenization reads the observed session rules.
#[derive(Debug)]
struct MariaSourceDialect {
    ansi_quotes: bool,
    backslash_escapes: bool,
}

impl Dialect for MariaSourceDialect {
    fn dialect(&self) -> TypeId {
        TypeId::of::<MySqlDialect>()
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        ch == '`' || (ch == '"' && self.ansi_quotes)
    }

    fn is_identifier_start(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_start(ch)
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_part(ch)
    }

    fn supports_string_literal_backslash_escape(&self) -> bool {
        self.backslash_escapes
    }

    fn ignores_wildcard_escapes(&self) -> bool {
        self.backslash_escapes
    }

    fn supports_numeric_prefix(&self) -> bool {
        true
    }

    fn supports_literal_prefix_in_qualified_name(&self) -> bool {
        true
    }

    fn requires_single_line_comment_whitespace(&self) -> bool {
        true
    }

    fn supports_hash_comment(&self) -> bool {
        true
    }
}

impl From<Profile> for MariaSourceDialect {
    fn from(profile: Profile) -> Self {
        match profile {
            Profile::MariaSession {
                ansi_quotes,
                backslash_escapes,
            } => Self {
                ansi_quotes,
                backslash_escapes,
            },
            _ => Self {
                ansi_quotes: false,
                backslash_escapes: true,
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
/// Reason the caller must preserve its original buffer.
pub enum Refusal {
    Size,
    Cancelled,
    Dialect,
    Compound,
    NoStatement,
    Syntax,
    Span,
    Drift,
}

pub const MAX_BYTES: usize = 64 * 1024;
const MAX_TOKENS: usize = 8192;
const MAX_STATEMENTS: usize = 128;

#[derive(Debug)]
/// Parsed token with its half-open original UTF-8 byte range.
pub struct SourceToken {
    pub token: Token,
    pub range: Range<usize>,
}

fn offset(lines: &[Vec<usize>], loc: Location) -> Result<usize, Refusal> {
    let index = |n: u64| {
        n.checked_sub(1)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Refusal::Span)
    };
    let line = index(loc.line)?;
    let col = index(loc.column)?;
    lines
        .get(line)
        .and_then(|line| line.get(col))
        .copied()
        .ok_or(Refusal::Span)
}

/// Tokenize the original text and reject incomplete coverage or unsupported modes.
pub fn lex(sql: &str, p: Profile, cancel: &AtomicBool) -> Result<Vec<SourceToken>, Refusal> {
    if sql.len() > MAX_BYTES {
        return Err(Refusal::Size);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Refusal::Cancelled);
    }
    if sql.contains('\0') {
        return Err(Refusal::Dialect);
    }
    if p == Profile::MariaUnknown
        && (sql
            .match_indices("--")
            .any(|(i, _)| !sql[i + 2..].starts_with(|ch: char| ch.is_ascii_whitespace()))
            || ["/*!", "/*M!", "/*m!", "/*+"]
                .iter()
                .any(|marker| sql.contains(marker)))
    {
        // sqlparser may expand MySQL executable comment text with overlapping
        // span coordinates. Reject the whole analysis before invoking that lexer.
        return Err(Refusal::Dialect);
    }
    let mut lines = vec![vec![0]];
    for (idx, ch) in sql.char_indices() {
        let next = idx + ch.len_utf8();
        if ch == '\n' {
            lines.push(vec![next]);
        } else {
            lines.last_mut().ok_or(Refusal::Span)?.push(next);
        }
    }
    let maria_dialect = MariaSourceDialect::from(p);
    let dialect: &dyn Dialect = if p.has_maria_mode() {
        &maria_dialect
    } else {
        p.dialect()
    };
    let tokens = Tokenizer::new(dialect, sql)
        .with_unescape(false)
        .tokenize_with_location()
        .map_err(|_| Refusal::Syntax)?;
    if tokens.len() > MAX_TOKENS {
        return Err(Refusal::Size);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Refusal::Cancelled);
    }
    let mut previous = 0;
    let mut result = Vec::with_capacity(tokens.len());
    for item in tokens {
        let start = offset(&lines, item.span.start)?;
        let end = offset(&lines, item.span.end)?;
        if start != previous || end <= start {
            return Err(Refusal::Span);
        }
        previous = end;
        let raw = &sql[start..end];
        if !matches!(p, Profile::PostgreSql | Profile::SqlServer)
            && raw
                .strip_prefix("/*")
                .is_some_and(|body| body.contains("/*"))
        {
            return Err(Refusal::Dialect);
        }
        if p == Profile::PostgreSql
            && matches!(
                item.token,
                Token::SingleQuotedString(_) | Token::NationalStringLiteral(_)
            )
            && raw.contains('\\')
        {
            // Plain and national strings with backslashes depend on standard_conforming_strings.
            // The editor profile has no authenticated session setting.
            return Err(Refusal::Dialect);
        }
        if p == Profile::SQLite
            && matches!(&item.token, Token::Word(word) if word.quote_style == Some('['))
            && raw[1..raw.len() - 1].contains(']')
        {
            // SQLite closes a bracket identifier at the first closing bracket.
            return Err(Refusal::Dialect);
        }
        if p.is_maria() {
            if raw
                .strip_prefix("--")
                .is_some_and(|body| !body.starts_with(|ch: char| ch.is_ascii_whitespace()))
                || (p == Profile::MariaUnknown && matches!(raw, "||" | "&&" | "!"))
            {
                return Err(Refusal::Dialect);
            }
            if ["/*!", "/*M!", "/*m!", "/*+"]
                .iter()
                .any(|marker| raw.starts_with(marker))
            {
                return Err(Refusal::Dialect);
            }
            if p == Profile::MariaUnknown
                && (raw.contains('\\')
                    || raw.contains('"')
                    || raw.contains('[')
                    || raw.contains(']'))
            {
                return Err(Refusal::Dialect);
            }
        }
        result.push(SourceToken {
            token: item.token,
            range: start..end,
        });
    }
    if previous != sql.len() {
        return Err(Refusal::Span);
    }
    Ok(result)
}

fn is_gap(t: &Token) -> bool {
    matches!(
        t,
        Token::Whitespace(Whitespace::Space | Whitespace::Tab | Whitespace::Newline)
    )
}

fn parse_one(text: &str, p: Profile) -> Result<Statement, Refusal> {
    let parser = Parser::new(p.dialect()).with_recursion_limit(32);
    let mut parser = if p.has_maria_mode() {
        let tokens = Tokenizer::new(&MariaSourceDialect::from(p), text)
            .tokenize_with_location()
            .map_err(|_| Refusal::Syntax)?;
        parser.with_tokens_with_locations(tokens)
    } else {
        parser.try_with_sql(text).map_err(|_| Refusal::Syntax)?
    };
    let stmt = parser.parse_statement().map_err(|_| Refusal::Syntax)?;
    if parser.peek_token_ref().token != Token::EOF {
        return Err(Refusal::Syntax);
    }
    Ok(stmt)
}

/// Original tokens and verified byte ranges paired with their statements in source order.
pub type Analysis = (Vec<SourceToken>, Vec<(Range<usize>, Statement)>);
/// Validate the entire script. Ranges and ordinal positions refer to this exact revision.
pub fn analyse(sql: &str, p: Profile, cancel: &AtomicBool) -> Result<Analysis, Refusal> {
    let tokens = lex(sql, p, cancel)?;
    let mut code_start = None;
    let mut create_prefix_pending = false;
    let mut end = 0;
    let mut ranges = Vec::new();
    for item in &tokens {
        match &item.token {
            Token::SemiColon => {
                if let Some(start) = code_start.take() {
                    ranges.push(start..item.range.start);
                }
                create_prefix_pending = false;
            }
            Token::Whitespace(_) => (),
            _ => {
                let keyword = match &item.token {
                    Token::Word(word) if word.quote_style.is_none() => Some(word.keyword),
                    _ => None,
                };
                if code_start.is_none() {
                    if matches!(
                        keyword,
                        Some(
                            Keyword::DELIMITER
                                | Keyword::BEGIN
                                | Keyword::END
                                | Keyword::SET
                                | Keyword::DO
                                | Keyword::CALL
                                | Keyword::DECLARE
                        )
                    ) {
                        return Err(Refusal::Compound);
                    }
                    create_prefix_pending = keyword == Some(Keyword::CREATE);
                } else if create_prefix_pending {
                    match keyword {
                        Some(Keyword::TABLE | Keyword::INDEX | Keyword::VIEW) => {
                            create_prefix_pending = false;
                        }
                        Some(
                            Keyword::TEMP
                            | Keyword::TEMPORARY
                            | Keyword::UNIQUE
                            | Keyword::OR
                            | Keyword::REPLACE
                            | Keyword::IF,
                        ) => {}
                        _ => return Err(Refusal::Compound),
                    }
                }
                code_start.get_or_insert(item.range.start);
                end = item.range.end;
            }
        }
    }
    if let Some(start) = code_start {
        ranges.push(start..end);
    }
    if ranges.is_empty() {
        return Err(Refusal::NoStatement);
    }
    if ranges.len() > MAX_STATEMENTS {
        return Err(Refusal::Size);
    }
    let mut statements = Vec::with_capacity(ranges.len());
    for range in ranges {
        if cancel.load(Ordering::Relaxed) {
            return Err(Refusal::Cancelled);
        }
        statements.push((range.clone(), parse_one(&sql[range], p)?));
    }
    Ok((tokens, statements))
}

/// Identify the complete original statement under a UTF-8 byte caret. A terminator
/// belongs to the preceding statement. Inter-statement trivia has no execution scope.
/// Validation of the whole buffer prevents execution of fragments of compound SQL.
pub fn current_statement(
    sql: &str,
    cursor_byte: usize,
    profile: Profile,
    cancel: &AtomicBool,
) -> Result<Range<usize>, Refusal> {
    if profile == Profile::MariaUnknown {
        return Err(Refusal::Dialect);
    }
    if !sql.is_char_boundary(cursor_byte) {
        return Err(Refusal::Span);
    }
    if profile == Profile::SqlServer {
        let batch = sql_server_batches(sql, cancel)?
            .into_iter()
            .find(|batch| {
                batch.contains(&cursor_byte) || cursor_byte == sql.len() && batch.end == cursor_byte
            })
            .ok_or(Refusal::NoStatement)?;
        let start = batch.start;
        let range = current_statement_in_batch(&sql[batch], cursor_byte - start, profile, cancel)?;
        return Ok(start + range.start..start + range.end);
    }
    current_statement_in_batch(sql, cursor_byte, profile, cancel)
}

fn current_statement_in_batch(
    sql: &str,
    cursor_byte: usize,
    profile: Profile,
    cancel: &AtomicBool,
) -> Result<Range<usize>, Refusal> {
    let (tokens, statements) = analyse(sql, profile, cancel)?;
    let (mut range, _) = statements
        .into_iter()
        .find(|(range, _)| range.start <= cursor_byte && cursor_byte <= range.end)
        .ok_or(Refusal::NoStatement)?;
    if let Some(terminator) = tokens
        .iter()
        .find(|token| token.range.start == range.end && token.token == Token::SemiColon)
    {
        range.end = terminator.range.end;
    } else if cursor_byte == range.end && cursor_byte != sql.len() {
        return Err(Refusal::NoStatement);
    }
    Ok(range)
}

fn raw_significant<'a>(sql: &'a str, tokens: &[SourceToken]) -> Vec<&'a str> {
    tokens
        .iter()
        .filter(|item| !is_gap(&item.token))
        .map(|item| &sql[item.range.clone()])
        .collect()
}

/// Reflow a complete native view definition for display, preserving every
/// significant token, including clauses outside the parsed query body.
pub fn format_view_definition(
    sql: &str,
    p: Profile,
    cancel: &AtomicBool,
) -> Result<String, Refusal> {
    let tokens = lex(sql, p, cancel)?;
    let (statement, _) = native_view_statement(sql, &tokens, p)?;
    let out = reflow(sql, &tokens, &(0..sql.len()));
    let new_tokens = lex(&out, p, cancel)?;
    let (new_statement, _) = native_view_statement(&out, &new_tokens, p)?;
    if raw_significant(sql, &tokens) != raw_significant(&out, &new_tokens)
        || statement.to_string() != new_statement.to_string()
    {
        return Err(Refusal::Drift);
    }
    Ok(out)
}

/// Check a fresh native definition before installing the logical baseline for
/// an acknowledged strict CREATE VIEW whose original readback was unavailable.
pub fn matches_strict_create_view_definition(
    native: &str,
    query: &str,
    profile: Profile,
    cancelled: &AtomicBool,
) -> bool {
    let Ok(tokens) = lex(native, profile, cancelled) else {
        return false;
    };
    let Ok((Statement::CreateView(view), false)) = native_view_statement(native, &tokens, profile)
    else {
        return false;
    };
    if view.or_replace
        || view.or_alter
        || view.temporary
        || view.materialized
        || view.if_not_exists
        || !view.columns.is_empty()
        || (profile.is_maria()
            && !view.params.is_some_and(|options| {
                options.security == Some(CreateViewSecurity::Invoker)
                    && matches!(
                        options.algorithm,
                        None | Some(CreateViewAlgorithm::Undefined)
                    )
            }))
    {
        return false;
    }
    let Ok((_, statements)) = analyse(query, profile, cancelled) else {
        return false;
    };
    let [(_, Statement::Query(draft))] = statements.as_slice() else {
        return false;
    };
    let expected = draft.to_string();
    let observed = view.query.to_string();
    if expected == observed {
        return true;
    }
    if !profile.is_maria() {
        return false;
    }
    let (Ok(expected), Ok(observed)) = (
        lex(&expected, profile, cancelled),
        lex(&observed, profile, cancelled),
    ) else {
        return false;
    };
    let mut expected = expected
        .iter()
        .filter(|item| !is_gap(&item.token))
        .map(|item| &item.token);
    observed
        .iter()
        .filter(|item| !is_gap(&item.token))
        .all(|item| {
            expected
                .next()
                .is_some_and(|token| same_native_query_token(token, &item.token))
        })
        && expected.next().is_none()
}

fn same_native_query_token(left: &Token, right: &Token) -> bool {
    if left == right {
        return true;
    }
    let (Token::Word(left), Token::Word(right)) = (left, right) else {
        return false;
    };
    let (quoted, unquoted) = if left.quote_style == Some('`') {
        (left, right)
    } else {
        (right, left)
    };
    quoted.quote_style == Some('`')
        && unquoted.quote_style.is_none()
        && unquoted.keyword == Keyword::NoKeyword
        && quoted.value == unquoted.value
}

fn native_view_statement(
    sql: &str,
    tokens: &[SourceToken],
    p: Profile,
) -> Result<(Statement, bool), Refusal> {
    let code: Vec<_> = tokens
        .iter()
        .filter(|item| !matches!(item.token, Token::Whitespace(_)))
        .collect();
    let code = if let [code @ .., terminator] = code.as_slice()
        && terminator.token == Token::SemiColon
    {
        code
    } else {
        &code
    };
    let keyword = |token: &SourceToken, key| matches!(&token.token, Token::Word(word) if word.quote_style.is_none() && word.keyword == key);
    // sqlparser leaves MariaDB's native check option unconsumed. Preserve
    // the validated trailing tokens verbatim and compare the full token stream.
    let (statement_tokens, check_option) = if p.is_maria()
        && let [head @ .., check, option] = code
        && keyword(check, Keyword::CHECK)
        && keyword(option, Keyword::OPTION)
    {
        let prefix = match head {
            [prefix @ .., with, mode]
                if keyword(with, Keyword::WITH)
                    && (keyword(mode, Keyword::LOCAL) || keyword(mode, Keyword::CASCADED)) =>
            {
                prefix
            }
            [prefix @ .., with] if keyword(with, Keyword::WITH) => prefix,
            _ => return Err(Refusal::Syntax),
        };
        (prefix, true)
    } else {
        (code, false)
    };
    let end = statement_tokens
        .last()
        .ok_or(Refusal::NoStatement)?
        .range
        .end;
    let statement = parse_one(&sql[..end], p)?;
    if !matches!(statement, Statement::CreateView(_)) {
        return Err(Refusal::Syntax);
    }
    Ok((statement, check_option))
}

/// Return only the replacement for the given byte range after validating the entire buffer.
pub fn format_range(
    sql: &str,
    range: Range<usize>,
    p: Profile,
    cancel: &AtomicBool,
) -> Result<String, Refusal> {
    let (tokens, statements) = analyse(sql, p, cancel)?;
    if range.start > range.end
        || range.end > sql.len()
        || [range.start, range.end].iter().any(|b| {
            tokens
                .iter()
                .any(|t| t.range.start < *b && *b < t.range.end)
                || sql.as_bytes().get(b.saturating_sub(1)..b.saturating_add(1)) == Some(b"\r\n")
        })
    {
        return Err(Refusal::Span);
    }
    let out = reflow(sql, &tokens, &range);
    let (new_tokens, new_statements) = analyse(&out, p, cancel)?;
    if raw_significant(sql, &tokens) != raw_significant(&out, &new_tokens)
        || statements
            .iter()
            .map(|(_, stmt)| stmt.to_string())
            .ne(new_statements.iter().map(|(_, stmt)| stmt.to_string()))
    {
        return Err(Refusal::Drift);
    }
    Ok(out[range.start..out.len() - (sql.len() - range.end)].to_owned())
}

fn reflow(sql: &str, tokens: &[SourceToken], range: &Range<usize>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut depth: u32 = 0;
    let mut last = 0;
    let mut prev_gap = false;
    // Put top-level clauses on new lines only across an existing
    // whitespace gap. Preserve raw tokens, comment terminators and adjacency.
    for item in tokens {
        let is_clause = depth == 0
            && matches!(&item.token, Token::Word(word) if word.quote_style.is_none() &&
            matches!(word.keyword, Keyword::FROM | Keyword::WHERE | Keyword::GROUP | Keyword::ORDER | Keyword::HAVING | Keyword::LIMIT | Keyword::JOIN | Keyword::VALUES));
        if is_gap(&item.token) {
            prev_gap = true;
            continue;
        }
        if prev_gap {
            if is_clause && !out.is_empty() && last >= range.start && item.range.start < range.end {
                out.push('\n');
            } else {
                out.push_str(&sql[last..item.range.start]);
            }
        }
        match item.token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
        out.push_str(&sql[item.range.clone()]);
        last = item.range.end;
        prev_gap = false;
    }
    out.push_str(&sql[last..]);
    out
}

/// Limit simultaneous background analysis across editors.
pub fn try_job<T>(work: impl FnOnce() -> T) -> Option<T> {
    use std::sync::atomic::AtomicUsize;
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    struct Permit;
    impl Drop for Permit {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::Release);
        }
    }
    let mut active = ACTIVE.load(Ordering::Acquire);
    loop {
        if active >= 2 {
            return None;
        }
        match ACTIVE.compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => break,
            Err(actual) => active = actual,
        }
    }
    let _permit = Permit;
    Some(work())
}
/// Convert a GTK character offset, including end-of-buffer, to its UTF-8 byte offset.
pub fn byte_at(sql: &str, character: usize) -> Option<usize> {
    sql.char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(sql.len()))
        .nth(character)
}
/// Convert a UTF-8 character boundary to a GTK character offset.
pub fn character_at(sql: &str, byte: usize) -> Option<usize> {
    Some(sql.get(..byte)?.chars().count())
}

/// A single unambiguous relation in the current SELECT scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
    pub catalog: Option<String>,
    pub name: String,
    pub alias: Option<String>,
}
#[derive(Debug, PartialEq, Eq, Clone)]
/// Metadata that can be resolved from the current syntactic context.
pub enum Scope {
    Local,
    Objects(Option<String>),
    Fields {
        relations: Vec<Relation>,
        dotted: bool,
        profile: Profile,
    },
}
/// Local candidates allowed at the cursor. Metadata selection is independent:
/// a projection without a binding still has the same local grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalTerms {
    Statement,
    Projection {
        first: bool,
        wildcard: bool,
    },
    Expression,
    AggregateExpression,
    Function {
        aggregates: bool,
        wildcard_argument: bool,
    },
    Clauses(Vec<&'static str>),
    None,
}

/// Exact replacement span, typed prefix and permitted metadata scope.
pub struct Completion {
    pub range: Range<usize>,
    pub prefix: String,
    pub quote: Option<char>,
    /// An empty replacement span immediately follows a complete SQL token.
    pub leading_space: bool,
    pub adjacent_word: bool,
    pub local: LocalTerms,
    pub scope: Scope,
}

fn relations(statement: &Statement, profile: Profile) -> Option<Vec<Relation>> {
    use sqlparser::ast::{ObjectNamePart, SetExpr, TableFactor};
    let Statement::Query(query) = statement else {
        return None;
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if query.with.is_some() {
        return None;
    }
    let mut found: Vec<Relation> = Vec::new();
    for factor in select.from.iter().flat_map(|item| {
        std::iter::once(&item.relation).chain(item.joins.iter().map(|join| &join.relation))
    }) {
        let TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } = factor
        else {
            return None;
        };
        let names = name
            .0
            .iter()
            .map(|part| match part {
                ObjectNamePart::Identifier(id) => {
                    Some(identifier_name(&id.value, id.quote_style, profile))
                }
                ObjectNamePart::Function(_) => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let (catalog, name) = match names.as_slice() {
            [n] => (None, n.clone()),
            [c, n] => (Some(c.clone()), n.clone()),
            _ => return None,
        };
        if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
            return None;
        }
        let alias = alias
            .as_ref()
            .map(|a| identifier_name(&a.name.value, a.name.quote_style, profile));
        let key = alias.as_ref().unwrap_or(&name);
        if found.iter().any(|r| {
            let found_key = r.alias.as_ref().unwrap_or(&r.name);
            if profile == Profile::PostgreSql {
                found_key == key
            } else {
                found_key.eq_ignore_ascii_case(key)
            }
        }) {
            return None;
        }
        found.push(Relation {
            catalog,
            name,
            alias,
        });
    }
    // ON can only reference the inputs of its own join. Previous comma
    // groups and future JOIN operands do not belong to this predicate.
    let mut start = 0;
    for item in &select.from {
        if let Some(index) = item.joins.iter().position(marker_in_join) {
            return Some(found[start..=start + index + 1].to_vec());
        }
        start += 1 + item.joins.len();
    }
    Some(found)
}

fn marker_in_join(join: &sqlparser::ast::Join) -> bool {
    use sqlparser::ast::{JoinConstraint, JoinOperator};
    match &join.join_operator {
        JoinOperator::Join(c)
        | JoinOperator::Inner(c)
        | JoinOperator::Left(c)
        | JoinOperator::LeftOuter(c)
        | JoinOperator::Right(c)
        | JoinOperator::RightOuter(c)
        | JoinOperator::FullOuter(c)
        | JoinOperator::CrossJoin(c)
        | JoinOperator::StraightJoin(c) => {
            matches!(c,JoinConstraint::On(e) if marker_operand(e))
        }
        _ => false,
    }
}

fn identifier_at(
    sql: &str,
    tokens: &[SourceToken],
    caret: usize,
) -> Option<(Range<usize>, String, Option<char>)> {
    if let Some(t) = tokens.iter().find(|t| t.range.start == caret)
        && let Token::Word(w) = &t.token
    {
        if w.quote_style.is_some() || w.keyword == Keyword::NoKeyword {
            return Some((t.range.clone(), String::new(), w.quote_style));
        }
        match w.keyword {
            // An empty expression can be inserted in front of a clause. The
            // parser later checks whether that slot exists in the full SQL.
            Keyword::FROM
            | Keyword::WHERE
            | Keyword::JOIN
            | Keyword::GROUP
            | Keyword::ORDER
            | Keyword::LIMIT
            | Keyword::HAVING
            | Keyword::ON
            | Keyword::AS
            | Keyword::UNION
            | Keyword::AND
            | Keyword::OR
            | Keyword::LEFT
            | Keyword::RIGHT
            | Keyword::INNER
            | Keyword::OUTER
            | Keyword::CROSS
            | Keyword::FULL => (),
            // At the very start of an existing operator or modifier the user
            // hasn't typed any part of it. Never replace that right-hand SQL.
            Keyword::DISTINCT
            | Keyword::ALL
            | Keyword::NOT
            | Keyword::NULL
            | Keyword::TRUE
            | Keyword::FALSE
            | Keyword::WHEN
            | Keyword::THEN
            | Keyword::ELSE
            | Keyword::CASE
            | Keyword::IN
            | Keyword::IS
            | Keyword::LIKE
            | Keyword::BETWEEN
            | Keyword::EXISTS
            | Keyword::ASC
            | Keyword::DESC
            | Keyword::BY => return None,
            kw if sqlparser::keywords::RESERVED_FOR_TABLE_ALIAS.contains(&kw)
                || sqlparser::keywords::RESERVED_FOR_COLUMN_ALIAS.contains(&kw) =>
            {
                return None;
            }
            _ => return Some((t.range.clone(), String::new(), None)),
        }
    }
    for t in tokens {
        if t.range.start < caret && caret <= t.range.end {
            match &t.token {
                Token::Word(w) => {
                    if let Some(open) = w.quote_style {
                        let close = if open == '[' { ']' } else { open };
                        let typed = &sql[t.range.start + open.len_utf8()
                            ..caret.min(t.range.end - close.len_utf8())];
                        let prefix = typed.replace(&format!("{close}{close}"), &close.to_string());
                        return Some((t.range.clone(), prefix, Some(open)));
                    }
                    return Some((t.range.clone(), sql[t.range.start..caret].into(), None));
                }
                Token::Period
                | Token::SemiColon
                | Token::Comma
                | Token::LParen
                | Token::Eq
                | Token::Gt
                | Token::Lt
                | Token::GtEq
                | Token::LtEq
                | Token::Neq
                | Token::Plus
                | Token::Minus
                | Token::Mul
                | Token::Div
                    if t.range.end == caret => {}
                token if is_gap(token) => (),
                _ => return None,
            }
        }
    }
    Some((caret..caret, String::new(), None))
}

const MARKER: &str = "sqarvo_editor_identifier";

/// Match a column reference in a supported expression, excluding aliases, cast
/// type names, function names and nested query scopes.
fn marker_operand(expr: &sqlparser::ast::Expr) -> bool {
    operand_within_depth(expr, 32)
}

fn operand_within_depth(expr: &sqlparser::ast::Expr, remaining: u8) -> bool {
    use sqlparser::ast::{Expr, FunctionArg, FunctionArgExpr, FunctionArguments};
    let Some(depth) = remaining.checked_sub(1) else {
        return false;
    };
    let contains = |e: &sqlparser::ast::Expr| operand_within_depth(e, depth);
    match expr {
        Expr::Identifier(id) => id.value == MARKER,
        Expr::CompoundIdentifier(ids) => ids.len() == 2 && ids[1].value == MARKER,
        Expr::Nested(inner)
        | Expr::UnaryOp { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner) => contains(inner),
        Expr::BinaryOp { left, right, .. } => contains(left) || contains(right),
        Expr::Between {
            expr, low, high, ..
        } => contains(expr) || contains(low) || contains(high),
        Expr::Like { expr, pattern, .. } => contains(expr) || contains(pattern),
        Expr::Function(f) => {
            matches!(&f.args, FunctionArguments::List(args) if args.args.iter().any(|arg| {
                matches!(arg,FunctionArg::Unnamed(FunctionArgExpr::Expr(inner)) if contains(inner))
            }))
        }
        _ => false,
    }
}

fn function_name_terms(expr: &sqlparser::ast::Expr, aggregates: bool) -> Option<LocalTerms> {
    use sqlparser::ast::{Expr, FunctionArg, FunctionArgExpr, FunctionArguments, ObjectNamePart};
    let Expr::Function(function) = expr else {
        return None;
    };
    if !matches!(function.name.0.as_slice(),[ObjectNamePart::Identifier(id)] if id.value==MARKER) {
        return None;
    }
    let wildcard_argument = matches!(&function.args,FunctionArguments::List(args) if args.args.iter().any(|arg| matches!(arg,FunctionArg::Unnamed(FunctionArgExpr::Wildcard))));
    Some(LocalTerms::Function {
        aggregates,
        wildcard_argument,
    })
}

fn operand_terms(statement: &Statement, first: bool, profile: Profile) -> LocalTerms {
    use sqlparser::ast::{Expr, GroupByExpr, OrderByKind, SelectItem, SetExpr};
    let Statement::Query(q) = statement else {
        return LocalTerms::None;
    };
    let SetExpr::Select(select) = q.body.as_ref() else {
        return LocalTerms::None;
    };
    for (index, item) in select.projection.iter().enumerate() {
        let expr = match item {
            SelectItem::UnnamedExpr(Expr::Identifier(id)) if id.value == MARKER => {
                return LocalTerms::Projection {
                    first,
                    wildcard: index == 0 || !profile.is_maria(),
                };
            }
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => continue,
        };
        if let Some(terms) = function_name_terms(expr, true) {
            return terms;
        }
        if marker_operand(expr) {
            return if matches!(expr, Expr::Identifier(_)) {
                LocalTerms::AggregateExpression
            } else {
                LocalTerms::Expression
            };
        }
    }
    for (expr, aggregates) in [
        (select.selection.as_ref(), false),
        (select.having.as_ref(), true),
    ] {
        if let Some(terms) = expr.and_then(|e| function_name_terms(e, aggregates)) {
            return terms;
        }
    }
    if let Some(order) = q.order_by.as_ref()
        && let OrderByKind::Expressions(items) = &order.kind
        && let Some(terms) = items
            .iter()
            .find_map(|x| function_name_terms(&x.expr, true))
    {
        return terms;
    }
    let in_join = select
        .from
        .iter()
        .flat_map(|f| &f.joins)
        .any(marker_in_join);
    if select.having.as_ref().is_some_and(marker_operand)
        || q.order_by.as_ref().is_some_and(|order| matches!(&order.kind, OrderByKind::Expressions(xs) if xs.iter().any(|e| marker_operand(&e.expr)))) {
        return LocalTerms::AggregateExpression;
    }
    if select.selection.as_ref().is_some_and(marker_operand)
        || in_join
        || matches!(&select.group_by, GroupByExpr::Expressions(xs,_) if xs.iter().any(marker_operand))
    {
        return LocalTerms::Expression;
    }
    LocalTerms::None
}

fn statement_bounds(
    tokens: &[SourceToken],
    range: &Range<usize>,
    buffer_len: usize,
) -> Range<usize> {
    let start = tokens
        .iter()
        .filter(|t| t.range.end <= range.start && t.token == Token::SemiColon)
        .map(|t| t.range.end)
        .next_back()
        .unwrap_or(0);
    let end = tokens
        .iter()
        .find(|t| t.range.start >= range.end && t.token == Token::SemiColon)
        .map_or(buffer_len, |t| t.range.start);
    start..end
}

fn identifier_name(value: &str, quote: Option<char>, profile: Profile) -> String {
    if profile == Profile::PostgreSql && quote.is_none() {
        value.to_ascii_lowercase()
    } else {
        value.to_owned()
    }
}

fn dotted_qualifier(sql: &str, before: &[&SourceToken], profile: Profile) -> Option<String> {
    let t = before.iter().rev().nth(1)?;
    let Token::Word(w) = &t.token else {
        return None;
    };
    if let Some(open) = w.quote_style {
        let close = if open == '[' { ']' } else { open };
        let raw = &sql[t.range.start + open.len_utf8()..t.range.end - close.len_utf8()];
        return Some(raw.replace(&format!("{close}{close}"), &close.to_string()));
    }
    Some(identifier_name(&w.value, None, profile))
}

fn clause_continuations(prefix: &str, head: &str, tail: &str, p: Profile) -> Vec<&'static str> {
    let prefix = prefix.to_ascii_uppercase();
    [
        ("FROM", "sqarvo_editor_identifier"),
        ("JOIN", "sqarvo_editor_identifier ON 1=1"),
        ("WHERE", "1=1"),
        ("GROUP BY", "1"),
        ("ORDER BY", "1"),
        ("LIMIT", "1"),
    ]
    .into_iter()
    .filter(|(keyword, rest)| {
        keyword.starts_with(&prefix)
            && parse_one(&format!("{head}{keyword} {rest} {tail}"), p).is_ok()
    })
    .map(|(keyword, _)| keyword)
    .collect()
}

fn flat_select(tokens: &[SourceToken], range: Range<usize>) -> bool {
    // Compound bodies span semicolons, and session-mode changes invalidate
    // later inference. Neither is safely analyzed as an independent SELECT.
    let mut selects = 0;
    for t in tokens {
        if let Token::Word(w) = &t.token {
            if w.value.eq_ignore_ascii_case(MARKER)
                || w.quote_style.is_none()
                    && matches!(
                        w.keyword,
                        Keyword::DELIMITER
                            | Keyword::PROCEDURE
                            | Keyword::TRIGGER
                            | Keyword::DECLARE
                            | Keyword::BEGIN
                            | Keyword::SET
                    )
            {
                return false;
            }
            if range.contains(&t.range.start) && w.keyword == Keyword::SELECT {
                selects += 1;
            }
        }
    }
    selects == 1
}

fn field_scope(
    mut tables: Vec<Relation>,
    dotted: bool,
    qualifier: Option<&str>,
    profile: Profile,
) -> Scope {
    if dotted {
        let Some(q) = qualifier else {
            return Scope::Local;
        };
        tables.retain(|r| {
            let alias = r.alias.as_ref().unwrap_or(&r.name);
            alias == q || (profile == Profile::SQLite && alias.eq_ignore_ascii_case(q))
        });
    }
    if tables.is_empty() {
        Scope::Local
    } else {
        Scope::Fields {
            relations: tables,
            dotted,
            profile,
        }
    }
}

fn fallback_terms(start: bool, identifier_only: bool, prior: Option<&str>) -> LocalTerms {
    if identifier_only {
        return LocalTerms::None;
    }
    if start {
        return LocalTerms::Statement;
    }
    match prior {
        Some("SELECT" | "HAVING") => LocalTerms::AggregateExpression,
        Some("WHERE" | "ON") => LocalTerms::Expression,
        _ => LocalTerms::None,
    }
}

/// Inspect only a single flat SELECT scope. Complete the missing identifier
/// temporarily for parser validation, without changing the editor buffer.
pub fn completion(
    sql: &str,
    cursor: usize,
    explicit: bool,
    p: Profile,
    cancel: &AtomicBool,
) -> Option<Completion> {
    let tokens = lex(sql, p, cancel).ok()?;
    let caret = byte_at(sql, cursor)?;
    let (mut range, mut prefix, quote) = identifier_at(sql, &tokens, caret)?;
    let immediate_relation = p.supports_immediate_from_completion();
    let after_from = immediate_relation
        && range.end == caret
        && quote.is_none()
        && prefix.eq_ignore_ascii_case("FROM")
        && sql[caret..]
            .trim_start()
            .chars()
            .next()
            .is_none_or(|ch| ch == ';');
    if after_from {
        range = caret..caret;
        prefix.clear();
    }
    let Range { start, end } = statement_bounds(&tokens, &range, sql.len());
    let before = tokens
        .iter()
        .filter(|t| {
            t.range.start >= start
                && t.range.end <= range.start
                && !matches!(t.token, Token::Whitespace(_))
        })
        .collect::<Vec<_>>();
    let word = |t: &&SourceToken| match &t.token {
        Token::Word(w) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    };
    let dotted = before.last().is_some_and(|t| t.token == Token::Period);
    let qualifier = dotted.then(|| dotted_qualifier(sql, &before, p)).flatten();
    let clause = before
        .iter()
        .rev()
        .nth(if dotted { 2 } else { 0 })
        .and_then(word);
    let context = matches!(
        clause.as_deref(),
        Some("FROM" | "JOIN" | "SELECT" | "WHERE" | "BY" | "ON")
    );
    let after_wildcard = immediate_relation
        && prefix.is_empty()
        && quote.is_none()
        && before.last().is_some_and(|t| t.token == Token::Mul);
    if !explicit
        && prefix.chars().count() < 2
        && !(prefix.is_empty() && (context || dotted || after_wildcard))
    {
        return None;
    }
    let mut result = Completion {
        range: range.clone(),
        prefix,
        quote,
        leading_space: after_from,
        adjacent_word: sql[range.end..].starts_with(|ch: char| ch == '_' || ch.is_alphanumeric()),
        local: fallback_terms(
            before.is_empty(),
            quote.is_some() || dotted,
            clause.as_deref(),
        ),
        scope: Scope::Local,
    };
    if tokens
        .iter()
        .filter(|t| t.token == Token::SemiColon)
        .count()
        > MAX_STATEMENTS
    {
        return None;
    }
    if !flat_select(&tokens, start..end) {
        return Some(result);
    }
    let head = &sql[start..range.start];
    let tail = &sql[range.end..end];
    if after_wildcard
        && parse_one(&format!("{head} FROM {MARKER} {tail}"), p)
            .ok()
            .and_then(|statement| relations(&statement, p))
            .is_some_and(|tables| tables.iter().any(|relation| relation.name == MARKER))
    {
        result.local = LocalTerms::Clauses(vec!["FROM"]);
        result.leading_space = head.ends_with('*');
        return Some(result);
    }
    Some(refine_select_completion(
        result,
        head,
        tail,
        p,
        dotted,
        qualifier.as_deref(),
        clause.as_deref(),
    ))
}

fn refine_select_completion(
    mut result: Completion,
    head: &str,
    tail: &str,
    p: Profile,
    dotted: bool,
    qualifier: Option<&str>,
    clause: Option<&str>,
) -> Completion {
    let separator = if result.leading_space { " " } else { "" };
    let patched = format!("{head}{separator}{MARKER} {tail}");
    let Ok(statement) = parse_one(&patched, p) else {
        return result;
    };
    let terms = operand_terms(&statement, clause == Some("SELECT"), p);
    // The AST identifies the syntactic role of the missing name. Even when an
    // alias is ambiguous the surrounding local grammar remains usable.
    if !dotted && result.quote.is_none() {
        result.local = terms.clone();
    }
    let Some(tables) = relations(&statement, p) else {
        return result;
    };
    if let Some(target) = tables.iter().find(|r| r.name == MARKER) {
        result.scope = Scope::Objects(target.catalog.clone());
        result.local = LocalTerms::None;
    } else if matches!(
        terms,
        LocalTerms::Projection { .. } | LocalTerms::Expression | LocalTerms::AggregateExpression
    ) {
        result.scope = field_scope(tables, dotted, qualifier, p);
    } else if terms == LocalTerms::None
        && !dotted
        && result.quote.is_none()
        && !result.prefix.is_empty()
        && clause != Some("AS")
    {
        // Validate clause continuations against the suffix too, so an existing
        // WHERE/ORDER BY cannot silently become a second copy of that clause.
        let clauses = clause_continuations(&result.prefix, head, tail, p);
        if !clauses.is_empty() {
            result.local = LocalTerms::Clauses(clauses);
        }
    }
    result
}

/// Preserve ordinary identifiers, quoting punctuation, reserved words and embedded delimiters.
pub fn identifier_sql(name: &str, profile: Profile) -> String {
    if (profile != Profile::PostgreSql
        || name.is_ascii() && !name.bytes().any(|b| b.is_ascii_uppercase()))
        && name
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
        && sqlparser::keywords::ALL_KEYWORDS
            .binary_search(&name.to_ascii_uppercase().as_str())
            .is_err()
    {
        return name.to_owned();
    }
    let (open, close) = match profile {
        Profile::SqlServer => ('[', ']'),
        profile if profile.is_maria() => ('`', '`'),
        _ => ('"', '"'),
    };
    format!(
        "{open}{}{close}",
        name.replace(close, &format!("{close}{close}"))
    )
}

/// Insert a metadata identifier in the quoting convention the user was editing.
/// Ordinary unquoted names follow the driver convention for reserved words.
pub fn completion_identifier(name: &str, profile: Profile, quote: Option<char>) -> String {
    let Some(open) = quote else {
        return identifier_sql(name, profile);
    };
    let close = if open == '[' { ']' } else { open };
    // SQLite bracket identifiers cannot escape a closing bracket. Its standard
    // double quote syntax still represents that metadata name exactly.
    if profile != Profile::SqlServer && open == '[' && name.contains(']') {
        return identifier_sql(name, profile);
    }
    format!(
        "{open}{}{close}",
        name.replace(close, &format!("{close}{close}"))
    )
}
