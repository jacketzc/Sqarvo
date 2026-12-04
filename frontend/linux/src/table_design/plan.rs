//! The desktop plan preview shared by the designer and structure commands.

use std::{cell::RefCell, rc::Rc};

use adw::prelude::*;
use gtk::{gdk, glib, pango};

use crate::proto::services::v1::{
    PreviewPlanResponse, SchemaAtomicity, SchemaConcurrencyProtection, SchemaPlanStep, SchemaRisk,
    SchemaTarget,
};
use crate::schema_dialog::{SchemaDialog, Size};
use crate::sql_editor::SqlEditor;
use crate::{l10n, layout};

pub(crate) fn target_text(target: &SchemaTarget) -> String {
    [
        Some(target.catalog.as_str()),
        target.schema.as_deref(),
        Some(target.name.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
    .collect::<Vec<_>>()
    .join(".")
}

pub(crate) fn present_plan(
    parent: &impl IsA<gtk::Widget>,
    plan: &PreviewPlanResponse,
    driver: Option<&str>,
    apply: impl FnOnce() + 'static,
    copy: impl FnOnce(String) + 'static,
) {
    let Some(dialog) = SchemaDialog::new(parent, l10n::t("table_design.plan_title"), Size::Plan)
    else {
        return;
    };
    if parent.as_ref().is::<gtk::Button>() {
        dialog.return_focus_to(parent);
    }
    let destructive = plan
        .steps
        .iter()
        .any(|step| step.risk == SchemaRisk::Destructive as i32);
    dialog.context().append(&plan_context(plan, driver));
    dialog.content().append(&plan_risk(plan, destructive));
    dialog.content().append(&plan_steps(&plan.steps));

    // Preserve the bytes of every statement. Separators make the preview and
    // the independent query draft readable as a script.
    let sql = plan
        .steps
        .iter()
        .map(|step| step.sql.as_str())
        .collect::<Vec<_>>()
        .join(";\n\n");
    append_sql_preview(&dialog, &sql, driver);

    let copy_to_query = SchemaDialog::button(l10n::t("table_design.plan_copy"));
    let cancel = SchemaDialog::button(l10n::t("table_design.plan_cancel"));
    let confirm = SchemaDialog::button(l10n::t("table_design.plan_apply"));
    confirm.add_css_class("schema-dialog-confirm");
    if destructive {
        confirm.add_css_class("destructive-action");
    }
    dialog.start_actions().append(&copy_to_query);
    dialog.end_actions().append(&cancel);
    dialog.end_actions().append(&confirm);
    dialog.set_cancel(&cancel);

    // Keep Space and the accessible click action available. Enter is never a
    // confirmation path, including GTK's default activation on focus changes.
    confirm.set_receives_default(false);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(|_, key, _, _| {
        if matches!(
            key,
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter
        ) {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    confirm.add_controller(keys);

    let pending = Rc::new(RefCell::new(Some((apply, copy))));
    dialog.window().connect_unmap({
        let pending = Rc::clone(&pending);
        move |_| {
            pending.take();
        }
    });
    let window = dialog.window().downgrade();
    confirm.connect_clicked({
        let window = window.clone();
        let pending = Rc::clone(&pending);
        move |_| {
            if let Some(window) = window.upgrade().filter(WidgetExt::is_mapped)
                && let Some((apply, _)) = pending.take()
            {
                window.close();
                glib::idle_add_local_once(apply);
            }
        }
    });
    copy_to_query.connect_clicked(move |_| {
        if let Some(window) = window.upgrade().filter(WidgetExt::is_mapped)
            && let Some((_, copy)) = pending.take()
        {
            window.close();
            let sql = sql.clone();
            glib::idle_add_local_once(move || copy(sql));
        }
    });
    dialog.present();
}

fn readable_label(label: &str) -> gtk::Label {
    let widget = gtk::Label::new(Some(label));
    widget.set_xalign(0.0);
    widget.set_wrap(true);
    widget.set_wrap_mode(pango::WrapMode::WordChar);
    widget.set_selectable(true);
    widget
}

fn step_targets(step: &SchemaPlanStep) -> &[SchemaTarget] {
    if step.affected_targets.is_empty() {
        step.target.as_slice()
    } else {
        &step.affected_targets
    }
}

fn plan_context(plan: &PreviewPlanResponse, driver: Option<&str>) -> gtk::ScrolledWindow {
    let metrics = layout::metrics();
    let mut targets = Vec::new();
    for target in plan.steps.iter().flat_map(step_targets) {
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    let count = l10n::tf_n(
        "table_design.plan_step_count",
        plan.steps.len() as i64,
        &[("count", plan.steps.len().to_string())],
    );
    let driver = match driver {
        Some("sqlite") => l10n::t("tabs.query_editor_dialect_sqlite"),
        Some("mariadb") => l10n::t("tabs.query_editor_dialect_mariadb"),
        Some("mysql") => l10n::t("tabs.query_editor_dialect_mysql"),
        Some(driver) => driver,
        None => l10n::t("table_design.unknown"),
    };
    let targets = targets
        .into_iter()
        .map(target_text)
        .collect::<Vec<_>>()
        .join(", ");
    let summary = if targets.is_empty() {
        format!("{driver} · {count}")
    } else {
        format!("{targets} · {driver} · {count}")
    };
    let label = readable_label(&summary);
    label.add_css_class("schema-dialog-plan-context");
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(metrics.schema_dialog_step_height)
        .child(&label)
        .build()
}

fn plan_risk(plan: &PreviewPlanResponse, destructive: bool) -> gtk::Box {
    let metrics = layout::metrics();
    let atomicity = SchemaAtomicity::try_from(plan.atomicity).ok();
    let (title, details) = match atomicity {
        Some(SchemaAtomicity::Transactional) => {
            ("table_design.plan_transaction", "table_design.atomic")
        }
        Some(SchemaAtomicity::ImplicitCommit) => (
            "table_design.plan_implicit_title",
            "table_design.implicit_commit",
        ),
        _ => ("table_design.unknown", "table_design.plan_evidence"),
    };
    let implicit = atomicity == Some(SchemaAtomicity::ImplicitCommit);
    let notice = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
    let icon = gtk::Image::from_icon_name(if destructive || implicit {
        "dialog-warning-symbolic"
    } else {
        "dialog-information-symbolic"
    });
    icon.set_pixel_size(metrics.icon_box);
    icon.set_valign(gtk::Align::Start);
    let description = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let severity = readable_label(l10n::t(if destructive {
        "table_design.risk_destructive"
    } else {
        title
    }));
    severity.add_css_class("schema-dialog-risk");
    if destructive {
        severity.add_css_class("error");
        icon.add_css_class("error");
    } else if implicit {
        severity.add_css_class("warning");
        icon.add_css_class("warning");
    }
    description.append(&severity);
    if destructive {
        description.append(&readable_label(l10n::t("table_design.impact_remove")));
    }
    description.append(&readable_label(l10n::t(details)));
    if plan
        .steps
        .iter()
        .any(|step| step.concurrency_protection == SchemaConcurrencyProtection::Optimistic as i32)
    {
        description.append(&readable_label(l10n::t("table_design.plan_optimistic")));
    }
    notice.append(&icon);
    notice.append(&description);
    notice
}

fn plan_steps(steps: &[SchemaPlanStep]) -> gtk::Expander {
    let metrics = layout::metrics();
    let list = gtk::ListBox::new();
    list.add_css_class("schema-dialog-step-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for (index, step) in steps.iter().enumerate() {
        let row = gtk::ListBoxRow::new();
        row.set_activatable(false);
        row.set_selectable(false);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
        content.set_size_request(-1, metrics.schema_dialog_step_height);
        content.add_css_class("schema-dialog-step");
        let number = readable_label(&format!("{}.", index + 1));
        number.set_valign(gtk::Align::Start);
        number.add_css_class("dim-label");
        content.append(&number);

        let details = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let targets = step_targets(step)
            .iter()
            .map(target_text)
            .collect::<Vec<_>>();
        details.append(&readable_label(&targets.join(" → ")));
        let risk = l10n::t(match SchemaRisk::try_from(step.risk) {
            Ok(SchemaRisk::Additive) => "table_design.risk_additive",
            Ok(SchemaRisk::Structural) => "table_design.risk_structural",
            Ok(SchemaRisk::Destructive) => "table_design.risk_destructive",
            _ => "table_design.unknown",
        });
        let action = l10n::t(match step.action.as_str() {
            "create_table" => "table_design.new_table",
            "add_column" => "table_design.plan_add_column",
            "drop_column" => "table_design.plan_drop_column",
            "rename_column" => "table_design.plan_rename_column",
            "rename_table" => "table_design.plan_rename_table",
            "drop_table" => "table_design.plan_drop_table",
            "create_view" => "view_design.plan_create",
            "alter_view" => "view_design.plan_alter",
            "drop_view" => "view_design.plan_drop",
            "create_index" => "table_design.plan_create_index",
            "drop_index" => "table_design.plan_drop_index",
            _ => "table_design.unknown",
        });
        let impact = l10n::t(match step.impact.as_str() {
            "adds_structure" => "table_design.impact_add",
            "removes_stored_data" => "table_design.impact_remove",
            "changes_identifiers_or_indexes" => "table_design.impact_change",
            _ => "table_design.plan_evidence",
        });

        let dependencies = if step.dependencies.is_empty() {
            l10n::t("table_design.plan_no_dependencies").to_owned()
        } else {
            let objects = step
                .dependencies
                .iter()
                .map(|dependency| format!("{} {}", dependency.kind, dependency.name))
                .collect::<Vec<_>>()
                .join(", ");
            l10n::tf("table_design.plan_dependencies", &[("objects", objects)])
        };
        let information = readable_label(&format!("{action} · {risk} · {impact} {dependencies}"));
        information.add_css_class("schema-dialog-step-note");
        details.append(&information);

        content.append(&details);
        row.set_child(Some(&content));
        list.append(&row);
    }
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(metrics.schema_dialog_steps_max_height)
        .child(&list)
        .build();
    scroll.set_focusable(true);
    let title = l10n::t("table_design.plan_steps");
    let expander = gtk::Expander::new(Some(title));
    expander.set_resize_toplevel(false);
    expander.set_child(Some(&scroll));
    expander.set_expanded(true);
    expander.update_property(&[gtk::accessible::Property::Label(title)]);
    expander
}

fn append_sql_preview(dialog: &SchemaDialog, sql: &str, driver: Option<&str>) {
    let metrics = layout::metrics();
    let editor = Rc::new(SqlEditor::new_plan_preview());
    editor.set_sql(sql);
    editor.set_dialect(driver);
    editor
        .view()
        .update_property(&[gtk::accessible::Property::Label(l10n::t(
            "table_design.plan_sql",
        ))]);
    let scroller = editor.scroll();
    scroller.set_min_content_height(metrics.schema_dialog_sql_min_height);
    scroller.add_css_class("schema-dialog-sql");
    editor.widget().set_vexpand(true);

    let heading = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
    let caption = readable_label(l10n::t("table_design.plan_sql_caption"));
    caption.set_hexpand(true);
    let find_title = l10n::t("tabs.query_edit_find");
    let find = SchemaDialog::button(find_title);
    let find_content = gtk::Box::new(gtk::Orientation::Horizontal, metrics.schema_dialog_item_gap);
    let find_icon = gtk::Image::from_icon_name(match layout::current_tier() {
        layout::Tier::Compact => "sqarvo-phase3-find-16-symbolic",
        layout::Tier::Comfortable => "sqarvo-phase3-find-20-symbolic",
        layout::Tier::Large => "sqarvo-phase3-find-24-symbolic",
    });
    find_icon.set_pixel_size(metrics.icon_box);
    find_content.append(&find_icon);
    let find_label = gtk::Label::new(Some(find_title));
    find_content.append(&find_label);
    find.set_child(Some(&find_content));
    find.set_tooltip_text(Some(find_title));
    find.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        find_label.upcast_ref()
    ])]);
    find.update_property(&[
        gtk::accessible::Property::Label(find_title),
        gtk::accessible::Property::KeyShortcuts("Control+F"),
    ]);
    let copy = SchemaDialog::button(l10n::t("table_design.plan_copy_sql"));
    editor.connect_preview_toolbar(&find, &copy);
    heading.append(&caption);
    heading.append(&find);
    heading.append(&copy);
    let preview = gtk::Box::new(gtk::Orientation::Vertical, 0);
    preview.set_vexpand(true);
    preview.append(&heading);
    preview.append(editor.widget());
    dialog.content().append(&preview);

    // When focus moves outside the editor, the first Escape still dismisses
    // the local find panel. The overlay handles Escape while it owns focus.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if key == gdk::Key::Escape
            && (modifiers & gtk::accelerator_get_default_mod_mask()).is_empty()
            && editor.dismiss_unfocused_panel()
        {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    dialog.window().add_controller(keys);
}
