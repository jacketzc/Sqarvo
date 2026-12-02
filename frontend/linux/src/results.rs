//! 结果表格：`GtkColumnView` + 自定义 `GListModel` 的虚拟化渲染。
//!
//! 结果集下拉与三个视图按钮共用一行工具栏。消息、摘要和结果网格使用单一
//! 外层 `GtkStack`，切换视图时保留结果集选择。
//!
//! # 为什么自定义 ListModel
//!
//! `GtkColumnView` 只对**当前可见的行**调用工厂的 `setup`/`bind`：行数再多也只存在几十个
//! `GtkLabel`。这里实现一个只按位置返回对象的 [`RowStore`]（`gio::ListModel`），每个
//! 位置对应一个 `BoxedAnyObject` 包着的 `Rc<RowView>`；行数据本身来自 worker 线程的
//! 格式化结果，界面只做 `label.set_text`。
//!
//! 绝不把每一行实例化成 widget：那会让 10 万行直接创建 10 万个 `GtkLabel`，启动即卡死。
//!
//! # 预取
//!
//! 滚动到接近末尾时通过回调请求下一批（[`prefetch_decision`]），配合 `worker` 的
//! `FetchNext` 命令。决策带消费门与单批背压：用户没有滚动到新区域就不继续拉，
//! 同一时刻最多一批在途。界面从不一次性拉全量，也不会因为「停在末尾」把整表读进内存。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::backend::query::{
    CellStyle, CellView, ColumnView, PrefetchDecision, PrefetchInput, PrefetchPause, RowView,
    prefetch_decision,
};
use crate::browse_view::ColumnVisibility;
use crate::grid_style;
use crate::l10n;
use crate::layout::{Gap, gap, metrics};

mod columns;
mod messages;
mod widths;

mod row_store {
    use super::*;
    use gio::subclass::prelude::*;

    #[derive(Default)]
    pub struct RowStore {
        pub rows: RefCell<Vec<Rc<RowView>>>,
        pub(super) widths: RefCell<widths::ResultWidths>,
        pub(super) visibility: RefCell<ColumnVisibility>,
        /// 惰性创建的 `BoxedAnyObject` 缓存：同一位置必须返回同一个对象（选择状态依赖身份）。
        pub items: RefCell<Vec<Option<glib::Object>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowStore {
        const NAME: &'static str = "SqarvoRowStore";
        type Type = super::RowStore;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for RowStore {}

    impl ListModelImpl for RowStore {
        fn item_type(&self) -> glib::Type {
            glib::BoxedAnyObject::static_type()
        }

        fn n_items(&self) -> u32 {
            u32::try_from(self.rows.borrow().len()).unwrap_or(u32::MAX)
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            let index = usize::try_from(position).ok()?;
            let row = self.rows.borrow().get(index).cloned()?;
            let mut items = self.items.borrow_mut();
            if items.len() <= index {
                items.resize_with(index + 1, || None);
            }
            if items[index].is_none() {
                items[index] = Some(glib::BoxedAnyObject::new(row).upcast());
            }
            items[index].clone()
        }
    }
}

glib::wrapper! {
    /// 结果行模型：只持有数据，不持有任何 widget。
    pub struct RowStore(ObjectSubclass<row_store::RowStore>) @implements gio::ListModel;
}

impl Default for RowStore {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl RowStore {
    /// 追加一批行（一次 `items_changed` 通知，避免逐行刷新）。
    pub fn append(&self, rows: impl IntoIterator<Item = RowView>) {
        let start = self.n_items();
        {
            let mut store = self.imp().rows.borrow_mut();
            for row in rows {
                store.push(Rc::new(row));
            }
        }
        let added = self.n_items().saturating_sub(start);
        if added > 0 {
            self.items_changed(start, 0, added);
        }
    }

    /// 按位置取一行（导出按需读取，不复制整份结果）。
    pub fn row_at(&self, index: usize) -> Option<Rc<RowView>> {
        self.imp().rows.borrow().get(index).cloned()
    }

    /// 当前行数。
    pub fn rows_len(&self) -> usize {
        self.imp().rows.borrow().len()
    }

    /// 换掉一行（编辑后用当前值重绘；通知只用一次 `items_changed`）。
    pub fn replace(&self, index: usize, row: RowView) {
        let replaced = {
            let mut rows = self.imp().rows.borrow_mut();
            match rows.get_mut(index) {
                Some(slot) => {
                    *slot = Rc::new(row);
                    true
                }
                None => false,
            }
        };
        if !replaced {
            return;
        }
        // 同一位置必须换一个新对象：`BoxedAnyObject` 的身份参与选择状态。
        self.imp().items.borrow_mut()[index] = None;
        self.items_changed(index as u32, 1, 1);
    }

    /// 追加一行（新行草稿的占位行）。
    pub fn push(&self, row: RowView) -> usize {
        let index = self.rows_len();
        self.append(std::iter::once(row));
        index
    }

    /// 删掉最后一行（放弃新行草稿时用）。
    pub fn pop(&self) -> Option<Rc<RowView>> {
        let removed = {
            let mut rows = self.imp().rows.borrow_mut();
            rows.pop()
        };
        if removed.is_some() {
            let len = self.rows_len();
            self.imp().items.borrow_mut().pop();
            self.items_changed(len as u32, 1, 0);
        }
        removed
    }

    /// 整表换一批行（编辑后重绘用）：只发一次 `items_changed`。
    pub fn replace_all(&self, rows: Vec<RowView>) {
        let old_len = self.rows_len();
        let new_len = rows.len();
        {
            let mut inner = self.imp().rows.borrow_mut();
            inner.clear();
            inner.extend(rows.into_iter().map(Rc::new));
        }
        self.imp().items.borrow_mut().clear();
        self.imp().items.borrow_mut().resize(new_len, None);
        self.items_changed(0, old_len as u32, new_len as u32);
    }

    fn imp(&self) -> &row_store::RowStore {
        glib::subclass::prelude::ObjectSubclassIsExt::imp(self)
    }
}

/// 结果区状态（界面必须可辨，不得把「空」「错」「取消」「断连」混为一谈）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// 还没执行过查询。
    Idle,
    /// 正在执行/等待首批。
    Loading,
    /// 已有部分行，仍在分批读取。
    Streaming,
    /// 结果已全部读取。
    Complete,
    /// 语句成功但没有返回行。
    Empty,
    /// 语句执行成功但不产生结果集（UPDATE / INSERT / DDL），显示影响行数。
    NoResultSet,
    /// #190 多语句失败场景：该语句已执行成功，但失败响应未返回其结果
    /// （Execute 原子失败，后端不保留已执行语句的游标）。
    Undelivered,
    /// 执行失败。
    Error,
    /// 达到客户端结果集上限（`result.limit_reached`）：已加载行保留，可继续新查询。
    Limited,
    Cancelling,
    CancelUnconfirmed,
    /// 用户取消。
    Cancelled,
    /// 后端/会话已断开。
    Disconnected,
}

impl RunState {
    /// 状态名（QA 断言与日志用；与变体一一对应，界面文案另在状态行里）。
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Streaming => "streaming",
            Self::Complete => "complete",
            Self::Empty => "empty",
            Self::NoResultSet => "no_result_set",
            Self::Undelivered => "undelivered",
            Self::Error => "error",
            Self::Limited => "limited",
            Self::Cancelling => "cancelling",
            Self::CancelUnconfirmed => "cancel_unconfirmed",
            Self::Cancelled => "cancelled",
            Self::Disconnected => "disconnected",
        }
    }
}

/// 结果区三种视图：消息日志、执行摘要、结果网格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultTab {
    /// 只读语句日志（每条语句一行，失败带错误行）。
    Messages,
    /// 脚本级键值摘要（已执行 / 成功 / 失败 / 开始 / 结束 / 总耗时）。
    Summary,
    /// 结果网格（既有行为）。
    Results,
}

impl ResultTab {
    const ALL: [Self; 3] = [Self::Messages, Self::Summary, Self::Results];

    fn icon_name(self) -> &'static str {
        match self {
            Self::Messages => "mail-unread-symbolic",
            Self::Summary => "dialog-information-symbolic",
            Self::Results => "view-grid-symbolic",
        }
    }

    fn toolbar_button(self) -> gtk::ToggleButton {
        let label = self.label();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        content.set_halign(gtk::Align::Center);
        content.append(&gtk::Image::from_icon_name(self.icon_name()));
        content.append(&gtk::Label::new(Some(&label)));
        let button = gtk::ToggleButton::builder()
            .accessible_role(gtk::AccessibleRole::Tab)
            .valign(gtk::Align::Center)
            .child(&content)
            .tooltip_text(&label)
            .build();
        button.add_css_class("query-result-tab");
        button.add_css_class("query-control");
        button.update_property(&[gtk::accessible::Property::Label(&label)]);
        button
    }

    /// 外层 stack 的页面 id（QA 断言与日志用；不是界面文案）。
    #[must_use]
    pub fn page_id(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Summary => "summary",
            Self::Results => "results",
        }
    }

    /// 页签显示文案的 catalog 条目（#231，zh/en 双语）。
    #[must_use]
    pub fn label(self) -> String {
        l10n::t(match self {
            Self::Messages => "tabs.results_tab_messages",
            Self::Summary => "tabs.results_tab_summary",
            Self::Results => "tabs.results_tab_results",
        })
        .to_owned()
    }

    /// 由 stack 页面 id 还原页签（未知 id 回落到「结果」，与单语句现状一致）。
    #[must_use]
    pub fn from_page_id(id: &str) -> Self {
        match id {
            "messages" => Self::Messages,
            "summary" => Self::Summary,
            _ => Self::Results,
        }
    }
}

/// 摘要页显示值，对应 `SUMMARY_KEYS` 的次序。
pub type SummaryValues = [String; SUMMARY_KEYS.len()];

const SUMMARY_KEYS: [&str; 14] = [
    "tabs.results_summary_executed",
    "tabs.results_summary_success",
    "tabs.results_summary_failed",
    "tabs.results_summary_started",
    "tabs.results_summary_ended",
    "tabs.results_summary_duration",
    "tabs.results_summary_result_sets",
    "tabs.results_summary_cancelled",
    "tabs.results_summary_unconfirmed",
    "tabs.results_summary_loaded",
    "tabs.results_summary_affected",
    "tabs.results_summary_server_duration",
    "tabs.results_summary_read_duration",
    "tabs.results_summary_read_status",
];

/// 还没拿到 Execute 结论时的摘要占位值。
#[must_use]
pub fn summary_pending_values() -> SummaryValues {
    std::array::from_fn(|_| l10n::t("tabs.results_summary_pending").to_owned())
}

/// 结果集下拉的选中回调：参数是 0 起的结果集序号。
pub type PickResult = Rc<dyn Fn(usize)>;

fn picker_item_name(position: u32) -> String {
    l10n::tf(
        "tabs.results_result_picker_item",
        &[("number", (u64::from(position) + 1).to_string())],
    )
}

struct ResultPicker {
    button: gtk::MenuButton,
    label: gtk::Label,
    popover: gtk::Popover,
    scroller: gtk::ScrolledWindow,
    choices: gtk::ListView,
    model: gtk::StringList,
    selected: Rc<Cell<Option<u32>>>,
    on_pick: Rc<RefCell<Option<PickResult>>>,
}

impl ResultPicker {
    fn new() -> Self {
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let menu_name = l10n::t("tabs.results_result_picker_a11y");
        let popover = gtk::Popover::builder()
            .accessible_role(gtk::AccessibleRole::Menu)
            .halign(gtk::Align::Start)
            .position(gtk::PositionType::Bottom)
            .has_arrow(false)
            .autohide(true)
            .build();
        popover.update_property(&[gtk::accessible::Property::Label(menu_name)]);
        for class in ["table-tool-panel", "table-tool-more", "query-tool-menu"] {
            popover.add_css_class(class);
        }
        let button = gtk::MenuButton::builder()
            .child(&label)
            .popover(&popover)
            .valign(gtk::Align::Center)
            .always_show_arrow(true)
            .visible(false)
            .build();
        for class in ["query-result-picker", "query-control"] {
            button.add_css_class(class);
        }
        button.set_tooltip_text(Some(menu_name));

        let model = gtk::StringList::new(&[]);
        let selected = Rc::new(Cell::new(None));
        let on_pick = Rc::new(RefCell::new(None::<PickResult>));
        let activate = Rc::new({
            let popover = popover.downgrade();
            let model = model.downgrade();
            let selected = Rc::clone(&selected);
            let on_pick = Rc::clone(&on_pick);
            move |position: u32| {
                let (Some(popover), Some(model)) = (popover.upgrade(), model.upgrade()) else {
                    return;
                };
                if !popover.is_mapped() || !popover.is_sensitive() || position >= model.n_items() {
                    return;
                }
                popover.popdown();
                if selected.get() != Some(position)
                    && let Some(callback) = on_pick.borrow().clone()
                {
                    callback(position as usize);
                }
            }
        });

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup({
            let activate = Rc::clone(&activate);
            move |_, object| {
                let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let text = gtk::Label::new(None);
                text.set_hexpand(true);
                text.set_xalign(0.0);
                text.set_ellipsize(gtk::pango::EllipsizeMode::End);
                let check = gtk::Image::from_icon_name("object-select-symbolic");
                check.add_css_class("table-tool-glyph");
                let content = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
                content.append(&text);
                content.append(&check);
                let row = gtk::Button::builder()
                    .accessible_role(gtk::AccessibleRole::MenuItemRadio)
                    .focusable(false)
                    .child(&content)
                    .build();
                for class in ["table-tool-button", "table-tool-entry", "query-choice"] {
                    row.add_css_class(class);
                }
                let weak = item.downgrade();
                let activate = Rc::clone(&activate);
                row.connect_clicked(move |_| {
                    if let Some(item) = weak.upgrade() {
                        activate(item.position());
                    }
                });
                item.set_selectable(false);
                item.set_child(Some(&row));
            }
        });
        factory.connect_bind({
            let selected = Rc::clone(&selected);
            move |_, object| {
                let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let (Some(row), Some(value)) = (
                    item.child().and_downcast::<gtk::Button>(),
                    item.item().and_downcast::<gtk::StringObject>(),
                ) else {
                    return;
                };
                let Some(content) = row.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let name = picker_item_name(item.position());
                let details = value.string();
                let display = if details.is_empty() {
                    name.clone()
                } else {
                    format!("{name} · {details}")
                };
                let current = Some(item.position()) == selected.get();
                if let Some(text) = content.first_child().and_downcast::<gtk::Label>() {
                    text.set_text(&display);
                }
                if let Some(check) = content.last_child() {
                    check.set_opacity(if current { 1.0 } else { 0.0 });
                }
                if current {
                    row.add_css_class("query-choice-selected");
                } else {
                    row.remove_css_class("query-choice-selected");
                }
                row.set_tooltip_text(Some(&display));
                row.update_property(&[
                    gtk::accessible::Property::Label(&name),
                    gtk::accessible::Property::Description(&details),
                ]);
                row.update_state(&[gtk::accessible::State::Checked(if current {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);
                item.set_accessible_label(&name);
            }
        });

        let choices = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(model.clone())))
            .factory(&factory)
            .build();
        choices.add_css_class("query-result-choices");
        choices.connect_activate(move |_, position| activate(position));
        popover.connect_map({
            let choices = choices.downgrade();
            let selected = Rc::clone(&selected);
            move |_| {
                if let (Some(choices), Some(position)) = (choices.upgrade(), selected.get()) {
                    choices.scroll_to(position, gtk::ListScrollFlags::FOCUS, None);
                }
            }
        });
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .child(&choices)
            .build();
        popover.set_child(Some(&scroller));

        Self {
            button,
            label,
            popover,
            scroller,
            choices,
            model,
            selected,
            on_pick,
        }
    }

    fn reapply_metrics(&self, metrics: &crate::layout::Metrics) {
        self.label
            .set_max_width_chars(metrics.query_result_picker_max_chars);
        // A non-horizontally-scrolling viewport follows its child requisition.
        // Set the short menu's minimum on the framed popover itself.
        self.popover
            .set_size_request(metrics.query_menu_min_width, -1);
        // The limits describe the outside of the popup. Reserve the shared
        // compact padding and the native and CSS one-pixel edges on both sides.
        let frame = 2 * (metrics.gap_px(Gap::Xs) + 2);
        self.scroller
            .set_max_content_width(metrics.query_menu_max_width - frame);
        self.scroller
            .set_max_content_height(metrics.query_menu_max_height - frame);
    }

    fn update_label(&self) {
        let current = self.selected.get().map(picker_item_name);
        let name = current
            .as_deref()
            .unwrap_or_else(|| l10n::t("tabs.results_result_picker_a11y"));
        self.label.set_text(name);
        self.button.set_tooltip_text(Some(name));
        self.button
            .update_property(&[gtk::accessible::Property::Label(name)]);
    }
}

/// Transient presentation of one result. Row data, widths and column visibility
/// remain on its `RowStore`.
#[derive(Default, Clone)]
pub(crate) struct ResultPresentation {
    selection: Option<gtk::Bitset>,
    scroll: (f64, f64),
    last_fetch_value: f64,
    last_fetch_loaded: u64,
}

/// 结果区：状态栏 + 三页签（消息 / 摘要 / 结果）+ 虚拟化表格 + 占位页。
pub struct ResultsView {
    root: gtk::Box,
    /// 「结果」页内部：网格 / 占位页。
    stack: gtk::Stack,
    /// 外层 Stack 是当前视图的唯一状态来源。
    views: gtk::Stack,
    /// #231：「结果」页在 `views` 里的页对象。**没有结果集时整页 `set_visible(false)`**，
    /// 页签条上就不会出现空页签（定稿版式：全写脚本只有 消息 / 摘要 两枚）。
    results_page: gtk::StackPage,
    tab_switcher: gtk::Box,
    tab_buttons: [gtk::ToggleButton; 3],
    user_chose_view: Cell<bool>,
    toolbar: gtk::Box,
    status_row: gtk::Box,
    /// #231：消息页缓冲区。
    messages: messages::MessageLog,
    summary_values: [gtk::Label; SUMMARY_KEYS.len()],
    /// #231：结果集下拉（多结果集折叠；`< 2` 个结果集时不出现）。
    result_picker: ResultPicker,
    /// 当前结果集个数（QA 取证与下拉显隐）。
    result_sets: Cell<usize>,
    placeholder: adw::StatusPage,
    grid: gtk::ColumnView,
    /// 当前网格的行模型。#190：多语句脚本每条语句一个 `RowStore`，切换语句时
    /// 整体换入换出（`swap_store`），已加载行不丢；单语句时始终是同一个。
    store: RefCell<RowStore>,
    /// 行选择（v0.2.5：单表结果可编辑，删除按选中集）。
    selection: gtk::MultiSelection,
    status: gtk::Label,
    spinner: gtk::Spinner,
    detail: gtk::Label,
    columns: RefCell<Vec<gtk::ColumnViewColumn>>,
    column_picker: gtk::Popover,
    width_pass: Cell<bool>,
    width_generation: Cell<u64>,
    setting_width: Cell<bool>,
    /// 导出的表头（不含行号列；`set_columns` 时记录）。
    column_names: RefCell<Vec<String>>,
    /// 列视图（名字 + 类型标签）：可编辑时据此构造 `TableColumn`。
    column_views: RefCell<Vec<ColumnView>>,
    /// 最近一次执行的 SQL 文本（「导出为 INSERT 语句」用它推断目标表名）。
    statement: RefCell<String>,
    /// 本次执行所在连接的驱动 ID（SQL 方言按它选）。
    driver: RefCell<Option<String>>,
    /// 已加载行里被服务端截断的单元格数（导出确认对话框统计用）。
    truncated_cells: Cell<u64>,
    /// 导出菜单按钮（SQL 结果区；v0.2.5 起与表工具条同一个入口形态）。
    ex_button: gtk::MenuButton,
    /// 「关闭结果区」按钮（#189）：可用性由 sql_page 按执行状态同步。
    close_button: gtk::Button,
    state: Cell<RunState>,
    loaded: Cell<u64>,
    has_more: Cell<bool>,
    /// 预取回调（由 SQL 页接线到 `worker.fetch_next()`）。
    on_fetch: RefCell<Rc<dyn Fn() -> bool>>,
    on_show_results: RefCell<Option<Rc<dyn Fn()>>>,
    show_results_pending: Cell<bool>,
    /// 预取请求是否在途：避免一次滚动连发多条命令。
    fetch_requested: Cell<bool>,
    scroll_value: Cell<f64>,
    scroll_geometry: Cell<(f64, f64)>,
    settling_scroll_layout: Cell<bool>,
    scroll_layout_epoch: Cell<u64>,
    pending_scroll: Cell<Option<(f64, f64)>>,
    workspace_visible: Cell<bool>,
    /// 是否已触达客户端结果集上限（此后不再预取）。
    limit_reached: Cell<bool>,
    /// 上次发起预取时的滚动位置（消费门的基准）。
    last_fetch_value: Cell<f64>,
    /// 上次发起预取时的已加载行数（填充门的基准）。
    last_fetch_loaded: Cell<u64>,
    /// 上一次记录的暂停原因：只在原因变化时打日志，避免滚动时刷屏。
    last_pause: Cell<Option<PrefetchPause>>,
    /// 编辑态（v0.2.5）：只有「唯一顶层 FROM + 结果含主键」的终态结果才有。
    edits_suspended: Cell<bool>,
    result_revision: Cell<u64>,
    edit: RefCell<Option<Rc<crate::result_edit::ResultEdit>>>,
    /// 新行草稿占位行在网格里的下标（`None` = 没有新行）。
    insert_row: Cell<Option<usize>>,
    /// 行选中变化：状态栏「删除行」的可用性随它变化（v0.2.5）。
    on_selection_changed: RefCell<Option<Rc<dyn Fn()>>>,
    /// 编辑态圆点（有未提交更改时亮起）。
    status_dot: gtk::Button,
    status_dot_core: gtk::Box,
    /// 圆点当前是否亮着（只在变化时打日志）。
    dot_on: Cell<bool>,
}

/// 编辑后整表重绘的行数上限：超过它只重绘被改的那一行（避免几十万行时逐行重建）。
const RELOAD_ROW_LIMIT: usize = 5_000;

impl ResultsView {
    /// 构建结果区；`on_fetch` 在接近末尾时被调用。
    pub fn new(on_fetch: Rc<dyn Fn()>) -> Rc<Self> {
        install_css();
        let toolbar_gap = metrics().query_result_toolbar_gap;

        let status = gtk::Label::new(Some(l10n::t("tabs.results_status_idle")));
        status.set_xalign(0.0);
        status.add_css_class("sqarvo-heading");
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);

        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);

        let detail = gtk::Label::new(None);
        detail.set_xalign(0.0);
        detail.add_css_class("dim-label");
        detail.add_css_class("caption");
        detail.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        detail.set_selectable(true);

        let status_row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
        status_row.set_margin_start(gap(Gap::Xl));
        status_row.set_margin_end(gap(Gap::Xl));
        status_row.append(&spinner);
        status_row.append(&status);
        status.set_hexpand(true);

        status_row.append(&detail);
        let toolbar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(toolbar_gap)
            .accessible_role(gtk::AccessibleRole::Toolbar)
            .build();
        toolbar.add_css_class("sqarvo-query-result-toolbar");
        toolbar.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_toolbar_a11y",
        ))]);

        // 导出（v0.2.5）：与表工具条**同一个形态**——图标 + 下拉箭头，两项
        // （导出 CSV / 导出为 INSERT 语句），范围固定为「已加载的结果行」。
        // 由 `sql_page` 接上菜单与 `export_ui`。
        // 状态圆点（v0.2.5）：与表工具条同一套 CSS / 文案口径，摆在导出按钮**前方**。
        // 表数据页的那一枚在 `data_page.rs`，两处只共用 CSS 类与直径口径。
        let status_dot_core = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        status_dot_core.add_css_class("sqarvo-status-dot");
        status_dot_core
            .set_size_request(metrics().status_dot_diameter, metrics().status_dot_diameter);
        status_dot_core.set_halign(gtk::Align::Center);
        status_dot_core.set_valign(gtk::Align::Center);
        let status_dot = gtk::Button::new();
        status_dot.add_css_class("flat");
        status_dot.add_css_class(crate::theme::STATUS_DOT_BUTTON_CLASS);
        status_dot.add_css_class("query-result-icon-action");
        status_dot.set_child(Some(&status_dot_core));
        status_dot.set_valign(gtk::Align::Center);
        status_dot.set_focusable(false);
        status_dot.set_focus_on_click(false);
        // 常驻（用户要求）：没有脏行时是灰点，有脏行时换成强调色——不是「有事才出现」。
        status_dot.set_visible(true);
        status_dot.set_tooltip_text(Some(l10n::t("tabs.results_dot_clean_tip")));
        status_dot.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_dot_clean_tip",
        ))]);

        let ex_button = gtk::MenuButton::new();
        ex_button.set_icon_name(crate::icons::EXPORT);
        ex_button.add_css_class("flat");
        ex_button.add_css_class("query-result-export");
        ex_button.add_css_class("query-control");
        ex_button.set_always_show_arrow(true);
        ex_button.set_sensitive(false);
        ex_button.set_valign(gtk::Align::Center);
        ex_button.set_tooltip_text(Some(l10n::t("tabs.results_export_tip")));
        ex_button.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.export_label",
        ))]);
        // 关闭结果区（#189）：「导出 ▾」右侧，原生 symbolic 图标（L0）。语义 =
        // Close RPC（幂等，复用既有客户端路径）+ 隐藏结果区 + 编辑器占满 + 清网格态；
        // 有未提交脏行先弹丢弃确认（复用仓库既有确认口径）；执行中置灰 + tooltip
        // 「查询执行中，请先取消」（状态级不可用保持可见，AGENTS.md §8.1）。
        // 可用性由 sql_page 按执行状态同步（`set_state`）。
        let close_button = gtk::Button::new();
        close_button.set_icon_name("window-close-symbolic");
        close_button.add_css_class("flat");
        close_button.add_css_class("query-result-icon-action");
        close_button.add_css_class("query-control");
        close_button.set_valign(gtk::Align::Center);
        close_button.set_tooltip_text(Some(l10n::t("tabs.results_close_tip")));
        close_button.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_close_a11y",
        ))]);

        let placeholder = adw::StatusPage::builder()
            .title(l10n::t("tabs.results_status_idle"))
            .build();
        placeholder.set_vexpand(true);
        let placeholder_icon = gtk::Image::from_icon_name("text-x-generic-symbolic");
        placeholder_icon.set_pixel_size(metrics().empty_icon_px);
        placeholder.set_child(Some(&placeholder_icon));

        let store = RowStore::default();
        // v0.2.5：单表结果可编辑 → 需要行选中（删除按选中集）；只读结果里它只多出
        // 一层「选中一行」的高亮，不改其它行为。
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let grid = grid_style::view(selection.clone());
        let column_picker = columns::column_picker();
        column_picker.set_parent(&grid);
        // ESC 取消行选中（v0.2.5）：与表数据页同一行为，不劫持其它键。
        {
            let selection = selection.clone();
            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                if keyval == gtk::gdk::Key::Escape {
                    selection.unselect_all();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            grid.add_controller(keys);
        }

        // 与数据页同一口径：宽结果集的横向滚动条不能因 overlay 自动淡出而失去
        // 回到左侧的入口（workspace-model §6）。
        let scroll = grid_style::viewport(&grid);
        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&placeholder, Some("placeholder"));
        stack.add_named(&grid_style::frame(&scroll), Some("grid"));
        stack.set_visible_child_name("placeholder");

        // ---- #231：消息页与摘要页 ----------------------------------------
        //
        // 消息页：只读 `GtkTextView` 放 `ScrolledWindow`，横向策略 `Never` +
        // 按词换行——日志永远不可能把窗口撑宽（本单存在的理由）。
        let messages = messages::MessageLog::new();

        // 保留计数与时间两列及现有六项的位置，补充整轮执行的读取进度和各项计时。
        let summary_columns = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xl));
        summary_columns.set_valign(gtk::Align::Start);
        summary_columns.set_homogeneous(true);
        let left_column = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        let right_column = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        for column in [&left_column, &right_column] {
            column.set_hexpand(true);
            summary_columns.append(column);
        }
        let summary_values = std::array::from_fn(|index| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
            let label = gtk::Label::new(Some(l10n::t(SUMMARY_KEYS[index])));
            label.set_xalign(0.0);
            label.add_css_class("dim-label");
            label.set_hexpand(true);
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            let value = gtk::Label::new(None);
            value.set_xalign(1.0);
            value.set_selectable(true);
            value.set_wrap(true);
            value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            value.set_text(l10n::t("tabs.results_summary_pending"));
            row.append(&label);
            row.append(&value);
            let column = match index {
                3..=5 | 11..=13 => &right_column,
                _ => &left_column,
            };
            column.append(&row);
            value
        });

        let summary_box = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Md));
        summary_box.set_margin_start(gap(Gap::Xl));
        summary_box.set_margin_end(gap(Gap::Xl));
        summary_box.set_margin_top(gap(Gap::Sm));
        summary_box.set_margin_bottom(gap(Gap::Sm));
        summary_box.set_valign(gtk::Align::Start);
        summary_box.append(&summary_columns);

        let timing_note = gtk::Label::new(Some(l10n::t("tabs.results_summary_timing_note")));
        timing_note.set_xalign(0.0);
        timing_note.set_wrap(true);
        timing_note.add_css_class("dim-label");
        timing_note.add_css_class("caption");
        summary_box.append(&timing_note);
        let summary_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .overlay_scrolling(false)
            .vexpand(true)
            .child(&summary_box)
            .build();
        summary_scroll.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_summary_a11y",
        ))]);

        let result_picker = ResultPicker::new();

        let results_page_box = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        results_page_box.set_vexpand(true);
        results_page_box.append(&stack);

        // GtkStack keeps one exposed content tree for each visible view.
        let views = gtk::Stack::new();
        views.set_vexpand(true);
        // AdwViewStack 按可见页定尺寸；gtk::Stack 默认 vhomogeneous 会按所有
        // 页的最大高度撑——关掉，保持「结果区高度零增量」口径（决策 D1）。
        views.set_vhomogeneous(false);
        views.add_named(messages.widget(), Some(ResultTab::Messages.page_id()));
        views.add_named(&summary_scroll, Some(ResultTab::Summary.page_id()));
        let results_page = views.add_named(&results_page_box, Some(ResultTab::Results.page_id()));
        // 初始（还没有任何 Execute 响应）：结果页不可见 → 页签只有 消息 / 摘要。
        results_page.set_visible(false);
        views.set_visible_child_name(ResultTab::Messages.page_id());

        let tab_switcher = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(toolbar_gap)
            .accessible_role(gtk::AccessibleRole::TabList)
            .build();
        let tab_buttons = ResultTab::ALL.map(ResultTab::toolbar_button);
        for (index, (tab, button)) in ResultTab::ALL.into_iter().zip(&tab_buttons).enumerate() {
            if index != 0 {
                button.set_group(Some(&tab_buttons[0]));
            }
            if let Some(child) = views.child_by_name(tab.page_id()) {
                let panel = views.page(&child);
                button
                    .update_relation(&[gtk::accessible::Relation::Controls(&[panel.upcast_ref()])]);
            }
            tab_switcher.append(button);
        }
        tab_switcher.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_view_switcher_a11y",
        ))]);
        toolbar.append(&result_picker.button);
        toolbar.append(&tab_switcher);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        spacer.set_hexpand(true);
        toolbar.append(&spacer);
        toolbar.append(&status_dot);
        toolbar.append(&ex_button);
        toolbar.append(&close_button);

        let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        root.set_accessible_role(gtk::AccessibleRole::Group);
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.results_workspace_a11y",
        ))]);
        root.append(&toolbar);
        root.append(&status_row);
        root.append(&views);

        let view = Rc::new(Self {
            root,
            stack,
            views,
            results_page,
            tab_switcher,
            tab_buttons,
            user_chose_view: Cell::new(false),
            toolbar,
            status_row,
            messages,
            summary_values,
            result_picker,
            result_sets: Cell::new(0),
            placeholder,
            grid: grid.clone(),
            store: RefCell::new(store),
            selection: selection.clone(),
            status,
            spinner,
            detail,
            columns: RefCell::new(Vec::new()),
            column_picker,
            width_pass: Cell::new(false),
            width_generation: Cell::new(0),
            setting_width: Cell::new(false),
            column_names: RefCell::new(Vec::new()),
            column_views: RefCell::new(Vec::new()),
            statement: RefCell::new(String::new()),
            driver: RefCell::new(None),
            truncated_cells: Cell::new(0),
            ex_button,
            close_button,
            state: Cell::new(RunState::Idle),
            loaded: Cell::new(0),
            has_more: Cell::new(false),
            on_fetch: RefCell::new(Rc::new(move || {
                on_fetch();
                true
            })),
            on_show_results: RefCell::new(None),
            show_results_pending: Cell::new(false),
            fetch_requested: Cell::new(false),
            scroll_value: Cell::new(0.0),
            scroll_geometry: Cell::new((0.0, 0.0)),
            settling_scroll_layout: Cell::new(false),
            scroll_layout_epoch: Cell::new(0),
            pending_scroll: Cell::new(None),
            workspace_visible: Cell::new(false),
            limit_reached: Cell::new(false),
            last_fetch_value: Cell::new(0.0),
            last_fetch_loaded: Cell::new(0),
            last_pause: Cell::new(None),
            edits_suspended: Cell::new(false),
            result_revision: Cell::new(0),
            edit: RefCell::new(None),
            insert_row: Cell::new(None),
            on_selection_changed: RefCell::new(None),
            status_dot,
            status_dot_core,
            dot_on: Cell::new(false),
        });

        view.views.connect_visible_child_name_notify({
            let weak = Rc::downgrade(&view);
            move |_| {
                if let Some(view) = weak.upgrade() {
                    view.sync_tab_buttons();
                }
            }
        });
        for (tab, button) in ResultTab::ALL.into_iter().zip(&view.tab_buttons) {
            let weak = Rc::downgrade(&view);
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.set_user_result_tab(tab);
                    view.sync_tab_buttons();
                }
            });
        }
        view.sync_tab_buttons();
        view.reapply_toolbar_metrics();

        // 行选中变化只用于「删除行」的可用性：把信号转给状态栏刷新。
        view.selection.connect_selection_changed({
            let weak = Rc::downgrade(&view);
            move |_, _, _| {
                if let Some(view) = weak.upgrade()
                    && let Some(callback) = view.on_selection_changed.borrow().as_ref()
                {
                    callback();
                }
            }
        });

        view.connect_scroll_prefetch(&scroll);
        view.connect_column_picker();
        let weak = Rc::downgrade(&view);
        results_page_box.connect_map(move |_| {
            let Some(view) = weak.upgrade() else {
                return;
            };
            if view.show_results_pending.replace(true) {
                return;
            }
            let weak = Rc::downgrade(&view);
            glib::idle_add_local_once(move || {
                if let Some(view) = weak.upgrade() {
                    view.show_results_pending.set(false);
                    if view.workspace_visible.get() && view.results_page.child().is_mapped() {
                        let callback = view.on_show_results.borrow().clone();
                        if let Some(callback) = callback {
                            callback();
                        }
                    }
                }
            });
        });

        view.set_state(RunState::Idle, 0, false, None);
        view
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(crate) fn reapply_toolbar_metrics(&self) {
        let metrics = metrics();
        self.toolbar
            .set_size_request(-1, metrics.query_result_toolbar_height);
        for button in &self.tab_buttons {
            if let Some(image) = button
                .child()
                .and_then(|content| content.first_child())
                .and_downcast::<gtk::Image>()
            {
                image.set_pixel_size(metrics.icon_box);
            }
        }
        self.result_picker.reapply_metrics(&metrics);
        self.status_dot_core
            .set_size_request(metrics.status_dot_diameter, metrics.status_dot_diameter);
    }

    fn sync_tab_buttons(&self) {
        let visible = self.result_tab();
        for (tab, button) in ResultTab::ALL.into_iter().zip(&self.tab_buttons) {
            let selected = tab == visible;
            button.set_active(selected);
            button.update_state(&[gtk::accessible::State::Selected(Some(selected))]);
            button.set_visible(tab != ResultTab::Results || self.results_page.is_visible());
        }
    }

    fn sync_status_row(&self) {
        // Each label's own visibility can reopen the row after an idle state.
        self.status_row
            .set_visible(self.status.get_visible() || self.detail.get_visible());
    }

    pub(crate) fn set_workspace_visible(self: &Rc<Self>, visible: bool) {
        self.workspace_visible.set(visible);
        if visible {
            self.settle_scroll_layout();
        }
    }

    pub(crate) fn focus_workspace(self: &Rc<Self>) -> bool {
        self.settle_scroll_layout();
        (self.grid.is_mapped() && self.grid.grab_focus())
            || self
                .tab_switcher
                .child_focus(gtk::DirectionType::TabForward)
    }

    pub(crate) fn qa_layout_state(&self) -> String {
        let (value, page_size, upper) = self.grid.vadjustment().map_or((0.0, 0.0, 0.0), |adj| {
            (adj.value(), adj.page_size(), adj.upper())
        });
        let (toolbar_top, toolbar_height) = self
            .toolbar
            .is_mapped()
            .then(|| self.toolbar.compute_bounds(&self.root))
            .flatten()
            .map_or((0.0, 0.0), |bounds| (bounds.y(), bounds.height()));
        let status_height = if self.status_row.is_mapped() {
            self.status_row.height()
        } else {
            0
        };
        let views_top = self
            .views
            .compute_bounds(&self.root)
            .map_or(0.0, |bounds| bounds.y());
        let center_y = |widget: &gtk::Widget| {
            if !widget.is_mapped() {
                return 0.0;
            }
            widget
                .compute_bounds(&self.toolbar)
                .map_or(0.0, |bounds| bounds.y() + bounds.height() / 2.0)
        };
        let picker_center = center_y(self.result_picker.button.upcast_ref());
        let [messages_center, summary_center, results_center] = self
            .tab_buttons
            .each_ref()
            .map(|button| center_y(button.upcast_ref()));
        let status_dot_center = center_y(self.status_dot.upcast_ref());
        let export_center = center_y(self.ex_button.upcast_ref());
        let close_center = center_y(self.close_button.upcast_ref());
        let picker = &self.result_picker;
        let size = |widget: &gtk::Widget| {
            widget
                .compute_bounds(widget)
                .map_or((0.0, 0.0), |bounds| (bounds.width(), bounds.height()))
        };
        let (
            popup_width,
            popup_height,
            popup_content_width,
            popup_content_height,
            popup_row_height,
        ) = if picker.popover.is_mapped() {
            let row =
                std::iter::successors(picker.choices.first_child(), gtk::Widget::next_sibling)
                    .find(gtk::Widget::is_mapped)
                    .and_then(|row| row.first_child());
            let (width, height) = size(picker.popover.upcast_ref());
            let (content_width, content_height) = size(picker.scroller.upcast_ref());
            (
                width,
                height,
                content_width,
                content_height,
                row.map_or(0.0, |row| size(&row).1),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0)
        };
        format!(
            "result_scroll={value:.2} result_page={page_size:.2} result_upper={upper:.2} selected_rows={} dirty_rows={} rows={} result_state={} result_toolbar_top={toolbar_top:.0} result_toolbar_height={toolbar_height:.0} result_toolbar_content_height={} result_tab_height={} result_picker_height={} result_export_height={} result_close_height={} result_status_height={status_height} result_views_top={views_top:.0} result_picker_center_y={picker_center:.1} result_messages_center_y={messages_center:.1} result_summary_center_y={summary_center:.1} result_results_center_y={results_center:.1} result_status_dot_center_y={status_dot_center:.1} result_export_center_y={export_center:.1} result_close_center_y={close_center:.1} result_picker_popup_width={popup_width:.0} result_picker_popup_height={popup_height:.0} result_picker_popup_content_width={popup_content_width:.0} result_picker_popup_content_height={popup_content_height:.0} result_picker_popup_row_height={popup_row_height:.0}",
            self.selected_rows().len(),
            self.dirty_rows(),
            self.row_count(),
            self.state().name(),
            self.toolbar.height(),
            self.tab_buttons[0].height(),
            self.result_picker.button.height(),
            self.ex_button.height(),
            self.close_button.height(),
        )
    }

    fn connect_scroll_prefetch(self: &Rc<Self>, scroll: &gtk::ScrolledWindow) {
        let adjustment = scroll.vadjustment();
        let weak = Rc::downgrade(self);
        adjustment.connect_changed(move |adjustment| {
            if let Some(view) = weak.upgrade() {
                view.scroll_value.set(adjustment.value());
                view.scroll_geometry
                    .set((adjustment.upper(), adjustment.page_size()));
            }
        });
        let weak = Rc::downgrade(self);
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(view) = weak.upgrade() {
                let value = adjustment.value();
                let previous = view.scroll_value.replace(value);
                let geometry = (adjustment.upper(), adjustment.page_size());
                // A native scrollbar, including its accessible Value interface,
                // can scroll without a GDK input event. GTK reconfiguration
                // changes the bounds as well as the value.
                if view.scroll_geometry.replace(geometry) == geometry
                    && !view.settling_scroll_layout.get()
                    && value > previous
                {
                    view.maybe_prefetch(false);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.grid.connect_map(move |_| {
            if let Some(view) = weak.upgrade() {
                view.settle_scroll_layout();
            }
        });
        let weak = Rc::downgrade(self);
        self.grid.connect_unmap(move |_| {
            if let Some(view) = weak.upgrade() {
                view.invalidate_scroll_layout();
            }
        });
    }

    fn invalidate_scroll_layout(&self) {
        self.scroll_layout_epoch
            .set(self.scroll_layout_epoch.get().wrapping_add(1));
        self.settling_scroll_layout.set(false);
    }

    fn settle_scroll_layout(self: &Rc<Self>) {
        if !self.grid.is_mapped() || self.settling_scroll_layout.replace(true) {
            return;
        }
        let epoch = self.scroll_layout_epoch.get();
        let weak = Rc::downgrade(self);
        self.grid.add_tick_callback(move |_, _| {
            if weak
                .upgrade()
                .is_none_or(|view| view.scroll_layout_epoch.get() != epoch)
            {
                return glib::ControlFlow::Break;
            }
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(view) = weak
                    .upgrade()
                    .filter(|view| view.scroll_layout_epoch.get() == epoch && view.grid.is_mapped())
                {
                    if let Some((horizontal, vertical)) = view.pending_scroll.take() {
                        if let Some(adjustment) = view.grid.hadjustment() {
                            adjustment.set_value(horizontal);
                        }
                        if let Some(adjustment) = view.grid.vadjustment() {
                            adjustment.set_value(vertical);
                        }
                    }
                    view.settling_scroll_layout.set(false);
                }
            });
            glib::ControlFlow::Break
        });
    }

    /// 当前已加载行数。
    pub fn row_count(&self) -> u64 {
        self.loaded.get()
    }

    /// 接线：行选中变化时通知状态栏重算行操作可用性。
    pub fn set_on_selection_changed(&self, callback: Rc<dyn Fn()>) {
        self.on_selection_changed.replace(Some(callback));
    }

    /// QA：把结果网格的横向滚动挪到 `px`（模拟「用户在第 N 列改完值」的状态）。
    pub fn qa_set_hscroll(&self, px: f64) {
        if let Some(adjustment) = self.grid.hadjustment() {
            adjustment.set_value(px);
            eprintln!(
                "[qa] 结果网格横向滚动 → {px:.0}（范围 {:.0}..{:.0}）",
                adjustment.lower(),
                adjustment.upper()
            );
        }
    }

    /// 回到首行首列。新列加入后 GTK 可能自动改变横向滚动位置，等布局稳定再复位。
    fn scroll_home(self: &Rc<Self>) {
        if self.rows_len() != 0 {
            let first = self.columns.borrow().first().cloned();
            self.grid
                .scroll_to(0, first.as_ref(), gtk::ListScrollFlags::NONE, None);
        }
        self.pending_scroll.set(Some((0.0, 0.0)));
        self.settle_scroll_layout();
    }

    /// 按草稿当前值整表重绘，并把视图回到第一行。
    ///
    /// 用户要求：新增 / 编辑 / 删除后「触发一次刷新、回到表格开始的位置」——重绘保证
    /// 脏行底色 / 删除线 / 新行占位立刻正确，回到首行避免停在半屏残影的位置。
    /// 只发一次 `items_changed`（`replace_all`），不做逐行通知。
    pub fn reload_from_draft(&self) {
        let Some(edit) = self.edit() else {
            return;
        };
        let total = self.store.borrow().rows_len();
        let mut rows = Vec::with_capacity(total);
        for index in 0..total {
            if self.insert_row.get() == Some(index) {
                rows.push(self.placeholder_row(&edit, index));
            } else if let Some(view) = edit.row_view(index) {
                rows.push(view);
            }
        }
        if !rows.is_empty() {
            self.store.borrow().replace_all(rows);
        }
        self.grid
            .scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
    }

    /// 一次编辑之后的重绘入口：小结果集整表重绘 + 回到首行，大结果集只重绘这一行
    /// （整表重绘在几十万行时成本不可接受，但仍回到首行——用户要的是「回到开始位置」）。
    pub fn after_edit(&self, row: usize) {
        if self.store.borrow().rows_len() <= RELOAD_ROW_LIMIT {
            self.reload_from_draft();
        } else {
            self.refresh_row(row);
            self.grid
                .scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
        }
        self.sync_edit_dot();
    }

    /// 一次批量变更（提交 / 放弃 / 多行标删）之后的重绘：小结果集整表重绘 + 回到首行，
    /// 大结果集只重绘 `touched` 里的行（仍然回到首行）。
    pub fn after_batch(&self, touched: &[usize]) {
        if self.store.borrow().rows_len() <= RELOAD_ROW_LIMIT {
            self.reload_from_draft();
        } else {
            for row in touched {
                self.refresh_row(*row);
            }
            self.grid
                .scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
        }
        self.sync_edit_dot();
    }

    /// 通知外部「页面内的可编辑状态变了」（状态栏据此重算按钮可用性）。
    pub fn notify_state_changed(&self) {
        if let Some(callback) = self.on_selection_changed.borrow().as_ref() {
            callback();
        }
    }

    /// 清空行选中（ESC）。
    pub fn clear_selection(&self) {
        self.selection.unselect_all();
    }

    /// 编辑态圆点：有未提交的更改（含新行）时亮起，口径与表工具条一致。
    pub fn sync_edit_dot(&self) {
        let (dirty, pending) = match self.edit.borrow().as_ref() {
            Some(edit) => (edit.dirty_rows(), edit.pending()),
            None => (0, 0),
        };
        let on = dirty > 0;
        // 只在「亮起 / 熄灭」变化时打一行日志（QA 断言与排障用）。
        if on != self.dot_on.get() {
            self.dot_on.set(on);
            eprintln!(
                "[query] 状态圆点：{}（脏行 {dirty} · 待提交 {pending} 条）",
                if on { "亮" } else { "灭" }
            );
        }
        if on {
            // 与表数据页同一份措辞：事务态 + 脏行计数（两态）+ 第二行说明。
            let tooltip = format!(
                "{} · {}\n{}",
                l10n::t("data_page.txn_autocommit"),
                l10n::tf_n(
                    "data_page.dirty_plain",
                    i64::try_from(dirty).unwrap_or(i64::MAX),
                    &[
                        ("dirty", dirty.to_string()),
                        ("pending", pending.to_string()),
                        ("insert_note", String::new()),
                    ],
                ),
                l10n::t("data_page.dot_note_autocommit"),
            );
            self.status_dot.set_tooltip_text(Some(&tooltip));
            self.status_dot
                .update_property(&[gtk::accessible::Property::Label(&tooltip)]);
            self.status_dot_core
                .add_css_class(crate::theme::STATUS_DOT_DIRTY_CLASS);
            self.status_dot_core
                .remove_css_class(crate::theme::STATUS_DOT_TXN_CLASS);
        } else {
            self.status_dot_core
                .remove_css_class(crate::theme::STATUS_DOT_DIRTY_CLASS);
            self.status_dot
                .set_tooltip_text(Some(l10n::t("tabs.results_dot_clean_tip")));
            self.status_dot
                .update_property(&[gtk::accessible::Property::Label(l10n::t(
                    "tabs.results_dot_clean_tip",
                ))]);
        }
    }

    /// 选中行下标（删除按选中集）。
    #[must_use]
    pub fn selected_rows(&self) -> Vec<usize> {
        (0..self.selection.n_items())
            .filter(|position| self.selection.is_selected(*position))
            .filter_map(|position| usize::try_from(position).ok())
            .collect()
    }

    /// 启用编辑态（单表结果、终态、主键齐全时由 SQL 页调用）。
    pub fn enable_edit(&self, edit: Rc<crate::result_edit::ResultEdit>) {
        eprintln!(
            "[query] 结果可编辑：表 {}，{} 行，主键 {:?}",
            edit.object.name,
            self.store.borrow().rows_len(),
            edit.primary_key
        );
        self.edit.replace(Some(edit));
        self.sync_edit_dot();
    }

    /// 当前编辑态（`None` = 只读结果）。
    #[must_use]
    pub fn edit(&self) -> Option<Rc<crate::result_edit::ResultEdit>> {
        self.edit.borrow().clone()
    }

    /// 放弃编辑态（新查询开始时调用）。
    pub fn clear_edit(&self) {
        self.edit.replace(None);
        self.remove_insert_row();
        self.sync_edit_dot();
    }

    /// 追加「新行」占位行（`+` 的入口；返回占位行下标）。
    pub fn begin_insert_row(&self) -> Result<usize, String> {
        let Some(edit) = self.edit() else {
            return Err(l10n::t("tabs.results_insert_not_single").to_owned());
        };
        if !edit.can_insert() {
            return Err(l10n::t("tabs.results_insert_dirty_exists").to_owned());
        }
        edit.begin_insert()?;
        let index = self.store.borrow().rows_len();
        let row = self.placeholder_row(&edit, index);
        let index = self.store.borrow().push(row);
        self.insert_row.set(Some(index));
        self.size_row_number();
        eprintln!("[query] 新行草稿：第 {} 行（占位）", index + 1);
        Ok(index)
    }

    /// 新行占位行下标（没有新行时 `None`）。
    #[must_use]
    pub fn insert_row_index(&self) -> Option<usize> {
        self.insert_row.get()
    }

    /// 去掉新行占位行（放弃 / 提交成功后调用）。
    pub fn remove_insert_row(&self) {
        if self.insert_row.take().is_some() {
            self.store.borrow().pop();
            self.size_row_number();
        }
    }

    /// 占位行（所有列显示「（默认）」）。
    fn placeholder_row(&self, edit: &Rc<crate::result_edit::ResultEdit>, index: usize) -> RowView {
        let mut cells = Vec::with_capacity(edit.columns.len());
        let mut values = Vec::with_capacity(edit.columns.len());
        for column in 0..edit.columns.len() {
            if let Some(view) = edit.insert_cell_view(column) {
                cells.push(CellView {
                    text: view.text,
                    style: CellStyle::Normal,
                    tooltip: view.tooltip,
                    truncated: false,
                });
                values.push(crate::table_data::null_value());
            }
        }
        RowView {
            // 行号按**位置**算：占位行是第 index+1 行（不读 store 长度，重绘时才不漂移）。
            number: index as u64 + 1,
            cells,
            values,
        }
    }

    /// 编辑后按当前值重绘一行（含占位行）。
    pub fn refresh_row(&self, row: usize) {
        self.sync_edit_dot();
        if self.insert_row.get() == Some(row) {
            if let Some(edit) = self.edit() {
                let placeholder = self.placeholder_row(&edit, row);
                self.store.borrow().replace(row, placeholder);
            }
            return;
        }
        if let Some(edit) = self.edit()
            && let Some(view) = edit.row_view(row)
        {
            self.store.borrow().replace(row, view);
        }
    }

    /// 双击单元格 → 编辑器（与数据网格共用同一份 UI）。
    pub(crate) fn suspend_edits(&self, suspended: bool) {
        self.edits_suspended.set(suspended);
    }

    fn open_cell_editor_at(self: &Rc<Self>, row: usize, column: usize, anchor: &gtk::Widget) {
        if self.edits_suspended.get() {
            return;
        }
        let Some(edit) = self.edit() else {
            return;
        };
        let is_insert = self.insert_row.get() == Some(row);
        let (is_insert_draft, initial, is_null) = if is_insert {
            let Some(view) = edit.insert_cell_view(column) else {
                return;
            };
            (
                true,
                if view.hint { String::new() } else { view.text },
                false,
            )
        } else {
            let Some(values) = edit.current_values(row) else {
                return;
            };
            let Some(value) = values.get(column) else {
                return;
            };
            let null = crate::proto::common::v1::ValueKind::try_from(value.kind)
                == Ok(crate::proto::common::v1::ValueKind::Null);
            (false, crate::table_data::edit_text(value), null)
        };
        let Some(column_meta) = edit.columns.get(column) else {
            return;
        };
        let nullable = column_meta.nullable;
        // 在 edit 被闭包移动之前取出选择器字段类型（Copy，不借用 edit）。
        let field = crate::table_data::DateTimeField::for_column(column_meta);
        // 标题模板：编辑态与数据网格同一句（复用 data_page.editor_title），
        // 新行草稿态是结果区自己的句式（「新行 列名 · 类型」，无前置间隔点）。
        let title = if is_insert_draft {
            l10n::tf(
                "tabs.results_editor_insert_title",
                &[
                    ("column_name", column_meta.name.clone()),
                    ("type_label", column_meta.type_label.clone()),
                ],
            )
        } else {
            l10n::tf(
                "data_page.editor_title",
                &[
                    ("column_name", column_meta.name.clone()),
                    ("type_label", column_meta.type_label.clone()),
                ],
            )
        };
        let page = Rc::clone(self);
        let on_apply: Rc<dyn Fn(Option<String>) -> Result<(), String>> =
            Rc::new(move |value: Option<String>| {
                if page.edits_suspended.get()
                    || page
                        .edit()
                        .is_none_or(|current| !Rc::ptr_eq(&current, &edit))
                {
                    return Err(l10n::t("tabs.query_execute_context_unavailable").to_owned());
                }
                if is_insert {
                    match value {
                        None => edit.set_insert_null(column)?,
                        Some(text) => edit.set_insert_text(column, &text)?,
                    }
                } else {
                    match value {
                        None => edit.set_null(row, column)?,
                        Some(text) => edit.set_text(row, column, &text)?,
                    }
                }
                page.after_edit(row);
                // 首次编辑也必须立刻让状态栏亮起 ✓（用户反馈：第一次改值按钮不变）。
                page.notify_state_changed();
                Ok(())
            });
        crate::data_page::open_cell_editor(
            anchor, &title, &initial, is_null, nullable, field, on_apply,
        );
    }

    /// 结果区单元格工厂：绑定文本 + 脏行样式 + 双击进入编辑（只读结果里双击不做事）。
    fn cell_factory(self: &Rc<Self>, column_index: usize) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let page = Rc::downgrade(self);
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(label), Some(boxed)) = (
                item.child().and_downcast::<gtk::Label>(),
                item.item().and_downcast::<glib::BoxedAnyObject>(),
            ) else {
                return;
            };
            let row = boxed.borrow::<Rc<RowView>>();
            let Some(cell) = row.cells.get(column_index) else {
                return;
            };
            let index = item.position() as usize;
            let (dirty, deleted) = page.upgrade().map_or((false, false), |page| {
                if page.insert_row.get() == Some(index) {
                    (true, false)
                } else {
                    page.edit().and_then(|edit| edit.row_flags(index)).map_or(
                        (false, false),
                        |(deleted, fields)| {
                            (fields.get(column_index).copied().unwrap_or(false), deleted)
                        },
                    )
                }
            });
            grid_style::bind_value(&label, cell, dirty, deleted);
        });
        factory.connect_unbind(|_, item| {
            if let Some(label) = item
                .downcast_ref::<gtk::ListItem>()
                .and_then(gtk::ListItem::child)
                .and_downcast::<gtk::Label>()
            {
                grid_style::reset_value(&label);
            }
        });
        let page = Rc::downgrade(self);
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let label = grid_style::value_label();
            item.set_child(Some(&label));
            let page = page.clone();
            let item = item.downgrade();
            let gesture = gtk::GestureClick::new();
            gesture.set_button(1);
            gesture.connect_pressed(move |gesture, presses, _, _| {
                if presses < 2 {
                    return;
                }
                let (Some(page), Some(item), Some(anchor)) =
                    (page.upgrade(), item.upgrade(), gesture.widget())
                else {
                    return;
                };
                gesture.set_state(gtk::EventSequenceState::Claimed);
                page.open_cell_editor_at(item.position() as usize, column_index, &anchor);
            });
            label.add_controller(gesture);
        });
        factory
    }

    /// 当前状态。
    pub fn state(&self) -> RunState {
        self.state.get()
    }

    /// 已加载的行（编辑态建立时的初始行）。
    #[must_use]
    pub fn loaded_rows(&self) -> Vec<RowView> {
        (0..self.store.borrow().rows_len())
            .filter_map(|index| self.store.borrow().row_at(index))
            .map(|row| (*row).clone())
            .collect()
    }

    /// 列视图（名字 + 类型标签）。
    #[must_use]
    pub fn column_views(&self) -> Vec<ColumnView> {
        self.column_views.borrow().clone()
    }

    /// 导出的列名（不含行号列）。
    pub fn column_names(&self) -> Vec<String> {
        self.column_names.borrow().clone()
    }

    /// 记录本次执行的 SQL（「导出为 INSERT 语句」推断目标表名用）。
    pub fn set_statement(&self, sql: &str) {
        self.statement.replace(sql.to_owned());
    }

    /// 最近一次执行的 SQL（没有执行过时为空串）。
    pub fn statement(&self) -> String {
        self.statement.borrow().clone()
    }

    /// 记录所在连接的驱动 ID（SQL 方言按它选）。
    pub fn set_driver(&self, driver: Option<&str>) {
        self.driver
            .replace(driver.map(str::to_owned).filter(|id| !id.is_empty()));
    }

    /// SQL 方言（未知驱动按标准写法）。
    pub fn dialect(&self) -> crate::export::SqlDialect {
        crate::export::SqlDialect::from_driver(self.driver.borrow().as_deref().unwrap_or(""))
    }

    /// 已加载的行数（`usize`，导出按下标读取）。
    pub fn rows_len(&self) -> usize {
        self.store.borrow().rows_len()
    }

    /// Clone the model handle for the current result, sharing the same row storage.
    pub(crate) fn row_store(&self) -> RowStore {
        self.store.borrow().clone()
    }

    /// 换入另一条语句的行模型，返回换出的旧模型。
    pub fn swap_store(self: &Rc<Self>, store: RowStore) -> RowStore {
        self.result_revision.set(self.result_revision.get() + 1);
        self.pending_scroll.set(None);
        self.invalidate_scroll_layout();
        self.settle_scroll_layout();
        self.fetch_requested.set(false);
        self.last_pause.set(None);
        let old = self.store.replace(store);
        self.selection.set_model(Some(&*self.store.borrow()));
        old
    }

    /// 结果切走前保留选中行及滚动状态。压缩位集避免逐行扫描或复制。
    pub(crate) fn capture_presentation(&self) -> ResultPresentation {
        let selection = self.selection.selection();
        ResultPresentation {
            selection: (!selection.is_empty()).then(|| selection.copy()),
            scroll: self.pending_scroll.get().unwrap_or_else(|| {
                (
                    self.grid.hadjustment().map_or(0.0, |adj| adj.value()),
                    self.grid.vadjustment().map_or(0.0, |adj| adj.value()),
                )
            }),
            last_fetch_value: self.last_fetch_value.get(),
            last_fetch_loaded: self.last_fetch_loaded.get(),
        }
    }

    /// 换入对应结果行模型后恢复选中和滚动。后台追加不改变已有行下标。
    pub(crate) fn restore_presentation(self: &Rc<Self>, presentation: &ResultPresentation) {
        self.last_fetch_value.set(presentation.last_fetch_value);
        self.last_fetch_loaded.set(presentation.last_fetch_loaded);
        self.pending_scroll.set(Some(presentation.scroll));
        self.settle_scroll_layout();
        if let Some(selection) = &presentation.selection {
            self.selection.set_selection(
                selection,
                &gtk::Bitset::new_range(0, self.selection.n_items()),
            );
        }
    }

    /// 在接近结果底部时请求读取，返回是否已接受这次读取。
    pub(crate) fn set_on_fetch(&self, callback: Rc<dyn Fn() -> bool>) {
        self.on_fetch.replace(callback);
    }

    /// When the result page is visible, resume an explicit first-batch choice
    /// that had to wait for another result's in-flight request to settle.
    pub(crate) fn set_on_show_results(&self, callback: Rc<dyn Fn()>) {
        self.on_show_results.replace(Some(callback));
    }

    /// 当前网格是否实际可见。后台批次和切换布局不借此显示隐藏的网格。
    pub(crate) fn is_grid_visible(&self) -> bool {
        self.workspace_visible.get() && self.grid.is_mapped()
    }

    /// #231：接线「用户在下拉里选了另一个结果集」（参数是 0 起的结果集序号）。
    pub fn set_on_pick_result(&self, callback: PickResult) {
        self.result_picker.on_pick.replace(Some(callback));
    }

    /// #231：重建结果集下拉的条目（`结果 1 / 结果 2 …` 按结果集顺序编号）。
    ///
    /// `count < 2` 时下拉不出现（一个结果集无需选择）；`selected` 是程序化选中
    /// 的结果集序号（越界时收敛到末项），不会触发 `on_pick_result`。
    pub fn set_result_sets(&self, count: usize, selected: usize) {
        let picker = &self.result_picker;
        picker.popover.popdown();
        let selected = count
            .checked_sub(1)
            .and_then(|last| u32::try_from(selected.min(last)).ok());
        picker.selected.set(selected);
        picker
            .model
            .splice(0, picker.model.n_items(), &vec![""; count]);
        picker.update_label();
        self.result_sets.set(count);
        picker.button.set_visible(count > 1);
    }

    /// 更新菜单条目详情，保留工具栏按钮和无障碍菜单项的固定结果序号名称。
    pub(crate) fn set_result_picker_details(&self, details: &[String]) {
        let model = &self.result_picker.model;
        for (index, details) in (0..model.n_items()).zip(details) {
            let existing = model.string(index);
            if existing.as_deref() != Some(details.as_str()) {
                model.splice(index, 1, &[details]);
            }
        }
    }

    /// Programmatically reflect the selected result without activating a menu action.
    pub fn set_result_picker_selected(&self, ordinal: usize) {
        let picker = &self.result_picker;
        let Ok(position) = u32::try_from(ordinal) else {
            return;
        };
        if position >= picker.model.n_items() || picker.selected.get() == Some(position) {
            return;
        }
        let previous = picker.selected.replace(Some(position));
        for index in previous.into_iter().chain([position]) {
            if let Some(name) = picker.model.string(index) {
                picker.model.splice(index, 1, &[name.as_str()]);
            }
        }
        picker.update_label();
    }

    /// Current number of result sets in this run.
    #[must_use]
    pub fn result_set_count(&self) -> usize {
        self.result_sets.get()
    }

    pub(crate) fn set_result_switching_enabled(&self, enabled: bool) {
        if !enabled {
            self.result_picker.popover.popdown();
        }
        self.result_picker.button.set_sensitive(enabled);
    }

    /// Let native result and export menus handle Escape before query actions.
    pub(crate) fn owns_transient_input(&self) -> bool {
        self.result_picker.popover.is_mapped()
            || self.messages.owns_find_input()
            || self.column_picker.is_mapped()
            || self
                .ex_button
                .popover()
                .is_some_and(|popover| popover.is_mapped())
    }

    /// Current result ordinal. An empty run has no selected result.
    #[must_use]
    pub fn result_picker_selected(&self) -> Option<usize> {
        self.result_picker
            .selected
            .get()
            .and_then(|ordinal| usize::try_from(ordinal).ok())
    }

    /// Read-only result menu labels for acceptance diagnostics.
    #[must_use]
    pub fn result_picker_items(&self) -> Vec<String> {
        let model = &self.result_picker.model;
        (0..model.n_items()).map(picker_item_name).collect()
    }

    /// #231：显示 / 隐藏「结果」页签。
    ///
    /// 没有结果集时只留下消息与摘要。隐藏当前结果页时先切回消息。
    pub fn set_results_tab_visible(&self, visible: bool) {
        if !visible && self.result_tab() == ResultTab::Results {
            self.views
                .set_visible_child_name(ResultTab::Messages.page_id());
        }
        self.results_page.set_visible(visible);
        self.sync_tab_buttons();
    }

    /// #231：当前可见的页签名（按 stack 里的顺序；QA 断言「全写脚本只有两枚」用）。
    #[must_use]
    pub fn visible_tab_ids(&self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        for tab in ResultTab::ALL {
            let Some(child) = self.views.child_by_name(tab.page_id()) else {
                continue;
            };
            if self.views.page(&child).is_visible() {
                ids.push(tab.page_id());
            }
        }
        ids
    }

    /// 当前是否还有后续批次（#190：同上）。
    pub fn has_more_flag(&self) -> bool {
        self.has_more.get()
    }

    /// 覆写截断单元格数（#190：切换语句时恢复该语句自己的计数）。
    pub fn set_truncated_cells(&self, count: u64) {
        self.truncated_cells.set(count);
    }

    /// 按位置取一行（导出按需读取；调用方只读）。
    pub fn row_at(&self, index: usize) -> Option<Rc<RowView>> {
        self.store.borrow().row_at(index)
    }

    /// 已加载行里被服务端截断的单元格数。
    pub fn truncated_cells(&self) -> u64 {
        self.truncated_cells.get()
    }

    /// 导出菜单按钮（由 `sql_page` 接线到 `export_ui`）。
    pub fn ex_button(&self) -> &gtk::MenuButton {
        &self.ex_button
    }

    /// 「关闭结果区」按钮（#189，由 `sql_page` 接线到 Close + 隐藏 + 清网格态）。
    pub fn close_button(&self) -> &gtk::Button {
        &self.close_button
    }

    /// 未提交变更涉及的行数（#189：关闭结果区前的丢弃确认按它判断）。
    pub fn dirty_rows(&self) -> usize {
        self.edit
            .borrow()
            .as_ref()
            .map_or(0, |edit| edit.dirty_rows())
    }

    /// QA 观测：首行首列的文本（`None` = 还没有行）。
    ///
    /// 只读一行，不实例化 widget：验收断言比对的是界面真实持有的行数据。
    pub fn first_cell_text(&self) -> Option<String> {
        let item = self.store.borrow().item(0)?;
        let boxed = item.downcast::<glib::BoxedAnyObject>().ok()?;
        let row = boxed.borrow::<Rc<RowView>>().clone();
        drop(boxed);
        row.cells.first().map(|cell| cell.text.clone())
    }

    /// 清空表格与状态（新查询开始前）。
    pub(crate) fn result_revision(&self) -> u64 {
        self.result_revision.get()
    }

    pub fn reset(self: &Rc<Self>) {
        self.user_chose_view.set(false);
        self.swap_store(RowStore::default());
        self.clear_columns();
        self.column_names.borrow_mut().clear();
        self.column_views.borrow_mut().clear();
        self.truncated_cells.set(0);
        self.loaded.set(0);
        self.has_more.set(false);
        self.fetch_requested.set(false);
        self.limit_reached.set(false);
        self.last_fetch_value.set(0.0);
        self.last_fetch_loaded.set(0);
        self.last_pause.set(None);
        self.stack.set_visible_child_name("placeholder");
        // #231：三页签随结果区重置回「消息」；结果集下拉清空、结果页隐藏
        // （响应到达后由 `set_results_tab_visible` + 默认页规则重新决定）。
        // 消息与摘要清空为占位，等本轮 Execute 响应再填。页签显隐时机不变
        // （#189，由 sql_page 控制整个结果区）。
        self.messages.set_text("");
        self.set_summary(summary_pending_values());
        self.set_result_sets(0, 0);
        self.set_results_tab_visible(false);
        self.set_result_tab(ResultTab::Messages);
        self.set_state(RunState::Idle, 0, false, None);
    }

    /// #231：写消息页日志文本（整段替换；口径见 `statements::message_log_text`）。
    pub fn set_messages_text(&self, text: &str) {
        self.messages.set_text(text);
    }

    /// 写入整轮执行摘要，顺序按 [`SummaryValues`]。
    pub fn set_summary(&self, values: SummaryValues) {
        for (label, value) in self.summary_values.iter().zip(values) {
            label.set_text(&value);
        }
    }

    /// #231：切到指定页签（不新增任何显隐路径，只动外层 stack）。
    pub fn set_result_tab(&self, tab: ResultTab) {
        self.views.set_visible_child_name(tab.page_id());
    }

    pub(crate) fn set_user_result_tab(&self, tab: ResultTab) {
        self.user_chose_view.set(true);
        self.set_result_tab(tab);
    }

    pub(crate) fn user_selected_result_tab(&self) -> bool {
        self.user_chose_view.get()
    }

    /// #231：当前页签。
    #[must_use]
    pub fn result_tab(&self) -> ResultTab {
        ResultTab::from_page_id(
            self.views
                .visible_child_name()
                .as_deref()
                .unwrap_or(ResultTab::Results.page_id()),
        )
    }

    /// QA 取证（只读）：摘要各项当前文本。
    #[must_use]
    pub fn qa_summary_text(&self) -> String {
        self.summary_values
            .iter()
            .map(|label| label.text().to_string())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// QA 只读记录工具栏、可见页签、结果集选择及当前加载状态。
    #[must_use]
    pub fn qa_view_probe(&self) -> String {
        let (row_min, row_nat, _, _) = self.toolbar.measure(gtk::Orientation::Vertical, -1);
        let (tab_min, tab_nat, _, _) = self.tab_switcher.measure(gtk::Orientation::Vertical, -1);
        let lines = self.messages.line_count();
        // 只统计结论文案。语句序号、结果集序号、警告及计时均不是结论。
        let statements = self
            .messages
            .text()
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                [
                    "tabs.results_msg_ok",
                    "tabs.results_msg_affected",
                    "tabs.results_msg_error_line",
                    "tabs.results_msg_undelivered",
                ]
                .into_iter()
                .any(|key| {
                    let template = l10n::t(key);
                    template
                        .split_once('{')
                        .map_or(line == template, |(prefix, _)| line.starts_with(prefix))
                })
            })
            .count();
        format!(
            "结果工具栏 高={} 需求(min/nat)={}/{}；页签控件 高={} 需求(min/nat)={}/{}；可见页签={:?}；结果集下拉={}（{} 项，选中 {:?}）；当前页={}；消息语句数={statements}；消息行数={lines}；网格已加载={}",
            self.toolbar.height(),
            row_min,
            row_nat,
            self.tab_switcher.height(),
            tab_min,
            tab_nat,
            self.visible_tab_ids(),
            self.result_picker.button.is_visible(),
            self.result_picker_items().len(),
            self.result_picker_selected(),
            self.result_tab().page_id(),
            self.loaded.get(),
        )
    }

    fn clear_columns(&self) {
        self.invalidate_width_pass();
        self.column_picker.popdown();
        self.column_picker.set_child(None::<&gtk::Widget>);
        for column in self.columns.take() {
            self.grid.remove_column(&column);
        }
    }

    /// 按列元数据重建列：每列一个 `GtkColumnViewColumn`，单元格工厂只为可见行创建 widget。
    pub fn set_columns(self: &Rc<Self>, columns: &[ColumnView]) {
        self.clear_columns();
        self.column_names
            .replace(columns.iter().map(|column| column.name.clone()).collect());
        self.column_views.replace(columns.to_vec());

        // 行号列：跨批次连续，便于对照「已加载到第几行」。
        let number_column = gtk::ColumnViewColumn::new(Some("#"), Some(number_factory()));
        number_column.set_fixed_width(metrics().table_grid_row_number_width);
        number_column.set_resizable(false);
        self.grid.append_column(&number_column);
        self.columns.borrow_mut().push(number_column);

        for (index, column) in columns.iter().enumerate() {
            let factory = self.cell_factory(index);
            let title = if column.type_label.is_empty() {
                column.name.clone()
            } else {
                format!("{} · {}", column.name, column.type_label)
            };
            let view_column = gtk::ColumnViewColumn::new(Some(&title), Some(factory));
            // 不设 expand：列宽固定、可拖动，宽表靠水平滚动，而不是把每列压成碎片。
            view_column.set_expand(false);
            view_column.set_resizable(true);
            view_column.set_fixed_width(metrics().table_grid_column_min);
            self.watch_column_width(index, &view_column);
            view_column.set_visible(
                self.store
                    .borrow()
                    .imp()
                    .visibility
                    .borrow()
                    .is_visible(index),
            );
            self.grid.append_column(&view_column);
            self.columns.borrow_mut().push(view_column);
        }
        if !columns.is_empty() {
            let sentinel = grid_style::resize_sentinel();
            self.grid.append_column(&sentinel);
            self.columns.borrow_mut().push(sentinel);
            self.restore_column_widths("restore");
        }
        // 追加列时 `GtkColumnView` 会把视图滚到新加的列；结果列每次重跑都重建，
        // 不收回来就会「第二次执行后从最后一列开始」。布局稳定后再兜一次。
        self.scroll_home();
    }

    /// 追加一批行并更新状态。
    pub fn append_rows(self: &Rc<Self>, rows: Vec<RowView>, has_more: bool, loaded: u64) {
        self.truncated_cells
            .set(self.truncated_cells.get() + count_truncated(&rows));
        let empty = rows.is_empty();
        if !empty {
            self.store.borrow().append(rows);
            self.size_row_number();
            self.schedule_auto_widths();
        }
        self.loaded.set(loaded);
        self.has_more.set(has_more);
        self.fetch_requested.set(false);
        let state = if has_more {
            RunState::Streaming
        } else if loaded == 0 {
            RunState::Empty
        } else {
            RunState::Complete
        };
        self.set_state(state, loaded, has_more, None);
        // An actual batch may fill a visible, underfilled viewport. A change
        // in its allocation alone never takes this path.
        if !empty {
            self.maybe_prefetch(true);
        }
    }

    /// 只追加行、更新计数，不改状态（用于「触顶」时保留最后一批已接收的行）。
    pub fn append_rows_only(self: &Rc<Self>, rows: Vec<RowView>, loaded: u64) {
        self.truncated_cells
            .set(self.truncated_cells.get() + count_truncated(&rows));
        if !rows.is_empty() {
            self.store.borrow().append(rows);
            self.size_row_number();
            self.schedule_auto_widths();
        }
        self.loaded.set(loaded);
        if loaded > 0 {
            self.stack.set_visible_child_name("grid");
        }
    }

    /// 更新状态栏（界面必须能分辨 Loading / Empty / Error / Cancelled / Disconnected）。
    pub fn set_state(&self, state: RunState, loaded: u64, has_more: bool, note: Option<&str>) {
        self.state.set(state);
        self.loaded.set(loaded);
        self.has_more.set(has_more);
        self.limit_reached.set(state == RunState::Limited);
        self.spinner.set_visible(matches!(state, RunState::Loading));
        self.ex_button.set_sensitive(loaded > 0);
        self.ex_button.set_tooltip_text(Some(&l10n::tf_n(
            "tabs.results_export_rows_tip",
            i64::try_from(loaded).unwrap_or(i64::MAX),
            &[("loaded", loaded.to_string())],
        )));
        if matches!(state, RunState::Loading) {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }

        let total = if matches!(state, RunState::Complete | RunState::Empty) {
            l10n::tf_n(
                "object_tree.total_exact",
                i64::try_from(loaded).unwrap_or(i64::MAX),
                &[("rows", loaded.to_string())],
            )
        } else {
            l10n::t("tabs.results_total_unknown").to_owned()
        };

        let plural = i64::try_from(loaded).unwrap_or(i64::MAX);
        let rows = loaded.to_string();
        let text = match state {
            RunState::Idle => l10n::t("tabs.results_status_idle").to_owned(),
            RunState::Loading => l10n::t("tabs.results_state_running").to_owned(),
            RunState::Streaming => l10n::tf_n(
                "tabs.results_state_streaming",
                plural,
                &[("rows", rows.clone()), ("total", total.clone())],
            ),
            RunState::Complete => l10n::tf_n(
                "tabs.results_state_complete",
                plural,
                &[("rows", rows.clone()), ("total", total.clone())],
            ),
            RunState::Empty => l10n::t("tabs.results_state_empty").to_owned(),
            RunState::NoResultSet => l10n::t("tabs.results_state_executed_no_result").to_owned(),
            RunState::Undelivered => l10n::t("tabs.results_state_executed_undelivered").to_owned(),
            RunState::Error => l10n::tf_n(
                "tabs.results_state_error",
                plural,
                &[("rows", rows.clone())],
            ),
            RunState::Limited => l10n::tf_n(
                "tabs.results_state_limited",
                plural,
                &[("rows", rows.clone())],
            ),
            RunState::Cancelling => l10n::t("tabs.query_state_cancelling").to_owned(),
            RunState::CancelUnconfirmed => {
                l10n::t("tabs.query_state_cancel_unconfirmed").to_owned()
            }
            RunState::Cancelled => l10n::tf_n(
                "tabs.results_state_cancelled",
                plural,
                &[("rows", rows.clone())],
            ),
            RunState::Disconnected => {
                l10n::tf_n("tabs.results_state_disconnected", plural, &[("rows", rows)])
            }
        };
        self.status.set_text(&text);
        // v0.2.5：正常路径不再常驻说明文案（「已完成 · 已加载 N 行 · 共 N 行」这类）。
        // 只有失败 / 触顶 / 取消 / 断连 / 执行中需要一句话时才对用户显示。
        self.status.set_visible(matches!(
            state,
            RunState::Loading
                | RunState::Empty
                | RunState::Error
                | RunState::Limited
                | RunState::Cancelling
                | RunState::CancelUnconfirmed
                | RunState::Cancelled
                | RunState::Disconnected
                | RunState::Undelivered
        ));
        // 状态行的原文也写进日志：QA 断言「已取消 · 已保留 N 行」这类文案时读的是它，
        // 不必靠截图判断（ADR 0029：截图不算交互证据）。隐藏时（正常完成）不写，免得刷屏。
        if self.status.get_visible() {
            eprintln!("[query] 状态行：{text}");
        }
        self.status.remove_css_class("error");
        self.status.remove_css_class("success");
        self.status.remove_css_class("warning");
        match state {
            RunState::Error => self.status.add_css_class("error"),
            RunState::Limited => self.status.add_css_class("warning"),
            RunState::CancelUnconfirmed | RunState::Cancelled | RunState::Disconnected => {
                self.status.add_css_class("warning");
            }
            RunState::Complete | RunState::NoResultSet => self.status.add_css_class("success"),
            _ => {}
        }

        if let Some(note) = note {
            self.detail.set_text(note);
            self.detail.set_visible(true);
        } else if matches!(state, RunState::Idle) {
            self.detail.set_visible(false);
        }
        self.sync_status_row();

        // 确认返回的空结果也有列定义。有数据时在取消、失败等状态保留网格。
        let empty_grid = state == RunState::Empty && !self.column_views.borrow().is_empty();
        if loaded == 0 && !empty_grid {
            self.stack.set_visible_child_name("placeholder");
            let (title, description) = match state {
                RunState::Idle => (
                    l10n::t("tabs.results_status_idle"),
                    l10n::t("tabs.results_ph_idle_desc").to_owned(),
                ),
                RunState::Loading => (
                    l10n::t("tabs.results_ph_running_title"),
                    l10n::t("tabs.results_ph_running_desc").to_owned(),
                ),
                RunState::Empty => (
                    l10n::t("tabs.results_ph_empty_title"),
                    l10n::t("tabs.results_ph_empty_desc").to_owned(),
                ),
                RunState::Error => (
                    l10n::t("tabs.results_ph_error_title"),
                    note.unwrap_or(l10n::t("tabs.results_ph_error_desc"))
                        .to_owned(),
                ),
                RunState::Limited => (
                    l10n::t("tabs.results_ph_limited_title"),
                    note.unwrap_or(l10n::t("tabs.results_ph_limited_desc"))
                        .to_owned(),
                ),
                RunState::NoResultSet => (
                    l10n::t("tabs.query_no_result_set"),
                    note.unwrap_or(l10n::t("tabs.results_ph_no_result_desc"))
                        .to_owned(),
                ),
                RunState::Undelivered => (
                    l10n::t("tabs.results_ph_undelivered_title"),
                    note.unwrap_or(l10n::t("tabs.results_ph_undelivered_desc"))
                        .to_owned(),
                ),
                RunState::Cancelling => (l10n::t("tabs.query_state_cancelling"), String::new()),
                RunState::CancelUnconfirmed => (
                    l10n::t("tabs.query_state_cancel_unconfirmed"),
                    String::new(),
                ),
                RunState::Cancelled => (
                    l10n::t("tabs.results_ph_cancelled_title"),
                    note.unwrap_or(l10n::t("tabs.results_ph_cancelled_desc"))
                        .to_owned(),
                ),
                RunState::Disconnected => (
                    l10n::t("data_page.txn_disconnected_label"),
                    note.unwrap_or(l10n::t("tabs.results_ph_disconnected_desc"))
                        .to_owned(),
                ),
                RunState::Streaming | RunState::Complete => {
                    (l10n::t("tabs.results_ph_empty_title"), String::new())
                }
            };
            self.placeholder.set_title(title);
            self.placeholder.set_description(Some(&description));
        } else {
            self.stack.set_visible_child_name("grid");
        }
    }

    /// 状态栏第二行（语句摘要、列类型、查询 ID…）。
    pub fn set_detail(&self, text: &str) {
        self.detail.set_text(text);
        self.detail.set_visible(!text.is_empty());
        self.sync_status_row();
    }

    /// 把横向滚动位置回到最左（窗口最大化后调用；不重新执行查询）。
    pub fn scroll_to_first_column(&self) {
        let Some(adjustment) = self.grid.hadjustment() else {
            return;
        };
        if adjustment.value() > adjustment.lower() {
            adjustment.set_value(adjustment.lower());
        }
    }

    /// 滚动到第 `row` 行（0 起），走 `GtkColumnView` 自己的滚动路径（内部就是调整
    /// `GtkAdjustment`，与用户拖动/滚轮一致）。
    ///
    /// 返回 `false` 表示该行还没加载（调用方应继续预取，而不是假装滚动成功）。
    pub fn scroll_to_row(&self, row: u32) -> bool {
        if u64::from(row) >= self.loaded.get() {
            return false;
        }
        self.grid
            .scroll_to(row, None, gtk::ListScrollFlags::NONE, None);
        true
    }

    /// 触发一次预取判定。
    ///
    /// 决策本身是纯函数（`prefetch_decision`）：这里只负责取控件状态、记录日志并调用
    /// 回调。**没有滚动到新区域就不会继续拉取**，避免「停在末尾」把整个结果集吃进内存；
    /// 同一时刻最多一批在途（`fetch_requested` + worker 的 `loading`）。
    fn maybe_prefetch(&self, filling: bool) {
        if !self.is_grid_visible()
            || self.settling_scroll_layout.get()
            || !matches!(self.state.get(), RunState::Streaming)
        {
            return;
        }
        let Some(adjustment) = self.grid.vadjustment() else {
            return;
        };
        if filling && adjustment.upper() > adjustment.page_size() + 0.5 {
            return;
        }
        let input = PrefetchInput {
            has_more: self.has_more.get(),
            in_flight: self.fetch_requested.get(),
            limit_reached: self.limit_reached.get(),
            upper: adjustment.upper(),
            page_size: adjustment.page_size(),
            value: adjustment.value(),
            loaded: self.loaded.get(),
            last_fetch_value: self.last_fetch_value.get(),
            last_fetch_loaded: self.last_fetch_loaded.get(),
        };
        match prefetch_decision(&input) {
            PrefetchDecision::Fetch => {
                self.fetch_requested.set(true);
                let fetch = Rc::clone(&self.on_fetch.borrow());
                if !fetch() {
                    self.fetch_requested.set(false);
                    return;
                }
                self.last_fetch_value.set(input.value);
                self.last_fetch_loaded.set(input.loaded);
                self.last_pause.set(None);
                eprintln!(
                    "[query] t=+{}ms 预取触发：距末尾 {:.0}px，视口 {:.0}px，已加载 {} 行",
                    crate::qa::elapsed_ms(),
                    adjustment.upper() - (adjustment.value() + adjustment.page_size()),
                    adjustment.page_size(),
                    self.loaded.get()
                );
            }
            PrefetchDecision::Pause(reason) => {
                // 只在原因变化时打一行：滚动会连续触发 value_changed，逐次打印会刷屏，
                // 但「为什么暂停」必须能在日志里复核（REQ-RESULT-005 背压证据）。
                if self.last_pause.get() != Some(reason) {
                    self.last_pause.set(Some(reason));
                    eprintln!(
                        "[query] t=+{}ms 暂停预取：{}（已加载 {} 行，距末尾 {:.0}px，视口 {:.0}px）",
                        crate::qa::elapsed_ms(),
                        reason.reason(),
                        self.loaded.get(),
                        adjustment.upper() - (adjustment.value() + adjustment.page_size()),
                        adjustment.page_size()
                    );
                }
            }
        }
    }
}

impl Drop for ResultsView {
    fn drop(&mut self) {
        if self.column_picker.parent().is_some() {
            self.column_picker.unparent();
        }
    }
}

/// 一批行里被服务端截断的单元格数（#190：非选中语句的批次直接进它自己的行模型，
/// 不经过 `append_rows`，截断计数由调用方按语句累计）。
pub fn count_truncated(rows: &[RowView]) -> u64 {
    rows.iter()
        .map(|row| row.cells.iter().filter(|cell| cell.truncated).count() as u64)
        .sum()
}

fn number_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&grid_style::number_label()));
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let (Some(label), Some(boxed)) = (
            item.child().and_downcast::<gtk::Label>(),
            item.item().and_downcast::<glib::BoxedAnyObject>(),
        ) else {
            return;
        };
        label.set_text(&boxed.borrow::<Rc<RowView>>().number.to_string());
    });
    factory
}

fn install_css() {
    use std::sync::OnceLock;
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(
        r#"
        .sqarvo-cell { font-feature-settings: "tnum"; }
        .sqarvo-cell-unsupported { font-style: italic; }
        .sqarvo-sql-editor { font-family: monospace; }
        .sqarvo-note { font-style: italic; }
        "#,
    );
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}
