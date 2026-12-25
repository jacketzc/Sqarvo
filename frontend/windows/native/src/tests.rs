use super::*;
use serde_json::{Value, json};

const SENTINEL: SqlRange = SqlRange {
    start: usize::MAX,
    length: usize::MAX,
};

fn statement(sql: &str, p: u32, caret: usize) -> Result<SqlRange, i32> {
    let mut result = SENTINEL;
    // SAFETY: sql is borrowed for the call and result is a separate aligned slot.
    let code =
        unsafe { sqarvo_sql_current_statement(sql.as_ptr(), sql.len(), p, caret, &mut result) };
    if code == OK {
        Ok(result)
    } else {
        assert_eq!(result, SENTINEL);
        Err(code)
    }
}

#[test]
fn statement_keeps_terminator_and_original_utf16_offsets() {
    let prefix = "SELECT '前😀';\r\n-- ;\n";
    let target = "SELECT 'e\u{301};😀';";
    let sql = format!("{prefix}{target}\r\nSELECT 2");
    let start = prefix.encode_utf16().count();
    let length = target.encode_utf16().count();
    for caret in [start, start + length - 1] {
        assert_eq!(statement(&sql, 1, caret), Ok(SqlRange { start, length }));
    }
    assert_eq!(statement(&sql, 1, start + length), Err(NO_STATEMENT));
    let batch = "SELECT N'文'\nGO 2\nSELECT 3";
    assert_eq!(statement(batch, 3, 12), Err(NO_STATEMENT));
    assert_eq!(
        statement(batch, 3, 17),
        Ok(SqlRange {
            start: 17,
            length: 8
        })
    );
}

#[test]
fn no_execution_range_on_refusal() {
    for (sql, profile, caret, code) in [
        ("SELECT 1", 5, 0, DIALECT),
        ("SELECT 1", 99, 0, INVALID),
        ("SELECT 1", 1, usize::MAX, INVALID_CARET),
        ("SELECT '😀'", 1, 9, INVALID_CARET),
        ("SELECT 1; SELECT '", 1, 0, SYNTAX),
        ("SELECT 1; BEGIN;", 1, 0, COMPOUND),
        ("-- comment", 1, 0, NO_STATEMENT),
    ] {
        assert_eq!(statement(sql, profile, caret), Err(code));
    }
    assert_eq!(
        statement(&"中".repeat(MAX_BYTES / 3 + 1), 1, 0),
        Err(TOO_LARGE)
    );
    assert_eq!(statement(&"SELECT 1;".repeat(129), 1, 0), Err(TOO_LARGE));
}

#[test]
fn dialect_ids_and_observed_modes() {
    for (driver, id) in [
        ("ansi", 0),
        ("sqlite", 1),
        ("postgresql", 2),
        ("sqlserver", 3),
        ("mariadb", 5),
        ("mysql", 5),
    ] {
        assert_eq!(analysis::driver_profile(driver), Ok(id));
    }
    assert_eq!(analysis::driver_profile("other"), Err(DIALECT));
    for (mode, id) in [
        ("", 4),
        ("ANSI_QUOTES", 6),
        ("NO_BACKSLASH_ESCAPES", 7),
        ("ANSI_QUOTES,NO_BACKSLASH_ESCAPES", 8),
    ] {
        assert_eq!(analysis::maria_profile(mode), Ok(id));
        assert_eq!(
            profile(id).unwrap(),
            sqarvo_sql_analysis::Profile::from_maria_mode(mode).unwrap()
        );
    }
    assert_eq!(analysis::maria_profile("ORACLE"), Err(DIALECT));
    let sql = "SELECT '\\' AS slash, ';' AS semi;";
    assert!(statement(sql, 7, 0).is_ok());
    assert!(statement(sql, 4, 0).is_err());
}

/// Size, retry short, then fill, checking that no partial copy occurs.
fn output(call: impl Fn(*mut u8, usize, *mut usize) -> i32) -> String {
    let mut n = usize::MAX;
    assert_eq!(call(ptr::null_mut(), 0, &mut n), SHORT_BUFFER);
    assert!((1..=MAX_OUTPUT).contains(&n));
    let mut bytes = vec![0xcc; n + 1];
    assert_eq!(call(bytes.as_mut_ptr(), n - 1, &mut n), SHORT_BUFFER);
    assert!(bytes.iter().all(|&b| b == 0xcc));
    assert_eq!(call(bytes.as_mut_ptr(), n, &mut n), OK);
    assert_eq!(bytes.pop(), Some(0xcc));
    assert_eq!(bytes.len(), n);
    String::from_utf8(bytes).unwrap()
}

fn complete(marker: &str) -> Value {
    let caret = marker.split_once('|').unwrap().0.encode_utf16().count();
    let sql = marker.replace('|', "");
    // SAFETY: output() supplies disjoint buffers and their actual capacities.
    let json = output(|out, cap, n| unsafe {
        sqarvo_sql_completion(sql.as_ptr(), sql.len(), 2, caret, 1, out, cap, n)
    });
    serde_json::from_str(&json).unwrap()
}

#[test]
fn postgres_completion_preserves_case_and_binding() {
    for (sql, catalog) in [
        ("SELECT * FROM Sales.|", "sales"),
        (r#"SELECT * FROM "Sales".|"#, "Sales"),
    ] {
        assert_eq!(
            complete(sql)["scope"],
            json!({"kind":"objects","catalog":catalog})
        );
    }
    let fields = complete(
        r#"SELECT "Items".| FROM "Sales"."Orders" "Items" JOIN sales.orders items ON true"#,
    );
    assert_eq!(
        fields["scope"],
        json!({"kind":"fields","profile":2,"dotted":true,
        "relations":[{"catalog":"Sales","name":"Orders","alias":"Items"}]})
    );
    assert_eq!(fields["local"], json!({"kind":"none"}));
}

#[test]
fn completion_uses_utf16_and_preserves_insertion_rules() {
    let c = complete("SELECT '😀';\r\nSELECT \"名😀|字\" FROM t");
    assert_eq!(c["start"], "SELECT '😀';\r\nSELECT ".encode_utf16().count());
    assert_eq!(c["length"], 6);
    assert_eq!(c["quote"], 34);
    assert_eq!(c["prefix"], "名😀");
    let wildcard = complete("SELECT *|");
    assert_eq!(
        wildcard["local"],
        json!({"kind":"clauses","items":["FROM"]})
    );
    assert_eq!(wildcard["leadingSpace"], true);
    assert_eq!(complete("SELECT |FROM t")["adjacentWord"], true);
    assert_eq!(
        complete("SELECT di| FROM t")["local"],
        json!({"kind":"projection","first":true,"wildcard":true})
    );
    assert_eq!(
        analysis::identifier("x]y", profile(3).unwrap(), 91).unwrap(),
        "[x]]y]"
    );
    assert_eq!(
        analysis::identifier("x]y", profile(1).unwrap(), 91).unwrap(),
        "\"x]y\""
    );
    assert_eq!(
        analysis::identifier("Mixed", profile(2).unwrap(), 0).unwrap(),
        "\"Mixed\""
    );
    assert_eq!(
        analysis::identifier("foo", profile(1).unwrap(), 1),
        Err(INVALID)
    );
}

#[test]
fn ddl_matches_shared_algorithm_and_preserves_source_on_refusal() {
    for (sql, p) in [
        (
            "CREATE TABLE \"订单😀\"(id INTEGER,label TEXT DEFAULT '한, 日')",
            1,
        ),
        (
            "CREATE VIEW v AS SELECT id,name FROM (SELECT * FROM t WHERE id>3) q -- FROM x\nWHERE name='FROM ; END'",
            2,
        ),
        (
            "CREATE TRIGGER t AFTER UPDATE ON x FOR EACH ROW SET NEW.id=1",
            5,
        ),
        (
            "CREATE PROCEDURE p() BEGIN IF x=1 THEN SELECT 1; ELSE SELECT 2; END IF; END",
            4,
        ),
    ] {
        // SAFETY: output() supplies disjoint buffers and their actual capacities.
        let actual = output(|buf, cap, n| unsafe {
            sqarvo_sql_format_ddl(sql.as_ptr(), sql.len(), p, buf, cap, n)
        });
        assert_eq!(
            actual,
            format_ddl_for_display(sql, profile(p).unwrap()).unwrap()
        );
        assert!(actual.contains('\n'));
    }
    for (sql, code) in [
        ("CREATE TABLE x(id int".to_owned(), REFUSED),
        ("x".repeat(MAX_BYTES + 1), TOO_LARGE),
    ] {
        let original = sql.clone();
        let mut buf = [42; 64];
        let mut n = 99;
        // SAFETY: separate live storage for source, output and length.
        let status = unsafe {
            sqarvo_sql_format_ddl(
                sql.as_ptr(),
                sql.len(),
                1,
                buf.as_mut_ptr(),
                buf.len(),
                &mut n,
            )
        };
        assert_eq!(status, code);
        assert_eq!(sql, original);
        assert_eq!((buf, n), ([42; 64], 99));
    }
}

#[test]
fn invalid_inputs_never_publish_partial_outputs() {
    let mut n = 99;
    let mut range = SENTINEL;
    // SAFETY: invalid pointers are null or deliberately misaligned for validation
    // before any access. All readable ranges are backed by the supplied slices.
    unsafe {
        for bad in [&b"A\xc0\xaf"[..], b"A\xed\xa0\x80", b"A\xf0\x9f"] {
            assert_eq!(
                sqarvo_sql_convert_offset(bad.as_ptr(), bad.len(), 0, 1, 0, &mut n),
                INVALID
            );
            assert_eq!(
                sqarvo_sql_current_statement(bad.as_ptr(), bad.len(), 1, 0, &mut range),
                INVALID
            );
        }
        let sql = "s";
        for (caret, explicit, code) in [
            (1, 0, NO_COMPLETION),
            (1, 2, INVALID),
            (2, 1, INVALID_CARET),
        ] {
            assert_eq!(
                sqarvo_sql_completion(
                    sql.as_ptr(),
                    1,
                    1,
                    caret,
                    explicit,
                    ptr::null_mut(),
                    0,
                    &mut n
                ),
                code
            );
        }
        assert_eq!(
            sqarvo_sql_format_ddl(ptr::null(), 0, 1, ptr::null_mut(), 1, &mut n),
            INVALID
        );
        assert_eq!(
            sqarvo_sql_convert_offset(ptr::null(), 1, 0, 1, 0, &mut n),
            INVALID
        );
        assert_eq!(
            sqarvo_sql_convert_offset(ptr::null(), 0, 0, 1, 0, ptr::null_mut()),
            INVALID
        );
        let unaligned = ptr::addr_of_mut!(range).byte_add(1);
        assert_eq!(
            sqarvo_sql_current_statement(ptr::null(), 0, 1, 0, unaligned),
            INVALID
        );
    }
    assert_eq!((n, range), (99, SENTINEL));
}

#[test]
fn exact_input_limit_and_scalar_boundaries() {
    let text = "😀".repeat(MAX_BYTES / 4);
    let mut result = 0;
    // SAFETY: text is live, and result is a separate, aligned slot.
    unsafe {
        assert_eq!(
            sqarvo_sql_convert_offset(text.as_ptr(), text.len(), 0, 1, MAX_BYTES, &mut result),
            OK
        );
        assert_eq!(result, MAX_BYTES / 2);
        for (from, to, offset) in [
            (0, 0, 1),
            (1, 2, 1),
            (2, 1, usize::MAX),
            (3, 0, 0),
            (0, 3, 0),
        ] {
            assert_eq!(
                sqarvo_sql_convert_offset(text.as_ptr(), text.len(), from, to, offset, &mut result),
                INVALID
            );
            assert_eq!(result, MAX_BYTES / 2);
        }
    }
}

#[test]
fn independent_callers_can_reuse_their_own_buffers() {
    std::thread::scope(|threads| {
        for name in ["Sales", "销售", "x😀", "a\"b"] {
            threads.spawn(move || {
                let mut buffer = [0; 64];
                let mut n = 0;
                for _ in 0..32 {
                    // SAFETY: the immutable input and both thread-local outputs
                    // remain separate and live until the call returns.
                    let code = unsafe {
                        sqarvo_sql_completion_identifier(
                            name.as_ptr(),
                            name.len(),
                            2,
                            34,
                            buffer.as_mut_ptr(),
                            buffer.len(),
                            &mut n,
                        )
                    };
                    assert_eq!(code, OK);
                    assert_eq!(
                        &buffer[..n],
                        format!("\"{}\"", name.replace('"', "\"\"")).as_bytes()
                    );
                }
            });
        }
    });
}

#[test]
fn panic_is_contained_and_subsequent_calls_work() {
    let mut n = 42;
    // SAFETY: null with zero length is valid for input, and n is writable.
    let code = unsafe { value_call(ptr::null(), 0, &mut n, |_| panic!("synthetic panic")) };
    assert_eq!((code, n), (PANIC, 42));
    assert!(statement("SELECT 1", 1, 0).is_ok());
}
