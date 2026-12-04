//! Native table designer. Every edit goes to a local draft, with reads owned by the workspace.

mod chrome;
mod constraints;
pub(crate) mod draft;
mod grid;
mod indexes;
mod options;
pub(crate) mod plan;
mod properties;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};

use crate::grid_style;
use crate::icons;
use crate::l10n;
use crate::layout::{self, Metrics, Tier};
use chrome::{ActionBar, ActionButton, DesignSplit};
use constraints::{ConstraintEdit, ConstraintPage};
use draft::{Draft, DraftError, FieldEdit, FieldId, NAME_MAX_CHARS, Submission};
use grid::FieldGrid;
use indexes::{IndexEdit, IndexPage};
use options::{OptionEdit, OptionsPage};
use properties::FieldProperties;

#[derive(Default)]
enum ReadState {
    #[default]
    Loading,
    Ready,
    Failed(String),
    Disconnected(String),
}

#[derive(Clone, Copy)]
enum Action {
    Add,
    Remove,
    MoveUp,
    MoveDown,
    Undo,
}

impl Action {
    const FIELD_ACTIONS: [Self; 4] = [Self::Add, Self::Remove, Self::MoveUp, Self::MoveDown];

    fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Add => "table_design.add",
            Self::Remove => "table_design.remove",
            Self::MoveUp => "table_design.move_up",
            Self::MoveDown => "table_design.move_down",
            Self::Undo => "table_design.undo",
        })
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Add => icons::ADD_ROW,
            Self::Remove => icons::DELETE_ROWS,
            Self::MoveUp => "go-up-symbolic",
            Self::MoveDown => "go-down-symbolic",
            Self::Undo => icons::UNDO_CHANGE,
        }
    }

    fn direction(self) -> i32 {
        match self {
            Self::MoveUp => -1,
            Self::MoveDown => 1,
            _ => 0,
        }
    }

    fn caption(self) -> &'static str {
        l10n::t(match self {
            Self::Add => "table_design.action_add_short",
            Self::Remove => "table_design.action_remove_short",
            Self::MoveUp => "table_design.action_move_up_short",
            Self::MoveDown => "table_design.action_move_down_short",
            Self::Undo => "table_design.undo",
        })
    }
}

const SECTIONS: [(&str, &str); 4] = [
    ("fields", "table_design.fields"),
    ("indexes", "table_design.indexes"),
    ("constraints", "table_design.constraints"),
    ("options", "table_design.options"),
];

fn section_navigation() -> (gtk::Box, [gtk::ToggleButton; 4]) {
    let group = accessible_box(
        gtk::Orientation::Horizontal,
        gtk::AccessibleRole::Group,
        "table_design.sections",
    );
    let buttons = SECTIONS.map(|(_, key)| {
        let button = gtk::ToggleButton::with_label(l10n::t(key));
        button.add_css_class("design-nav-button");
        button.set_valign(gtk::Align::Center);
        group.append(&button);
        button
    });
    for button in &buttons[1..] {
        button.set_group(Some(&buttons[0]));
    }
    buttons[0].set_active(true);
    (group, buttons)
}

/// An independent workspace page with an immutable loaded baseline and an undoable local draft.
pub(crate) struct TableDesignPage {
    root: gtk::Box,
    heading: gtk::Box,
    name: gtk::Entry,
    section_row: gtk::Box,
    section_navigation: gtk::Box,
    section_buttons: [gtk::ToggleButton; 4],
    status: gtk::Label,
    retry: gtk::Button,
    retry_action: RefCell<Option<Box<dyn Fn()>>>,
    plan_action: RefCell<Option<Box<dyn Fn()>>>,
    plan_buttons: [gtk::Button; 2],
    plan_origin: Cell<Option<glib::WeakRef<gtk::Button>>>,
    plan_message: RefCell<Option<String>>,
    plan_pending: Cell<bool>,
    plan_blocked: Cell<bool>,
    retry_readback: Cell<bool>,
    write_acknowledged: Cell<bool>,
    revision: Cell<u64>,
    grid: FieldGrid,
    empty: gtk::Label,
    field_actions: ActionBar,
    actions: [ActionButton; 4],
    sections: gtk::Stack,
    split: DesignSplit,
    properties_scroll: gtk::ScrolledWindow,
    properties: FieldProperties,
    indexes: IndexPage,
    constraints: ConstraintPage,
    options: OptionsPage,
    read_state: RefCell<ReadState>,
    draft: RefCell<Option<Draft>>,
    edit_error: Cell<Option<&'static str>>,
    pending_grid: Cell<bool>,
    syncing_name: Cell<bool>,
    rendering: Cell<bool>,
    render_pending: Cell<bool>,
    presented_field: Cell<Option<FieldId>>,
    selection_override: Cell<Option<Option<FieldId>>>,
    reveal: Cell<Option<FieldId>>,
    changed: Box<dyn Fn()>,
}

impl TableDesignPage {
    pub(crate) fn new(name: &str, target_label: &str, changed: impl Fn() + 'static) -> Rc<Self> {
        let page = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let root = accessible_box(
                gtk::Orientation::Vertical,
                gtk::AccessibleRole::Group,
                "table_design.workspace",
            );
            root.set_vexpand(true);
            root.add_css_class("table-designer");
            let actions = Action::FIELD_ACTIONS.map(|action| {
                ActionButton::with_caption(action.icon(), action.label(), action.caption())
            });
            let section_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            section_row.add_css_class("design-section-row");
            let (section_navigation, section_buttons) = section_navigation();
            section_row.append(&section_navigation);
            let status = gtk::Label::new(None);
            status.set_xalign(1.0);
            status.set_hexpand(true);
            status.set_ellipsize(gtk::pango::EllipsizeMode::End);
            status.set_width_chars(1);
            status.add_css_class("design-status");
            status.add_css_class("dim-label");
            section_row.append(&status);
            let retry = gtk::Button::with_label(l10n::t("table_design.retry"));
            retry.add_css_class("design-action");
            retry.set_valign(gtk::Align::Center);
            retry.set_visible(false);
            section_row.append(&retry);
            let plan_buttons = ["table_design.preview", "table_design.save"].map(|key| {
                let button = gtk::Button::with_label(l10n::t(key));
                button.add_css_class("design-action");
                button.set_valign(gtk::Align::Center);
                section_row.append(&button);
                button
            });

            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            heading.add_css_class("design-name-row");
            let name_label = gtk::Label::new(Some(l10n::t("table_design.table_name")));
            let name_and_scope = gtk::Grid::builder()
                .column_homogeneous(true)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            let name = gtk::Entry::builder()
                .text(name)
                .width_chars(1)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            name.add_css_class("design-table-name");
            name.connect_editable_notify(|entry| {
                if entry.is_editable() {
                    entry.remove_css_class("read-only");
                } else {
                    entry.add_css_class("read-only");
                }
            });
            name.update_property(&[gtk::accessible::Property::Label(l10n::t(
                "table_design.table_name",
            ))]);
            heading.append(&name_label);
            name_and_scope.attach(&name, 0, 0, 1, 1);
            let target = gtk::Label::new(Some(target_label));
            target.set_ellipsize(gtk::pango::EllipsizeMode::End);
            target.set_width_chars(1);
            target.set_hexpand(true);
            target.set_xalign(1.0);
            target.set_tooltip_text(Some(target_label));
            target.add_css_class("dim-label");
            name_and_scope.attach(&target, 1, 0, 3, 1);
            heading.append(&name_and_scope);
            root.append(&heading);
            root.append(&section_row);

            let (rename_page, pending_page) = (weak.clone(), weak.clone());
            let grid = FieldGrid::new(
                move |id, text| {
                    rename_page
                        .upgrade()
                        .is_some_and(|page| page.edit_field(id, FieldEdit::Name(text)).is_ok())
                },
                move |pending| {
                    if let Some(page) = pending_page.upgrade() {
                        page.pending_grid.set(pending);
                        page.pending_changed();
                    }
                },
            );
            let fields = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let grid_frame = grid_style::frame(&grid_style::viewport(grid.view()));
            grid_frame.set_vexpand(true);
            let empty = gtk::Label::new(Some(l10n::t("table_design.empty")));
            empty.add_css_class("dim-label");
            empty.set_halign(gtk::Align::Center);
            empty.set_valign(gtk::Align::Center);
            empty.set_can_target(false);
            grid_frame.add_overlay(&empty);
            fields.append(&grid_frame);

            let field_actions = ActionBar::new(l10n::t("table_design.field_actions"));
            for action in &actions {
                field_actions.append(action.widget());
            }
            fields.append(field_actions.widget());

            let (edit_page, pending_page) = (weak.clone(), weak.clone());
            let properties = FieldProperties::new(
                move |id, edit| {
                    edit_page
                        .upgrade()
                        .ok_or(DraftError::ReadOnly)?
                        .edit_field(id, edit)
                },
                move || {
                    if let Some(page) = pending_page.upgrade() {
                        page.pending_changed();
                    }
                },
            );
            let properties_scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Automatic)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .propagate_natural_height(false)
                .child(properties.widget())
                .build();
            let split =
                DesignSplit::new(&fields, &properties_scroll, l10n::t("table_design.fields"));
            let index_page = weak.clone();
            let indexes = IndexPage::new(move |edit| {
                index_page
                    .upgrade()
                    .ok_or(DraftError::ReadOnly)?
                    .edit_structure(StructureEdit::Index(edit))
            });
            let constraint_page = weak.clone();
            let constraints = ConstraintPage::new(move |edit| {
                constraint_page
                    .upgrade()
                    .ok_or(DraftError::ReadOnly)?
                    .edit_structure(StructureEdit::Constraint(edit))
            });
            let options_page = weak.clone();
            let pending_options_page = weak.clone();
            let options = OptionsPage::new(
                move |edit| {
                    options_page
                        .upgrade()
                        .ok_or(DraftError::ReadOnly)?
                        .edit_structure(StructureEdit::Option(edit))
                },
                move || {
                    if let Some(page) = pending_options_page.upgrade() {
                        page.pending_changed();
                    }
                },
            );
            let sections = gtk::Stack::builder()
                .vexpand(true)
                .hhomogeneous(false)
                .vhomogeneous(false)
                .build();
            sections.add_named(split.widget(), Some("fields"));
            sections.add_named(indexes.widget(), Some("indexes"));
            sections.add_named(constraints.widget(), Some("constraints"));
            sections.add_named(options.widget(), Some("options"));
            root.append(&sections);

            Self {
                root,
                heading,
                name,
                section_row,
                section_navigation,
                section_buttons,
                status,
                retry,
                retry_action: RefCell::new(None),
                plan_action: RefCell::new(None),
                plan_buttons,
                plan_origin: Cell::new(None),
                plan_message: RefCell::new(None),
                plan_pending: Cell::new(false),
                plan_blocked: Cell::new(false),
                retry_readback: Cell::new(false),
                write_acknowledged: Cell::new(false),
                revision: Cell::new(0),
                grid,
                empty,
                field_actions,
                actions,
                sections,
                split,
                properties_scroll,
                properties,
                indexes,
                constraints,
                options,
                read_state: RefCell::new(ReadState::default()),
                draft: RefCell::new(None),
                edit_error: Cell::new(None),
                pending_grid: Cell::new(false),
                syncing_name: Cell::new(false),
                rendering: Cell::new(false),
                render_pending: Cell::new(false),
                presented_field: Cell::new(None),
                selection_override: Cell::new(None),
                reveal: Cell::new(None),
                changed: Box::new(changed),
            }
        });
        page.connect_signals();
        page.apply_metrics(layout::current_tier(), &layout::metrics());
        page.render();
        page
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(crate) fn name(&self) -> String {
        self.draft.borrow().as_ref().map_or_else(
            || self.name.text().to_string(),
            |draft| draft.name().to_owned(),
        )
    }

    pub(crate) fn dirty(&self) -> bool {
        if self.write_acknowledged.get() {
            return false;
        }
        let draft = self.draft.borrow();
        draft
            .as_ref()
            .is_some_and(|draft| draft.dirty() || self.name.text().as_str() != draft.name())
            || self.pending_grid.get()
            || self.properties.has_pending_edit()
            || self.options.has_pending_edit()
    }

    pub(crate) fn loading(&self) {
        self.set_state(ReadState::Loading);
    }

    pub(crate) fn ready(&self, draft: Draft) {
        // A fresh read can populate a clean page. A retry or a delayed read must
        // preserve a local draft and its original baseline until explicitly discarded.
        if !self.dirty() {
            self.sync_name(draft.name());
            self.selection_override
                .set(Some(draft.fields().first().map(|field| field.id)));
            self.draft.replace(Some(draft));
        }
        self.set_state(ReadState::Ready);
    }

    pub(crate) fn failed(&self, message: &str) {
        self.set_state(ReadState::Failed(message.to_owned()));
    }

    pub(crate) fn disconnected(&self, message: &str) {
        self.set_state(ReadState::Disconnected(message.to_owned()));
    }

    pub(crate) fn set_plan_action(&self, action: impl Fn() + 'static) {
        self.plan_action.replace(Some(Box::new(action)));
    }

    pub(crate) fn take_plan_parent(&self) -> gtk::Widget {
        self.plan_origin
            .take()
            .and_then(|origin| origin.upgrade())
            .map_or_else(|| self.root.clone().upcast(), Cast::upcast)
    }

    pub(crate) fn requested_save(&self) -> bool {
        let origin = self.plan_origin.take();
        let save = origin.as_ref().and_then(glib::WeakRef::upgrade).as_ref()
            == Some(&self.plan_buttons[1]);
        self.plan_origin.set(origin);
        save
    }

    pub(crate) fn prepare_submission(self: &Rc<Self>) -> Result<(u64, Submission), &'static str> {
        if !self.is_ready() || self.plan_pending.get() || self.plan_blocked.get() {
            return Err("table_design.plan_stale");
        }
        self.grid.commit_inline();
        self.commit_name();
        if !self.properties.commit_pending()
            || !self.options.commit_pending()
            || self.pending_grid.get()
            || self.name() != self.name.text()
        {
            return Err("table_design.draft_invalid_input");
        }
        let draft = self.draft.borrow();
        let submission = draft
            .as_ref()
            .ok_or("table_design.plan_stale")?
            .submission()?;
        self.revision.set(self.revision.get().saturating_add(1));
        Ok((self.revision.get(), submission))
    }

    pub(crate) fn revision_is(&self, revision: u64) -> bool {
        self.is_ready() && !self.plan_blocked.get() && self.revision.get() == revision
    }

    pub(crate) fn set_plan_feedback(
        &self,
        message: Option<String>,
        pending: bool,
        blocked: bool,
        allow_readback: bool,
    ) {
        self.update_plan_feedback(message, pending, blocked, allow_readback);
    }

    fn update_plan_feedback(
        &self,
        message: Option<String>,
        pending: bool,
        blocked: bool,
        allow_readback: bool,
    ) {
        self.plan_message.replace(message);
        self.plan_pending.set(pending);
        self.plan_blocked.set(blocked);
        self.retry_readback.set(allow_readback);
        self.render();
    }

    pub(crate) fn install_readback(&self, draft: Draft) {
        self.write_acknowledged.set(false);
        self.sync_name(draft.name());
        self.selection_override
            .set(Some(draft.fields().first().map(|field| field.id)));
        self.draft.replace(Some(draft));
        self.plan_blocked.set(false);
        self.plan_pending.set(false);
        self.retry_readback.set(false);
        self.revision.set(self.revision.get().saturating_add(1));
        self.set_state(ReadState::Ready);
    }

    pub(crate) fn set_retry(&self, retry: impl Fn() + 'static) {
        self.retry_action.replace(Some(Box::new(retry)));
    }

    pub(crate) fn acknowledge_saved_structure(&self) {
        self.write_acknowledged.set(true);
    }

    pub(crate) fn apply_metrics(&self, _tier: Tier, metrics: &Metrics) {
        self.root.set_margin_start(metrics.table_grid_inset);
        self.root.set_margin_end(metrics.table_grid_inset);
        self.heading.set_height_request(metrics.table_top_height);
        self.heading.set_spacing(metrics.query_toolbar_item_gap);
        self.name.set_height_request(metrics.table_top_button);
        self.retry.set_height_request(metrics.table_top_button);
        for button in &self.plan_buttons {
            button.set_height_request(metrics.table_top_button);
        }
        self.section_row
            .set_height_request(metrics.table_top_height);
        self.section_row.set_spacing(metrics.query_toolbar_item_gap);
        self.section_navigation
            .set_spacing(metrics.query_toolbar_item_gap);
        for button in &self.section_buttons {
            button.set_height_request(metrics.table_top_button);
        }
        self.field_actions.apply_metrics(metrics);
        self.split.apply_metrics(metrics);
        self.properties_scroll
            .set_min_content_height(metrics.table_grid_row_height);
        for button in &self.actions {
            button.apply_metrics(metrics);
        }
        self.grid.apply_metrics(metrics);
        self.properties.apply_metrics();
        self.indexes.apply_metrics(metrics);
        self.constraints.apply_metrics(metrics);
        self.options.apply_metrics(metrics);
    }

    fn is_ready(&self) -> bool {
        !self.plan_blocked.get() && matches!(*self.read_state.borrow(), ReadState::Ready)
    }

    fn set_state(&self, state: ReadState) {
        if self.is_ready() {
            self.grid.commit_inline();
            self.properties.commit_pending();
            self.options.commit_pending();
        }
        self.dismiss_structure_editors();
        self.read_state.replace(state);
        self.edit_error.set(None);
        self.render();
        (self.changed)();
    }

    fn pending_changed(&self) {
        if !self.syncing_name.get() && !self.rendering.get() {
            self.note_edit();
            self.update_status();
            (self.changed)();
        }
    }

    fn sync_name(&self, name: &str) {
        self.syncing_name.set(true);
        self.name
            .set_max_length(if name.chars().count() <= NAME_MAX_CHARS as usize {
                NAME_MAX_CHARS
            } else {
                0
            });
        self.name.set_text(name);
        self.syncing_name.set(false);
    }

    fn commit_name(self: &Rc<Self>) {
        if self.rendering.get() || !self.is_ready() {
            return;
        }
        let text = self.name.text();
        let mut draft = self.draft.borrow_mut();
        let Some(draft) = draft.as_mut() else { return };
        if text.as_str() != draft.name() && draft.can_rename_table() {
            let result = draft.rename_table(text.to_string());
            self.report_edit(result);
        }
    }

    fn edit_field(self: &Rc<Self>, id: FieldId, edit: FieldEdit) -> Result<bool, DraftError> {
        if self.rendering.get() || !self.is_ready() {
            return Err(DraftError::ReadOnly);
        }
        let result = self
            .draft
            .borrow_mut()
            .as_mut()
            .ok_or(DraftError::ReadOnly)?
            .edit(id, edit);
        self.report_edit(result);
        result
    }

    fn edit_structure(self: &Rc<Self>, edit: StructureEdit) -> Result<bool, DraftError> {
        if self.rendering.get() || !self.is_ready() {
            return Err(DraftError::ReadOnly);
        }
        let mut draft = self.draft.borrow_mut();
        let draft = draft.as_mut().ok_or(DraftError::ReadOnly)?;
        let result = match edit {
            StructureEdit::Index(edit) => draft.edit_index(edit),
            StructureEdit::Constraint(edit) => draft.edit_constraint(edit),
            StructureEdit::Option(edit) => draft.edit_option(edit),
        };
        self.report_edit(result);
        result
    }

    fn note_edit(&self) {
        self.revision.set(self.revision.get().saturating_add(1));
        if !self.plan_blocked.get() && !self.plan_pending.get() {
            self.plan_message.replace(None);
        }
    }

    fn report_edit(self: &Rc<Self>, result: Result<bool, DraftError>) {
        if matches!(result, Ok(true)) {
            self.note_edit();
        }
        self.edit_error
            .set(result.err().map(|error| error.message()));
        self.schedule_render();
    }

    fn action_reason(
        &self,
        draft: Option<&Draft>,
        selected: Option<FieldId>,
        action: Action,
    ) -> Option<String> {
        if !self.is_ready() {
            return Some(l10n::t("table_design.read_only").to_owned());
        }
        if matches!(action, Action::Undo) {
            return (!draft.is_some_and(Draft::can_undo))
                .then(|| l10n::t("table_design.no_undo").to_owned());
        }
        let Some(draft) = draft.filter(|draft| !draft.read_only() && self.is_ready()) else {
            return Some(l10n::t("table_design.read_only").to_owned());
        };
        if matches!(action, Action::Add) {
            return (!draft.can_add()).then(|| l10n::t("table_design.limit").to_owned());
        }
        let Some(id) = selected else {
            return Some(l10n::t("table_design.select_field").to_owned());
        };
        match action {
            Action::Remove if !draft.can_remove(id) => Some(
                draft
                    .remove_dependency_message(id)
                    .unwrap_or_else(|| l10n::t("table_design.protected").to_owned()),
            ),
            Action::MoveUp | Action::MoveDown if !draft.can_move(id, action.direction()) => {
                let at_edge = match action {
                    Action::MoveUp => draft.fields().first(),
                    _ => draft.fields().last(),
                }
                .is_some_and(|field| field.id == id);
                Some(
                    l10n::t(if at_edge {
                        "table_design.edge"
                    } else {
                        "table_design.protected"
                    })
                    .to_owned(),
                )
            }
            _ => None,
        }
    }

    fn run_action(self: &Rc<Self>, action: Action) -> bool {
        self.grid.commit_inline();
        self.commit_name();
        if self.is_ready() && (!self.properties.commit_pending() || !self.options.commit_pending())
        {
            return true;
        }
        let selected = self.grid.selected();
        let mut draft = self.draft.borrow_mut();
        if self
            .action_reason(draft.as_ref(), selected, action)
            .is_some()
        {
            return false;
        }
        let Some(draft) = draft.as_mut() else {
            return false;
        };
        let result = match (action, selected) {
            (Action::Undo, _) => {
                self.dismiss_structure_editors();
                let undone = draft.undo();
                self.sync_name(draft.name());
                Ok(undone)
            }
            (Action::Add, _) => draft.add().map(|id| {
                self.selection_override.set(Some(Some(id)));
                self.reveal.set(Some(id));
                true
            }),
            (Action::Remove, Some(id)) => {
                let position = draft.fields().iter().position(|field| field.id == id);
                let result = draft.remove(id);
                if matches!(result, Ok(true)) {
                    let selected = position.and_then(|position| {
                        draft
                            .fields()
                            .get(position)
                            .or_else(|| draft.fields().last())
                            .map(|field| field.id)
                    });
                    self.selection_override.set(Some(selected));
                }
                result
            }
            (Action::MoveUp | Action::MoveDown, Some(id)) => {
                self.reveal.set(Some(id));
                draft.move_field(id, action.direction())
            }
            _ => return false,
        };
        self.report_edit(result);
        true
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.grid.connect_selected(move || {
            if let Some(page) = weak.upgrade() {
                page.schedule_render();
            }
        });

        for (control, action) in self.actions.iter().zip(Action::FIELD_ACTIONS) {
            let weak = Rc::downgrade(self);
            control.widget().connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.run_action(action);
                }
            });
        }

        for (button, (child, _)) in self.section_buttons.iter().zip(SECTIONS) {
            let stack = self.sections.downgrade();
            button.connect_toggled(move |button| {
                if button.is_active()
                    && let Some(stack) = stack.upgrade()
                {
                    stack.set_visible_child_name(child);
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.sections.connect_visible_child_name_notify(move |_| {
            if let Some(page) = weak.upgrade() {
                page.dismiss_structure_editors();
                if page.is_ready() {
                    page.grid.commit_inline();
                    page.properties.commit_pending();
                    page.options.commit_pending();
                }
                page.schedule_render();
            }
        });

        let weak = Rc::downgrade(self);
        self.retry.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && let Some(retry) = page.retry_action.borrow().as_ref()
            {
                retry();
            }
        });

        for button in &self.plan_buttons {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |button| {
                if let Some(page) = weak.upgrade()
                    && let Some(action) = page.plan_action.borrow().as_ref()
                {
                    page.plan_origin.set(Some(button.downgrade()));
                    action();
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.name.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.pending_changed();
            }
        });
        let weak = Rc::downgrade(self);
        self.name.connect_activate(move |_| {
            if let Some(page) = weak.upgrade() {
                page.commit_name();
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(page) = weak.upgrade() {
                page.commit_name();
            }
        });
        self.name.add_controller(focus);

        let shortcuts = gtk::EventControllerKey::new();
        shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        shortcuts.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::z
                && modifiers & gtk::accelerator_get_default_mod_mask()
                    == gdk::ModifierType::CONTROL_MASK
                && weak.upgrade().is_some_and(|page| {
                    !page.text_editor_focused() && page.run_action(Action::Undo)
                })
            {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.root.add_controller(shortcuts);
    }

    fn text_editor_focused(&self) -> bool {
        self.root
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| {
                focus
                    .clone()
                    .dynamic_cast::<gtk::Editable>()
                    .is_ok_and(|entry| entry.is_editable())
                    || focus
                        .downcast_ref::<gtk::TextView>()
                        .is_some_and(gtk::TextView::is_editable)
            })
    }

    fn dismiss_structure_editors(&self) {
        self.indexes.dismiss_editor();
        self.constraints.dismiss_editor();
    }

    fn schedule_render(self: &Rc<Self>) {
        if self.render_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(page) = weak.upgrade() {
                page.render_pending.set(false);
                page.render();
                (page.changed)();
            }
        });
    }

    fn render(&self) {
        let ready = self.is_ready();
        let mut selected = self
            .selection_override
            .take()
            .unwrap_or_else(|| self.grid.selected());
        let shown = self.presented_field.get();
        if shown != selected && ready && !self.properties.commit_pending() {
            selected = shown;
        }
        self.rendering.set(true);
        {
            let draft = self.draft.borrow();
            let draft = draft.as_ref();
            self.name
                .set_editable(ready && draft.is_some_and(Draft::can_rename_table));
            self.grid.sync(draft, selected, ready);
            let selected = self.grid.selected();
            self.presented_field.set(selected);
            self.empty
                .set_visible(ready && draft.is_some_and(|draft| draft.fields().is_empty()));
            for (control, action) in self.actions.iter().zip(Action::FIELD_ACTIONS) {
                control.set_reason(self.action_reason(draft, selected, action).as_deref());
            }
            self.properties.set_field(draft, selected);
            self.properties.widget().set_sensitive(ready);
            self.section_navigation.set_sensitive(draft.is_some());
            if let Some(draft) = draft {
                match self.sections.visible_child_name().as_deref() {
                    Some("indexes") => self.indexes.render(draft, !ready),
                    Some("constraints") => self.constraints.render(draft, !ready),
                    Some("options") => self.options.render(draft, !ready),
                    _ => {}
                }
            }
        }
        self.rendering.set(false);
        if let Some(id) = self.reveal.take() {
            self.grid.reveal(id);
        }
        self.update_status();
    }

    fn update_status(&self) {
        let dirty = self.dirty();
        let state = self.read_state.borrow();
        let description = match &*state {
            ReadState::Loading => Some(l10n::t("table_design.loading")),
            ReadState::Failed(message) | ReadState::Disconnected(message) => Some(message.as_str()),
            ReadState::Ready if self.draft.borrow().as_ref().is_some_and(Draft::read_only) => {
                Some(l10n::t("table_design.read_only"))
            }
            ReadState::Ready => None,
        };
        let allow_readback = self.retry_readback.get();
        self.retry.set_label(l10n::t(if allow_readback {
            "table_design.retry_readback"
        } else {
            "table_design.retry"
        }));
        self.retry.set_visible(
            !self.plan_pending.get()
                && self.retry_action.borrow().is_some()
                && (allow_readback || (!dirty && matches!(*state, ReadState::Failed(_)))),
        );
        let draft = self.draft.borrow();
        let writable = draft.as_ref().is_some_and(|draft| !draft.read_only());
        drop(draft);
        let reason = if self.plan_blocked.get() {
            Some(l10n::t("table_design.plan_evidence"))
        } else if self.plan_pending.get() {
            Some(l10n::t("table_design.plan_working"))
        } else if !matches!(*state, ReadState::Ready) {
            description
        } else if !dirty {
            Some(l10n::t("table_design.no_changes"))
        } else {
            None
        };
        for button in &self.plan_buttons {
            button.set_visible(writable);
            button.set_sensitive(writable && reason.is_none());
            button.set_tooltip_text(reason);
        }
        let plan_message = self.plan_message.borrow();
        let message = self
            .edit_error
            .get()
            .or_else(|| {
                plan_message
                    .as_deref()
                    .and_then(|message| message.lines().next())
            })
            .or(description);
        let draft_state = l10n::t(if dirty {
            "table_design.dirty"
        } else {
            "table_design.clean"
        });
        match (message, dirty) {
            (Some(message), true) => self.status.set_text(&format!("{message} · {draft_state}")),
            (Some(message), false) => self.status.set_text(message),
            (None, _) => self.status.set_text(draft_state),
        }
        self.status.set_tooltip_text(Some(&format!(
            "{}\n{}",
            plan_message
                .as_deref()
                .unwrap_or(self.status.text().as_str()),
            l10n::t("table_design.local_scope"),
        )));
    }
}

enum StructureEdit {
    Index(IndexEdit),
    Constraint(ConstraintEdit),
    Option(OptionEdit),
}

fn accessible_box(
    orientation: gtk::Orientation,
    role: gtk::AccessibleRole,
    key: &'static str,
) -> gtk::Box {
    let widget = gtk::Box::builder()
        .orientation(orientation)
        .accessible_role(role)
        .build();
    widget.update_property(&[gtk::accessible::Property::Label(l10n::t(key))]);
    widget
}
