//! Native table designer. Every edit goes to a local draft, with reads owned by the workspace.

pub(crate) mod draft;
mod grid;
mod properties;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};

use crate::grid_style;
use crate::icons;
use crate::l10n;
use crate::layout::{self, Metrics, Tier};
use draft::{Draft, DraftError, FieldEdit, FieldId, NAME_MAX_CHARS};
use grid::FieldGrid;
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
    const ALL: [Self; 5] = [
        Self::Undo,
        Self::Add,
        Self::Remove,
        Self::MoveUp,
        Self::MoveDown,
    ];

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
}

struct ActionButton {
    action: Action,
    widget: gtk::Button,
    icon: gtk::Image,
}

impl ActionButton {
    fn new(action: Action) -> Self {
        let icon = gtk::Image::from_icon_name(action.icon());
        let widget = gtk::Button::builder()
            .child(&icon)
            .valign(gtk::Align::Center)
            .build();
        widget.add_css_class("query-control");
        widget.add_css_class("objects-action-icon");
        widget.update_property(&[gtk::accessible::Property::Label(action.label())]);
        Self {
            action,
            widget,
            icon,
        }
    }

    fn set_reason(&self, reason: Option<&str>) {
        self.widget.set_sensitive(reason.is_none());
        self.widget
            .set_tooltip_text(Some(reason.unwrap_or_else(|| self.action.label())));
    }
}

/// An independent workspace page with an immutable loaded baseline and an undoable local draft.
pub(crate) struct TableDesignPage {
    root: gtk::Box,
    toolbar: gtk::Box,
    heading: gtk::Box,
    name: gtk::Entry,
    status: gtk::Label,
    retry: gtk::Button,
    retry_action: RefCell<Option<Box<dyn Fn()>>>,
    fields: gtk::Box,
    grid: FieldGrid,
    empty: gtk::Label,
    field_actions: gtk::Box,
    actions: [ActionButton; 5],
    split: gtk::Paned,
    properties_scroll: gtk::ScrolledWindow,
    properties: FieldProperties,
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

            let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            toolbar.add_css_class("objects-toolbar");
            let actions = Action::ALL.map(ActionButton::new);
            toolbar.append(&actions[0].widget);
            let status = gtk::Label::new(None);
            status.set_xalign(1.0);
            status.set_hexpand(true);
            status.set_wrap(true);
            status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            status.set_width_chars(1);
            status.add_css_class("dim-label");
            toolbar.append(&status);
            let retry = gtk::Button::with_label(l10n::t("table_design.retry"));
            retry.add_css_class("query-control");
            retry.set_valign(gtk::Align::Center);
            retry.set_visible(false);
            toolbar.append(&retry);
            root.append(&toolbar);

            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let name_label = gtk::Label::new(Some(l10n::t("table_design.table_name")));
            let name_and_scope = gtk::Grid::builder()
                .column_homogeneous(true)
                .hexpand(true)
                .build();
            let name = gtk::Entry::builder()
                .text(name)
                .width_chars(1)
                .hexpand(true)
                .build();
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

            let field_actions = accessible_box(
                gtk::Orientation::Horizontal,
                gtk::AccessibleRole::Toolbar,
                "table_design.field_actions",
            );
            field_actions.add_css_class("objects-toolbar");
            for action in &actions[1..] {
                field_actions.append(&action.widget);
            }
            fields.append(&field_actions);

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
            let split = gtk::Paned::builder()
                .orientation(gtk::Orientation::Vertical)
                .accessible_role(gtk::AccessibleRole::Group)
                .start_child(&fields)
                .end_child(&properties_scroll)
                .resize_start_child(true)
                .resize_end_child(true)
                .shrink_start_child(false)
                .shrink_end_child(false)
                .wide_handle(true)
                .vexpand(true)
                .build();
            split.update_property(&[gtk::accessible::Property::Label(l10n::t(
                "table_design.fields",
            ))]);
            root.append(&split);

            Self {
                root,
                toolbar,
                heading,
                name,
                status,
                retry,
                retry_action: RefCell::new(None),
                fields,
                grid,
                empty,
                field_actions,
                actions,
                split,
                properties_scroll,
                properties,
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
        let draft = self.draft.borrow();
        draft
            .as_ref()
            .is_some_and(|draft| draft.dirty() || self.name.text().as_str() != draft.name())
            || self.pending_grid.get()
            || self.properties.has_pending_edit()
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

    pub(crate) fn set_retry(&self, retry: impl Fn() + 'static) {
        self.retry_action.replace(Some(Box::new(retry)));
    }

    pub(crate) fn apply_metrics(&self, _tier: Tier, metrics: &Metrics) {
        self.root.set_margin_start(metrics.table_grid_inset);
        self.root.set_margin_end(metrics.table_grid_inset);
        self.toolbar.set_height_request(metrics.table_top_height);
        self.toolbar.set_spacing(metrics.query_toolbar_item_gap);
        self.heading.set_spacing(metrics.query_toolbar_item_gap);
        self.heading.set_margin_bottom(metrics.gap_xs);
        self.name.set_height_request(metrics.table_top_button);
        self.field_actions
            .set_height_request(metrics.table_bottom_height);
        self.field_actions
            .set_spacing(metrics.table_bottom_item_gap);
        self.properties_scroll
            .set_min_content_height(metrics.table_grid_row_height);
        self.fields.set_height_request(
            metrics.table_grid_header_height
                + metrics.table_grid_row_height
                + metrics.table_bottom_height,
        );
        if !self.split.is_position_set() {
            self.split.set_position(
                metrics.table_grid_header_height
                    + metrics.table_grid_row_height * 4
                    + metrics.table_bottom_height,
            );
        }
        for button in &self.actions {
            button.icon.set_pixel_size(metrics.icon_box);
        }
        self.grid.apply_metrics(metrics);
        self.properties.apply_metrics();
    }

    fn is_ready(&self) -> bool {
        matches!(*self.read_state.borrow(), ReadState::Ready)
    }

    fn set_state(&self, state: ReadState) {
        if self.is_ready() {
            self.grid.commit_inline();
            self.properties.commit_pending();
        }
        self.read_state.replace(state);
        self.edit_error.set(None);
        self.render();
        (self.changed)();
    }

    fn pending_changed(&self) {
        if !self.syncing_name.get() && !self.rendering.get() {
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

    fn report_edit(self: &Rc<Self>, result: Result<bool, DraftError>) {
        self.edit_error
            .set(result.err().map(|error| error.message()));
        self.schedule_render();
    }

    fn action_reason(
        &self,
        draft: Option<&Draft>,
        selected: Option<FieldId>,
        action: Action,
    ) -> Option<&'static str> {
        if matches!(action, Action::Undo) {
            return (!draft.is_some_and(Draft::can_undo)).then(|| l10n::t("table_design.no_undo"));
        }
        let Some(draft) = draft.filter(|draft| !draft.read_only() && self.is_ready()) else {
            return Some(l10n::t("table_design.read_only"));
        };
        if matches!(action, Action::Add) {
            return (!draft.can_add()).then(|| l10n::t("table_design.limit"));
        }
        let Some(id) = selected else {
            return Some(l10n::t("table_design.select_field"));
        };
        match action {
            Action::Remove if !draft.can_remove(id) => Some(l10n::t("table_design.protected")),
            Action::MoveUp | Action::MoveDown if !draft.can_move(id, action.direction()) => {
                let at_edge = match action {
                    Action::MoveUp => draft.fields().first(),
                    _ => draft.fields().last(),
                }
                .is_some_and(|field| field.id == id);
                Some(l10n::t(if at_edge {
                    "table_design.edge"
                } else {
                    "table_design.protected"
                }))
            }
            _ => None,
        }
    }

    fn run_action(self: &Rc<Self>, action: Action) -> bool {
        self.grid.commit_inline();
        self.commit_name();
        if self.is_ready() && !self.properties.commit_pending() {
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

        for control in &self.actions {
            let weak = Rc::downgrade(self);
            let action = control.action;
            control.widget.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.run_action(action);
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.retry.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade()
                && let Some(retry) = page.retry_action.borrow().as_ref()
            {
                retry();
            }
        });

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
        let weak = Rc::downgrade(self);
        shortcuts.connect_key_pressed(move |_, key, _, modifiers| {
            // The native editor consumes its own text shortcuts before the grid's
            // draft Undo. Grid and action focus use the same draft history.
            if key == gdk::Key::z
                && modifiers == gdk::ModifierType::CONTROL_MASK
                && weak
                    .upgrade()
                    .is_some_and(|page| page.run_action(Action::Undo))
            {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.grid.view().add_controller(shortcuts);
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
            for control in &self.actions {
                control.set_reason(self.action_reason(draft, selected, control.action));
            }
            self.properties.set_field(draft, selected);
            self.properties.widget().set_sensitive(ready);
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
        self.retry.set_visible(
            !dirty
                && self.retry_action.borrow().is_some()
                && matches!(*state, ReadState::Failed(_)),
        );
        let message = self.edit_error.get().or(description);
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
    }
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
