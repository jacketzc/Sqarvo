//! One-shot script input and its status on the existing Messages page.

use super::{
    ExecutionStatus, PageState, QueryFailure, ResultTab, RunInput, RunState, SqlPage, statements,
};
use crate::{backend::execution::ScriptTarget, l10n, tabs::sql_files::ConfirmedScript};
use adw::prelude::*;
use std::rc::Rc;

impl SqlPage {
    pub(crate) fn queue_sql_file(&self, script: ConfirmedScript) {
        self.set_sql(&script.sql);
        self.editor.view().set_editable(false);
        self.pending_sql_file.replace(Some(script));
    }

    pub(crate) fn sql_file_target(&self) -> Option<ScriptTarget> {
        let pending = self.pending_sql_file.borrow();
        let script = pending.as_ref()?;
        Some(ScriptTarget {
            profile_id: script.profile.clone(),
            revision: script.revision,
            catalog: script.catalog.clone(),
        })
    }

    pub(crate) fn take_sql_file(&self) -> Option<ConfirmedScript> {
        let script = self.pending_sql_file.take()?;
        self.editor.view().set_editable(true);
        Some(script)
    }

    pub(crate) fn execute_sql_file(self: &Rc<Self>, script: ConfirmedScript) -> bool {
        let range = 0..script.sql.chars().count();
        let target = ScriptTarget {
            profile_id: script.profile,
            revision: script.revision,
            catalog: script.catalog,
        };
        let submitted = self.submit_run(
            RunInput::File {
                sql: script.sql,
                range,
                target,
            },
            None,
        );
        if submitted {
            self.sql_file_ordinal.set(Some(self.ordinal.get()));
        }
        submitted
    }

    pub(crate) fn discard_sql_file(&self, reason: &'static str) {
        if self.take_sql_file().is_some() {
            self.show_sql_file_not_run(reason);
        }
    }

    pub(crate) fn show_sql_file_not_run(&self, reason: &'static str) {
        self.show_results();
        self.results.set_messages_text(l10n::t(reason));
        self.results.set_result_tab(ResultTab::Messages);
        self.toolbar.show_notice(Some(l10n::t(reason)));
    }

    pub(crate) fn stop_sql_file_session(&self, ordinal: u64) -> bool {
        if !self.owns_run(ordinal) || !self.is_sql_file_run() || self.query_id.borrow().is_some() {
            return false;
        }
        self.sql_file_stopping.set(true);
        self.set_session_ready(false);
        true
    }

    pub(crate) fn finish_sql_file_stop(self: &Rc<Self>, confirmed: bool) {
        if !self.sql_file_stopping.replace(false) {
            return;
        }
        let reason = if confirmed {
            self.show_cancelled(None);
            l10n::t("tabs.sql_file_stopped_session")
        } else {
            self.cancel_unconfirmed();
            l10n::t("tabs.query_release_unconfirmed")
        };
        self.mark_disconnected(reason);
    }

    pub(super) fn is_sql_file_run(&self) -> bool {
        self.sql_file_ordinal.get() == Some(self.ordinal.get())
    }

    pub(super) fn show_sql_file_failure(self: &Rc<Self>, failure: &QueryFailure) {
        if failure.code() == "profile.revision_conflict" {
            self.set_state(PageState::Error, Some(failure.headline()));
            self.show_sql_file_not_run("dialogs.sql_file_target_changed");
            return;
        }
        let range = failure.statement_position().map_or_else(
            || l10n::t("tabs.sql_file_extent_unknown").to_owned(),
            statements::failure_status_line,
        );
        self.run_failure_note
            .replace(Some(format!("{}\n{range}", failure.message())));
        self.results
            .set_state(RunState::Error, 0, false, Some(failure.headline()));
        self.set_state(PageState::Error, Some(failure.headline()));
        self.touch_run_finish();
        self.refresh_run_panels();
        self.apply_default_tab(true);
    }

    pub(super) fn with_sql_file_status(&self, mut messages: String) -> String {
        if self.is_sql_file_run() {
            let status = match self.run_execution.get() {
                ExecutionStatus::Pending if self.state.get() == PageState::Cancelling => {
                    l10n::t("tabs.sql_file_cancelling").to_owned()
                }
                ExecutionStatus::Pending => l10n::t("tabs.sql_file_running").to_owned(),
                ExecutionStatus::Reported => l10n::t("tabs.sql_file_finished").to_owned(),
                ExecutionStatus::Failed => String::new(),
                ExecutionStatus::Cancelled | ExecutionStatus::Unconfirmed => {
                    l10n::t("tabs.sql_file_extent_unknown").to_owned()
                }
            };
            if !status.is_empty() {
                messages = format!("{status}\n\n{messages}");
            }
        }
        messages
    }
}
