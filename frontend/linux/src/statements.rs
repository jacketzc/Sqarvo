//! SQL execution reporting from immutable source and service acknowledgements.

use std::sync::atomic::AtomicBool;

use sqarvo_sql_analysis::{Profile, analyse};

use crate::backend::query::{StatementPosition, StatementView};
use crate::l10n;

/// The confirmed outcome of one statement and its delivered rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    Rows { loaded: u64, has_more: bool },
    Unloaded,
    Affected(u64),
    Complete,
    Undelivered,
    Failed,
}

/// Statement identity and evidence associated with an immutable execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementEntry {
    pub index: u32,
    pub sql: String,
    pub previewed: bool,
    pub has_result_set: bool,
    pub state: SlotState,
    pub elapsed_millis: u64,
    pub(crate) result_ordinal: Option<usize>,
    pub(crate) reliable_index: bool,
}

/// Establish source boundaries with the shared editor analyser, then corroborate
/// every candidate with the observed index and preview. Drivers differ on the
/// terminator: SQLite script segments include it, MariaDB segments omit it.
fn verified_source<'a>(
    statements: &[StatementView],
    sql: &'a str,
    profile: Profile,
) -> Option<Vec<(&'a str, bool)>> {
    let (tokens, ranges) = analyse(sql, profile, &AtomicBool::new(false)).ok()?;
    if ranges.len() != statements.len() || !ordered_indices(statements) {
        return None;
    }
    let mut semicolons = tokens
        .iter()
        .filter(|token| &sql[token.range.clone()] == ";")
        .map(|token| token.range.start)
        .peekable();
    let mut start = 0;
    ranges
        .into_iter()
        .zip(statements)
        .map(|((range, _), statement)| {
            while let Some(separator) = semicolons.next_if(|sep| *sep < range.start) {
                start = separator + 1;
            }
            let delimiter = semicolons.peek().copied();
            let candidate = sql[start..delimiter.unwrap_or(sql.len())].trim();
            let with_terminator = delimiter.map(|separator| sql[start..=separator].trim());
            let matches = matches_preview(candidate, &statement.preview)
                || with_terminator
                    .is_some_and(|candidate| matches_preview(candidate, &statement.preview))
                || (statements.len() == 1 && matches_preview(sql.trim(), &statement.preview));
            // SQLite's changes counter can retain the value of the preceding
            // write after DDL. Only use affected counts for verified DML.
            let keyword = sql[range.start..range.end]
                .split(|ch: char| !ch.is_ascii_alphabetic())
                .next()?;
            let dml = ["INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE"]
                .iter()
                .any(|known| keyword.eq_ignore_ascii_case(known));
            matches.then_some((candidate, dml))
        })
        .collect()
}

/// A truncated preview is insufficient to establish exact source identity.
fn matches_preview(sql: &str, preview: &str) -> bool {
    !preview.is_empty() && sql == preview
}

fn ordered_indices(statements: &[StatementView]) -> bool {
    statements
        .iter()
        .enumerate()
        .all(|(position, statement)| usize::try_from(statement.index).ok() == Some(position))
}

#[must_use]
pub fn result_set_indices(statements: &[StatementView]) -> Vec<u32> {
    statements
        .iter()
        .filter(|statement| statement.has_result_set)
        .map(|statement| statement.index)
        .collect()
}

/// 是否进入多语句路径（#190）：`statements.len() <= 1` 一律走单语句现状。
#[must_use]
pub fn is_multi(statements: &[StatementView]) -> bool {
    statements.len() > 1
}

/// Use the service summaries for outcomes and the source only for their labels.
#[must_use]
pub fn entries_from_statements(
    statements: &[StatementView],
    sql: &str,
    profile: Profile,
    first_loaded: u64,
    first_has_more: bool,
) -> Vec<StatementEntry> {
    let verified = verified_source(statements, sql, profile);
    let reliable_index = ordered_indices(statements);
    let mut result_number = 0;
    statements
        .iter()
        .enumerate()
        .map(|(position, statement)| {
            let source = verified.as_ref().and_then(|sources| sources.get(position));
            let result_ordinal = statement.has_result_set.then(|| {
                result_number += 1;
                result_number
            });
            let state = match result_ordinal {
                Some(1) => SlotState::Rows {
                    loaded: first_loaded,
                    has_more: first_has_more,
                },
                Some(_) => SlotState::Unloaded,
                None if source.is_some_and(|(_, dml)| *dml) => {
                    SlotState::Affected(statement.rows_affected)
                }
                None => SlotState::Complete,
            };
            StatementEntry {
                index: statement.index,
                sql: source
                    .map_or_else(|| statement.preview.clone(), |(text, _)| (*text).to_owned()),
                previewed: source.is_none(),
                has_result_set: statement.has_result_set,
                state,
                elapsed_millis: statement.elapsed_millis,
                reliable_index,
                result_ordinal,
            }
        })
        .collect()
}

/// Both current drivers report a confirmed prefix followed by a failing position.
/// An error reply carries no per-statement source previews. The message renderer
/// presents the whole input separately from these ordinal conclusions.
#[must_use]
pub fn entries_from_failure(position: StatementPosition, sql: &str) -> Vec<StatementEntry> {
    let max_separators = sql.bytes().filter(|byte| *byte == b';').count();
    if position.failed_index != position.completed
        || usize::try_from(position.failed_index).map_or(true, |index| index > max_separators)
    {
        return Vec::new();
    }
    (0..=position.failed_index)
        .map(|index| StatementEntry {
            index,
            sql: String::new(),
            previewed: true,
            has_result_set: false,
            state: if index == position.failed_index {
                SlotState::Failed
            } else {
                SlotState::Undelivered
            },
            elapsed_millis: 0,
            reliable_index: true,
            result_ordinal: None,
        })
        .collect()
}

/// 失败位置的状态行文案：「前 N-1 条已执行，第 N 条失败」（1 起，给人看）。
pub fn failure_status_line(position: StatementPosition) -> String {
    l10n::tf_n(
        "tabs.stmt_failure_line",
        i64::from(position.completed),
        &[
            ("completed", position.completed.to_string()),
            (
                "failed",
                position.failed_index.saturating_add(1).to_string(),
            ),
        ],
    )
}

/// 毫秒 → 秒文本，固定 3 位小数（`42` → `0.042`）；整数运算，不经浮点。
#[must_use]
pub fn seconds_text(millis: u64) -> String {
    format!("{}.{:03}", millis / 1000, millis % 1000)
}

/// Outcome of Execute independently of the result-reading lifecycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ExecutionStatus {
    #[default]
    Pending,
    Reported,
    Failed,
    Cancelled,
    Unconfirmed,
}

/// Immutable execution input and observations for the run's messages and summary.
#[derive(Default)]
pub(crate) struct ReportContext<'a> {
    pub sql: &'a str,
    pub error: Option<&'a str>,
    pub warnings: &'a [String],
    pub execution: ExecutionStatus,
    pub started: Option<&'a str>,
    pub finished: Option<&'a str>,
    pub execution_millis: Option<u64>,
    pub read_millis: Option<u64>,
    pub read_status: Option<&'a str>,
}

/// Retain the service error and scope the report to the actual submitted SQL.
pub(crate) fn message_log_text(entries: &[StatementEntry], report: &ReportContext<'_>) -> String {
    let mut blocks = Vec::new();
    let needs_input = entries.is_empty() || entries.iter().any(|entry| entry.sql.is_empty());
    if needs_input && !report.sql.is_empty() {
        blocks.push(l10n::tf(
            "tabs.results_msg_submitted",
            &[("sql", report.sql.to_owned())],
        ));
    }
    for entry in entries {
        let mut lines = Vec::new();
        if !entry.sql.is_empty() {
            let prefix = if entry.previewed {
                l10n::t("tabs.results_msg_preview_prefix")
            } else {
                ""
            };
            lines.push(format!("{prefix}{}", entry.sql));
        }
        if entry.reliable_index {
            let statement = entry.index.saturating_add(1).to_string();
            lines.push(match entry.result_ordinal {
                Some(result) => l10n::tf(
                    "tabs.results_msg_statement_result",
                    &[("statement", statement), ("result", result.to_string())],
                ),
                None => l10n::tf("tabs.results_msg_statement", &[("statement", statement)]),
            });
        }
        lines.push(match entry.state {
            SlotState::Failed => error_line(report.error),
            SlotState::Affected(rows) => {
                l10n::tf("tabs.results_msg_affected", &[("rows", rows.to_string())])
            }
            SlotState::Undelivered => l10n::t("tabs.results_msg_undelivered").to_owned(),
            SlotState::Rows { .. } | SlotState::Unloaded | SlotState::Complete => {
                l10n::t("tabs.results_msg_ok").to_owned()
            }
        });
        if entry.elapsed_millis > 0 {
            lines.push(l10n::tf(
                "tabs.results_msg_query_time",
                &[("seconds", seconds_text(entry.elapsed_millis))],
            ));
        }
        blocks.push(lines.join("\n"));
    }
    match report.execution {
        ExecutionStatus::Pending | ExecutionStatus::Reported => {}
        ExecutionStatus::Failed
            if !entries.iter().any(|entry| entry.state == SlotState::Failed) =>
        {
            blocks.push(error_line(report.error));
        }
        ExecutionStatus::Cancelled => {
            blocks.push(l10n::t("tabs.results_msg_cancelled").to_owned());
        }
        ExecutionStatus::Unconfirmed => {
            blocks.push(l10n::t("tabs.results_msg_unconfirmed").to_owned());
        }
        ExecutionStatus::Failed => {}
    }
    if let Some(error) = report.error
        && matches!(
            report.execution,
            ExecutionStatus::Reported | ExecutionStatus::Unconfirmed | ExecutionStatus::Cancelled
        )
    {
        blocks.push(error_line(Some(error)));
    }
    for warning in report.warnings {
        blocks.push(l10n::tf(
            "tabs.results_msg_warning",
            &[("warning", warning.clone())],
        ));
    }
    blocks.join("\n\n")
}

fn error_line(error: Option<&str>) -> String {
    l10n::tf(
        "tabs.results_msg_error_line",
        &[(
            "error",
            error
                .unwrap_or_else(|| l10n::t("tabs.results_ph_error_desc"))
                .to_owned(),
        )],
    )
}

/// Run-wide counts and clocks in the ResultsView summary field order.
pub(crate) fn summary_values(
    entries: &[StatementEntry],
    report: &ReportContext<'_>,
) -> [String; 14] {
    let known_counts = !entries.is_empty()
        && entries.iter().all(|entry| entry.reliable_index)
        && matches!(
            report.execution,
            ExecutionStatus::Reported | ExecutionStatus::Failed
        );
    let reported = known_counts && report.execution == ExecutionStatus::Reported;
    let failed = entries
        .iter()
        .filter(|entry| entry.state == SlotState::Failed)
        .count();
    let results = entries.iter().filter(|entry| entry.has_result_set).count();
    let mut loaded = entries.iter().filter_map(|entry| match entry.state {
        SlotState::Rows { loaded, .. } => Some(loaded),
        _ => None,
    });
    let affected = entries.iter().filter_map(|entry| match entry.state {
        SlotState::Affected(rows) => Some(rows),
        _ => None,
    });
    let affected = reported.then(|| checked_total(affected)).flatten();
    let driver_millis = reported
        .then(|| checked_total(entries.iter().map(|entry| entry.elapsed_millis)))
        .flatten()
        .filter(|_| entries.iter().all(|entry| entry.elapsed_millis > 0));
    let pending = || l10n::t("tabs.results_summary_pending").to_owned();
    let count = |value: Option<usize>| value.map_or_else(pending, |value| value.to_string());
    let rows = |value: Option<u64>| value.map_or_else(pending, |value| value.to_string());
    let duration = |value: Option<u64>| {
        value.map_or_else(pending, |millis| {
            l10n::tf(
                "tabs.results_summary_duration_value",
                &[("seconds", seconds_text(millis))],
            )
        })
    };
    let text = |value: Option<&str>| value.map_or_else(pending, str::to_owned);
    [
        count(known_counts.then_some(entries.len())),
        count(known_counts.then_some(entries.len() - failed)),
        count(known_counts.then_some(failed)),
        text(report.started),
        text(report.finished),
        duration(report.execution_millis),
        count(reported.then_some(results)),
        count(known_counts.then_some(0)),
        count(known_counts.then_some(0)),
        rows(
            reported
                .then(|| loaded.try_fold(0, u64::checked_add))
                .flatten(),
        ),
        rows(affected),
        duration(driver_millis),
        duration(report.read_millis),
        text(if reported && results == 0 {
            Some(l10n::t("tabs.query_no_result_set"))
        } else {
            report.read_status
        }),
    ]
}

/// Unknown for an empty series or a counter total which cannot fit.
fn checked_total(mut values: impl Iterator<Item = u64>) -> Option<u64> {
    let first = values.next()?;
    values.try_fold(first, u64::checked_add)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statement(index: u32, preview: &str, result: bool) -> StatementView {
        StatementView {
            index,
            preview: preview.to_owned(),
            columns: Vec::new(),
            rows_affected: if result { 9999 } else { 2 },
            has_result_set: result,
            elapsed_millis: 42,
        }
    }

    #[test]
    fn corroborated_sqlite_boundaries_keep_original_text_and_distinct_ordinals() {
        let summaries = [
            statement(0, "SELECT '引号;''😀' AS [split;me];", true),
            statement(1, "-- comment;\nINSERT INTO t VALUES (1);", false),
            statement(2, "SELECT 2;", true),
        ];
        let sql =
            "SELECT '引号;''😀' AS [split;me];\n-- comment;\nINSERT INTO t VALUES (1); SELECT 2;";
        let entries = entries_from_statements(&summaries, sql, Profile::SQLite, 1, false);
        assert!(entries.iter().all(|entry| !entry.previewed));
        assert_eq!(entries[1].sql, "-- comment;\nINSERT INTO t VALUES (1)");
        assert_eq!(entries[1].state, SlotState::Affected(2));
        assert_eq!(entries[2].state, SlotState::Unloaded);
        assert_eq!(entries[2].result_ordinal, Some(2));
    }

    #[test]
    fn counts_and_matching_prefixes_alone_cannot_prove_source() {
        for statements in [
            [
                statement(0, "SELECT 1", true),
                statement(1, "SELECT 22", true),
            ],
            [
                statement(0, "SELECT 1", true),
                statement(1, "SELECT 2…", true),
            ],
            [
                statement(0, "SELECT 1", true),
                statement(0, "SELECT 2", true),
            ],
        ] {
            let entries = entries_from_statements(
                &statements,
                "SELECT 1; SELECT 2",
                Profile::SQLite,
                1,
                false,
            );
            assert!(entries.iter().all(|entry| entry.previewed));
            assert_eq!(entries[1].sql, statements[1].preview);
        }
    }

    #[test]
    fn compound_sql_and_ambiguous_mariadb_mode_fall_back_to_previews() {
        let compound = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END; SELECT 2";
        let previews = [
            statement(
                0,
                "CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END;",
                false,
            ),
            statement(1, "SELECT 2", true),
        ];
        let entries = entries_from_statements(&previews, compound, Profile::SQLite, 1, false);
        assert!(entries.iter().all(|entry| entry.previewed));

        let sql = r#"SELECT 'it\'s;a'; SELECT 'b'"#;
        let summaries = [
            statement(0, r#"SELECT 'it\'s;a'"#, true),
            statement(1, "SELECT 'b'", true),
        ];
        let unknown = entries_from_statements(&summaries, sql, Profile::MariaUnknown, 1, false);
        assert!(unknown.iter().all(|entry| entry.previewed));
        let default = entries_from_statements(&summaries, sql, Profile::MariaDefault, 1, false);
        assert!(default.iter().all(|entry| !entry.previewed));
    }

    #[test]
    fn partial_failure_is_counted_without_inventing_sql_boundaries_or_effects() {
        let sql = "INSERT INTO t VALUES (1); SELECT * FROM nope; SELECT 9";
        let entries = entries_from_failure(
            StatementPosition {
                failed_index: 1,
                completed: 1,
            },
            sql,
        );
        let context = ReportContext {
            sql,
            error: Some("no such table: nope"),
            execution: ExecutionStatus::Failed,
            ..ReportContext::default()
        };
        assert!(entries.iter().all(|entry| entry.sql.is_empty()));
        assert_eq!(entries[0].state, SlotState::Undelivered);
        assert_eq!(entries[1].state, SlotState::Failed);
        let report = message_log_text(&entries, &context);
        assert!(report.contains(sql) && report.contains("> Error: no such table: nope"));
        assert!(!report.contains("> Affected rows: 0"));
        let values = summary_values(&entries, &context);
        assert_eq!(&values[..3], ["2", "1", "1"]);
        assert_eq!(&values[9..13], ["—", "—", "—", "—"]);
        assert!(
            entries_from_failure(
                StatementPosition {
                    completed: u32::MAX,
                    failed_index: u32::MAX,
                },
                sql,
            )
            .is_empty()
        );
        assert!(
            entries_from_failure(
                StatementPosition {
                    completed: 0,
                    failed_index: 1,
                },
                sql,
            )
            .is_empty()
        );
    }

    #[test]
    fn summary_uses_loaded_rows_once_and_dml_affected_rows_only() {
        let sql = "SELECT 1; INSERT INTO t VALUES (1); CREATE TABLE u(a INT); SELECT 2";
        let mut entries = entries_from_statements(
            &[
                statement(0, "SELECT 1;", true),
                statement(1, "INSERT INTO t VALUES (1);", false),
                statement(2, "CREATE TABLE u(a INT);", false),
                statement(3, "SELECT 2", true),
            ],
            sql,
            Profile::SQLite,
            1,
            false,
        );
        let context = ReportContext {
            execution: ExecutionStatus::Reported,
            execution_millis: Some(441),
            read_millis: Some(53),
            ..ReportContext::default()
        };
        assert_eq!(entries[2].state, SlotState::Complete);
        assert_eq!(
            &summary_values(&entries, &context)[6..11],
            ["2", "0", "0", "1", "2"]
        );
        entries[3].state = SlotState::Rows {
            loaded: 7,
            has_more: true,
        };
        assert_eq!(
            &summary_values(&entries, &context)[5..13],
            ["0.441 s", "2", "0", "0", "8", "2", "0.168 s", "0.053 s",]
        );
        entries[1].elapsed_millis = 0;
        assert_eq!(summary_values(&entries, &context)[11], "—");
        assert_eq!(
            message_log_text(&entries, &context)
                .matches("> Query Time:")
                .count(),
            3
        );
    }

    #[test]
    fn cancelled_or_unknown_execution_does_not_fabricate_statement_counts() {
        for execution in [
            ExecutionStatus::Pending,
            ExecutionStatus::Cancelled,
            ExecutionStatus::Unconfirmed,
        ] {
            let context = ReportContext {
                execution,
                ..ReportContext::default()
            };
            let values = summary_values(&[], &context);
            assert!(values.iter().all(|value| value == "—"));
        }
        let warnings = ["SYNTHETIC: server warning".to_owned()];
        let context = ReportContext {
            execution: ExecutionStatus::Unconfirmed,
            warnings: &warnings,
            error: Some("transport status unavailable"),
            ..ReportContext::default()
        };
        let message = message_log_text(&[], &context);
        assert!(message.contains("> Warning: SYNTHETIC: server warning"));
        assert!(message.contains("> Error: transport status unavailable"));
    }

    #[test]
    fn confirmed_write_has_no_result_set_to_read() {
        let sql = "INSERT INTO t VALUES (1)";
        let entries =
            entries_from_statements(&[statement(0, sql, false)], sql, Profile::SQLite, 0, false);
        let values = summary_values(
            &entries,
            &ReportContext {
                execution: ExecutionStatus::Reported,
                ..ReportContext::default()
            },
        );
        assert_eq!(values[6], "0");
        assert_eq!(values[9], "0");
        assert_eq!(values[13], l10n::t("tabs.query_no_result_set"));
    }
}
