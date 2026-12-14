//! Native presentation for structure operation progress and receipts.

use adw::prelude::*;

use crate::proto::services::v1::{
    PreviewPlanResponse, SchemaOperation, SchemaOperationState, SchemaStepState,
};
use crate::schema_dialog::{SchemaDialog, Size};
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
    progress(parent, l10n::t("table_design.applying"), true, |body| {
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
    progress(parent, title, true, |_| {})
}

/// Show settlement progress without blocking unrelated work in the parent window.
pub(crate) fn loading_modeless(parent: &impl IsA<gtk::Widget>, title: &str) -> Progress {
    progress(parent, title, false, |_| {})
}

fn progress(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    modal: bool,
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
    window.set_modal(modal);
    window.set_deletable(false);
    window.connect_close_request(|_| gtk::glib::Propagation::Stop);
    dialog.present();
    Progress(Some(window.clone()))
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
        "mysql" => "MySQL",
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

pub(crate) fn confirmed_warning(operation: &SchemaOperation) -> Option<&'static str> {
    operation.steps.iter().find_map(|step| {
        (step.state == SchemaStepState::Confirmed as i32
            && step.error_code.as_deref() == Some("schema.view_alter_warning"))
        .then(|| l10n::t("view_design.alter_saved_warning"))
    })
}

fn reason_key(code: &str) -> Option<&'static str> {
    match code {
        "schema.stale" => Some("table_design.plan_stale"),
        "schema.blocked" => Some("table_design.plan_evidence"),
        "schema.conflict_busy" => Some("table_design.operation_conflict"),
        "schema.unsettled" => Some("table_design.operation_locked"),
        "schema.name_conflict" => Some("table_design.target_exists"),
        "schema.view_projection_changed" => Some("view_design.alter_projection_changed"),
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
