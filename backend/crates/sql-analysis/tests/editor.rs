use sqarvo_sql_analysis::*;
use std::sync::atomic::AtomicBool;

static LIVE: AtomicBool = AtomicBool::new(false);

#[test]
fn native_view_display_preserves_mariadb_properties_and_sqlite_literals() {
    let maria = "CREATE ALGORITHM=MERGE DEFINER=`user`@`localhost` SQL SECURITY INVOKER VIEW `v` AS select `id` from `t` where `id` = 7 WITH LOCAL CHECK OPTION";
    assert_eq!(
        format_view_definition(maria, Profile::MariaUnknown, &LIVE).unwrap(),
        maria
            .replace(" from ", "\nfrom ")
            .replace(" where ", "\nwhere ")
    );
    let sqlite = "CREATE VIEW v AS SELECT 'a  FROM t', [field] FROM t WHERE [field] > 1;";
    assert_eq!(
        format_view_definition(sqlite, Profile::SQLite, &LIVE).unwrap(),
        "CREATE VIEW v AS SELECT 'a  FROM t', [field]\nFROM t\nWHERE [field] > 1;"
    );
    assert!(
        format_view_definition(
            "CREATE VIEW v AS SELECT 1; DROP VIEW v",
            Profile::SQLite,
            &LIVE
        )
        .is_err()
    );
    assert!(
        format_view_definition(
            r#"CREATE VIEW v AS SELECT "incompatible modes" FROM t"#,
            Profile::MariaUnknown,
            &LIVE
        )
        .is_err()
    );
}

#[test]
fn view_readback_accepts_plain_equivalent_definitions_only() {
    let maria = "CREATE ALGORITHM=UNDEFINED DEFINER=`user`@`localhost` SQL SECURITY INVOKER VIEW `v` AS select 7 AS `visible_id`";
    assert!(matches_strict_create_view_definition(
        maria,
        "SELECT 7 AS visible_id;",
        Profile::MariaUnknown,
        &LIVE,
    ));
    for changed in [
        maria.replace("UNDEFINED", "TEMPTABLE"),
        maria.replace("INVOKER", "DEFINER"),
        maria.replace("`v` AS", "`v` (`another_name`) AS"),
        format!("{maria} WITH LOCAL CHECK OPTION"),
        maria.replace("select 7", "select 2"),
    ] {
        assert!(!matches_strict_create_view_definition(
            &changed,
            "SELECT 7 AS visible_id",
            Profile::MariaUnknown,
            &LIVE,
        ));
    }
    assert!(matches_strict_create_view_definition(
        "CREATE VIEW v AS select id from t",
        "SELECT id FROM t;",
        Profile::SQLite,
        &LIVE,
    ));
}

#[test]
fn current_statement_uses_original_bytes_and_keeps_the_delimiter() {
    let target = "SELECT /* ; */ '它''s;😀e\u{301}\\' AS value;";
    let sql = format!("SELECT 1;\n-- between;\n{target}\n SELECT 2");
    let start = sql.find(target).unwrap();
    for offset in [start, sql.find('😀').unwrap(), start + target.len() - 1] {
        let range = current_statement(&sql, offset, Profile::SQLite, &LIVE).unwrap();
        assert_eq!(&sql[range], target);
    }
    for offset in [
        sql.find("between").unwrap(),
        start - 1,
        start + target.len(),
    ] {
        assert_eq!(
            current_statement(&sql, offset, Profile::SQLite, &LIVE),
            Err(Refusal::NoStatement)
        );
    }
    assert_eq!(
        current_statement(&sql, sql.find('😀').unwrap() + 1, Profile::SQLite, &LIVE),
        Err(Refusal::Span)
    );
    assert_eq!(
        &sql[current_statement(&sql, sql.len(), Profile::SQLite, &LIVE).unwrap()],
        "SELECT 2"
    );

    for sql in [
        "SELECT 1; CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 2; END;",
        "SELECT 1; DELIMITER $$\n SELECT 2;",
        "SELECT 1; SELECT 'unterminated",
        "SELECT 1; /* nested /* comment */ */ SELECT 2",
    ] {
        assert!(
            current_statement(sql, 0, Profile::SQLite, &LIVE).is_err(),
            "{sql}"
        );
    }
}

#[test]
fn current_statement_obeys_confirmed_mariadb_mode() {
    let default = Profile::from_maria_mode("STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION").unwrap();
    let no_escape = Profile::from_maria_mode("NO_BACKSLASH_ESCAPES").unwrap();
    let ansi = Profile::from_maria_mode("ANSI_QUOTES,NO_BACKSLASH_ESCAPES").unwrap();
    let escaped = "SELECT 'that\\'; still quoted' AS value;";
    let raw = "SELECT '\\' AS slash, ';' AS semi;";
    for (target, profile, incompatible) in
        [(escaped, default, no_escape), (raw, no_escape, default)]
    {
        let sql = format!("SELECT 0;\n{target}\nSELECT 3;");
        let offset = sql.find("\nSELECT").unwrap() + 1;
        assert_eq!(
            &sql[current_statement(&sql, offset, profile, &LIVE).unwrap()],
            target
        );
        assert!(current_statement(&sql, offset, incompatible, &LIVE).is_err());
    }
    let target = r#"SELECT 1 AS "a\;b";"#;
    let sql = format!("SELECT 0;\n{target}\nSELECT 3;");
    assert_eq!(
        &sql[current_statement(&sql, 12, ansi, &LIVE).unwrap()],
        target
    );
    assert_eq!(
        current_statement("SELECT 1", 7, Profile::MariaUnknown, &LIVE),
        Err(Refusal::Dialect)
    );
    assert_eq!(
        Profile::from_maria_mode("ORACLE,ANSI_QUOTES"),
        Err(Refusal::Dialect)
    );
    for sql in [
        "SELECT 1; /*! DELETE FROM t */",
        "SELECT 1; /*M! DELETE FROM t */",
    ] {
        assert_eq!(
            current_statement(sql, 0, default, &LIVE),
            Err(Refusal::Dialect)
        );
    }
}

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
#[test]
fn postgres_uses_native_lexing_and_preserves_identifier_case() {
    use sqarvo_sql_analysis::{Refusal, analyse, identifier_sql, lex};
    let profile = Profile::from_driver(Some("postgresql"));
    let sql = "SELECT $tag$one; two$tag$, $1 /* outer /* inner */ */; SELECT 2";
    let (_, statements) = analyse(sql, profile, &AtomicBool::new(false)).unwrap();
    assert_eq!(statements.len(), 2);
    assert_eq!(&sql[statements[1].0.clone()], "SELECT 2");
    assert_eq!(identifier_sql("MixedCase", profile), "\"MixedCase\"");
    assert_eq!(identifier_sql("snake_case", profile), "snake_case");
    let cancel = AtomicBool::new(false);
    for sql in [r"SELECT '文\n'", r"SELECT N'文\n'", r"SELECT n'文\n'"] {
        assert_eq!(lex(sql, profile, &cancel).unwrap_err(), Refusal::Dialect);
    }
    assert!(lex(r"SELECT E'文\n'", profile, &cancel).is_ok());
}

#[test]
fn sql_server_splits_only_at_unquoted_go_lines() {
    use sqarvo_sql_analysis::{Refusal, identifier_sql, sql_server_batches};
    let sql = "SELECT N'one\r\nGO\r\ntwo';\r\n/* outer /* nested */\r\n GO\r\n*/\r\ngO 2 -- repeat\r\nSELECT [GO];\r\nGO\r\n";
    let ranges = sql_server_batches(sql, &AtomicBool::new(false)).unwrap();
    assert_eq!(ranges.len(), 3);
    assert_eq!(ranges[0], ranges[1]);
    assert!(sql[ranges[0].clone()].contains("nested"));
    assert_eq!(&sql[ranges[2].clone()], "SELECT [GO];\r\n");
    assert_eq!(identifier_sql("x]y", Profile::SqlServer), "[x]]y]");
    let commented = "SELECT 1; /* one\n */ GO /* two\n */ SELECT 2;";
    let ranges = sql_server_batches(commented, &AtomicBool::new(false)).unwrap();
    let batches: Vec<_> = ranges.into_iter().map(|range| &commented[range]).collect();
    assert_eq!(batches, ["SELECT 1; /* one\n */", "/* two\n */ SELECT 2;"]);
    assert_eq!(
        sql_server_batches("SELECT 1\nGO 10000", &AtomicBool::new(false)),
        Err(Refusal::Size)
    );
    for separator in ["GO;", "GO 2;", "GO 2 twice"] {
        let malformed = format!("SELECT 1;\n{separator}\nSELECT 2;");
        assert_eq!(
            sql_server_batches(&malformed, &AtomicBool::new(false)),
            Err(Refusal::Syntax)
        );
    }
    let script = "SELECT N'文'\nGO 2\nSELECT 3";
    let cancel = AtomicBool::new(false);
    let profile = Profile::SqlServer;
    let go = script.find("GO").unwrap();
    let next = script.find("SELECT 3").unwrap();
    assert_eq!(
        &script[current_statement(script, 7, profile, &cancel).unwrap()],
        "SELECT N'文'"
    );
    assert_eq!(
        current_statement(script, go, profile, &cancel),
        Err(Refusal::NoStatement)
    );
    assert_eq!(
        &script[current_statement(script, next, profile, &cancel).unwrap()],
        "SELECT 3"
    );
}
