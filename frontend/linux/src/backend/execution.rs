//! Original editor source and the session identity captured for a single execution.

use std::fmt;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

use sqarvo_sql_analysis::{Profile, byte_at, character_at, current_statement, try_job};

use super::query::SessionDatabaseContext;

pub(crate) enum RunInput {
    Exact {
        sql: String,
        range: Range<usize>,
    },
    File {
        sql: String,
        range: Range<usize>,
        target: ScriptTarget,
    },
    Current {
        source: String,
        caret: usize,
    },
}

pub(crate) struct ScriptTarget {
    pub profile_id: String,
    pub revision: u64,
    pub catalog: String,
}

#[derive(Debug)]
pub(crate) struct StructureOwner {
    pub profile: String,
    pub revision: u64,
    pub browse_session: Option<String>,
}

pub struct RunRequest {
    pub(crate) tab_id: String,
    pub(crate) session_id: String,
    pub(crate) driver_id: String,
    pub(crate) ordinal: u64,
    pub(crate) actual_catalog: Option<String>,
    pub(crate) requested_catalog: Option<String>,
    pub(crate) input: RunInput,
    pub(crate) structure_owner: Option<StructureOwner>,
}

/// A validated run. The session ID is the generation, and the range is in GTK character offsets.
pub struct ExecutionSnapshot {
    pub(crate) tab_id: String,
    pub(crate) session_id: String,
    pub(crate) driver_id: String,
    pub(crate) ordinal: u64,
    pub(crate) actual_catalog: Option<String>,
    pub(crate) requested_catalog: Option<String>,
    pub(crate) script: Option<ScriptTarget>,
    pub(crate) sql: String,
    pub(crate) range: Range<usize>,
    pub(crate) profile: Profile,
    pub(crate) structure_owner: Option<StructureOwner>,
    pub(crate) structure_hints: Vec<sqarvo_sql_analysis::structure::StructureHint>,
}

impl fmt::Debug for RunRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunRequest")
            .field("tab_id", &self.tab_id)
            .field("ordinal", &self.ordinal)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ExecutionSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutionSnapshot")
            .field("tab_id", &self.tab_id)
            .field("ordinal", &self.ordinal)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl RunRequest {
    pub(crate) fn resolve(
        self,
        context: Option<&SessionDatabaseContext>,
        cancelled: &AtomicBool,
    ) -> Option<ExecutionSnapshot> {
        let (sql, range, profile, script) = match self.input {
            RunInput::Exact { sql, range } => (
                sql,
                range,
                Profile::from_driver(Some(&self.driver_id)),
                None,
            ),
            RunInput::File { sql, range, target } => (
                sql,
                range,
                Profile::from_driver(Some(&self.driver_id)),
                Some(target),
            ),
            RunInput::Current { source, caret } => {
                let context = context?;
                if context.session_id != self.session_id {
                    return None;
                }
                let profile = match context.driver_id.as_str() {
                    "sqlite" => Profile::SQLite,
                    "mariadb" => Profile::from_maria_mode(context.sql_mode.as_deref()?).ok()?,
                    _ => return None,
                };
                let range = try_job(|| {
                    current_statement(&source, byte_at(&source, caret)?, profile, cancelled).ok()
                })??;
                let start = character_at(&source, range.start)?;
                let end = character_at(&source, range.end)?;
                (source[range].to_owned(), start..end, profile, None)
            }
        };
        let actual_catalog = context.map_or(self.actual_catalog, |ctx| ctx.default_catalog.clone());
        let catalog = self
            .requested_catalog
            .as_deref()
            .or(actual_catalog.as_deref())
            .unwrap_or_default();
        let structure_hints =
            sqarvo_sql_analysis::structure::structure_hints(&sql, profile, catalog, cancelled)
                .unwrap_or_else(|_| {
                    vec![sqarvo_sql_analysis::structure::StructureHint::Catalogs(
                        vec![catalog.to_owned()],
                    )]
                });
        Some(ExecutionSnapshot {
            tab_id: self.tab_id,
            session_id: self.session_id,
            driver_id: self.driver_id,
            ordinal: self.ordinal,
            actual_catalog,
            requested_catalog: self.requested_catalog,
            script,
            sql,
            range,
            profile,
            structure_hints,
            structure_owner: self.structure_owner,
        })
    }
}
