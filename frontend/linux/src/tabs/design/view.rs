//! The single SQL editor and data preview for a view design.

mod chrome;
mod definition;

use super::{page::DesignPage, *};
use crate::backend::schema::ViewData;
use crate::layout::{Metrics, Tier};
use crate::proto::services::v1::{
    ReadSnapshotResponse, SchemaAvailability, SchemaFieldCapabilities, schema_draft_step::Action,
};
use crate::sql_editor::{EditorMode, SqlEditor};
use crate::sql_page::split::WorkspaceSplit;
use crate::table_design::chrome::name_row;
use crate::table_design::draft::{StructureBaseline, validate_name};
use chrome::{PreviewPane, Toolbar};
pub(super) use definition::format_snapshot_query;

enum State {
    Loading,
    Ready,
    Failed(String),
    Disconnected(String),
}

pub(super) struct ViewDesignPage {
    root: gtk::Box,
    heading: gtk::Box,
    toolbar: Rc<Toolbar>,
    split: Rc<WorkspaceSplit>,
    data_preview: PreviewPane,
    name: gtk::Entry,
    query: SqlEditor,
    status_row: gtk::Box,
    status: gtk::Label,
    retry: gtk::Button,
    state: RefCell<State>,
    revision: Cell<u64>,
    completion_epoch: Cell<u64>,
    draft_name: RefCell<String>,
    original_sql: RefCell<String>,
    baseline: RefCell<Option<StructureBaseline>>,
    writable: Cell<bool>,
    read_only_reason: Cell<&'static str>,
    can_preview: Cell<bool>,
    can_preview_draft: Cell<bool>,
    can_cancel: Cell<bool>,
    preview_source_tables: RefCell<Option<Vec<String>>>,
    previewing: Cell<bool>,
    preview_dispatched: Cell<bool>,
    preview_stopping: Cell<bool>,
    existing: Cell<bool>,
    populating: Cell<bool>,
    acknowledged: Cell<bool>,
    pending: Cell<bool>,
    blocked: Cell<bool>,
    retry_readback: Cell<bool>,
    feedback: RefCell<Option<String>>,
    retry_action: RefCell<Option<Box<dyn Fn()>>>,
    plan_action: RefCell<Option<Box<dyn Fn()>>>,
    run_action: RefCell<Option<Box<dyn Fn()>>>,
    stop_action: RefCell<Option<Box<dyn Fn()>>>,
    changed: Box<dyn Fn()>,
}

impl ViewDesignPage {
    pub(super) fn new(
        name: &str,
        scope: &str,
        existing: bool,
        driver: Option<&str>,
        changed: impl Fn() + 'static,
    ) -> Rc<Self> {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .vexpand(true)
            .build();
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "view_design.workspace",
        ))]);
        root.add_css_class("table-designer");

        let (heading, name_field) = name_row(l10n::t("view_design.name"), name, scope);
        root.append(&heading);

        let query = SqlEditor::new(EditorMode::View);
        query.set_dialect(driver);
        query
            .view()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "view_design.query",
            ))]);
        let toolbar = Toolbar::new();
        query.connect_format(toolbar.format.widget());
        root.append(toolbar.widget());
        let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_width_chars(1);
        status.add_css_class("design-status");
        status.add_css_class("dim-label");
        status_row.append(&status);
        let retry = gtk::Button::with_label(l10n::t("table_design.retry"));
        retry.add_css_class("design-action");
        retry.set_valign(gtk::Align::Center);
        status_row.append(&retry);
        root.append(&status_row);

        let data_preview = PreviewPane::new();
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .start_child(query.widget())
            .end_child(&data_preview.root)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(true)
            .shrink_end_child(true)
            .wide_handle(true)
            .vexpand(true)
            .build();
        paned.add_css_class("sqarvo-query-split");
        paned.add_css_class("view-preview-split");
        paned.update_property(&[
            gtk::accessible::Property::Label(l10n::t("view_design.preview_split")),
            gtk::accessible::Property::Description(l10n::t("table_design.split_help")),
        ]);
        let split = WorkspaceSplit::for_view_preview(paned.clone());
        if std::env::var_os("SQARVO_QA_VIEW_SPLIT").is_some() {
            let split = Rc::downgrade(&split);
            let last = RefCell::new(String::new());
            paned.add_tick_callback(move |paned, _| {
                let Some(split) = split.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if paned.is_mapped() && paned.end_child().is_some_and(|child| child.is_visible()) {
                    let report = format!("focused={} {}", paned.has_focus(), split.qa_probe());
                    if *last.borrow() != report {
                        eprintln!("[qa.view-split] {report}");
                        last.replace(report);
                    }
                }
                glib::ControlFlow::Continue
            });
        }
        root.append(&paned);

        let page = Rc::new(Self {
            root,
            heading,
            toolbar,
            split,
            data_preview,
            name: name_field,
            query,
            status_row,
            status,
            retry,
            state: RefCell::new(State::Loading),
            revision: Cell::new(0),
            completion_epoch: Cell::new(0),
            draft_name: RefCell::new(name.to_owned()),
            original_sql: RefCell::new(String::new()),
            baseline: RefCell::new(None),
            writable: Cell::new(false),
            read_only_reason: Cell::new("view_design.read_only"),
            can_preview: Cell::new(false),
            can_preview_draft: Cell::new(false),
            can_cancel: Cell::new(false),
            preview_source_tables: RefCell::new(None),
            previewing: Cell::new(false),
            preview_dispatched: Cell::new(false),
            preview_stopping: Cell::new(false),
            existing: Cell::new(existing),
            populating: Cell::new(false),
            acknowledged: Cell::new(false),
            pending: Cell::new(false),
            blocked: Cell::new(false),
            retry_readback: Cell::new(false),
            feedback: RefCell::new(None),
            retry_action: RefCell::new(None),
            plan_action: RefCell::new(None),
            run_action: RefCell::new(None),
            stop_action: RefCell::new(None),
            changed: Box::new(changed),
        });
        let weak = Rc::downgrade(&page);
        page.name.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.edited();
            }
        });
        let weak = Rc::downgrade(&page);
        page.query.buffer().connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.edited();
            }
        });
        let weak = Rc::downgrade(&page);
        page.toolbar.save.widget().connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && !page.previewing.get()
                && let Some(action) = page.plan_action.borrow().as_ref()
            {
                action();
            }
        });
        let weak = Rc::downgrade(&page);
        page.retry.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && let Some(action) = page.retry_action.borrow().as_ref()
            {
                action();
            }
        });
        let weak = Rc::downgrade(&page);
        page.toolbar.run.widget().connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && let Some(action) = page.run_action.borrow().as_ref()
            {
                action();
            }
        });
        let weak = Rc::downgrade(&page);
        page.toolbar.stop.widget().connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && let Some(action) = page.stop_action.borrow().as_ref()
            {
                action();
            }
        });
        let weak = Rc::downgrade(&page);
        page.data_preview.close.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && !page.previewing.get()
            {
                page.data_preview.set_shown(false);
                page.split.layout_changed();
                page.render();
                page.query.view().grab_focus();
            }
        });
        let weak = Rc::downgrade(&page);
        page.toolbar.restore.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.toolbar.restored();
                page.data_preview.set_shown(true);
                page.split.layout_changed();
                page.render();
            }
        });
        page.apply_metrics(crate::layout::current_tier(), &crate::layout::metrics());
        page.render();
        page
    }

    fn edited(&self) {
        if !self.populating.get() {
            self.bump_revision();
            self.data_preview.mark_stale();
            self.feedback.take();
            self.render();
        }
    }

    fn bump_revision(&self) {
        self.revision.set(self.revision.get().saturating_add(1));
    }

    fn query_text(&self) -> glib::GString {
        let buffer = self.query.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), true)
    }

    fn set_state(&self, state: State) {
        self.state.replace(state);
        self.render();
    }

    fn adopt(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>) {
        let Some(definition) = snapshot.native_definition.filter(|sql| !sql.is_empty()) else {
            self.mark_preview_stale();
            self.failed(l10n::t("view_design.definition_unavailable"));
            return;
        };
        let Some(target) = snapshot.target else {
            self.mark_preview_stale();
            self.failed(l10n::t("table_design.plan_evidence"));
            return;
        };
        let query = snapshot.view_query.filter(|sql| !sql.trim().is_empty());
        let has_query = query.is_some();
        let sql = query.unwrap_or(definition);
        let available =
            |action| snapshot.actions.get(action) == Some(&(SchemaAvailability::Available as i32));
        let can_preview = available("preview_view") && has_query;
        let preview_changed = self.name.text().as_str() != target.name
            || self.query_text().as_str() != sql
            || (self.can_preview.get() && !can_preview);
        self.can_preview.set(can_preview);
        let writable = available("alter_view")
            && has_query
            && !snapshot.fingerprint.is_empty()
            && snapshot
                .identity_evidence
                .as_ref()
                .is_some_and(|evidence| !evidence.is_empty());
        let supports = |capability| {
            snapshot.field_capabilities.as_ref().is_some_and(|caps| {
                caps.structure_capabilities
                    .iter()
                    .any(|value| value == capability)
            })
        };
        self.can_preview_draft
            .set(writable && supports("view.preview"));
        self.can_cancel.set(
            available("cancel_view_preview")
                || (self.can_preview_draft.get() && supports("view.preview.cancel")),
        );
        let alter_reason = if !has_query {
            "view_design.select_unavailable"
        } else if snapshot.actions.get("alter_view")
            == Some(&(SchemaAvailability::PermissionDenied as i32))
        {
            "view_design.alter_permission"
        } else {
            match snapshot
                .options
                .get("alter_view_reason")
                .map(String::as_str)
            {
                Some("native_definition") => "view_design.alter_native_definition",
                Some("dependencies") => "view_design.alter_dependencies",
                Some("concurrency") => "view_design.alter_concurrency",
                Some("session") => "view_design.alter_session",
                _ => "view_design.read_only",
            }
        };
        self.read_only_reason.set(alter_reason);
        self.baseline.replace(Some(StructureBaseline {
            fingerprint: snapshot.fingerprint,
            identity_evidence: snapshot.identity_evidence.unwrap_or_default(),
        }));
        self.populating.set(true);
        self.acknowledged.set(false);
        self.existing.set(true);
        self.writable.set(writable);
        self.name.set_text(&target.name);
        self.draft_name.replace(target.name);
        self.query.set_dialect(driver);
        self.query.set_sql(&sql);
        self.original_sql.replace(sql);
        self.populating.set(false);
        self.bump_revision();
        if preview_changed {
            self.data_preview.mark_stale();
        }
        self.set_state(State::Ready);
    }

    fn render(&self) {
        let state = self.state.borrow();
        let ready = matches!(*state, State::Ready);
        let writable = self.writable.get();
        let editable = ready && writable && !self.pending.get() && !self.blocked.get();
        let dirty = self.dirty();
        self.name.set_editable(editable && !self.existing.get());
        if self.name.is_editable() {
            self.name.remove_css_class("read-only");
        } else {
            self.name.add_css_class("read-only");
        }
        self.query.view().set_editable(editable);
        self.query.view().set_accepts_tab(editable);
        let previewing = self.previewing.get();
        let ready_reason = self.preview_disabled_reason(ready);
        self.toolbar.run.set_reason(ready_reason);
        self.toolbar.stop.set_reason(if !previewing {
            Some(l10n::t("view_design.preview_stop_idle"))
        } else if self.preview_stopping.get() {
            Some(l10n::t("view_design.preview_stopping"))
        } else if self.preview_dispatched.get() && !self.can_cancel.get() {
            Some(l10n::t("view_design.preview_stop_unsupported"))
        } else {
            None
        });
        let plan_reason = if previewing {
            Some(l10n::t("view_design.preview_running"))
        } else if !editable || !dirty {
            Some(l10n::t("table_design.draft_invalid_input"))
        } else {
            None
        };
        self.toolbar.save.set_reason(plan_reason);
        self.toolbar
            .set_actions(editable, writable, self.data_preview.restorable());
        let retry_visible = !self.pending.get()
            && (self.retry_readback.get() || matches!(*state, State::Failed(_)));
        self.retry.set_visible(retry_visible);
        self.retry.set_label(l10n::t(if self.retry_readback.get() {
            "table_design.retry_readback"
        } else {
            "table_design.retry"
        }));
        let default = match &*state {
            State::Loading => l10n::t("view_design.loading"),
            State::Failed(reason) | State::Disconnected(reason) => reason,
            State::Ready if !writable => l10n::t(self.read_only_reason.get()),
            State::Ready => "",
        };
        let feedback = self.feedback.borrow();
        let message = feedback.as_deref().unwrap_or(default);
        self.status.set_text(message);
        self.status
            .set_tooltip_text((!message.is_empty()).then_some(message));
        self.status.set_visible(!message.is_empty());
        self.status_row
            .set_visible(retry_visible || !message.is_empty());
        (self.changed)();
    }

    fn preview_disabled_reason(&self, ready: bool) -> Option<&'static str> {
        let key = if self.previewing.get() {
            "view_design.preview_running"
        } else if !ready || self.blocked.get() || self.pending.get() {
            "view_design.preview_context"
        } else if !(self.can_preview.get() || self.can_preview_draft.get() && self.dirty()) {
            "view_design.preview_unavailable"
        } else if self.query.is_preediting() {
            "table_design.draft_invalid_input"
        } else if self.query.buffer().char_count() == 0 {
            "view_design.missing_query"
        } else {
            return None;
        };
        Some(l10n::t(key))
    }

    pub(super) fn set_preview_actions(&self, run: Box<dyn Fn()>, stop: Box<dyn Fn()>) {
        self.run_action.replace(Some(run));
        self.stop_action.replace(Some(stop));
    }

    pub(super) fn start_preview(&self) -> Option<(String, u64)> {
        if self
            .preview_disabled_reason(matches!(*self.state.borrow(), State::Ready))
            .is_some()
        {
            return None;
        }
        let sql = self.query_text();
        (!sql.trim().is_empty()).then(|| (sql.to_string(), self.revision.get()))
    }

    pub(super) fn begin_preview(&self) {
        self.previewing.set(true);
        self.preview_dispatched.set(false);
        self.preview_stopping.set(false);
        self.preview_source_tables.take();
        self.data_preview.begin();
        self.split.layout_changed();
        self.render();
    }

    pub(super) fn preview_dispatched(&self) {
        self.preview_dispatched.set(true);
        self.render();
    }

    pub(super) fn can_stop_preview(&self) -> bool {
        !self.preview_stopping.get() && self.can_cancel.get()
    }

    pub(super) fn preview_stopping(&self) {
        self.preview_stopping.set(true);
        self.data_preview.stopping();
        self.render();
    }

    pub(super) fn preview_stop_unconfirmed(&self) {
        self.data_preview.stop_unconfirmed();
    }

    pub(super) fn preview_cancelled_before_dispatch(&self) {
        self.previewing.set(false);
        self.data_preview.cancel_pending();
        self.render();
    }

    pub(super) fn preview_failed(&self, message: &str) {
        self.previewing.set(false);
        self.data_preview.failed(message);
        self.render();
    }

    pub(super) fn preview_completed(&self, mut data: ViewData, revision: u64) {
        self.previewing.set(false);
        self.preview_source_tables
            .replace(data.source_tables.take());
        if self.revision.get() != revision {
            self.data_preview.mark_stale();
        }
        self.data_preview.complete(data);
        self.render();
    }

    pub(super) fn mark_preview_stale(&self) {
        self.data_preview.mark_stale();
        self.invalidate_completion_scope();
    }

    pub(super) fn invalidate_structure(
        &self,
        change: &structure::Change,
        catalog: &str,
        sqlite: bool,
    ) {
        if change.affects_view_data_preview(
            catalog,
            self.preview_source_tables.borrow().as_deref(),
            sqlite,
        ) {
            self.data_preview.mark_stale();
        }
        self.invalidate_completion_scope();
    }

    fn invalidate_completion_scope(&self) {
        self.completion_epoch
            .set(self.completion_epoch.get().wrapping_add(1));
        use sourceview5::prelude::ViewExt;
        self.query.source_view().completion().hide();
    }

    pub(super) fn completion_epoch(&self) -> u64 {
        self.completion_epoch.get()
    }

    pub(super) fn query_editor(&self) -> &SqlEditor {
        &self.query
    }
}

impl DesignPage for ViewDesignPage {
    fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn name(&self) -> String {
        self.name.text().to_string()
    }

    fn dirty(&self) -> bool {
        if self.acknowledged.get() {
            return false;
        }
        let original = self.original_sql.borrow();
        self.name.text().as_str() != self.draft_name.borrow().as_str()
            || if original.is_empty() {
                self.query.buffer().char_count() != 0
            } else {
                self.query_text().as_str() != original.as_str()
            }
    }

    fn loading(&self) {
        self.set_state(State::Loading);
    }

    fn failed(&self, reason: &str) {
        self.set_state(State::Failed(reason.to_owned()));
    }

    fn disconnected(&self, reason: &str) {
        self.set_state(State::Disconnected(reason.to_owned()));
    }

    fn set_retry(&self, action: Box<dyn Fn()>) {
        self.retry_action.replace(Some(action));
    }

    fn set_plan_action(&self, action: Box<dyn Fn()>) {
        self.plan_action.replace(Some(action));
    }

    fn ready_draft(&self, capabilities: SchemaFieldCapabilities) {
        let writable = !capabilities.read_only
            && capabilities
                .structure_capabilities
                .iter()
                .any(|value| value == "view.create");
        let supports = |action| {
            capabilities
                .structure_capabilities
                .iter()
                .any(|value| value == action)
        };
        self.can_preview.set(supports("view.preview"));
        self.can_cancel.set(supports("view.preview.cancel"));
        self.writable.set(writable);
        if writable {
            self.set_state(State::Ready);
        } else {
            self.failed(l10n::t("view_design.create_unavailable"));
        }
    }

    fn ready_snapshot(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>) {
        if !self.dirty() {
            self.adopt(snapshot, driver);
        }
    }

    fn install_readback(&self, snapshot: ReadSnapshotResponse, driver: Option<&str>) {
        self.adopt(snapshot, driver);
    }

    fn prepare_submission(self: Rc<Self>) -> Result<(u64, Submission), &'static str> {
        if !self.revision_is(self.revision.get())
            || self.pending.get()
            || self.previewing.get()
            || !self.writable.get()
        {
            return Err("table_design.plan_stale");
        }
        if !self.dirty() || self.query.is_preediting() {
            return Err("table_design.draft_invalid_input");
        }
        let target_name = self.name();
        validate_name(&target_name).map_err(|_| "view_design.missing_name")?;
        let query = self.query_text();
        if query.trim().is_empty() {
            return Err("view_design.missing_query");
        }
        let baseline = self.baseline.borrow().clone();
        let action = if baseline.is_some() {
            Action::AlterView(query.to_string())
        } else {
            Action::CreateView(query.to_string())
        };
        self.bump_revision();
        Ok((
            self.revision.get(),
            Submission {
                target_name,
                baseline,
                action,
            },
        ))
    }

    fn revision_is(&self, revision: u64) -> bool {
        matches!(*self.state.borrow(), State::Ready)
            && !self.blocked.get()
            && self.revision.get() == revision
    }

    fn take_plan_parent(&self) -> gtk::Widget {
        self.toolbar.save.widget().clone().upcast()
    }

    fn set_plan_feedback(
        &self,
        message: Option<String>,
        pending: bool,
        blocked: bool,
        retry: bool,
    ) {
        self.feedback.replace(message);
        self.pending.set(pending);
        self.blocked.set(blocked);
        self.retry_readback.set(retry);
        self.render();
    }

    fn acknowledge_saved_structure(&self) {
        self.acknowledged.set(true);
    }

    fn apply_metrics(&self, tier: Tier, metrics: &Metrics) {
        self.root.set_margin_start(metrics.table_grid_inset);
        self.root.set_margin_end(metrics.table_grid_inset);
        self.heading.set_height_request(metrics.table_top_height);
        self.heading.set_spacing(metrics.query_toolbar_item_gap);
        self.toolbar.apply_metrics(tier, metrics);
        self.name.set_height_request(metrics.table_top_button);
        self.retry.set_height_request(metrics.table_top_button);
        self.data_preview.apply_metrics(metrics);
        self.split.layout_changed();
        self.query.reapply_metrics();
    }
}
