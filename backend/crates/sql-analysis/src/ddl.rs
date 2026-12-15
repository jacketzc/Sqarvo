//! Display-only layout. Never serialize an AST or rewrite a literal, identifier or comment.
use super::{MAX_BYTES, Profile, Refusal, Token, is_gap, lex, raw_significant};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Columns,
    Expression,
    Query,
    Block,
    Branch,
    Case,
}

fn comparison(word: &str) -> bool {
    matches!(word, "=" | "<>" | "!=" | "<=" | ">=" | "<" | ">")
}

fn clause(word: &str, prev: &str, next: &str) -> bool {
    match word {
        "SELECT" | "FROM" | "WHERE" | "HAVING" | "LIMIT" | "UNION" | "VALUES" | "OFFSET" => true,
        "GROUP" | "ORDER" => next == "BY",
        "LEFT" | "RIGHT" | "INNER" | "CROSS" | "FULL" => matches!(next, "JOIN" | "OUTER"),
        "JOIN" => !matches!(
            prev,
            "LEFT" | "RIGHT" | "INNER" | "CROSS" | "FULL" | "OUTER"
        ),
        _ => false,
    }
}

struct Layout<'a> {
    kind: &'a str,
    columns: bool,
    header: bool,
    scopes: Vec<Scope>,
    indent: usize,
    newline: bool,
}

struct Spacing {
    line_indent: Option<usize>,
    space: bool,
}

impl Layout<'_> {
    fn starts_body(&self, prev: &str, word: &str) -> bool {
        if self.kind == "TRIGGER" && matches!(prev, "BEFORE" | "AFTER" | "OF" | "OR") {
            return false;
        }
        match word {
            "SET" => prev != "CHARACTER",
            "RETURN" | "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "CALL" | "SIGNAL" | "WITH" => {
                true
            }
            _ => false,
        }
    }

    // A closing delimiter belongs to the enclosing line. Opening delimiters
    // affect indentation starting at the following token.
    fn advance(&mut self, prev: &str, w: &str, next: &str) -> Result<Spacing, Refusal> {
        let top = self.scopes.last().copied();
        let open_columns = self.columns && w == "(";
        let mut extra = 0;
        let mut open = None;
        let mut close = None;
        if w == ")" {
            close = Some(match top {
                Some(scope @ (Scope::Columns | Scope::Query | Scope::Expression)) => scope,
                _ => return Err(Refusal::Syntax),
            });
        } else if w == "(" {
            open = Some(if open_columns {
                self.columns = false;
                Scope::Columns
            } else if matches!(next, "SELECT" | "WITH") {
                Scope::Query
            } else {
                Scope::Expression
            });
        } else if top == Some(Scope::Columns) {
            self.newline |= prev == ",";
        } else if top == Some(Scope::Expression) {
            // MariaDB wraps joined tables in parentheses in SHOW CREATE VIEW.
            if self.kind == "VIEW"
                && (w == "JOIN" || matches!(next, "JOIN" | "OUTER"))
                && clause(w, prev, next)
            {
                self.newline = true;
                extra = 1;
            }
        } else if w == "CASE" && prev != "END" {
            open = Some(Scope::Case);
        } else if top == Some(Scope::Case) {
            self.newline |= matches!(w, "WHEN" | "ELSE");
            if w == "END" {
                close = top;
            }
        } else if w == "BEGIN" {
            self.header = false;
            self.newline = true;
            open = Some(Scope::Block);
        } else if w == "END" && matches!(top, Some(Scope::Block | Scope::Branch)) {
            close = top;
        } else if matches!(w, "ELSE" | "ELSEIF") && top == Some(Scope::Branch) {
            close = top;
            if w == "ELSE" {
                open = Some(Scope::Branch);
            }
        } else if w == "THEN" && matches!(top, Some(Scope::Block | Scope::Branch)) {
            open = Some(Scope::Branch);
        } else if self.header && top.is_none() && self.starts_body(prev, w) {
            self.header = false;
            self.indent = 1;
            self.newline = true;
        } else if self.header {
            self.newline |= matches!(w, "BEFORE" | "AFTER" | "INSTEAD" | "RETURNS" | "WHEN")
                || (w == "FOR" && next == "EACH");
        } else {
            self.newline |= clause(w, prev, next) || (w == "WITH" && prev == "AS");
            if prev == "," {
                self.newline = true;
                extra = 1;
            }
        }

        if let Some(scope) = close {
            self.scopes.pop();
            if scope != Scope::Expression {
                self.indent -= 1;
                self.newline = true;
            }
        }
        let spacing = Spacing {
            line_indent: self.newline.then_some(self.indent + extra),
            space: open_columns
                || prev == ","
                || comparison(w)
                || comparison(prev)
                || (matches!(w, "*" | "/" | "%") && !matches!(prev, "." | "("))
                || (matches!(prev, "*" | "/" | "%") && !matches!(w, ")" | "," | ";")),
        };
        self.newline = w == ";";
        if let Some(scope) = open {
            self.scopes.push(scope);
            if scope != Scope::Expression {
                self.indent += 1;
                self.newline = true;
            }
        }
        Ok(spacing)
    }
}

/// Lay out native object definitions for read-only display. On refusal the caller
/// should display the untouched source. The original remains the copy/export value.
pub fn format_ddl_for_display(sql: &str, profile: Profile) -> Result<String, Refusal> {
    let cancel = AtomicBool::new(false);
    let tokens = lex(sql, profile, &cancel)?;
    let items: Vec<_> = tokens.iter().filter(|t| !is_gap(&t.token)).collect();
    let words: Vec<_> = items
        .iter()
        .map(|t| sql[t.range.clone()].to_ascii_uppercase())
        .collect();
    let word = |i| words.get(i).map_or("", String::as_str);
    let kind = words
        .iter()
        .map(String::as_str)
        .find(|w| matches!(*w, "TABLE" | "VIEW" | "TRIGGER" | "PROCEDURE" | "FUNCTION"))
        .ok_or(Refusal::NoStatement)?;
    let mut layout = Layout {
        kind,
        columns: kind == "TABLE",
        header: matches!(kind, "FUNCTION" | "PROCEDURE" | "TRIGGER"),
        scopes: Vec::new(),
        indent: 0,
        newline: false,
    };
    let mut out = String::with_capacity(sql.len());
    let mut end = 0;
    let mut prev = "";

    for (i, item) in items.iter().enumerate() {
        let raw = &sql[item.range.clone()];
        let gap = &sql[end..item.range.start];
        let w = word(i);
        let next = word(i + 1);
        let indent = layout.indent;
        let spacing = layout.advance(prev, w, next)?;
        if !out.is_empty() {
            if spacing.line_indent.is_some() || gap.contains('\n') || out.ends_with('\n') {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                for _ in 0..spacing.line_indent.unwrap_or(indent) {
                    out.push_str("    ");
                }
            } else if spacing.space || !gap.is_empty() {
                out.push(' ');
            }
        }
        out.push_str(raw);
        if out.len() > MAX_BYTES || layout.scopes.len() > 64 {
            return Err(Refusal::Size);
        }
        end = item.range.end;
        if !matches!(item.token, Token::Whitespace(_)) {
            prev = w;
        }
    }
    if !layout.scopes.is_empty() {
        return Err(Refusal::Syntax);
    }
    let check = lex(&out, profile, &cancel)?;
    if raw_significant(sql, &tokens) != raw_significant(&out, &check) {
        return Err(Refusal::Drift);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_keep_expression_commas_and_literals() {
        let src = "CREATE TABLE \"订单\"(id INTEGER,amount DECIMAL(10,2),label TEXT DEFAULT 'A, B (x)',PRIMARY KEY(id,label))";
        assert_eq!(
            format_ddl_for_display(src, Profile::SQLite).as_deref(),
            Ok(
                "CREATE TABLE \"订单\" (\n    id INTEGER,\n    amount DECIMAL(10, 2),\n    label TEXT DEFAULT 'A, B (x)',\n    PRIMARY KEY(id, label)\n)"
            )
        );
    }

    #[test]
    fn nested_view_and_comments() {
        let src = "CREATE VIEW v AS SELECT id,name FROM (SELECT * FROM t WHERE id>3) q -- FROM x\nWHERE name='FROM ; END'";
        let expected = "CREATE VIEW v AS\nSELECT id,\n    name\nFROM (\n    SELECT *\n    FROM t\n    WHERE id > 3\n) q -- FROM x\nWHERE name = 'FROM ; END'";
        for sql in [src, expected] {
            assert_eq!(
                format_ddl_for_display(sql, Profile::SQLite).as_deref(),
                Ok(expected)
            );
        }
    }

    #[test]
    fn routines_have_indented_bodies() {
        for (src, expected) in [
            (
                "CREATE FUNCTION f() RETURNS INT RETURN 29",
                "CREATE FUNCTION f()\nRETURNS INT\n    RETURN 29",
            ),
            (
                "CREATE TRIGGER t AFTER UPDATE ON x FOR EACH ROW SET NEW.id=1",
                "CREATE TRIGGER t\nAFTER UPDATE ON x\nFOR EACH ROW\n    SET NEW.id = 1",
            ),
            (
                "CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT CASE WHEN NEW.id>1 THEN 1 ELSE 0 END; END",
                "CREATE TRIGGER t\nAFTER INSERT ON x\nBEGIN\n    SELECT CASE\n        WHEN NEW.id > 1 THEN 1\n        ELSE 0\n    END;\nEND",
            ),
            (
                "CREATE PROCEDURE p() BEGIN IF x=1 THEN SELECT 1; ELSE SELECT 2; END IF; END",
                "CREATE PROCEDURE p()\nBEGIN\n    IF x = 1 THEN\n        SELECT 1;\n    ELSE\n        SELECT 2;\n    END IF;\nEND",
            ),
        ] {
            assert_eq!(
                format_ddl_for_display(src, Profile::MariaUnknown).as_deref(),
                Ok(expected)
            );
        }
    }

    #[test]
    fn ambiguous_and_incomplete_text_is_refused() {
        assert_eq!(
            format_ddl_for_display("CREATE TABLE x(id int", Profile::SQLite),
            Err(Refusal::Syntax)
        );
        assert_eq!(
            format_ddl_for_display("CREATE VIEW v AS SELECT \"x\"", Profile::MariaUnknown),
            Err(Refusal::Dialect)
        );
    }
}
