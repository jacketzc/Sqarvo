//! A SQL file run owns one confirmed target and is consumed after catalog verification.

use super::{ActionTarget, SessionDatabaseContext, TabHandle, TabSet, TargetState};
use std::rc::Rc;

pub(crate) struct ConfirmedScript {
    pub profile: String,
    pub revision: u64,
    pub catalog: String,
    pub sql: String,
}

impl TabSet {
    pub(crate) fn open_sql_file(self: &Rc<Self>, source: &str) -> Result<(), String> {
        let id = self.new_query_tab_for_target(TargetState::None)?;
        if let Some(page) = self.by_id(&id).and_then(|tab| tab.sql.clone()) {
            page.set_sql(source);
        }
        Ok(())
    }

    pub(crate) fn run_sql_file(
        self: &Rc<Self>,
        target: ActionTarget,
        script: ConfirmedScript,
    ) -> Result<(), String> {
        self.create_query_tab(TargetState::Available(target), Some(script))?;
        Ok(())
    }

    /// Before Execute yields a query ID, Disconnect is the existing interrupt path.
    /// The fresh file tab owns that session exclusively. Its receipt settles the stop,
    /// and the query router discards late events once the session ID is removed.
    pub(super) fn stop_sql_file_session(&self, tab_id: &str, ordinal: u64) -> bool {
        let Some(tab) = self.by_id(tab_id).filter(|tab| tab.query_ready()) else {
            return false;
        };
        if !tab
            .sql
            .as_ref()
            .is_some_and(|sql| sql.stop_sql_file_session(ordinal))
        {
            return false;
        }
        self.close_session(tab_id);
        tab.session.replace(None);
        tab.dispatched_sql.replace(None);
        self.publish_tab_tooltip(&tab);
        self.refresh_current();
        true
    }

    pub(super) fn dispatch_sql_file(&self, tab: &Rc<TabHandle>, context: &SessionDatabaseContext) {
        let Some(sql) = tab.sql.as_ref() else {
            return;
        };
        let Some(script) = sql.take_sql_file() else {
            return;
        };
        let revision = self
            .context
            .registry
            .as_ref()
            .and_then(|registry| registry.saved(&script.profile))
            .map(|profile| profile.revision);
        if revision != Some(script.revision)
            || tab.bound_connection() != script.profile
            || context.default_catalog.as_deref() != Some(script.catalog.as_str())
            || context.transaction_open != Some(false)
            || !sql.execute_sql_file(script.sql)
        {
            sql.show_sql_file_not_run("dialogs.sql_file_target_changed");
        }
    }
}
