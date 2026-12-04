//! Native presentation for structure operation progress and receipts.

use std::cell::Cell;

use adw::prelude::*;

use crate::proto::services::v1::{
    PreviewPlanResponse, ReadSnapshotResponse, SchemaOperation, SchemaOperationState,
    SchemaStepState,
};
use crate::schema_dialog::{SchemaDialog, Size};
use crate::sql_editor::SqlEditor;
use crate::table_design::plan::target_text;
use crate::{l10n, layout};

pub(crate) fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label
}

pub(crate) fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(child)
        .build()
}

pub(crate) fn message(parent: &impl IsA<gtk::Widget>, title: &str, text: &str) {
    let Some(dialog) = SchemaDialog::new(parent, title, Size::Settlement) else {
        return;
    };
    dialog.content().append(&scroll(&label(text)));
    add_close(&dialog);
    dialog.present();
}

/// Transient presentation owns its window only. Settlement stays in the worker.
pub(crate) struct Progress(Option<gtk::Window>);

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(window) = self.0.take() {
            window.destroy();
        }
    }
}

pub(crate) fn busy_dialog(
    parent: &impl IsA<gtk::Widget>,
    plan: &PreviewPlanResponse,
    driver: Option<&str>,
) -> Progress {
    progress(parent, l10n::t("table_design.applying"), |body| {
        let targets = plan
            .steps
            .iter()
            .flat_map(|step| {
                if step.affected_targets.is_empty() {
                    step.target.as_slice()
                } else {
                    step.affected_targets.as_slice()
                }
            })
            .map(target_text)
            .collect::<Vec<_>>()
            .join("\n");
        append_context(body, &targets, driver);
        body.append(&label(l10n::t("table_design.waiting_receipt")));
    })
}

pub(crate) fn loading(parent: &impl IsA<gtk::Widget>, title: &str) -> Progress {
    progress(parent, title, |_| {})
}

fn progress(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    append: impl FnOnce(&gtk::Box),
) -> Progress {
    let Some(dialog) = SchemaDialog::new(parent, title, Size::Settlement) else {
        return Progress(None);
    };
    let body = gtk::Box::new(
        gtk::Orientation::Vertical,
        layout::metrics().schema_dialog_item_gap,
    );
    body.append(&adw::Spinner::builder().halign(gtk::Align::Start).build());
    append(&body);
    dialog.content().append(&scroll(&body));
    let window = dialog.window();
    window.set_deletable(false);
    window.connect_close_request(|_| gtk::glib::Propagation::Stop);
    dialog.present();
    Progress(Some(window.clone()))
}

pub(crate) fn show_current_structure(
    parent: &impl IsA<gtk::Widget>,
    snapshot: &ReadSnapshotResponse,
    driver: Option<&str>,
) {
    let title = l10n::t("table_design.current_structure_title");
    let Some(dialog) = SchemaDialog::new(parent, title, Size::Settlement) else {
        return;
    };
    if let Some(target) = snapshot.target.as_ref() {
        dialog.context().append(&label(&target_text(target)));
    }
    if snapshot.exists
        && let Some(ddl) = snapshot
            .native_definition
            .as_deref()
            .filter(|ddl| !ddl.is_empty())
    {
        let editor = SqlEditor::new_plan_preview();
        editor.set_dialect(driver);
        editor.set_sql(ddl);
        editor
            .view()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "object_tree.schema_recovery_structure",
            ))]);
        dialog.content().append(editor.widget());
    } else {
        let key = if snapshot.exists {
            "table_design.current_structure_unavailable"
        } else {
            "table_design.current_structure_missing"
        };
        dialog.content().append(&label(l10n::t(key)));
    }
    add_close(&dialog);
    dialog.present();
}

pub(crate) fn readback_failure(
    parent: &impl IsA<gtk::Widget>,
    retry: Option<impl FnOnce() + 'static>,
) {
    let Some(dialog) = SchemaDialog::new(
        parent,
        l10n::t("table_design.operation_succeeded"),
        Size::Settlement,
    ) else {
        return;
    };
    dialog
        .content()
        .append(&label(l10n::t("table_design.saved_structure_unavailable")));
    add_close(&dialog);
    if let Some(retry) = retry {
        add_retry(&dialog, l10n::t("table_design.retry_readback"), retry);
    }
    dialog.present();
}

fn add_retry(dialog: &SchemaDialog, caption: &str, retry: impl FnOnce() + 'static) {
    let button = SchemaDialog::button(caption);
    let window = dialog.window().downgrade();
    let retry = Cell::new(Some(retry));
    button.connect_clicked(move |_| {
        if let Some(window) = window.upgrade()
            && let Some(retry) = retry.take()
        {
            window.close();
            gtk::glib::idle_add_local_once(retry);
        }
    });
    dialog.end_actions().append(&button);
}

fn add_close(dialog: &SchemaDialog) {
    let close = SchemaDialog::button(l10n::t("object_tree.schema_close"));
    dialog.end_actions().append(&close);
    dialog.set_cancel(&close);
}

fn append_context(body: &gtk::Box, targets: &str, driver: Option<&str>) {
    if !targets.is_empty() {
        body.append(&label(targets));
    }
    if let Some(driver) = driver {
        let driver = label(driver_name(driver));
        driver.add_css_class("schema-dialog-summary");
        body.append(&driver);
    }
}

pub(crate) fn driver_name(driver: &str) -> &str {
    match driver {
        "sqlite" => "SQLite",
        "mariadb" => "MariaDB",
        id => id,
    }
}

pub(crate) fn operation_feedback(operation: &SchemaOperation) -> String {
    let status = l10n::t(match SchemaOperationState::try_from(operation.state) {
        Ok(SchemaOperationState::Partial) => "table_design.save_partial",
        _ if operation
            .steps
            .iter()
            .any(|step| step.state == SchemaStepState::RolledBack as i32) =>
        {
            "table_design.operation_rolled_back"
        }
        _ => "table_design.operation_failed",
    });
    operation
        .steps
        .iter()
        .find_map(|step| step.error_code.as_deref())
        .and_then(reason_key)
        .map_or_else(
            || status.to_owned(),
            |key| format!("{status} {}", l10n::t(key)),
        )
}

fn reason_key(code: &str) -> Option<&'static str> {
    match code {
        "schema.stale" => Some("table_design.plan_stale"),
        "schema.blocked" => Some("table_design.plan_evidence"),
        "schema.unsettled" => Some("table_design.plan_unsettled"),
        "schema.not_implemented" => Some("table_design.plan_unsupported"),
        "mariadb.permission_denied" | "sqlite.read_only" => Some("table_design.plan_permission"),
        "mariadb.object_not_found" | "sqlite.object_not_found" => {
            Some("table_design.missing_table")
        }
        "mariadb.deadlock" | "mariadb.query_active" | "sqlite.query_active" | "sqlite.busy" => {
            Some("table_design.operation_locked")
        }
        "mariadb.connection_failed" | "mariadb.session_closed" | "sqlite.session_closed" => {
            Some("table_design.disconnected")
        }
        _ => None,
    }
}
