//! Native saved-query projection and editor commands for the fixed Objects page.

use super::{KindShortcut, ObjectsPage, TabHandle, TabSet};
use crate::context_menu::{ContextMenu, Entry};
use crate::grid_style;
use crate::l10n::t;
use crate::layout::{self, Gap, Tier, gap};
use crate::saved_queries::{self as store, Endpoint, Query, Scope, Summary};
use crate::workspace_context::{ActionTarget, TargetState};

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};

pub(super) const PAGE: &str = "saved-queries";

const OPEN: &str = "objects_page.queries_open";
const RENAME: &str = "objects_page.queries_rename";
const DELETE: &str = "objects_page.queries_delete";

#[derive(Clone, Copy)]
enum Command {
    Open,
    New,
    Rename,
    Delete,
}

type Dispatch = dyn Fn(Command, Option<Summary>);

#[derive(Clone, PartialEq, Eq)]
struct Target {
    action: ActionTarget,
    scope: Scope,
}

pub(super) struct Panel {
    pub(super) root: gtk::Box,
    rows: gio::ListStore,
    filter: gtk::CustomFilter,
    term: Rc<RefCell<glib::GString>>,
    list: gtk::SingleSelection,
    view: gtk::ColumnView,
    number: gtk::ColumnViewColumn,
    name: gtk::ColumnViewColumn,
    modified: gtk::ColumnViewColumn,
    status: gtk::Label,
    page: RefCell<Weak<ObjectsPage>>,
    target: RefCell<Option<Target>>,
    loading: Cell<bool>,
    opening: Cell<bool>,
    refresh_pending: Cell<bool>,
    dispatch: RefCell<Option<Rc<Dispatch>>>,
}

impl Panel {
    pub(super) fn new() -> Rc<Self> {
        let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let term = Rc::new(RefCell::new(glib::casefold("")));
        let filter = gtk::CustomFilter::new({
            let term = term.clone();
            move |object| {
                let row = object
                    .downcast_ref::<glib::BoxedAnyObject>()
                    .expect("query summary");
                glib::casefold(&row.borrow::<Summary>().name).contains(term.borrow().as_str())
            }
        });
        let filtered = gtk::FilterListModel::new(Some(rows.clone()), Some(filter.clone()));
        let list = gtk::SingleSelection::new(Some(filtered));
        list.set_autoselect(false);
        list.set_can_unselect(true);

        let view = grid_style::view(list.clone());
        view.set_single_click_activate(false);
        view.update_property(&[gtk::accessible::Property::Label(t("objects_page.queries"))]);
        let number_factory = ObjectsPage::number_factory();
        let name_factory = ObjectsPage::name_factory();
        name_factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("query item");
            let cell = item.child().and_downcast::<gtk::Box>().expect("name cell");
            let (icon, name) = super::name_cell_parts(&cell).expect("query name");
            let data = item
                .item()
                .and_downcast::<glib::BoxedAnyObject>()
                .expect("query summary");
            let query = data.borrow::<Summary>();
            icon.set_icon_name(Some(crate::tree::KindGroup::Queries.icon()));
            name.set_text(&query.name);
            cell.set_tooltip_text(Some(&query.name));
        });
        let modified_factory = gtk::SignalListItemFactory::new();
        modified_factory.connect_setup(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("query item");
            item.set_child(Some(&grid_style::value_label()));
        });
        modified_factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("query item");
            let label = item
                .child()
                .and_downcast::<gtk::Label>()
                .expect("modified cell");
            let data = item
                .item()
                .and_downcast::<glib::BoxedAnyObject>()
                .expect("query summary");
            let date = glib::DateTime::from_unix_local(data.borrow::<Summary>().modified)
                .and_then(|date| date.format("%x %X"))
                .unwrap_or_default();
            label.set_text(&date);
            label.set_tooltip_text(Some(&date));
        });
        let metrics = layout::metrics();
        let number = gtk::ColumnViewColumn::new(
            Some(t("objects_page.header_row")),
            Some(number_factory.clone()),
        );
        number.set_fixed_width(metrics.table_grid_row_number_width);
        let name = gtk::ColumnViewColumn::new(
            Some(t("objects_page.queries_name")),
            Some(name_factory.clone()),
        );
        name.set_expand(true);
        let modified = gtk::ColumnViewColumn::new(
            Some(t("objects_page.queries_modified")),
            Some(modified_factory.clone()),
        );
        for column in [&name, &modified] {
            column.set_resizable(true);
            column.set_fixed_width(metrics.column_width);
        }
        view.append_column(&number);
        view.append_column(&name);
        view.append_column(&modified);
        view.append_column(&grid_style::resize_sentinel());

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Sm))
            .accessible_role(gtk::AccessibleRole::Group)
            .vexpand(true)
            .build();
        root.update_property(&[gtk::accessible::Property::Label(t("objects_page.queries"))]);
        let status = gtk::Label::new(None);
        ObjectsPage::style_status(&status);
        status.connect_label_notify(|label| label.set_tooltip_text(Some(&label.label())));
        root.append(&grid_style::viewport(&view));
        root.append(&status);
        let panel = Rc::new(Self {
            root,
            rows,
            filter,
            term,
            list,
            view: view.clone(),
            status,
            page: RefCell::new(Weak::new()),
            number,
            name,
            modified,
            target: RefCell::new(None),
            loading: Cell::new(false),
            opening: Cell::new(false),
            refresh_pending: Cell::new(false),
            dispatch: RefCell::new(None),
        });
        for factory in [number_factory, name_factory, modified_factory] {
            let weak = Rc::downgrade(&panel);
            factory.connect_setup(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().expect("query item");
                let cell = item.child().expect("query cell");
                let gesture = gtk::GestureClick::new();
                gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
                gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
                let weak = weak.clone();
                let bound_item = item.downgrade();
                gesture.connect_pressed(move |gesture, _, x, y| {
                    let (Some(panel), Some(item), Some(widget)) =
                        (weak.upgrade(), bound_item.upgrade(), gesture.widget())
                    else {
                        return;
                    };
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    panel.list.set_selected(item.position());
                    panel.popup_menu(&widget, x, y);
                });
                cell.add_controller(gesture);
            });
        }
        view.connect_activate({
            let weak = Rc::downgrade(&panel);
            move |_, position| {
                if let Some(panel) = weak.upgrade() {
                    panel.run(Command::Open, panel.at(position));
                }
            }
        });
        panel.list.connect_selection_changed({
            let weak = Rc::downgrade(&panel);
            move |_, _, _| {
                if let Some(panel) = weak.upgrade() {
                    panel.sync_actions();
                }
            }
        });
        panel
    }

    pub(super) fn attach(&self, page: &Rc<ObjectsPage>) {
        self.page.replace(Rc::downgrade(page));
    }

    pub(super) fn reapply_tier(&self, old: Tier, new: Tier) {
        let metrics = layout::Metrics::for_tier(new);
        self.number
            .set_fixed_width(metrics.table_grid_row_number_width);
        for column in [&self.name, &self.modified] {
            let width = column.fixed_width();
            if width == layout::Metrics::for_tier(old).column_width {
                column.set_fixed_width(metrics.column_width);
            } else if width > 0 {
                column.set_fixed_width(grid_style::manual_width_for_tier((width, old), new));
            }
        }
    }

    pub(super) fn focus_result(&self) -> bool {
        if self.list.n_items() == 0 {
            return false;
        }
        let selected = self.list.selected();
        self.focus_row(if selected == gtk::INVALID_LIST_POSITION {
            0
        } else {
            selected
        });
        true
    }

    fn focus_row(&self, position: u32) {
        self.view.scroll_to(
            position,
            None,
            gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
            None,
        );
    }

    fn at(&self, position: u32) -> Option<Summary> {
        let item = self
            .list
            .item(position)?
            .downcast::<glib::BoxedAnyObject>()
            .ok()?;
        Some(item.borrow::<Summary>().clone())
    }

    pub(super) fn busy(&self) -> bool {
        self.loading.get() || self.opening.get()
    }

    pub(super) fn has_selection(&self) -> bool {
        self.list.selected_item().is_some()
    }

    pub(super) fn new_query(&self) {
        self.run(Command::New, None);
    }

    fn sync_actions(&self) {
        if let Some(page) = self.page.borrow().upgrade()
            && page.kind_shortcut() == Some(KindShortcut::Queries)
        {
            page.close_row_menu();
            page.update_toolbar();
        }
    }

    pub(super) fn entries(self: &Rc<Self>) -> Vec<Entry> {
        let Some(row) = self.at(self.list.selected()) else {
            return Vec::new();
        };
        [
            (Command::Open, OPEN, "open-query"),
            (Command::Rename, RENAME, "rename-query"),
            (Command::Delete, DELETE, "delete-query"),
        ]
        .into_iter()
        .map(|(command, key, id)| {
            let weak = Rc::downgrade(self);
            let row = row.clone();
            Entry::action(
                t(key),
                !self.busy(),
                Rc::new(move || {
                    if let Some(panel) = weak.upgrade()
                        && panel.root.is_mapped()
                        && panel
                            .at(panel.list.selected())
                            .is_some_and(|selected| selected.id == row.id)
                    {
                        panel.run(command, Some(row.clone()));
                    }
                }),
            )
            .with_id(id)
        })
        .collect()
    }

    fn popup_menu(self: &Rc<Self>, widget: &gtk::Widget, x: f64, y: f64) {
        let Some(page) = self.page.borrow().upgrade() else {
            return;
        };
        page.close_row_menu();
        let entries = self.entries();
        if !entries.is_empty() {
            page.track_menu(ContextMenu::popup_sections(
                widget,
                x,
                y,
                Some(t("objects_page.queries")),
                [entries],
            ));
        }
    }

    fn run(&self, command: Command, summary: Option<Summary>) {
        if !self.busy()
            && let Some(dispatch) = self.dispatch.borrow().clone()
        {
            dispatch(command, summary);
        }
    }

    pub(super) fn apply_filter(&self, text: &str) {
        self.term.replace(glib::casefold(text));
        self.filter.changed(gtk::FilterChange::Different);
        self.sync_actions();
        if !self.loading.get() && self.rows.n_items() != 0 {
            self.show_count();
        }
    }

    fn show_count(&self) {
        let total = self.rows.n_items();
        let matched = self.list.n_items();
        if total == 0 {
            self.status.set_text(t("objects_page.queries_empty"));
        } else if matched == 0 {
            self.status.set_text(t("objects_page.queries_no_match"));
        } else {
            self.status
                .set_text(&ObjectsPage::count_text(matched, total, false));
        }
    }

    fn change_target(&self, target: Target) -> bool {
        let changed = self.target.borrow().as_ref() != Some(&target);
        if changed {
            self.target.replace(Some(target));
            self.rows.remove_all();
        }
        changed
    }

    pub(super) fn reload(self: &Rc<Self>) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        if self.loading.replace(true) {
            self.refresh_pending.set(true);
            return;
        }
        self.status.set_text(t("objects_page.status_loading"));
        self.sync_actions();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = store::list(target.scope.clone()).await;
            let Some(panel) = weak.upgrade() else { return };
            panel.loading.set(false);
            if panel.target.borrow().as_ref() == Some(&target) {
                match result {
                    Ok(rows) => {
                        let selected = panel.at(panel.list.selected()).map(|row| row.id);
                        let rows: Vec<_> =
                            rows.into_iter().map(glib::BoxedAnyObject::new).collect();
                        panel.rows.splice(0, panel.rows.n_items(), &rows);
                        if let Some(id) = selected
                            && let Some(index) = (0..panel.list.n_items())
                                .find(|&index| panel.at(index).is_some_and(|row| row.id == id))
                        {
                            panel.list.set_selected(index);
                        }
                        panel.show_count();
                    }
                    Err(error) => panel.status.set_text(error.label()),
                }
            }
            panel.sync_actions();
            if panel.refresh_pending.replace(false) {
                panel.reload();
            }
        });
    }
}

impl TabSet {
    pub(crate) fn can_browse_saved_queries(&self, action: &ActionTarget) -> bool {
        self.saved_query_target(action.clone()).is_some()
    }

    fn saved_query_target(&self, mut action: ActionTarget) -> Option<Target> {
        let profile = self.context.registry.as_ref()?.saved(&action.profile_id)?;
        if crate::backend::database_scope::has_database_schema(&profile.driver) {
            let catalog = crate::backend::database_scope::database(action.scope.as_ref()?)?;
            action.scope = Some(crate::proto::services::v1::ObjectRef {
                name: catalog.to_owned(),
                catalog: catalog.to_owned(),
                kind: crate::proto::services::v1::ObjectKind::Catalog as i32,
                ..Default::default()
            });
        }
        let scope = Scope::new(
            &action.profile_id,
            action.scope.as_ref()?,
            Endpoint::from_params(&profile.params())?,
        )?;
        action.resource = None;
        Some(Target { action, scope })
    }

    pub(super) fn saved_queries_context(&self, page: &ObjectsPage) -> Option<TargetState> {
        if page.kind_shortcut() != Some(KindShortcut::Queries) {
            return None;
        }
        let target = page.queries.target.borrow().clone()?;
        let available = self.saved_query_target(target.action.clone()).as_ref() == Some(&target);
        Some(TargetState::for_target(target.action, available))
    }

    pub(crate) fn browse_saved_queries(self: &Rc<Self>, action: ActionTarget) {
        let Some(target) = self.saved_query_target(action) else {
            (self.context.command_feedback)(t("tabs.saved_query_scope"));
            return;
        };
        let Some(page) = self.objects.borrow().clone() else {
            return;
        };
        if page.kind_shortcut() != Some(KindShortcut::Queries)
            || page.queries.target.borrow().as_ref() != Some(&target)
        {
            page.show_empty();
        }
        if page.queries.change_target(target) {
            page.queries.apply_filter("");
        }
        page.explicit_category.set(true);
        page.kind.replace(Some(KindShortcut::Queries));
        page.stack.set_visible_child_name(PAGE);
        page.update_toolbar();
        self.show_objects_page();
        self.sync_objects_status();
        page.queries.reload();
    }

    pub(super) fn install_saved_queries(self: &Rc<Self>, page: &ObjectsPage) {
        let weak = Rc::downgrade(self);
        page.queries
            .dispatch
            .replace(Some(Rc::new(move |command, summary| {
                if let Some(tabs) = weak.upgrade() {
                    tabs.saved_query_command(command, summary);
                }
            })));
    }

    fn saved_query_command(self: &Rc<Self>, command: Command, summary: Option<Summary>) {
        let Some(page) = self.objects.borrow().clone() else {
            return;
        };
        let Some(target) = page.queries.target.borrow().clone() else {
            return;
        };
        if self.saved_query_target(target.action.clone()).as_ref() != Some(&target) {
            self.saved_query_feedback(t("tabs.saved_query_scope"));
            return;
        }
        let weak = Rc::downgrade(self);
        match (command, summary) {
            (Command::New, _) => {
                if let Err(error) =
                    self.new_query_tab_for_target(TargetState::Available(target.action))
                {
                    self.saved_query_feedback(&error);
                }
            }
            (Command::Open, Some(summary)) => {
                page.queries.opening.set(true);
                page.queries.sync_actions();
                let panel = Rc::downgrade(&page.queries);
                glib::spawn_future_local(async move {
                    let result = store::open(target.scope.clone(), summary).await;
                    let Some(panel) = panel.upgrade() else { return };
                    panel.opening.set(false);
                    panel.sync_actions();
                    if !panel.root.is_mapped() || panel.target.borrow().as_ref() != Some(&target) {
                        return;
                    }
                    if let Some(tabs) = weak.upgrade() {
                        match result {
                            Ok(query)
                                if tabs.saved_query_target(target.action.clone()).as_ref()
                                    == Some(&target) =>
                            {
                                tabs.open_saved_query(target.action, query)
                            }
                            Ok(_) => tabs.saved_query_feedback(t("tabs.saved_query_scope")),
                            Err(error) => tabs.saved_query_feedback(error.label()),
                        }
                    }
                });
            }
            (Command::Rename, Some(summary)) => {
                self.query_name_dialog(&summary.name.clone(), move |name| {
                    glib::spawn_future_local(async move {
                        let result = store::rename(target.scope, summary.clone(), name).await;
                        if let Some(tabs) = weak.upgrade() {
                            if let Ok(current) = &result {
                                for tab in tabs.tabs() {
                                    if let Some(sql) = &tab.sql {
                                        sql.rename_saved_query(&summary, current);
                                    }
                                }
                            }
                            tabs.finish_query_list_change(result.map(|_| ()));
                        }
                    });
                });
            }
            (Command::Delete, Some(summary)) => {
                let Some(window) = self.window() else { return };
                let body = crate::l10n::tf(
                    "objects_page.queries_delete_body",
                    &[("name", summary.name.clone())],
                );
                let dialog = adw::AlertDialog::new(Some(t(DELETE)), Some(&body));
                dialog.add_response("cancel", t("dialogs.btn_cancel"));
                dialog.add_response("delete", t("objects_page.queries_delete_confirm"));
                dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.connect_response(Some("delete"), move |_, _| {
                    let (weak, scope, summary) =
                        (weak.clone(), target.scope.clone(), summary.clone());
                    glib::spawn_future_local(async move {
                        let result = store::delete(scope, summary.clone()).await;
                        if let Some(tabs) = weak.upgrade() {
                            if result.is_ok() {
                                for tab in tabs.tabs() {
                                    if let Some(sql) = &tab.sql {
                                        sql.detach_saved_query(&summary.id);
                                    }
                                }
                            }
                            tabs.finish_query_list_change(result);
                        }
                    });
                });
                dialog.present(Some(&window));
            }
            _ => {}
        }
    }

    fn finish_query_list_change(&self, result: Result<(), store::Error>) {
        if let Err(error) = result {
            self.saved_query_feedback(error.label());
        }
        if let Some(page) = self.objects.borrow().as_ref()
            && page.kind_shortcut() == Some(KindShortcut::Queries)
        {
            page.queries.reload();
        }
    }

    fn open_saved_query(self: &Rc<Self>, action: ActionTarget, query: Query) {
        let summary = Summary::from(&query);
        for tab in self.tabs() {
            if self
                .editor_query_target(&tab)
                .is_some_and(|target| target.scope == query.scope)
                && tab
                    .sql
                    .as_ref()
                    .and_then(|sql| sql.saved_query())
                    .is_some_and(|saved| saved.matches(&summary))
            {
                self.select_page(&tab.page);
                return;
            }
        }
        match self.new_query_tab_for_target(TargetState::Available(action)) {
            Ok(id) => {
                if let Some(sql) = self.by_id(&id).and_then(|tab| tab.sql.clone()) {
                    sql.set_sql(&query.sql);
                    sql.record_saved_query(query);
                }
            }
            Err(error) => self.saved_query_feedback(&error),
        }
    }

    pub(super) fn sync_query_save_controls(&self, tab: &TabHandle) {
        if let Some(sql) = &tab.sql {
            sql.set_query_save_available(self.editor_query_target(tab).is_some());
        }
    }

    fn editor_query_target(&self, tab: &TabHandle) -> Option<Target> {
        if tab.catalog.saved_query_verified.get()
            && let TargetState::Available(action) = self.context_for(tab)
            && let Some(endpoint) = tab.catalog.saved_query_endpoint.borrow().clone()
            && let Some(target) = self.saved_query_target(action)
            && Scope::new(
                &target.action.profile_id,
                target.action.scope.as_ref()?,
                endpoint,
            )
            .as_ref()
                == Some(&target.scope)
        {
            Some(target)
        } else {
            None
        }
    }

    pub(super) fn install_query_save(
        self: &Rc<Self>,
        tab_id: &str,
        sql: &Rc<crate::sql_page::SqlPage>,
    ) {
        let weak = Rc::downgrade(self);
        let id = tab_id.to_owned();
        sql.connect_query_save(move || {
            if let Some(tabs) = weak.upgrade() {
                tabs.request_query_save(&id);
            }
        });
    }

    fn request_query_save(self: &Rc<Self>, id: &str) {
        let Some(tab) = self.by_id(id) else { return };
        let Some(editor) = tab.sql.as_ref() else {
            return;
        };
        let Some(target) = self.editor_query_target(&tab) else {
            self.saved_query_feedback(t("tabs.saved_query_scope"));
            return;
        };
        let saved = editor.saved_query();
        if saved
            .as_ref()
            .is_some_and(|query| query.scope != target.scope)
        {
            self.saved_query_feedback(t("tabs.saved_query_scope_changed"));
            return;
        }
        let expected = saved.as_ref().map(Summary::from);
        if expected.is_some() {
            self.write_editor_query(id, target, expected, String::new());
        } else {
            let weak = Rc::downgrade(self);
            let id = id.to_owned();
            self.query_name_dialog("", move |name| {
                if let Some(tabs) = weak.upgrade() {
                    tabs.write_editor_query(&id, target, None, name);
                }
            });
        }
    }

    fn write_editor_query(
        self: &Rc<Self>,
        id: &str,
        target: Target,
        expected: Option<Summary>,
        name: String,
    ) {
        let Some(tab) = self.by_id(id) else { return };
        let Some(editor) = tab.sql.as_ref() else {
            return;
        };
        if self.editor_query_target(&tab).as_ref() != Some(&target) {
            self.saved_query_feedback(t("tabs.saved_query_scope"));
            return;
        }
        if !editor.begin_query_save() {
            return;
        }
        let sql = editor.sql();
        let weak_editor = Rc::downgrade(editor);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = store::save(target.scope, expected, name, sql).await;
            if let Some(editor) = weak_editor.upgrade() {
                editor.end_query_save();
                if let Ok(query) = &result {
                    editor.record_saved_query(query.clone());
                    editor.announce_query_saved();
                }
            }
            if let Some(tabs) = weak.upgrade() {
                tabs.finish_query_list_change(result.map(|_| ()));
            }
        });
    }

    fn query_name_dialog(&self, initial: &str, submit: impl FnOnce(String) + 'static) {
        let Some(window) = self.window() else { return };
        let title = t("objects_page.queries_name");
        let dialog = adw::AlertDialog::new(Some(title), None);
        let entry = gtk::Entry::builder()
            .text(initial)
            .max_length(128)
            .activates_default(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(title)]);
        dialog.set_extra_child(Some(&entry));
        dialog.set_focus(Some(&entry));
        dialog.add_response("cancel", t("dialogs.btn_cancel"));
        dialog.add_response("save", t("objects_page.queries_name_save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let submit = RefCell::new(Some(submit));
        dialog.connect_response(Some("save"), move |_, _| {
            if let Some(submit) = submit.take() {
                submit(entry.text().to_string());
            }
        });
        dialog.present(Some(&window));
    }

    fn saved_query_feedback(&self, message: &str) {
        let Some(window) = self.window() else { return };
        let dialog = adw::AlertDialog::new(Some(t("objects_page.queries")), Some(message));
        dialog.add_response("ok", t("tabs.limit_btn_ok"));
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        dialog.present(Some(&window));
    }
}
