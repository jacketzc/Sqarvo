use sqarvo_sql_analysis::{Completion, LocalTerms, Profile, Scope, completion};
use std::sync::atomic::AtomicBool;

fn at(s: &str) -> Completion {
    at_with_profile(s, Profile::SQLite)
}

fn at_with_profile(s: &str, profile: Profile) -> Completion {
    let cursor = s[..s.find('|').unwrap()].chars().count();
    completion(
        &s.replace('|', ""),
        cursor,
        true,
        profile,
        &AtomicBool::new(false),
    )
    .unwrap()
}

#[test]
fn postgresql_completion_folds_unquoted_names_and_preserves_quoted_case() {
    use sqarvo_sql_analysis::Relation;

    let at = |s| at_with_profile(s, Profile::PostgreSql).scope;
    assert_eq!(
        at("SELECT * FROM Sales.|"),
        Scope::Objects(Some("sales".into()))
    );
    assert_eq!(
        at("SELECT * FROM \"Sales\".|"),
        Scope::Objects(Some("Sales".into()))
    );
    let fields = |schema: &str, table: &str, alias: &str| Scope::Fields {
        relations: vec![Relation {
            catalog: Some(schema.into()),
            name: table.into(),
            alias: Some(alias.into()),
        }],
        dotted: true,
        profile: Profile::PostgreSql,
    };
    assert_eq!(
        at("SELECT ITEMS.| FROM Sales.Orders ITEMS"),
        fields("sales", "orders", "items")
    );
    assert_eq!(
        at(
            "SELECT \"Items\".| FROM \"Sales\".\"Orders\" \"Items\" JOIN sales.orders items ON true"
        ),
        fields("Sales", "Orders", "Items")
    );
}

#[test]
fn completes_wildcard_and_from_without_replacing_the_keyword() {
    for profile in [Profile::PostgreSql, Profile::MariaUnknown] {
        let complete = |sql: &str| {
            completion(
                sql,
                sql.chars().count(),
                false,
                profile,
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        let wildcard = complete("SELECT *");
        assert_eq!(wildcard.local, LocalTerms::Clauses(vec!["FROM"]));
        assert!(wildcard.leading_space);
        assert!(!complete("SELECT * ").leading_space);
        let from = complete("select * from");
        assert_eq!(from.scope, Scope::Objects(None));
        assert_eq!(from.range, 13..13);
        assert!(from.leading_space);
        assert!(!complete("select * from ").leading_space);
        assert_eq!(complete("SELECT 2 *").local, LocalTerms::Expression);
    }
}

#[test]
fn local_vocabulary_is_exclusive_to_its_slot() {
    assert_eq!(at("seL|").local, LocalTerms::Statement);
    assert_eq!(
        at("SELECT |").local,
        LocalTerms::Projection {
            first: true,
            wildcard: true
        }
    );
    assert_eq!(
        at("SELECT di| FROM data").local,
        LocalTerms::Projection {
            first: true,
            wildcard: true
        }
    );
    assert_eq!(
        at("SELECT DISTINCT | FROM data").local,
        LocalTerms::Projection {
            first: false,
            wildcard: true
        }
    );
    assert_eq!(
        at("SELECT id, | FROM data").local,
        LocalTerms::Projection {
            first: false,
            wildcard: true
        }
    );
    for sql in [
        "SELECT * FROM |",
        "SELECT * FROM \"main\".|",
        "SELECT a.| FROM foo a",
        "SELECT ghost.| FROM foo a",
        "SELECT a.| FROM foo a JOIN bar a ON 1=1",
    ] {
        assert_eq!(at(sql).local, LocalTerms::None, "{sql}");
    }
    for sql in [
        "SELECT id FROM foo WHERE |",
        "SELECT id FROM foo WHERE id = |",
    ] {
        assert_eq!(at(sql).local, LocalTerms::Expression, "{sql}");
        assert!(matches!(at(sql).scope, Scope::Fields { .. }), "{sql}");
    }
    assert_eq!(
        at("SELECT id FROM foo ORDER BY |").local,
        LocalTerms::AggregateExpression
    );
    for sql in [
        "SELECT id FROM foo AS ba|",
        "SELECT id AS new| FROM foo",
        "SELECT id FROM foo LIMIT |",
        "SELECT 1 ORDER BY x DESC |",
    ] {
        assert_eq!(at(sql).scope, Scope::Local, "{sql}");
    }
}

#[test]
fn quoted_qualifiers_and_suffix_spans_preserve_the_adjacent_sql() {
    let sql = "SELECT * FROM \"库名\".账|单 JOIN other ON 1=1";
    let c = at(sql);
    assert_eq!(c.scope, Scope::Objects(Some("库名".into())));
    assert_eq!(c.prefix, "账");
    assert_eq!(&sql.replace('|', "")[c.range], "账单");
    let sql = "SELECT 别名.\"总|价\" FROM 数据 AS 别名";
    let c = at(sql);
    assert!(matches!(c.scope, Scope::Fields { dotted: true, .. }));
    assert_eq!(c.prefix, "总");
    assert_eq!(c.quote, Some('"'));
    assert_eq!(&sql.replace('|', "")[c.range], "\"总价\"");
    assert_eq!(
        at("SELECT * FROM \"a\"\"b\".|").scope,
        Scope::Objects(Some("a\"b".into()))
    );
}

#[test]
fn first_character_of_existing_identifier_replaces_whole_token() {
    for (sql, expected) in [
        ("SELECT * FROM |orders", "orders"),
        ("SELECT a.|amount FROM ord a", "amount"),
        ("SELECT |FROM ord", ""),
    ] {
        let c = at(sql);
        assert_eq!(&sql.replace('|', "")[c.range], expected);
    }
    assert_eq!(
        at("SELECT | AS total FROM ord").local,
        LocalTerms::AggregateExpression
    );
    assert_eq!(at("SELECT SUM(|) FROM ord").local, LocalTerms::Expression);
    let sql = "SELECT id,  FROM ord";
    let at = completion(
        sql,
        11,
        true,
        Profile::MariaUnknown,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        at.local,
        LocalTerms::Projection {
            first: false,
            wildcard: false
        }
    );
}

#[test]
fn existing_function_suffix_and_unreliable_relations() {
    let result = at("SELECT CO|UNT(*) FROM invoices");
    assert_eq!(
        result.local,
        LocalTerms::Function {
            aggregates: true,
            wildcard_argument: true
        }
    );
    assert_eq!(result.scope, Scope::Local);
    assert_eq!(result.prefix, "CO");
    let incomplete = at("WITH c AS (SELECT * FROM aa) SELECT ab| FROM c");
    assert_eq!(incomplete.local, LocalTerms::AggregateExpression);
    assert_eq!(incomplete.scope, Scope::Local);
    let alias = at(r#"SELECT "a""b".| FROM t AS "a""b""#);
    assert!(matches!(alias.scope, Scope::Fields { dotted: true, .. }));
}

#[test]
fn right_hand_operators_and_query_modifiers_are_preserved() {
    for text in [
        "SELECT |DISTINCT n FROM widgets",
        "SELECT |ALL n FROM widgets",
        "SELECT id FROM widgets WHERE |NOT ready",
    ] {
        let (head, tail) = text.split_once('|').unwrap();
        let sql = format!("{head}{tail}");
        assert!(
            completion(
                &sql,
                head.chars().count(),
                true,
                Profile::SQLite,
                &AtomicBool::new(false)
            )
            .is_none(),
            "{text}"
        );
    }
}

#[test]
fn join_predicates_only_see_their_current_join_chain() {
    let sql = "SELECT * FROM z, a LEFT JOIN b ON | LEFT JOIN c ON c.id=b.id";
    let Scope::Fields { relations, .. } = at(sql).scope else {
        panic!("expected local ON operands")
    };
    assert_eq!(
        relations
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(
        at("SELECT * FROM a LEFT JOIN b ON c.| LEFT JOIN c ON c.id=b.id").scope,
        Scope::Local
    );
    let Scope::Fields { relations, .. } =
        at("SELECT * FROM a RIGHT JOIN b ON a.id=b.id FULL JOIN c ON b.|").scope
    else {
        panic!("prior joined relation should be in scope")
    };
    assert_eq!(
        relations
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
}
