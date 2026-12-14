//! Native workspace regions and window-level layout commands.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib::variant::ToVariant;
use gtk::{gio, glib};

use crate::data_page::{PagerAction, RowOp};
use crate::l10n;
use crate::layout::{self, Allocation, Gap, Panel, PanelLayout, gap};
use crate::tabs::KindShortcut;

mod status_bar;
mod workspace_operations;
pub use status_bar::StatusBar;

// 区域 02 的按钮 tooltip：后端就绪与否两套文案（禁用时必须说明原因）都在
// `l10n/shell.toml`（#199：文案进 catalog，`zh` 与迁移前逐字节相等）。

/// 外壳需要的回调。
pub struct ShellHandlers {
    /// 左栏内容（对象树）。
    pub sidebar: gtk::Box,
    /// 工作区内容（SQL / 数据页栈）。
    pub work_area: gtk::Widget,
    /// 信息面板内容（#119：连接 / 库 / 表三态检查器）。
    pub inspector: gtk::Widget,
    pub layout: PanelLayout,
    /// 行操作（状态栏按钮组）。
    pub row_op: Rc<dyn Fn(RowOp)>,
    /// 分页器动作（首页 / 上页 / 下页 / 末页）。
    pub page_op: Rc<dyn Fn(PagerAction)>,
    /// 主工具条（区域 02）：由窗口在**握手之前**创建并挂在 headerbar 之下；
    /// 外壳持有它供布局自检与高亮使用，可用性由 `Toolbar::set_backend_ready` 统一控制。
    pub toolbar: Rc<Toolbar>,
}

/// 窗口内的外壳（区域 02–06）。
pub struct Shell {
    root: gtk::Box,
    toolbar: Rc<Toolbar>,
    sidebar_pane: gtk::Paned,
    sidebar: gtk::Box,
    work_pane: gtk::Paned,
    status: Rc<StatusBar>,
    inspector: gtk::Box,
    layout: Cell<PanelLayout>,
    actual: Cell<Allocation>,
    last_width: Cell<i32>,
}

impl Shell {
    pub fn new(handlers: ShellHandlers) -> Rc<Self> {
        let status = StatusBar::new(handlers.row_op, handlers.page_op);
        let weak = Rc::downgrade(&status);
        glib::timeout_add_seconds_local(30, move || {
            let Some(status) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            status.tick_relative_time();
            glib::ControlFlow::Continue
        });

        let inspector = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        inspector.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.layout_inspector",
        ))]);
        inspector.add_css_class("sqarvo-inspector");
        inspector.append(&handlers.inspector);

        let center = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        center.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.layout_workspace",
        ))]);
        handlers
            .sidebar
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "shell.layout_navigation",
            ))]);
        center.append(&handlers.work_area);
        center.append(status.workspace_operations());
        let work_pane = gtk::Paned::new(gtk::Orientation::Horizontal);
        work_pane.set_start_child(Some(&center));
        work_pane.set_end_child(Some(&inspector));
        work_pane.set_resize_start_child(false);
        work_pane.set_resize_end_child(true);
        work_pane.set_shrink_start_child(false);
        work_pane.add_css_class("sqarvo-layout-split");

        let sidebar_pane = gtk::Paned::new(gtk::Orientation::Horizontal);
        sidebar_pane.set_start_child(Some(&handlers.sidebar));
        sidebar_pane.set_end_child(Some(&work_pane));
        sidebar_pane.set_resize_start_child(false);
        sidebar_pane.set_shrink_end_child(false);
        sidebar_pane.add_css_class("sqarvo-layout-split");
        sidebar_pane.add_css_class("sqarvo-navigation-split");
        sidebar_pane.set_vexpand(true);

        let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        root.set_vexpand(true);
        root.append(&sidebar_pane);
        root.append(status.widget());

        let shell = Rc::new(Self {
            root,
            toolbar: handlers.toolbar,
            sidebar_pane,
            sidebar: handlers.sidebar,
            work_pane,
            status,
            inspector,
            layout: Cell::new(handlers.layout),
            actual: Cell::default(),
            last_width: Cell::new(0),
        });

        // The frame clock observes allocation after GTK has finished laying out both panes.
        // Position changes are never interpreted as a user's preferred width.
        let weak = Rc::downgrade(&shell);
        shell.root.add_tick_callback(move |root, _| {
            let Some(shell) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if root.width() > 0 && root.width() != shell.last_width.get() {
                shell.relayout(root.width());
                shell.status.reflow();
            }
            glib::ControlFlow::Continue
        });
        shell.install_handle_gestures();
        shell.toolbar.layout_shell.replace(Rc::downgrade(&shell));
        for button in &shell.toolbar.layout_buttons {
            button.set_sensitive(true);
        }
        shell.relayout(0);
        shell
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn toolbar(&self) -> &Rc<Toolbar> {
        &self.toolbar
    }

    pub fn sidebar(&self) -> &gtk::Box {
        &self.sidebar
    }

    pub fn status(&self) -> &Rc<StatusBar> {
        &self.status
    }

    pub fn layout_state(&self) -> PanelLayout {
        self.layout.get()
    }

    pub fn inspector_visible(&self) -> bool {
        self.actual.get().panels[1] > 0
    }

    pub(crate) fn on_inspector_visibility(&self, changed: impl Fn(bool) + 'static) {
        changed(self.inspector.is_visible());
        self.inspector
            .connect_visible_notify(move |panel| changed(panel.is_visible()));
    }

    pub fn inspector_width(&self) -> i32 {
        self.layout.get().preferred(layout::current_tier())[1]
    }

    pub fn set_inspector_visible(&self, visible: bool) {
        if visible != self.inspector_visible() {
            self.toggle_panel(Panel::Inspector);
        }
    }

    pub fn set_inspector_width(&self, width: i32) {
        self.change_layout(|state| {
            state.set_preferred(
                Panel::Inspector,
                layout::clamp_inspector(width),
                layout::current_tier(),
            );
        });
    }

    pub fn reapply_tier(&self) {
        self.sidebar
            .set_width_request(layout::metrics().sidebar_min);
        self.last_width.set(0);
    }

    pub fn toggle_panel(&self, panel: Panel) {
        self.change_layout(|state| state.toggle(panel, self.actual.get()));
    }

    pub fn reset_layout(&self) {
        self.change_layout(|state| *state = PanelLayout::default());
    }

    pub fn reveal_navigation(&self) -> bool {
        if self.actual.get().panels[0] == 0 {
            self.change_layout(|state| state.request(Panel::Navigation));
        }
        self.actual.get().panels[0] > 0
    }

    fn change_layout(&self, change: impl FnOnce(&mut PanelLayout)) {
        let mut state = self.layout.get();
        let before = state.preferences;
        change(&mut state);
        self.layout.set(state);
        self.relayout(self.root.width());
        if before != state.preferences {
            self.save_preferences();
        }
    }

    fn save_preferences(&self) {
        crate::window_state::save_panels(self.layout.get().preferences);
    }

    fn relayout(&self, width: i32) {
        let mut state = self.layout.get();
        let measured = width > 0;
        // On first mount, the toolbar can provide a provisional size. Only
        // measurements of the workspace update the hysteresis history.
        let width = if measured {
            width
        } else {
            self.toolbar.widget().width()
        };
        if width <= 0 {
            return;
        }
        let allocation = state.solve(width, layout::current_tier());
        if measured {
            self.last_width.set(width);
            self.layout.set(state);
        }
        self.apply_allocation(allocation);
    }

    fn apply_allocation(&self, allocation: Allocation) {
        self.actual.set(allocation);
        let [left, right] = allocation.panels;
        let state = self.layout.get();
        let [nav, focus, inspector] = &self.toolbar.layout_buttons;
        nav.set_active(left > 0);
        focus.set_active(state.focus);
        inspector.set_active(right > 0);
        for (i, (widget, button, width)) in [
            (self.sidebar.upcast_ref::<gtk::Widget>(), nav, left),
            (self.inspector.upcast_ref::<gtk::Widget>(), inspector, right),
        ]
        .into_iter()
        .enumerate()
        {
            let visible = width > 0;
            if !visible
                && widget
                    .root()
                    .and_then(|root| root.focus())
                    .is_some_and(|focus| focus == *widget || focus.is_ancestor(widget))
            {
                button.grab_focus();
            }
            widget.set_visible(visible);
            let blocked = !state.focus && state.preferences.shown[i] && !visible;
            let name = if i == 0 {
                "shell.layout_navigation"
            } else {
                "shell.layout_inspector"
            };
            let description = l10n::t(if state.focus {
                "shell.layout_exit_focus"
            } else if blocked {
                "shell.layout_space"
            } else {
                name
            });
            button.set_tooltip_text(Some(description));
            button.update_property(&[gtk::accessible::Property::Description(description)]);
        }
        if left > 0 && self.sidebar_pane.position() != left {
            self.sidebar_pane.set_position(left);
        }
        if right > 0 && self.work_pane.position() != allocation.workspace {
            self.work_pane.set_position(allocation.workspace);
        }
    }

    fn handle_at(&self, x: f64, y: f64) -> Option<Panel> {
        let handle = f64::from(layout::metrics().panel_handle);
        for (panel, widget, pane) in [
            (Panel::Navigation, &self.sidebar, &self.sidebar_pane),
            (Panel::Inspector, &self.inspector, &self.work_pane),
        ] {
            if !widget.is_mapped() {
                continue;
            }
            let Some(bounds) = widget.compute_bounds(&self.root) else {
                continue;
            };
            let left_edge =
                (panel == Panel::Inspector) != (pane.direction() == gtk::TextDirection::Rtl);
            let start = f64::from(bounds.x())
                + if left_edge {
                    -handle
                } else {
                    f64::from(bounds.width())
                };
            if (start..start + handle).contains(&x)
                && (f64::from(bounds.y())..f64::from(bounds.y() + bounds.height())).contains(&y)
            {
                return Some(panel);
            }
        }
        None
    }

    fn install_handle_gestures(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, count, x, y| {
            if count == 2
                && let Some(shell) = weak.upgrade()
                && let Some(panel) = shell.handle_at(x, y)
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                shell.change_layout(|state| {
                    state.preferences.preferred[panel.index()] =
                        layout::PanelPreferences::default().preferred[panel.index()];
                });
            }
        });

        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let origin = Rc::new(Cell::new(None));
        let changed = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin({
            let origin = Rc::clone(&origin);
            move |gesture, x, y| {
                let Some(shell) = weak.upgrade() else { return };
                origin.set(
                    shell
                        .handle_at(x, y)
                        .map(|panel| (panel, shell.actual.get())),
                );
                gesture.set_state(if origin.get().is_some() {
                    gtk::EventSequenceState::Claimed
                } else {
                    gtk::EventSequenceState::Denied
                });
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update({
            let origin = Rc::clone(&origin);
            let changed = Rc::clone(&changed);
            move |_, x, _| {
                // A press or release can produce a zero-offset update. In particular,
                // the second press of a double-click must not write back its old width.
                if !changed.get() && x.round() == 0.0 {
                    return;
                }
                let (Some(shell), Some((panel, initial))) = (weak.upgrade(), origin.get()) else {
                    return;
                };
                let tier = layout::current_tier();
                let from_left = (panel == Panel::Navigation)
                    != (shell.root.direction() == gtk::TextDirection::Rtl);
                let direction = if from_left { 1 } else { -1 };
                let mut state = shell.layout.get();
                let actual = state.drag(
                    panel,
                    initial.panels[panel.index()] + direction * x.round() as i32,
                    shell.root.width(),
                    tier,
                    initial,
                );
                changed.set(true);
                shell.layout.set(state);
                shell.apply_allocation(actual);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            origin.take();
            if changed.replace(false)
                && let Some(shell) = weak.upgrade()
            {
                shell.save_preferences();
            }
        });
        self.root.add_controller(click.clone());
        self.root.add_controller(drag.clone());
        click.group_with(&drag);
    }
}

impl Shell {
    /// Mount the existing search and feedback above the navigation tree.
    pub fn mount_search(&self, entry: &impl IsA<gtk::Widget>, status: &gtk::Label) {
        let entry = entry.as_ref().clone();
        entry.set_hexpand(true);
        entry.set_valign(gtk::Align::Center);
        entry.set_margin_top(gap(Gap::None));
        entry.set_margin_bottom(gap(Gap::None));

        let column = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        column.add_css_class("sqarvo-navigation-search-area");
        column.set_valign(gtk::Align::Center);
        column.set_hexpand(true);
        column.append(&entry);

        {
            let status = status.clone();
            status.set_hexpand(true);
            status.set_halign(gtk::Align::Fill);
            status.set_valign(gtk::Align::Center);
            status.set_margin_start(gap(Gap::Md));
            status.set_margin_end(gap(Gap::Md));
            status.set_margin_top(gap(Gap::None));
            status.set_margin_bottom(gap(Gap::None));
            {
                let label = &status;
                // 一行、省略号：长文案（错误 / 连接失败）不把状态栏撑成三行。
                label.set_wrap(false);
                label.set_single_line_mode(true);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.add_css_class("dim-label");
                label.set_visible(false);
                label.connect_label_notify(|label| {
                    let text = label.text().to_string();
                    label.set_tooltip_text(Some(text.as_str()));
                    // 没有文字时整行隐藏：搜索框在沟里单独居中。
                    label.set_visible(!text.is_empty());
                });
            }
            column.append(&status);
        }

        self.sidebar.prepend(&column);
    }
}

/// 区域 02：主工具条。
///
/// The existing Action Context and the browse generation relevant to a menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolbarTarget {
    pub action: crate::workspace_context::TargetState,
    pub browse_session: Option<String>,
    pub profile_revision: Option<u64>,
    pub workspace_session: Option<String>,
}

impl ToolbarTarget {
    pub fn can_dispatch_with(&self, current: &Self) -> bool {
        self == current
            && !matches!(
                current.action,
                crate::workspace_context::TargetState::Unavailable(_)
            )
    }
}

type BrowseKind = Rc<dyn Fn(KindShortcut, ToolbarTarget)>;
const CATEGORY_COUNT: usize = 6;

pub struct Toolbar {
    layout_shell: Rc<RefCell<Weak<Shell>>>,
    layout_buttons: [gtk::ToggleButton; 3],
    root: gtk::Box,
    viewport: gtk::ScrolledWindow,
    row: gtk::Box,
    left: gtk::Box,
    kinds: gtk::Box,
    separator: gtk::Separator,
    connect: gtk::Button,
    new_query: gtk::Button,
    action_labels: [gtk::Label; 2],
    categories: [gtk::Button; CATEGORY_COUNT],
    more: gtk::MenuButton,
    more_menu: gtk::PopoverMenu,
    more_actions: [gio::SimpleAction; CATEGORY_COUNT],
    target_label: gtk::Label,
    target: RefCell<ToolbarTarget>,
    menu_target: RefCell<Option<ToolbarTarget>>,
    supported: Cell<[bool; CATEGORY_COUNT]>,
    overflow: Cell<[bool; CATEGORY_COUNT]>,
    active: Cell<Option<KindShortcut>>,
    backend_ready: Cell<bool>,
    workspace_ready: Cell<bool>,
    width: Cell<i32>,
    tier: Cell<layout::Tier>,
    on_kind: BrowseKind,
}

impl Toolbar {
    pub const KINDS: [KindShortcut; CATEGORY_COUNT] = [
        KindShortcut::Tables,
        KindShortcut::Views,
        KindShortcut::Functions,
        KindShortcut::Procedures,
        KindShortcut::Triggers,
        KindShortcut::Queries,
    ];

    pub fn new(on_connect: Rc<dyn Fn()>, on_kind: BrowseKind) -> Rc<Self> {
        let horizontal = gtk::Orientation::Horizontal;
        let root = gtk::Box::builder()
            .orientation(horizontal)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        root.add_css_class("sqarvo-toolbar");
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.toolbar_name",
        ))]);

        // Keep the window minimum independent of the currently expanded labels.
        // The row fits its viewport by moving categories into the native More menu.
        let viewport = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .kinetic_scrolling(false)
            .has_frame(false)
            .hexpand(true)
            .build();
        root.append(&viewport);
        let row = gtk::Box::new(horizontal, gap(Gap::Xl));
        row.set_valign(gtk::Align::Center);
        viewport.set_child(Some(&row));

        let left = gtk::Box::new(horizontal, gap(Gap::Xs));
        let [(connect, connect_label), (new_query, query_label)] = [
            ("shell.toolbar_connect", "network-server-symbolic"),
            ("shell.toolbar_new_query", "tab-new-symbolic"),
        ]
        .map(|(key, icon)| {
            let name = l10n::t(key);
            let content = gtk::Box::new(horizontal, gap(Gap::Sm));
            content.add_css_class("sqarvo-toolbar-action-content");
            content.set_halign(gtk::Align::Center);
            content.set_valign(gtk::Align::Center);
            let image = gtk::Image::from_icon_name(icon);
            image.set_valign(gtk::Align::Center);
            let label = gtk::Label::new(Some(name));
            label.set_valign(gtk::Align::Center);
            content.append(&image);
            content.append(&label);
            let button = gtk::Button::new();
            button.set_child(Some(&content));
            button.update_property(&[gtk::accessible::Property::Label(name)]);
            left.append(&button);
            (button, label)
        });
        connect.connect_clicked(move |_| on_connect());
        new_query.set_action_name(Some("win.new-tab"));
        row.append(&left);

        let separator = gtk::Separator::new(gtk::Orientation::Vertical);
        separator.set_valign(gtk::Align::Center);
        separator.set_size_request(-1, layout::metrics().min_target);
        row.append(&separator);
        let kinds = gtk::Box::new(horizontal, gap(Gap::Xs));
        let categories = Self::KINDS.map(|kind| {
            let button = gtk::Button::with_label(kind.display_label());
            button.add_css_class("flat");
            button.add_css_class("sqarvo-kind");
            kinds.append(&button);
            button
        });
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(l10n::t("shell.toolbar_more"))
            .build();
        more.add_css_class("flat");
        more.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.toolbar_more",
        ))]);
        let more_menu = gtk::PopoverMenu::from_model(gio::MenuModel::NONE);
        more.set_popover(Some(&more_menu));
        kinds.append(&more);
        let menu_actions = gio::SimpleActionGroup::new();
        let more_actions = [
            "tables",
            "views",
            "functions",
            "procedures",
            "triggers",
            "queries",
        ]
        .map(|name| {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            menu_actions.add_action(&action);
            action
        });
        more_menu.insert_action_group("categories", Some(&menu_actions));
        row.append(&kinds);

        let target_label = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .xalign(1.0)
            .hexpand(true)
            .build();
        row.append(&target_label);

        let layout_shell: Rc<RefCell<Weak<Shell>>> = Rc::default();
        let layout_buttons = [
            (
                "shell.layout_navigation",
                "sidebar-show-symbolic",
                Some(Panel::Navigation),
            ),
            ("shell.layout_focus", "view-fullscreen-symbolic", None),
            (
                "shell.layout_inspector",
                "sidebar-show-right-symbolic",
                Some(Panel::Inspector),
            ),
        ]
        .map(|(key, icon, panel)| {
            let button = gtk::ToggleButton::new();
            button.set_icon_name(icon);
            button.set_sensitive(false);
            button.add_css_class("flat");
            button.add_css_class("sqarvo-layout-control");
            button.set_tooltip_text(Some(l10n::t(key)));
            button.update_property(&[gtk::accessible::Property::Label(l10n::t(key))]);
            let current = Rc::clone(&layout_shell);
            button.connect_clicked(move |_| {
                if let Some(shell) = current.borrow().upgrade() {
                    match panel {
                        Some(panel) => shell.toggle_panel(panel),
                        None => shell.change_layout(|state| state.focus = !state.focus),
                    }
                }
            });
            row.append(&button);
            button
        });

        let toolbar = Rc::new(Self {
            layout_shell,
            layout_buttons,
            root,
            viewport,
            row,
            left,
            kinds,
            separator,
            connect,
            new_query,
            action_labels: [connect_label, query_label],
            categories,
            more,
            more_menu,
            more_actions,
            target_label,
            target: RefCell::default(),
            menu_target: RefCell::default(),
            supported: Cell::new([true, true, false, false, false, false]),
            overflow: Cell::new([false; CATEGORY_COUNT]),
            active: Cell::new(None),
            backend_ready: Cell::new(false),
            workspace_ready: Cell::new(false),
            width: Cell::new(-1),
            tier: Cell::new(layout::current_tier()),
            on_kind,
        });
        for (i, kind) in Self::KINDS.into_iter().enumerate() {
            let weak = Rc::downgrade(&toolbar);
            toolbar.categories[i].connect_clicked(move |_| {
                if let Some(toolbar) = weak.upgrade() {
                    (toolbar.on_kind)(kind, toolbar.target.borrow().clone());
                }
            });
            let weak = Rc::downgrade(&toolbar);
            toolbar.more_actions[i].connect_activate(move |_, _| {
                if let Some(toolbar) = weak.upgrade() {
                    let captured = toolbar.menu_target.borrow().clone();
                    if let Some(target) = captured {
                        (toolbar.on_kind)(kind, target);
                    }
                }
            });
        }
        let weak = Rc::downgrade(&toolbar);
        toolbar.more_menu.connect_map(move |_| {
            if let Some(toolbar) = weak.upgrade() {
                toolbar
                    .menu_target
                    .replace(Some(toolbar.target.borrow().clone()));
                toolbar.label_more_items();
            }
        });
        let weak = Rc::downgrade(&toolbar);
        toolbar.more_menu.connect_closed(move |_| {
            // Model buttons emit closed before activating their GAction.
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(toolbar) = weak.upgrade()
                    && !toolbar.more_menu.is_mapped()
                {
                    toolbar.menu_target.replace(None);
                }
            });
        });
        toolbar.more.set_visible(false);
        toolbar.apply_density();
        toolbar.set_backend_ready(false);
        let weak = Rc::downgrade(&toolbar);
        toolbar.viewport.add_tick_callback(move |widget, _| {
            let Some(toolbar) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let width = widget.width();
            let tier = layout::current_tier();
            let density_changed = toolbar.tier.replace(tier) != tier;
            if density_changed {
                toolbar.apply_density();
            }
            if width > 0 && (toolbar.width.replace(width) != width || density_changed) {
                toolbar.reflow(width);
            }
            glib::ControlFlow::Continue
        });
        toolbar
    }

    fn apply_density(&self) {
        let metrics = layout::metrics();
        self.row.set_spacing(gap(Gap::Xl));
        self.left.set_spacing(gap(Gap::Xs));
        self.kinds.set_spacing(gap(Gap::Xs));
        self.separator.set_size_request(-1, metrics.min_target);
        for button in [&self.connect, &self.new_query] {
            if let Some(content) = button.child().and_downcast::<gtk::Box>() {
                content.set_spacing(gap(Gap::Sm));
            }
        }
        for button in [&self.connect, &self.new_query]
            .into_iter()
            .chain(&self.categories)
        {
            button.set_size_request(-1, metrics.toolbar_button_height);
        }
    }

    pub fn set_backend_ready(&self, ready: bool) {
        self.backend_ready.set(ready);
        if !ready {
            self.close_more();
        }
        self.connect.set_sensitive(ready);
        self.connect
            .set_css_classes(if ready { &["suggested-action"] } else { &[] });
        self.connect.set_tooltip_text(Some(l10n::t(if ready {
            "shell.tooltip_connect"
        } else {
            "shell.tooltip_connect_not_ready"
        })));
        self.update_buttons(None);
    }

    pub fn update_target(
        &self,
        target: ToolbarTarget,
        supported: [bool; CATEGORY_COUNT],
        display: Option<&str>,
        details: Option<&str>,
    ) -> String {
        let changed = *self.target.borrow() != target;
        let text_changed = self.target_label.label() != display.unwrap_or_default();
        if changed {
            self.close_more();
            self.target.replace(target);
            self.rebuild_more(self.overflow.get());
        }
        self.workspace_ready.set(true);
        self.target_label.set_label(display.unwrap_or_default());
        self.target_label.set_can_target(display.is_some());
        let shown_details = display.and(details);
        self.target_label.set_tooltip_text(shown_details);
        self.target_label
            .update_property(&[gtk::accessible::Property::Description(
                shown_details.unwrap_or_default(),
            )]);
        let support_changed = self.supported.replace(supported) != supported;
        self.update_buttons(details);
        if support_changed || changed || text_changed {
            self.width.set(-1);
        }
        self.query_tooltip(details)
    }

    fn query_tooltip(&self, details: Option<&str>) -> String {
        let key = if self.backend_ready.get() {
            "shell.tooltip_new_query"
        } else {
            "shell.tooltip_new_query_not_ready"
        };
        match details {
            Some(details) if self.backend_ready.get() => format!("{}\n{details}", l10n::t(key)),
            _ => l10n::t(key).to_owned(),
        }
    }

    fn update_buttons(&self, details: Option<&str>) {
        use crate::workspace_context::TargetState;
        let ready = self.backend_ready.get() && self.workspace_ready.get();
        let tooltip = self.query_tooltip(details);
        self.new_query.set_sensitive(ready);
        self.new_query.set_tooltip_text(Some(&tooltip));
        self.new_query
            .update_property(&[gtk::accessible::Property::Description(&tooltip)]);
        let reason = match &self.target.borrow().action {
            _ if !ready => Some(l10n::t("shell.tooltip_kind_not_ready")),
            TargetState::Unavailable(_) => Some(l10n::t("object_tree.target_unavailable")),
            TargetState::Available(target)
                if target.scope.is_some() && self.target.borrow().browse_session.is_some() =>
            {
                None
            }
            _ => Some(l10n::t("object_tree.target_database_required")),
        };
        let saved_queries_ready = {
            let target = self.target.borrow();
            ready
                && target.profile_revision.is_some()
                && matches!(&target.action, TargetState::Available(action) if action.scope.is_some())
        };
        for (i, key) in [
            "shell.tooltip_kind_tables",
            "shell.tooltip_kind_views",
            "shell.tooltip_kind_functions",
            "shell.tooltip_kind_procedures",
            "shell.tooltip_kind_triggers",
            "shell.tooltip_kind_queries",
        ]
        .into_iter()
        .enumerate()
        {
            let reason = if Self::KINDS[i] == KindShortcut::Queries
                && self.supported.get()[i]
                && saved_queries_ready
            {
                None
            } else {
                reason
            };
            self.categories[i].set_sensitive(reason.is_none());
            let message = reason.unwrap_or_else(|| l10n::t(key));
            let tooltip = details.map_or_else(
                || message.to_owned(),
                |target| format!("{message}\n{target}"),
            );
            self.categories[i].set_tooltip_text(Some(&tooltip));
            self.more_actions[i].set_enabled(reason.is_none());
        }
    }

    fn close_more(&self) {
        self.menu_target.replace(None);
        if self.more_menu.is_mapped() {
            self.more.popdown();
        }
    }

    pub fn target_needs_confirmation(&self, summary: &str) -> bool {
        self.target_label.label() != summary
            || self.target_label.width() <= 0
            || self.target_label.layout().is_ellipsized()
    }

    fn reflow(&self, width: i32) {
        let width_of = |widget: &gtk::Widget| {
            let visible = widget.is_visible();
            if !visible {
                widget.set_visible(true);
            }
            let width = widget.measure(gtk::Orientation::Horizontal, -1).1;
            if !visible {
                widget.set_visible(false);
            }
            width
        };
        let actions_have_text = self.action_labels[0].is_visible();
        let action_width = width_of(self.left.upcast_ref());
        let compact_width = if actions_have_text {
            for label in &self.action_labels {
                label.set_visible(false);
            }
            width_of(self.left.upcast_ref())
        } else {
            action_width
        };
        if !actions_have_text {
            for label in &self.action_labels {
                label.set_visible(true);
            }
        }
        let full_width = width_of(self.left.upcast_ref());
        let right = self
            .layout_buttons
            .iter()
            .map(|b| width_of(b.upcast_ref()))
            .sum::<i32>();
        let target = self
            .target_label
            .create_pango_layout(Some(&self.target_label.label()))
            .pixel_size()
            .0;
        // Left actions, the expanding target, and three layout controls remain in the row.
        let fixed = right + 4 * self.row.spacing();
        let available = width - fixed;
        let supported = self.supported.get();
        let count = supported.iter().filter(|&&show| show).count();
        let widths = self
            .categories
            .each_ref()
            .map(|button| width_of(button.upcast_ref()));
        let more_width = width_of(self.more.upcast_ref());
        let separator_width = if count == 0 {
            0
        } else {
            width_of(self.separator.upcast_ref()) + 2 * self.row.spacing()
        };
        let mut inline = supported;
        let mut show_text = true;
        loop {
            let overflow = (0..supported.len()).any(|i| supported[i] && !inline[i]);
            let inline_width = (0..inline.len())
                .filter(|&i| inline[i])
                .map(|i| widths[i])
                .sum::<i32>();
            let button_count = inline.iter().filter(|&&show| show).count() + usize::from(overflow);
            let kinds_width = inline_width
                + if overflow { more_width } else { 0 }
                + button_count.saturating_sub(1) as i32 * self.kinds.spacing();
            let left = if show_text { full_width } else { compact_width };
            if left + separator_width + kinds_width + target <= available {
                break;
            }
            if let Some(i) = inline.iter().rposition(|&show| show) {
                inline[i] = false;
            } else if show_text {
                show_text = false;
            } else {
                break;
            }
        }
        for label in &self.action_labels {
            label.set_visible(show_text);
        }
        self.separator.set_visible(count > 0);
        self.kinds.set_visible(count > 0);
        for (i, button) in self.categories.iter().enumerate() {
            button.set_visible(inline[i]);
        }
        let overflow = std::array::from_fn(|i| supported[i] && !inline[i]);
        if self.overflow.replace(overflow) != overflow {
            self.close_more();
            self.rebuild_more(overflow);
        }
        self.more.set_visible(overflow.contains(&true));
        self.apply_active();
    }

    fn rebuild_more(&self, overflow: [bool; CATEGORY_COUNT]) {
        let model = gio::Menu::new();
        for (i, kind) in Self::KINDS
            .into_iter()
            .enumerate()
            .filter(|(i, _)| overflow[*i])
        {
            model.append(
                Some(kind.display_label()),
                Some(&format!("categories.{}", self.more_actions[i].name())),
            );
        }
        self.more_menu.set_menu_model(Some(&model));
    }

    fn label_more_items(&self) {
        crate::context_menu::label_native_menu_items(&self.more_menu);
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn left_group(&self) -> &gtk::Box {
        &self.left
    }

    pub fn kinds_group(&self) -> &gtk::Box {
        &self.kinds
    }

    pub fn set_active(&self, shortcut: Option<KindShortcut>) {
        if self.active.replace(shortcut) != shortcut {
            self.apply_active();
        }
    }

    fn apply_active(&self) {
        let mut more_active = false;
        for (i, kind) in Self::KINDS.into_iter().enumerate() {
            let selected = self.supported.get()[i] && self.active.get() == Some(kind);
            self.categories[i].set_css_classes(if selected {
                &["flat", "sqarvo-kind", "sqarvo-kind-active"]
            } else {
                &["flat", "sqarvo-kind"]
            });
            self.categories[i].update_state(&[gtk::accessible::State::Selected(Some(selected))]);
            self.more_actions[i].set_state(&selected.to_variant());
            more_active |= selected && self.overflow.get()[i];
        }
        self.more.set_css_classes(if more_active {
            &["flat", "sqarvo-kind-active"]
        } else {
            &["flat"]
        });
        self.more
            .update_state(&[gtk::accessible::State::Selected(Some(more_active))]);
    }

    pub fn qa_click(&self, shortcut: KindShortcut) {
        if let Some(i) = Self::KINDS.iter().position(|&kind| kind == shortcut)
            && self.supported.get()[i]
            && self.categories[i].is_sensitive()
        {
            self.categories[i].emit_clicked();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_target_rejects_lost_and_replaced_sessions() {
        use crate::workspace_context::{ActionTarget, TargetState};

        let scope = ActionTarget::new("original", None);
        let captured = ToolbarTarget {
            action: TargetState::Available(scope.clone()),
            browse_session: Some("original browse session".into()),
            profile_revision: Some(4),
            workspace_session: None,
        };
        assert!(captured.can_dispatch_with(&captured));
        for changed in [
            ToolbarTarget {
                action: TargetState::Unavailable(scope),
                ..ToolbarTarget::default()
            },
            ToolbarTarget {
                browse_session: Some("reconnected browse session".into()),
                ..captured.clone()
            },
            ToolbarTarget {
                profile_revision: Some(5),
                ..captured.clone()
            },
            ToolbarTarget {
                action: TargetState::Available(ActionTarget::new("different-profile", None)),
                ..captured.clone()
            },
            ToolbarTarget::default(),
        ] {
            assert!(!captured.can_dispatch_with(&changed));
        }

        let fallback = ToolbarTarget {
            browse_session: None,
            workspace_session: Some("surviving workspace session".into()),
            ..captured
        };
        assert!(!fallback.can_dispatch_with(&ToolbarTarget {
            workspace_session: Some("replacement workspace session".into()),
            ..fallback.clone()
        }));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn more_clears_selection_when_target_lacks_active_category() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let toolbar = Toolbar::new(Rc::new(|| {}), Rc::new(|_, _| {}));
            let long_target = "long connection name ".repeat(50);
            toolbar.update_target(
                ToolbarTarget::default(),
                [true, true, false, false, false, false],
                Some(&long_target),
                None,
            );
            toolbar.set_active(Some(KindShortcut::Views));
            toolbar.reflow(layout::metrics().min_window_width);
            assert!(toolbar.more.is_visible());
            assert!(
                toolbar.more_actions[1]
                    .state()
                    .and_then(|value| value.get::<bool>())
                    .unwrap()
            );

            toolbar.update_target(
                ToolbarTarget::default(),
                [true, false, false, false, false, false],
                Some(&long_target),
                None,
            );
            toolbar.reflow(layout::metrics().min_window_width);
            assert!(toolbar.more.is_visible());
            assert_eq!(toolbar.more_menu.menu_model().unwrap().n_items(), 1);
            assert!(!toolbar.categories[1].is_visible());
            for action in &toolbar.more_actions {
                assert_eq!(
                    action.state().and_then(|value| value.get::<bool>()),
                    Some(false)
                );
            }

            toolbar.update_target(
                ToolbarTarget::default(),
                [false; CATEGORY_COUNT],
                Some(&long_target),
                None,
            );
            toolbar.reflow(layout::metrics().min_window_width);
            assert!(!toolbar.more.is_visible());
        });
    }

    #[test]
    fn cancel_button_is_two_purpose_and_says_which_one() {
        use workspace_operations::{OpsContext, cancel_copy};

        // 查询页：取消查询（与 Esc 同一个方法）。
        let (base, idle) = cancel_copy(OpsContext::Query);
        assert_eq!(base, "取消当前查询（Esc）");
        assert_eq!(idle, Some("当前没有执行中的查询"));
        let (base, idle) = cancel_copy(OpsContext::Table);
        assert_eq!(base, "停止");
        assert_eq!(idle, Some("没有可停止的在途批次"));
        // Objects 页 / 启动态：两用的两个语义都不成立，文案仍是数据页那句。
        let (base, idle) = cancel_copy(OpsContext::None);
        assert_eq!(base, "取消在途的提交批次");
        assert_eq!(idle, None);
    }
}
