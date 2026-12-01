use sqarvo_sql_analysis::*;
use std::sync::atomic::AtomicBool;

static LIVE: AtomicBool = AtomicBool::new(false);
#[test]
fn ranges_and_unfinished_relations() {
    for (sql, needle, expected) in [
        (
            "SELECT 客.金 FROM 账单 AS 客",
            "客.金",
            Scope::Fields {
                relations: vec![Relation {
                    catalog: None,
                    name: "账单".into(),
                    alias: Some("客".into()),
                }],
                dotted: true,
                profile: Profile::SQLite,
            },
        ),
        (
            "SELECT * FROM main.",
            "main.",
            Scope::Objects(Some("main".into())),
        ),
        ("SELECT * FROM ", "FROM ", Scope::Objects(None)),
        ("SELECT a. FROM foo a JOIN bar a ON 1=1", "a.", Scope::Local),
        (
            "WITH a AS (SELECT * FROM x) SELECT a. FROM a",
            "a.",
            Scope::Local,
        ),
    ] {
        let byte = sql.find(needle).unwrap() + needle.len();
        let cursor = character_at(sql, byte).unwrap();
        assert_eq!(byte_at(sql, cursor), Some(byte));
        assert_eq!(
            completion(sql, cursor, true, Profile::SQLite, &LIVE)
                .unwrap()
                .scope,
            expected
        );
    }
    for s in [
        "SELECT 'unfinished",
        "SELECT x -- comment",
        "/* x */",
        "SELECT 'FROM'",
    ] {
        assert!(completion(s, s.chars().count(), true, Profile::SQLite, &LIVE).is_none());
    }
}
#[test]
fn format_selected_clauses_preserves_context() {
    let sql = "SELECT '青' AS 名 /*标记*/ FROM demo WHERE id=1;";
    let from = sql.find("/*").unwrap();
    assert_eq!(
        format_range(sql, from..sql.len(), Profile::SQLite, &LIVE).unwrap(),
        "/*标记*/\nFROM demo\nWHERE id=1;"
    );
    assert_eq!(
        format_range(sql, from + 1..sql.len(), Profile::SQLite, &LIVE),
        Err(Refusal::Span)
    );
    for s in [
        "SELECT 4--2 AS n",
        "SELECT 1 /*! SQL */",
        "SELECT 'a\\b'",
        "SELECT /* nest /* sql */ */ 1",
        "CREATE PROCEDURE p() BEGIN SELECT 1; END",
    ] {
        assert!(
            format_range(s, 0..s.len(), Profile::MariaUnknown, &LIVE).is_err(),
            "{s}"
        );
    }
    let sql = "SELECT x\r\nFROM t";
    assert_eq!(
        format_range(sql, 0..sql.find('\n').unwrap(), Profile::SQLite, &LIVE),
        Err(Refusal::Span)
    );
    assert!(format_range(sql, 0..sql.len(), Profile::SQLite, &AtomicBool::new(true)).is_err());
}

#[test]
fn budgets_and_statement_identity() {
    let text = "SELECT '中;文'; -- next\n SELECT 2;";
    let (tokens, stmts) = analyse(text, Profile::SQLite, &LIVE).unwrap();
    assert_eq!(
        tokens
            .iter()
            .map(|t| &text[t.range.clone()])
            .collect::<String>(),
        text
    );
    assert_eq!(
        stmts.iter().map(|s| &text[s.0.clone()]).collect::<Vec<_>>(),
        ["SELECT '中;文'", "SELECT 2"]
    );
    for oversized in [
        "x".repeat(MAX_BYTES + 1),
        "SELECT 1;".repeat(129),
        "SELECT 1 ".to_owned() + &" + 0".repeat(3000),
    ] {
        assert_eq!(
            analyse(&oversized, Profile::SQLite, &LIVE).unwrap_err(),
            Refusal::Size
        );
    }
    let sql = "CREATE TRIGGER x AFTER INSERT ON t BEGIN SELECT 1; SELECT a. FROM t a; END;";
    assert_eq!(
        completion(
            sql,
            sql.find("a.").unwrap() + 2,
            true,
            Profile::SQLite,
            &LIVE
        )
        .unwrap()
        .scope,
        Scope::Local
    );
    let sql = "SELECT FROM example";
    assert!(matches!(
        completion(sql, 7, true, Profile::SQLite, &LIVE)
            .unwrap()
            .scope,
        Scope::Fields { .. }
    ));
}

#[test]
fn identifiers_and_shared_worker_limit() {
    assert_eq!(identifier_sql("from", Profile::SQLite), "\"from\"");
    assert_eq!(identifier_sql("a`b", Profile::MariaUnknown), "`a``b`");
    assert_eq!(try_job(|| try_job(|| try_job(|| true))), Some(Some(None)));
}
