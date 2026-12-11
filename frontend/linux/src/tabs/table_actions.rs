//! Confirm and dispatch the same native table action from either object menu.

use super::*;
use crate::backend::schema::SettlementError;
use crate::l10n;
use crate::object_commands::{Guard, qualified_name};
use crate::proto::services::v1::{
    DisconnectedTableActionEditor, ExecuteTableActionRequest, ResolveTableActionImpactRequest,
    TableAction, TableActionRelation,
};
use crate::schema_dialog::{SchemaDialog, Size};
use crate::schema_settlement::{label, loading_modeless};

fn message(parent: &impl IsA<gtk::Widget>, title: &str, text: &str) {
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    dialog.add_response("close", l10n::t("object_tree.schema_close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(parent));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Empty,
    Truncate,
}

impl Action {
    pub(crate) const fn capability(self) -> &'static str {
        match self {
            Self::Empty => "table_empty",
            Self::Truncate => "table_truncate",
        }
    }

    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::Empty => "object_tree.table_action_empty",
            Self::Truncate => "object_tree.table_action_truncate",
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Empty => "empty-table",
            Self::Truncate => "truncate-table",
        }
    }

    const fn body(self) -> &'static str {
        match self {
            Self::Empty => "object_tree.table_action_empty_body",
            Self::Truncate => "object_tree.table_action_truncate_body",
        }
    }

    const fn wire(self) -> TableAction {
        match self {
            Self::Empty => TableAction::Empty,
            Self::Truncate => TableAction::Truncate,
        }
    }
}

#[derive(PartialEq)]
struct EditorScope {
    id: String,
    object: ObjectRef,
    disconnected_query_id: Option<String>,
}

impl TabSet {
    pub(crate) fn confirm_table_action(
        self: &Rc<Self>,
        action: Action,
        object: ObjectRef,
        profile: String,
        revision: u64,
        current: Guard,
    ) {
        let Some(saved) = self
            .context
            .registry
            .as_ref()
            .and_then(|registry| registry.saved(&profile))
        else {
            return;
        };
        let title = l10n::t(action.label_key());
        let Some(dialog) = SchemaDialog::new(&self.root, title, Size::Small) else {
            return;
        };
        let dialect = sqarvo_sql_analysis::Profile::from_driver(Some(&saved.driver));
        let target = qualified_name(&object, dialect);
        dialog.content().append(&label(&l10n::tf(
            "object_tree.table_action_target",
            &[("connection", saved.display_label()), ("table", target)],
        )));
        dialog.content().append(&label(l10n::t(action.body())));
        let cancel = SchemaDialog::button(l10n::t("object_tree.schema_cancel"));
        let confirm = SchemaDialog::button(title);
        confirm.add_css_class("destructive-action");
        dialog.end_actions().append(&cancel);
        dialog.end_actions().append(&confirm);
        dialog.set_cancel(&cancel);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !dialog.choose(&confirm).await {
                return;
            }
            let Some(tabs) = weak.upgrade() else {
                return;
            };
            let result_title = l10n::t("object_tree.table_action_result");
            if !current() || tabs.has_schema_apply_in_flight() {
                message(
                    &tabs.root,
                    result_title,
                    l10n::t("object_tree.target_unavailable"),
                );
                return;
            }
            let editors = tabs.table_action_editors();
            let impact = match tabs
                .resolve_table_action_impact(&object, action, &editors)
                .await
            {
                Ok(impact)
                    if current()
                        && editors == tabs.table_action_editors()
                        && !tabs.has_schema_apply_in_flight() =>
                {
                    impact
                }
                _ => {
                    message(
                        &tabs.root,
                        result_title,
                        l10n::t("object_tree.target_unavailable"),
                    );
                    return;
                }
            };
            if let Err(reason) = tabs.guard_table_action(&editors, &impact) {
                message(&tabs.root, result_title, &reason);
                return;
            }
            tabs.schema_applying.set(true);
            let progress =
                loading_modeless(&tabs.root, l10n::t("object_tree.table_action_running"));
            let result = tabs
                .context
                .worker
                .execute_table_action(ExecuteTableActionRequest {
                    object: Some(object.clone()),
                    action: action.wire() as i32,
                    acknowledge_risk: true,
                    unrelated_editors: editors
                        .iter()
                        .zip(&impact)
                        .filter(|(_, relation)| **relation == TableActionRelation::UnrelatedTable)
                        .map(|(editor, _)| DisconnectedTableActionEditor {
                            object: Some(editor.object.clone()),
                            proof_id: editor.disconnected_query_id.clone().unwrap_or_default(),
                        })
                        .collect(),
                })
                .await;
            if let Err(SettlementError::Rejected(reason)) = &result {
                tabs.schema_applying.set(false);
                drop(progress);
                message(&tabs.root, result_title, reason);
                return;
            }
            let current_editors = tabs.table_action_editors();
            let current_impact = if current_editors == editors {
                impact
            } else {
                let previous = |candidate| {
                    editors
                        .iter()
                        .position(|editor| editor == candidate)
                        .map_or(TableActionRelation::Unverified, |index| impact[index])
                };
                let resolved = tabs
                    .resolve_table_action_impact(&object, action, &current_editors)
                    .await
                    .ok();
                current_editors
                    .iter()
                    .enumerate()
                    .map(|(index, candidate)| {
                        resolved
                            .as_ref()
                            .map(|relations| relations[index])
                            .filter(|relation| *relation != TableActionRelation::Unverified)
                            .unwrap_or_else(|| previous(candidate))
                    })
                    .collect()
            };
            tabs.schema_applying.set(false);
            drop(progress);
            tabs.refresh_table_action(
                &profile,
                revision,
                &object,
                result.is_ok(),
                &current_editors,
                &current_impact,
            );
            match result {
                Ok(()) => message(
                    &tabs.root,
                    result_title,
                    l10n::t("object_tree.table_action_done"),
                ),
                Err(reason) => message(&tabs.root, result_title, &reason.to_string()),
            }
        });
    }

    fn table_action_editors(&self) -> Vec<EditorScope> {
        self.tabs()
            .into_iter()
            .filter_map(|tab| {
                if tab.data.is_none() && tab.sql.is_none() {
                    return None;
                }
                let reference = tab
                    .data
                    .as_ref()
                    .and_then(|data| data.table_reference())
                    .or_else(|| tab.sql.as_ref().and_then(|sql| sql.schema_edit_target()));
                let mut object = reference.unwrap_or_else(|| ObjectRef {
                    kind: ObjectKind::Table as i32,
                    ..Default::default()
                });
                let session = tab.session();
                let disconnected_query_id = if session.is_none() {
                    tab.sql
                        .as_ref()
                        .and_then(|sql| sql.disconnected_edit_query_id())
                } else {
                    None
                };
                if disconnected_query_id.is_none() {
                    object.session_id = session.unwrap_or_default();
                }
                Some(EditorScope {
                    id: tab.id.clone(),
                    object,
                    disconnected_query_id,
                })
            })
            .collect()
    }

    async fn resolve_table_action_impact(
        &self,
        target: &ObjectRef,
        action: Action,
        editors: &[EditorScope],
    ) -> Result<Vec<TableActionRelation>, String> {
        self.context
            .worker
            .resolve_table_action_impact(ResolveTableActionImpactRequest {
                target: Some(target.clone()),
                action: action.wire() as i32,
                editors: editors.iter().map(|editor| editor.object.clone()).collect(),
                disconnected_query_ids: editors
                    .iter()
                    .enumerate()
                    .filter_map(|(index, editor)| {
                        Some((
                            u32::try_from(index).ok()?,
                            editor.disconnected_query_id.clone()?,
                        ))
                    })
                    .collect(),
            })
            .await
    }

    fn guard_table_action(
        &self,
        editors: &[EditorScope],
        impact: &[TableActionRelation],
    ) -> Result<(), String> {
        for (editor, relation) in editors.iter().zip(impact) {
            if *relation == TableActionRelation::DifferentDomain {
                continue;
            }
            let Some(tab) = self.by_id(&editor.id) else {
                continue;
            };
            let reason = if let Some(data) = &tab.data {
                if data.schema_has_pending_edits() {
                    Some("object_tree.schema_conflict_data")
                } else if data.schema_has_activity() {
                    Some("object_tree.schema_conflict_activity")
                } else {
                    None
                }
            } else if let Some(sql) = &tab.sql {
                let has_activity = sql.write_outcome_unknown()
                    || sql.transaction_gate().is_some()
                    || sql.schema_has_cursor();
                if *relation == TableActionRelation::UnrelatedTable
                    && editor.disconnected_query_id.is_some()
                    && tab.session().is_none()
                {
                    has_activity.then_some("object_tree.schema_conflict_activity")
                } else if sql.has_pending_result_edits() {
                    Some("object_tree.schema_conflict_results")
                } else if has_activity {
                    Some("object_tree.schema_conflict_activity")
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(key) = reason {
                return Err(l10n::tf(key, &[("tab", tab.page.title().to_string())]));
            }
        }
        Ok(())
    }

    fn refresh_table_action(
        &self,
        profile: &str,
        revision: u64,
        target: &ObjectRef,
        confirmed: bool,
        editors: &[EditorScope],
        impact: &[TableActionRelation],
    ) {
        let live_editors = self.table_action_editors();
        for (editor, relation) in editors.iter().zip(impact) {
            if matches!(
                relation,
                TableActionRelation::DifferentDomain | TableActionRelation::UnrelatedTable
            ) || !live_editors.contains(editor)
            {
                continue;
            }
            let Some(tab) = self.by_id(&editor.id) else {
                continue;
            };
            if tab.session().as_deref() != Some(editor.object.session_id.as_str()) {
                continue;
            }
            if let Some(data) = &tab.data
                && tab.session().is_some()
                && !data.structure_is_missing()
            {
                self.context.worker.invalidate_table(&tab.id);
                data.invalidate_structure(None, false);
                if confirmed && *relation == TableActionRelation::SameDomain {
                    data.retry_structure();
                }
            }
            if let Some(page) = &tab.sql
                && page.schema_edit_target().is_some()
            {
                page.invalidate_result_structure();
            }
        }
        if confirmed {
            let mut change = structure::Change::default();
            change.objects.push(target.clone());
            if let Some(commands) = self
                .objects
                .borrow()
                .as_ref()
                .and_then(|page| page.commands.borrow().clone())
            {
                commands.refresh_structure_scopes(profile, revision, &change);
            }
        }
    }
}
