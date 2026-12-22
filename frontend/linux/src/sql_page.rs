//! SQL 工作区：原生 SQL 编辑器、执行/取消与结果区。
//!
//! # 状态机
//!
//! ```text
//! Idle ──执行──▶ Running ──首批──▶ Streaming ──读完──▶ Complete
//!                   │                 │
//!                   ├──失败───────────┴──▶ Error
//!                   ├──请求取消──▶ Cancelling ──实际回执──▶ 终态
//!                   └──断连──────────────────────────────▶ Disconnected
//! ```
//!
//! 执行范围、结果关闭、绑定保护和取消均使用本标签的会话及运行身份。

mod sql_files;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::backend::execution::{ExecutionSnapshot, RunInput};
use crate::backend::query::{CatalogKind, QueryFailure, RowView, StatementPosition, StatementView};
use crate::backend::table::TableColumn;
use crate::backend::table::{ApplyReport, InsertReport};
use crate::backend::worker::{SubmitOptions, TableEvent};
use crate::data_page::{RowOp, RowOpsState};
use crate::l10n;
use crate::layout::{self, Gap, gap};
use crate::proto::services::v1::{ObjectRef, QueryEditTarget};
use crate::qa;
use crate::result_edit::ResultEdit;
use crate::results::{ResultPresentation, ResultTab, ResultsView, RowStore, RunState};
use crate::sql_editor::{EditorMode, SqlEditor};
use crate::sql_toolbar::{ExecuteScope, LayoutMode, SqlToolbar};
use crate::statements::{self, ExecutionStatus, ReportContext, SlotState, StatementEntry};
use crate::table_data::ChangeBatch;

pub(crate) mod result_access;
pub(crate) mod split;

use result_access::{EditEvidence, ResultAccess, ResultIdentity, ResultReadState};

use split::WorkspaceSplit;

/// 页面状态（与 [`RunState`] 分开：后者只管结果区，前者还管按钮可用性）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageState {
    Idle,
    Running,
    Streaming,
    Cancelling,
    ExecuteUnconfirmed,
    CancelUnconfirmed,
    Closing,
    CloseUnconfirmed,
    Complete,
    Cancelled,
    Error,
    Disconnected,
}

impl PageState {
    fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Streaming | Self::Cancelling)
    }

    fn enables_cancel(self) -> bool {
        matches!(self, Self::Running | Self::Streaming)
    }

    fn blocks_session_change(self) -> bool {
        self.is_active()
            || matches!(
                self,
                Self::CancelUnconfirmed | Self::Closing | Self::CloseUnconfirmed
            )
    }
}

/// 页面与 worker 的接线（全部是非阻塞命令）。
pub struct SqlPageCallbacks {
    /// 执行 SQL。
    pub(crate) execute: ExecuteRun,
    /// 取消当前查询（幂等）。
    pub cancel: Rc<dyn Fn(u64)>,
    /// 预取下一批。
    pub(crate) fetch: FetchResult,
    /// 释放游标。
    pub close: Rc<dyn Fn()>,
    /// #190：多语句模式下窗口状态栏的 SQL 摘要随选中语句回写（单语句不调用）。
    pub sql_summary: Rc<dyn Fn(String)>,
    /// 重新绑定查询会话，或打开「重启 Sqarvo / 查看日志」对话框。
    pub backend_failure: Rc<dyn Fn()>,
    /// 提交行变更：目标表由 SQL 页显式给出（v0.2.5）。
    pub apply_changes: ApplyChanges,
    /// 页面内的可编辑状态变了（脏行 / 选中 / 是否可编辑）：让状态栏重算按钮可用性。
    pub state_changed: Rc<dyn Fn()>,
    /// 动作行左端的库选择器（ADR 0030）。
    pub catalog: SqlPageCatalog,
    /// 动作行最左端的连接选择器（改动确认单 #7）。
    pub connection: SqlPageConnection,
}

pub(crate) type FetchResult = Rc<dyn Fn(u64, &str, u32) -> bool>;

pub(crate) type ExecuteRun = Rc<dyn Fn(u64, RunInput, Option<&ExecutionSnapshot>) -> bool>;

/// 连接选择器的接线（动作行最左端，改动确认单 #7）。
///
/// 选中另一条连接会把**这个标签**的会话重绑到它（顺序由 tabs 固定：取消在途查询 →
/// 关游标 → 断开旧会话 → 用目标连接参数 `Connect`）。选择器自己不发 RPC。
pub struct SqlPageConnection {
    pub cancel: Rc<dyn Fn()>,
    /// 用户选了一条连接（参数是连接键，不是显示名）。
    pub select: Rc<dyn Fn(&str)>,
}

/// 库选择器的接线（动作行左端，ADR 0030）。
pub struct SqlPageCatalog {
    /// 用户选了一个库：由 tabs 发 `SetSessionContext`。
    pub select: Rc<dyn Fn(&str)>,
    /// 需要可见库列表（tabs 侧按连接取一次并缓存）。
    pub request: Rc<dyn Fn()>,
}

/// 提交行变更的回调签名：目标表 + 批次 + 选项。
///
/// 单独起名字是因为写在内联位置会触发 `clippy::type_complexity`（CI 用 `-D warnings`，
/// 一条都不放过）。
pub type ApplyChanges = Rc<dyn Fn(ObjectRef, ChangeBatch, SubmitOptions) -> bool>;

/// #190：多语句脚本的逐语句网格状态（单语句时为 `None`，现状完全不变）。
///
/// 每条语句一个独立的 `RowStore`：切换语句只是把行模型换入换出，已加载行不丢。
/// 选中语句的 store 就是结果区当前持有的那个（`ResultsView::swap_store`），
/// 所以批次到达时直接 append 即可，无需二次搬运。
struct MultiState {
    /// 逐语句条目（消息页 / 摘要页读它；下标 = 语句 index）。
    entries: Vec<StatementEntry>,
    /// 逐语句网格状态（下标 = 语句 index）。
    slots: Vec<StatementSlot>,
    /// 有结果集的语句下标（按脚本顺序）：结果页下拉的编号顺序就是它。
    result_sets: Vec<u32>,
    /// 当前呈现的语句下标（0 起）。
    selected: u32,
    /// 失败错误码（状态栏「语句 K · 失败 [code]」用；成功脚本为 None）。
    failure_code: Option<String>,
}

/// 一条语句的网格状态。
struct StatementSlot {
    /// 服务端摘要（失败场景为 `None`：失败响应不带摘要）。
    summary: Option<StatementView>,
    /// 这条语句自己的行模型（与其它语句互不影响）。
    store: RowStore,
    presentation: ResultPresentation,
    state: RunState,
    loaded: u64,
    has_more: bool,
    /// 结果集语句是否已请求过首批（写语句恒 true）。
    fetched: bool,
    /// 该语句自己的截断单元格数（导出确认用）。
    truncated: u64,
    /// 状态备注（影响行数 / 失败详情 / 结果未返回说明）。
    note: Option<String>,
}

struct FrozenApply {
    identity: ResultIdentity,
    object: ObjectRef,
    batch: ChangeBatch,
    options: SubmitOptions,
}

/// SQL 工作区页面。
type CompletionInvalidation = dyn Fn(&crate::tabs::structure::Change) -> bool;

pub struct SqlPage {
    saved_query: RefCell<Option<crate::saved_queries::Query>>,
    query_save_controls: gtk::Box,
    query_save_available: Cell<bool>,
    query_save_busy: Cell<bool>,
    root: gtk::Box,
    disconnect_reason: RefCell<Option<String>>,
    editor: SqlEditor,
    split: Rc<WorkspaceSplit>,
    layout_mode: Cell<LayoutMode>,
    results_available: Cell<bool>,
    toolbar: SqlToolbar,
    execute_selection_action: gio::SimpleAction,
    selection_menu: gio::Menu,
    // GTK only keeps a weak reference to the observer.
    editor_children: gio::ListModel,
    results: Rc<ResultsView>,
    state: Cell<PageState>,
    ordinal: Cell<u64>,
    pending_sql_file: RefCell<Option<crate::tabs::sql_files::ConfirmedScript>>,
    sql_file_ordinal: Cell<Option<u64>>,
    sql_file_stopping: Cell<bool>,
    prior_state: Cell<PageState>,
    snapshot: RefCell<Option<Arc<ExecutionSnapshot>>>,
    /// 取消点击时刻，用于记录「点击 → Cancelled」耗时。
    cancel_clicked_at: Cell<Option<std::time::Instant>>,
    /// QA 导出（`--qa-export`）每次执行只触发一次。
    qa_export_started: Cell<bool>,
    /// QA 钩子：关闭结果区的丢弃确认自动应答（与数据页同一口径）。
    qa_auto_confirm: Cell<bool>,
    /// QA 的滚动目标队列：按顺序逐个滚动（用户连续快速滚动的等价路径）。
    scroll_queue: RefCell<VecDeque<u32>>,
    /// 当前查询 ID（仅用于状态栏展示，不含敏感信息）。
    query_id: RefCell<Option<String>>,
    cursor_open: Cell<bool>,
    result_session_live: Cell<bool>,
    close_requested: Cell<bool>,
    fetch_in_flight: Cell<Option<u32>>,
    read_time: Cell<Option<std::time::Duration>>,
    edit_evidence: RefCell<EditEvidence>,
    completion_schema_epoch: Cell<u64>,
    editor_revision: Cell<u64>,
    completion_invalidation: RefCell<Option<Box<CompletionInvalidation>>>,
    run_execution: Cell<ExecutionStatus>,
    run_warnings: RefCell<Vec<String>>,
    /// worker 命令回调。
    callbacks: SqlPageCallbacks,
    edit_note: RefCell<Option<String>>,
    pending_apply: RefCell<Option<FrozenApply>>,
    confirming_apply: Cell<bool>,
    last_batch: RefCell<Option<ChangeBatch>>,
    writing_insert: Cell<bool>,
    write_unconfirmed: Cell<bool>,
    transaction_read_only: Cell<bool>,
    /// 动作行左端的库选择器（`tabs.query.database_picker`）。
    catalog: Rc<CatalogPicker>,
    /// 动作行最左端的连接选择器（`tabs.query.connection_picker`）。
    connection: Rc<ConnectionPicker>,
    /// 这条标签的会话是否已经就绪（选择器可用性的一半条件）。
    session_ready: Cell<bool>,
    /// 这条会话是否有未提交事务（事务中切库会被服务端拒绝，选择器先禁用）。
    transaction_open: Cell<bool>,
    transaction_verified: Cell<bool>,
    /// 读不到库上下文的原因（`GetSessionContext` 失败）：选择器禁用并说明原因。
    catalog_failure: RefCell<Option<String>>,
    /// #190：多语句脚本的逐语句状态（单语句 / 未执行时为 `None`）。
    multi: RefCell<Option<MultiState>>,
    /// #231：单语句路径本轮逐语句条目（多语句路径以 `MultiState.entries` 为准）。
    run_entries: RefCell<Vec<StatementEntry>>,
    /// #231：本轮失败语句的可安全展示错误文案（消息页挂在失败语句下面）。
    run_failure_note: RefCell<Option<String>>,
    /// #231：本轮脚本的客户端计时（决策 D3：提交 Execute → 终态到达）。
    run_clock: RefCell<Option<RunClock>>,
    /// #231 QA：本轮的版式取证是否已排程（每轮只打印一次）。
    qa_probe_scheduled: Cell<bool>,
}

/// #231：一次脚本执行的客户端计时（总耗时口径）。
///
/// **只含「提交 Execute → 到达终态（首批 / 完成 / 失败 / 取消 / 触顶）」的
/// 前端墙钟与单调钟，含 IPC 与渲染，不代表数据库服务端执行时间**；逐语句的
/// 数据库侧耗时另有真值（消息页的 `Query Time`，协议 `StatementSummary.elapsed_millis`）。
/// 后到的终态覆盖先到的结束时刻（首批之后还有完成时，取完成）。
struct RunClock {
    /// 提交 Execute 的时刻（单调钟，算总耗时）。
    started_at: std::time::Instant,
    /// 提交 Execute 的墙钟文本（`%H:%M:%S`）。
    started_text: String,
    /// 最近一次终态到达的时刻。
    finished_at: Option<std::time::Instant>,
    /// 最近一次终态到达的墙钟文本。
    finished_text: Option<String>,
}

/// 墙钟文本 `%H:%M:%S`（本地时区，秒精度；取不到时间时如实回落为占位符）。
fn wall_clock_text() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0));
    glib::DateTime::from_unix_local(seconds)
        .ok()
        .and_then(|moment| moment.format("%H:%M:%S").ok())
        .map(|text| text.to_string())
        .unwrap_or_else(|| l10n::t("tabs.results_summary_pending").to_owned())
}

/// #231 默认页规则（纯函数，可无显示器单测）：
///
/// - 执行失败 → 「消息」（并把错误行写进消息页）；
/// - 本次结果里有任意语句带结果集 → 「结果」；
/// - 全是写语句 → 「消息」；
/// - 还没有任何逐语句结论（空日志，防御路径）→ 「结果」，与单语句现状一致。
///
/// 取消 / 触顶 / 断连**不调用**本函数（不抢用户当前页，规则见 Issue #231）。
#[must_use]
fn default_tab_for(entries: &[StatementEntry], failed: bool) -> ResultTab {
    if failed {
        ResultTab::Messages
    } else if entries.is_empty() || entries.iter().any(|entry| entry.has_result_set) {
        // 空日志 = 防御路径（还没有任何逐语句结论）：落「结果」，与单语句现状一致。
        ResultTab::Results
    } else {
        ResultTab::Messages
    }
}

impl SqlPage {
    /// 构建页面（不改变任何后端状态）。
    pub fn new(callbacks: SqlPageCallbacks) -> Rc<Self> {
        let connection = ConnectionPicker::new(ConnectionPickerCallbacks {
            select: Rc::clone(&callbacks.connection.select),
            cancel: Rc::clone(&callbacks.connection.cancel),
        });
        let catalog = CatalogPicker::new(CatalogPickerCallbacks {
            select: Rc::clone(&callbacks.catalog.select),
            request: Rc::clone(&callbacks.catalog.request),
        });
        // 顺序与可访问名取自同一张表（`ACTION_ROW_PICKERS`）：单测断言它，日志据此取证。
        eprintln!(
            "[query] 动作行左端：{}（可访问名）→ {}（可访问名），两枚都不带可见文字",
            ACTION_ROW_PICKERS[0].0, ACTION_ROW_PICKERS[1].0
        );

        let editor = SqlEditor::new(EditorMode::Query);
        let toolbar = SqlToolbar::new(connection.widget(), catalog.widget(), &editor);
        let editor_children = editor.view().observe_children();
        let execute_selection_action = gio::SimpleAction::new("execute-selected", None);
        let editor_actions = gio::SimpleActionGroup::new();
        editor_actions.add_action(&execute_selection_action);
        editor
            .view()
            .insert_action_group("query", Some(&editor_actions));
        let results = ResultsView::new(Rc::new(|| {}));

        // #189：纵向 GtkPaned 替换固定分隔线；隐藏不绘把手，厚度见主题 CSS（query_splitter_width）。
        let split = gtk::Paned::new(gtk::Orientation::Vertical);
        split.add_css_class("sqarvo-query-split");
        // §8.1：容器挂可访问名（GTK 4.20.3 实测 AT-SPI 未暴露此名，见注册表 impl_notes）。
        split.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.query_split_a11y",
        ))]);
        split.set_start_child(Some(editor.widget()));
        split.set_end_child(Some(results.widget()));
        // 允许小工作区压缩自然尺寸，分栏状态按密度最小值约束正常分配。
        split.set_shrink_start_child(true);
        split.set_shrink_end_child(true);
        split.set_resize_start_child(true);
        split.set_resize_end_child(true);
        split.set_vexpand(true);
        // 新标签：结果区（含把手）在真正开始执行前隐藏。
        results.set_workspace_visible(false);
        results.widget().set_visible(false);

        let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        // 必须可扩展：否则页面按自然高度布局，结果表会溢出到窗口外（被底部状态行遮住）。
        root.set_vexpand(true);
        root.set_valign(gtk::Align::Fill);
        let query_save_controls = gtk::Box::new(
            gtk::Orientation::Horizontal,
            layout::metrics().query_toolbar_item_gap,
        );
        toolbar.add_save_controls(&query_save_controls);
        root.append(toolbar.widget());
        root.append(&split);

        let page = Rc::new(Self {
            saved_query: RefCell::new(None),
            query_save_controls,
            query_save_available: Cell::new(false),
            query_save_busy: Cell::new(false),
            root,
            disconnect_reason: RefCell::new(None),
            editor,
            split: WorkspaceSplit::new(split),
            layout_mode: Cell::new(LayoutMode::Split),
            results_available: Cell::new(false),
            toolbar,
            execute_selection_action,
            selection_menu: gio::Menu::new(),
            editor_children,
            results,
            state: Cell::new(PageState::Idle),
            ordinal: Cell::new(0),
            pending_sql_file: RefCell::new(None),
            sql_file_ordinal: Cell::new(None),
            sql_file_stopping: Cell::new(false),
            prior_state: Cell::new(PageState::Idle),
            snapshot: RefCell::new(None),
            cancel_clicked_at: Cell::new(None),
            qa_export_started: Cell::new(false),
            qa_auto_confirm: Cell::new(false),
            scroll_queue: RefCell::new(VecDeque::new()),
            query_id: RefCell::new(None),
            cursor_open: Cell::new(false),
            result_session_live: Cell::new(false),
            close_requested: Cell::new(false),
            fetch_in_flight: Cell::new(None),
            read_time: Cell::new(None),
            edit_evidence: RefCell::new(EditEvidence::Unverified),
            completion_schema_epoch: Cell::new(0),
            editor_revision: Cell::new(0),
            completion_invalidation: RefCell::new(None),
            run_execution: Cell::new(ExecutionStatus::Pending),
            run_warnings: RefCell::new(Vec::new()),
            callbacks,
            edit_note: RefCell::new(None),
            pending_apply: RefCell::new(None),
            confirming_apply: Cell::new(false),
            last_batch: RefCell::new(None),
            writing_insert: Cell::new(false),
            write_unconfirmed: Cell::new(false),
            transaction_read_only: Cell::new(false),
            catalog,
            connection,
            session_ready: Cell::new(false),
            transaction_open: Cell::new(false),
            transaction_verified: Cell::new(true),
            catalog_failure: RefCell::new(None),
            multi: RefCell::new(None),
            run_entries: RefCell::new(Vec::new()),
            run_failure_note: RefCell::new(None),
            run_clock: RefCell::new(None),
            qa_probe_scheduled: Cell::new(false),
        });

        page.connect_execute_controls();
        {
            let weak = Rc::downgrade(&page);
            page.results.set_on_fetch(Rc::new(move || {
                weak.upgrade()
                    .is_some_and(|page| page.request_result_batch(false))
            }));
            let weak = Rc::downgrade(&page);
            page.results.set_on_show_results(Rc::new(move || {
                if let Some(page) = weak.upgrade() {
                    page.try_selected_first_batch();
                }
            }));
        }
        {
            // #231：结果集下拉的选中变化 → 换网格与列（与用户点选同一个入口）。
            let weak = Rc::downgrade(&page);
            page.results.set_on_pick_result(Rc::new(move |ordinal| {
                if let Some(page) = weak.upgrade() {
                    page.select_result_set(ordinal);
                }
            }));
        }
        {
            // #189：结果区关闭按钮——有脏行先问丢弃，确认后释放游标并隐藏。
            let button = page.results.close_button().clone();
            let page = Rc::clone(&page);
            button.connect_clicked(move |_| page.request_close_results());
        }
        {
            let weak = Rc::downgrade(&page);
            page.toolbar.layout_button().connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    let next = page.layout_mode.get().next(page.results_available.get());
                    page.set_layout_mode(next);
                }
            });
        }
        {
            // 导出菜单（v0.2.5）：与表工具条同款的图标 + 下拉箭头，两项：
            // 导出 CSV / 导出为 INSERT 语句。范围固定「已加载的结果行」。
            let button = page.results.ex_button().clone();
            let page = Rc::clone(&page);
            let popover = gtk::Popover::new();
            popover.add_css_class("table-tool-panel");
            popover.add_css_class("table-tool-more");
            popover.add_css_class("query-tool-menu");
            let list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
            for (label, tooltip, kind) in [
                (
                    l10n::t("data_page.export_menu_csv"),
                    l10n::t("tabs.query_export_csv_tip"),
                    crate::export_ui::ExportKind::Csv,
                ),
                (
                    l10n::t("data_page.export_menu_insert"),
                    l10n::t("tabs.query_export_insert_tip"),
                    crate::export_ui::ExportKind::Insert,
                ),
            ] {
                let caption = gtk::Label::new(Some(label));
                caption.set_xalign(0.0);
                let item = gtk::Button::builder().child(&caption).build();
                item.add_css_class("flat");
                item.add_css_class("table-tool-button");
                item.add_css_class("table-tool-entry");
                item.set_halign(gtk::Align::Fill);
                item.set_tooltip_text(Some(tooltip));
                let page = Rc::clone(&page);
                let popover_for_item = popover.clone();
                item.connect_clicked(move |_| {
                    eprintln!("[query] 导出菜单：{label}");
                    popover_for_item.popdown();
                    crate::export_ui::begin(
                        page.root.upcast_ref::<gtk::Widget>(),
                        crate::export_ui::ExportSource::Query(Rc::clone(&page.results)),
                        kind,
                    );
                });
                list.append(&item);
            }
            popover.set_child(Some(&list));
            button.set_popover(Some(&popover));
        }
        {
            let backend_failure = Rc::clone(&page.callbacks.backend_failure);
            page.toolbar
                .recovery
                .connect_clicked(move |_| backend_failure());
        }
        {
            // 编辑器临时输入优先，其余执行和取消继续沿用查询页作用域。
            let weak = Rc::downgrade(&page);
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, keyval, _, modifiers| {
                let mods = modifiers & gtk::accelerator_get_default_mod_mask();
                let execute =
                    matches!(
                        mods - gtk::gdk::ModifierType::SHIFT_MASK,
                        gtk::gdk::ModifierType::CONTROL_MASK
                    ) && matches!(keyval, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter);
                let cancel = keyval == gtk::gdk::Key::Escape;
                if !execute && !cancel {
                    return glib::Propagation::Proceed;
                }
                let Some(page_for_keys) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if page_for_keys.toolbar.owns_transient_input()
                    || page_for_keys.results.owns_transient_input()
                    || dropdown_popup_mapped(&page_for_keys.connection.dropdown)
                    || dropdown_popup_mapped(&page_for_keys.catalog.dropdown)
                {
                    return glib::Propagation::Proceed;
                }
                if cancel && page_for_keys.results.grid_will_handle_escape() {
                    return glib::Propagation::Proceed;
                }
                if cancel && page_for_keys.editor.dismiss_unfocused_panel() {
                    return glib::Propagation::Stop;
                }
                if page_for_keys.editor.owns_transient_input() {
                    return glib::Propagation::Proceed;
                }
                if execute {
                    let scope = if modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                        ExecuteScope::Current
                    } else {
                        ExecuteScope::Smart
                    };
                    page_for_keys.execute_editor_sql(scope);
                    return glib::Propagation::Stop;
                }
                if page_for_keys.split.has_focus() {
                    return glib::Propagation::Proceed;
                }
                // 执行中：ESC 取消查询；空闲时：ESC 只取消行选中（v0.2.5）。
                if page_for_keys.state.get().is_active() {
                    page_for_keys.request_cancel();
                } else {
                    page_for_keys.results.clear_selection();
                    (page_for_keys.callbacks.state_changed)();
                }
                glib::Propagation::Stop
            });
            page.root.add_controller(keys);
        }

        page.set_state(PageState::Idle, None);
        // 会话还没建立：选择器一开始就是「可见但禁用 + 说明原因」，不是灰块也不是可点。
        page.results.set_on_apply({
            let page = Rc::downgrade(&page);
            Rc::new(move || {
                if let Some(page) = page.upgrade() {
                    page.perform_row_op(RowOp::Apply);
                }
            })
        });
        page.results.set_on_edit_blocked({
            let page = Rc::downgrade(&page);
            Rc::new(move || page.upgrade().map(|page| page.edit_block_reason()))
        });
        page.apply_catalog_gate();
        page
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(crate) fn bind_analysis_context(
        &self,
        current: impl Fn() -> Option<String> + 'static,
    ) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.editor.bind_analysis_context(current)
    }

    pub(crate) fn completion_view(&self) -> &sourceview5::View {
        self.editor.source_view()
    }

    pub fn show_binding_status(&self, message: Option<&str>) {
        if !self.toolbar.recovery.is_visible() {
            self.toolbar.show_notice(message);
        }
    }

    /// 采用已确认的连接驱动更新编辑器方言和结果导出规则。
    pub fn set_driver(&self, driver: &str) {
        self.editor.set_dialect(Some(driver));
        self.results.set_driver(Some(driver));
    }

    /// 库选择器（tabs 侧要写真值、可见性、可用性与列表）。
    #[must_use]
    pub fn catalog_picker(&self) -> &Rc<CatalogPicker> {
        &self.catalog
    }

    /// 连接选择器（tabs 侧要写条目、绑定值与「正在切换」态）。
    #[must_use]
    pub fn connection_picker(&self) -> &Rc<ConnectionPicker> {
        &self.connection
    }

    /// 正在把本标签的会话重绑到另一条连接：选择器置灰并说明在做什么（避免连点两次）。
    pub fn set_connection_pending(&self, target: Option<&str>) {
        self.connection.set_pending(target);
    }

    /// 会话就绪状态：未就绪时选择器可见但禁用，并说明原因。
    pub fn set_session_ready(&self, ready: bool) {
        self.session_ready.set(ready);
        self.sync_edit_guard();
        self.apply_catalog_gate();
        self.sync_execute_controls();
    }

    pub fn session_opened(&self, ready: bool) {
        self.sql_file_stopping.set(false);
        if matches!(
            self.state.get(),
            PageState::Disconnected | PageState::ExecuteUnconfirmed
        ) {
            self.state.set(PageState::Idle);
            self.disconnect_reason.take();
            self.toolbar.show_recovery(None);
        }
        self.set_transaction_open(false);
        self.set_session_ready(ready);
    }

    pub fn set_unbound_backend_status(&self, reason: Option<&str>) {
        self.toolbar.show_recovery(reason);
        if reason.is_none() {
            self.show_binding_status(Some(l10n::t("tabs.query_unbound")));
        }
    }

    pub(crate) fn connect_query_save(&self, dispatch: impl Fn() + 'static) {
        let button = gtk::Button::with_label(l10n::t("tabs.saved_query_save"));
        button.add_css_class("query-control");
        button.connect_clicked(move |_| dispatch());
        self.query_save_controls.append(&button);
        self.sync_query_save_controls();
    }

    pub(crate) fn set_query_save_available(&self, available: bool) {
        if self.query_save_available.replace(available) != available {
            self.sync_query_save_controls();
        }
    }

    pub(crate) fn begin_query_save(&self) -> bool {
        if !self.query_save_controls.is_sensitive() {
            return false;
        }
        self.query_save_busy.set(true);
        self.sync_query_save_controls();
        true
    }

    pub(crate) fn end_query_save(&self) {
        self.query_save_busy.set(false);
        self.sync_query_save_controls();
    }

    fn sync_query_save_controls(&self) {
        let reason = if self.query_save_busy.get() {
            Some(l10n::t("tabs.saved_query_saving"))
        } else if !self.query_save_available.get() {
            Some(l10n::t("tabs.saved_query_scope"))
        } else {
            None
        };
        self.query_save_controls.set_sensitive(reason.is_none());
        self.query_save_controls.set_tooltip_text(reason);
        let mut control = self.query_save_controls.first_child();
        while let Some(button) = control {
            button.set_sensitive(reason.is_none());
            button.update_property(&[gtk::accessible::Property::Description(
                reason.unwrap_or_default(),
            )]);
            control = button.next_sibling();
        }
    }

    pub(crate) fn record_saved_query(&self, query: crate::saved_queries::Query) {
        self.saved_query.replace(Some(query));
    }

    pub(crate) fn announce_query_saved(&self) {
        self.toolbar
            .show_notice(Some(l10n::t("tabs.saved_query_saved")));
    }

    pub(crate) fn saved_query(&self) -> Option<crate::saved_queries::Query> {
        self.saved_query.borrow().clone()
    }

    pub(crate) fn rename_saved_query(
        &self,
        previous: &crate::saved_queries::Summary,
        current: &crate::saved_queries::Summary,
    ) {
        if let Some(query) = self.saved_query.borrow_mut().as_mut() {
            query.apply_rename(previous, current);
        }
    }

    pub(crate) fn detach_saved_query(&self, id: &str) {
        if self
            .saved_query
            .borrow()
            .as_ref()
            .is_some_and(|query| query.id == id)
        {
            self.saved_query.take();
        }
    }

    pub fn has_unsaved_sql(&self) -> bool {
        if let Some(query) = self.saved_query.borrow().as_ref() {
            return self.sql() != query.sql;
        }
        let buffer = self.editor.buffer();
        buffer
            .start_iter()
            .forward_find_char(|ch| !ch.is_whitespace(), None)
            || (!buffer.start_iter().is_end() && !buffer.start_iter().char().is_whitespace())
    }

    pub(crate) fn connect_draft_changed(&self, callback: impl Fn() + 'static) {
        self.editor.buffer().connect_changed(move |_| callback());
    }

    pub fn has_open_transaction(&self) -> bool {
        self.transaction_open.get()
    }

    pub fn has_active_query(&self) -> bool {
        self.state.get().blocks_session_change() || self.write_busy()
    }

    pub(crate) fn workspace_close_status(&self) -> Option<&'static str> {
        let key = match self.state.get() {
            PageState::ExecuteUnconfirmed => "tabs.query_state_execute_unconfirmed",
            PageState::CancelUnconfirmed => "tabs.query_close_tip_cancel_unconfirmed",
            PageState::CloseUnconfirmed => "tabs.results_read_unconfirmed",
            PageState::Closing => "tabs.results_read_closing",
            state if state.is_active() => "tabs.close_sql_running",
            _ => return None,
        };
        Some(l10n::t(key))
    }

    pub(crate) fn write_outcome_unknown(&self) -> bool {
        self.write_unconfirmed.get()
    }

    pub(crate) fn close_draft_revision(&self) -> (u64, Option<(u64, u64)>, u64) {
        (
            self.editor_revision.get(),
            self.results.edit().map(|edit| edit.draft_revision()),
            self.results.input_revision(),
        )
    }

    /// 重算选择器的可用性（会话就绪 + 没有未提交事务 + 读到过真值）。
    fn apply_catalog_gate(&self) {
        let failure = self.catalog_failure.borrow().clone();
        let reason = if let Some(failure) = failure {
            Some(failure)
        } else if !self.session_ready.get() {
            Some(l10n::t("tabs.query_gate_no_session").to_owned())
        } else if self.has_active_query() || self.state.get() == PageState::ExecuteUnconfirmed {
            self.result_close_reason().map(str::to_owned)
        } else {
            self.transaction_gate().map(str::to_owned)
        };
        self.catalog
            .set_enabled(reason.is_none(), reason.as_deref());
    }

    /// 读不到库上下文（`GetSessionContext` 失败）：选择器禁用并在 tooltip 里说明原因。
    pub fn set_catalog_failure(&self, reason: &str) {
        self.catalog_failure.replace(Some(reason.to_owned()));
        self.apply_catalog_gate();
    }

    /// 读到了真值：清掉上一次的失败原因。
    pub fn clear_catalog_failure(&self) {
        if self.catalog_failure.borrow().is_none() {
            return;
        }
        self.catalog_failure.replace(None);
        self.apply_catalog_gate();
    }

    /// 事务状态变化（`TableEvent::Transaction`）：事务中服务端会拒绝切库，选择器先禁用。
    pub(crate) fn set_transaction_open(&self, open: bool) {
        self.transaction_open.set(open);
        self.transaction_verified.set(true);
        self.apply_catalog_gate();
        self.sync_connection_gate();
    }

    fn sync_connection_gate(&self) {
        let reason = self
            .result_close_reason()
            .or_else(|| self.transaction_gate());
        self.connection.set_run_lock(reason);
    }

    pub(crate) fn transaction_gate(&self) -> Option<&'static str> {
        if !self.transaction_verified.get() {
            Some(l10n::t("tabs.query_execute_context_unavailable"))
        } else if self.transaction_open.get() {
            Some(l10n::t("tabs.query_gate_transaction"))
        } else {
            None
        }
    }

    /// 把 SQL 放进编辑器缓冲区（与用户输入同一个控件；QA 也走这里）。
    pub fn set_sql(&self, sql: &str) {
        self.editor.set_sql(sql);
    }

    /// 编辑器内容。
    pub fn sql(&self) -> String {
        let buffer = self.editor.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// 让编辑器获得焦点。
    pub fn focus_editor(&self) {
        self.editor.view().grab_focus();
    }

    fn connect_execute_controls(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.toolbar.connect_execute(move |scope| {
            if let Some(page) = weak.upgrade() {
                page.execute_editor_sql(scope);
            }
        });
        let weak = Rc::downgrade(self);
        self.toolbar.connect_cancel(move || {
            if let Some(page) = weak.upgrade() {
                page.request_cancel();
            }
        });
        let weak = Rc::downgrade(self);
        self.execute_selection_action.connect_activate(move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.execute_editor_sql(ExecuteScope::Selection);
            }
        });

        let buffer = self.editor.buffer();
        let weak = Rc::downgrade(self);
        buffer.connect_mark_set(move |buffer, _, mark| {
            if (*mark == buffer.get_insert() || *mark == buffer.selection_bound())
                && let Some(page) = weak.upgrade()
            {
                page.sync_execute_controls();
            }
        });
        let weak = Rc::downgrade(self);
        buffer.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.editor_revision
                    .set(page.editor_revision.get().wrapping_add(1));
                page.sync_execute_controls();
            }
        });

        // GtkTextView::set_extra_menu appends after the native items. GTK currently
        // parents its lazily constructed GtkPopoverMenu directly under GtkTextView.
        // Observe that child via public APIs and copy its model items in order, so
        // GTK retains ownership of menu presentation and its native actions.
        let selection_menu = self.selection_menu.clone();
        self.editor_children
            .connect_items_changed(move |children, start, _, added| {
                for index in start..start + added {
                    if let Some(popover) = children.item(index).and_downcast::<gtk::PopoverMenu>()
                        && let Some(native) = popover.menu_model()
                        && native.item_link(0, gio::MENU_LINK_SECTION).as_ref()
                            != Some(selection_menu.upcast_ref())
                    {
                        let model = gio::Menu::new();
                        model.append_section(None, &selection_menu);
                        for index in 0..native.n_items() {
                            model.append_item(&gio::MenuItem::from_model(&native, index));
                        }
                        popover.set_menu_model(Some(&model));
                    }
                }
            });
    }

    /// For QA waiting on this tab's own connection, surface a terminal failure
    /// with the same display-safe reason as the toolbar.
    pub(crate) fn qa_session_ready(&self) -> Result<bool, String> {
        if self.state.get() == PageState::Disconnected {
            let reason = self.disconnect_reason.borrow();
            return Err(format!(
                "查询标签会话不可用：{}",
                reason.as_deref().unwrap_or_default()
            ));
        }
        Ok(self.session_ready.get())
    }

    pub fn can_execute(&self) -> bool {
        let state = self.state.get();
        self.session_ready.get()
            && !self.write_busy()
            && !matches!(
                state,
                PageState::Disconnected | PageState::ExecuteUnconfirmed
            )
            && (!state.blocks_session_change()
                || (state == PageState::Streaming
                    && self.fetch_in_flight.get().is_none()
                    && matches!(self.results.state(), RunState::Complete | RunState::Empty)))
    }

    fn sync_execute_controls(&self) {
        let selection = self.editor.buffer().selection_bounds();
        let has_selection = selection.is_some();
        let selection_available = selection.is_some_and(|(mut start, end)| {
            !start.char().is_whitespace()
                || start.forward_find_char(|ch| !ch.is_whitespace(), Some(&end))
        });
        let disconnected = self.disconnect_reason.borrow();
        let reason = disconnected
            .as_deref()
            .or_else(|| self.result_close_reason())
            .or_else(|| (!self.session_ready.get()).then(|| l10n::t("tabs.query_unbound")));
        self.toolbar.sync_execute(
            has_selection,
            selection_available,
            self.can_execute(),
            reason,
            self.state.get().enables_cancel() && !self.awaiting_apply_release(),
            (!self.state.get().enables_cancel() || self.awaiting_apply_release())
                .then_some(reason)
                .flatten(),
        );
        self.execute_selection_action
            .set_enabled(self.can_execute() && selection_available);
        if has_selection && self.selection_menu.n_items() == 0 {
            self.selection_menu.append(
                Some(l10n::t("tabs.query_btn_execute_selected")),
                Some("query.execute-selected"),
            );
        } else if !has_selection {
            self.selection_menu.remove_all();
        }
    }

    /// 执行按钮、快捷键和 QA 共用的入口。
    pub fn execute(self: &Rc<Self>) -> bool {
        self.execute_editor_sql(ExecuteScope::Smart)
    }

    fn execute_editor_sql(self: &Rc<Self>, scope: ExecuteScope) -> bool {
        if !self.can_execute() {
            return false;
        }
        let buffer = self.editor.buffer();
        let selection = buffer.selection_bounds();
        let input = match scope {
            ExecuteScope::Current => {
                // UTF-8 may be wider than the character count. Check before and after the copy.
                if buffer.char_count() as usize > sqarvo_sql_analysis::MAX_BYTES {
                    self.execution_notice("tabs.query_execute_current_unavailable");
                    return false;
                }
                let source = self.sql();
                if source.len() > sqarvo_sql_analysis::MAX_BYTES {
                    self.execution_notice("tabs.query_execute_current_unavailable");
                    return false;
                }
                RunInput::Current {
                    source,
                    caret: buffer.cursor_position() as usize,
                }
            }
            scope => {
                let selected = match scope {
                    ExecuteScope::Smart | ExecuteScope::Selection => selection,
                    _ => None,
                };
                let input = if let Some((start, end)) = selected {
                    let sql = buffer.text(&start, &end, false).to_string();
                    let range = start.offset() as usize..end.offset() as usize;
                    RunInput::Exact { sql, range }
                } else if scope == ExecuteScope::Selection {
                    self.execution_notice("tabs.query_empty_sql");
                    return false;
                } else {
                    let sql = self.sql();
                    let range = 0..buffer.char_count() as usize;
                    RunInput::Exact { sql, range }
                };
                if matches!(&input, RunInput::Exact { sql, .. } if sql.trim().is_empty()) {
                    self.execution_notice("tabs.query_empty_sql");
                    return false;
                }
                input
            }
        };
        self.submit_run(input, None)
    }

    fn check_execute_guard(&self) -> bool {
        if !self.can_execute() {
            return false;
        }
        if self.has_pending_result_edits() {
            self.execution_notice("tabs.query_execute_dirty");
            return false;
        }
        true
    }

    fn execution_notice(&self, key: &'static str) {
        let notice = l10n::t(key);
        eprintln!("[query] {notice}");
        self.toolbar.show_notice(Some(notice));
    }

    fn submit_run(
        self: &Rc<Self>,
        input: RunInput,
        expected_context: Option<&ExecutionSnapshot>,
    ) -> bool {
        if !self.check_execute_guard() {
            return false;
        }
        let ordinal = self.ordinal.get() + 1;
        if !(self.callbacks.execute)(ordinal, input, expected_context) {
            self.execution_notice("tabs.query_execute_context_unavailable");
            return false;
        }
        self.ordinal.set(ordinal);
        self.prior_state.set(self.state.get());
        self.cancel_clicked_at.set(None);
        self.toolbar.show_notice(None);
        eprintln!("[query] t=+{}ms 点击执行", qa::elapsed_ms());
        self.set_state(PageState::Running, None);
        true
    }

    pub(crate) fn owns_run(&self, ordinal: u64) -> bool {
        self.ordinal.get() == ordinal
    }

    pub(crate) fn reject_run(self: &Rc<Self>, cancelled: bool) {
        self.set_state(self.prior_state.get(), None);
        if self.run_clock.borrow().is_some() {
            self.refresh_run_panels();
        }
        if self.is_sql_file_run() {
            self.show_sql_file_not_run(if cancelled {
                "dialogs.sql_file_cancelled"
            } else {
                "dialogs.sql_file_target_changed"
            });
        }
        if cancelled {
            self.execution_notice("tabs.results_ph_cancelled_title");
        } else {
            self.execution_notice("tabs.query_execute_current_unavailable");
        }
    }

    pub(crate) fn accept_run(self: &Rc<Self>, snapshot: Arc<ExecutionSnapshot>) {
        self.transaction_read_only.set(false);
        self.query_id.replace(None);
        self.cursor_open.set(false);
        self.result_session_live.set(true);
        self.close_requested.set(false);
        self.fetch_in_flight.set(None);
        self.read_time.set(None);
        self.multi.replace(None);
        self.begin_run_panels();
        self.run_execution.set(ExecutionStatus::Pending);
        self.run_warnings.borrow_mut().clear();
        self.transaction_verified.set(false);
        self.results.set_statement(&snapshot.sql);
        self.results.set_driver(Some(&snapshot.driver_id));
        self.results.reset();
        self.reset_edit();
        self.results.set_state(
            RunState::Loading,
            0,
            false,
            Some(l10n::t("tabs.query_state_executing")),
        );
        eprintln!(
            "[query] 本轮 {} · SQL {} 行 · 原文范围 {:?}",
            snapshot.ordinal,
            snapshot.sql.lines().count(),
            snapshot.range
        );
        eprintln!("[query] SQL 共 {} 行", snapshot.sql.lines().count());
        self.snapshot.replace(Some(snapshot));
        self.show_results();
        if self.state.get() == PageState::Cancelling {
            self.results.set_state(RunState::Cancelling, 0, false, None);
        }
        self.refresh_run_panels();
        if self.is_sql_file_run() {
            self.results.set_result_tab(ResultTab::Messages);
        }
    }

    /// Stop、状态栏取消、Escape 与 QA 共用的入口。
    pub fn request_cancel(self: &Rc<Self>) {
        if !self.awaiting_apply_release() {
            self.stop_remaining();
        }
    }

    fn stop_remaining(self: &Rc<Self>) {
        if !self.state.get().enables_cancel() {
            return;
        }
        self.cancel_clicked_at.set(Some(std::time::Instant::now()));
        self.set_state(PageState::Cancelling, None);
        if self
            .snapshot
            .borrow()
            .as_ref()
            .is_some_and(|run| self.owns_run(run.ordinal))
        {
            self.results.set_state(
                RunState::Cancelling,
                self.results.row_count(),
                self.results.has_more_flag(),
                None,
            );
        }
        eprintln!("[query] t=+{}ms 点击取消", qa::elapsed_ms());
        self.refresh_run_panels();
        (self.callbacks.cancel)(self.ordinal.get());
    }

    fn retain_cancelling_state(self: &Rc<Self>) {
        self.results.set_state(
            RunState::Cancelling,
            self.results.row_count(),
            self.results.has_more_flag(),
            None,
        );
        self.set_state(PageState::Cancelling, None);
    }

    pub(crate) fn cancel_unconfirmed(self: &Rc<Self>) {
        let applying = self.pending_apply.borrow_mut().take().is_some();
        self.results.set_state(
            RunState::CancelUnconfirmed,
            self.results.row_count(),
            false,
            None,
        );
        self.set_state(PageState::CancelUnconfirmed, None);
        if self.run_execution.get() == ExecutionStatus::Pending {
            self.run_execution.set(ExecutionStatus::Unconfirmed);
        }
        self.refresh_run_panels();
        if applying {
            self.apply_feedback(l10n::t("tabs.query_apply_unconfirmed"));
        }
    }

    pub(crate) fn show_execute_unconfirmed(self: &Rc<Self>) {
        self.result_session_live.set(false);
        self.run_execution.set(ExecutionStatus::Unconfirmed);
        self.touch_run_finish();
        self.show_results();
        self.results.set_detail("");
        self.results
            .set_state(RunState::ExecuteUnconfirmed, 0, false, None);
        self.set_state(PageState::ExecuteUnconfirmed, None);
        self.refresh_run_panels();
        self.apply_default_tab(false);
    }

    /// QA 观测：已加载行数（与界面显示同一份计数）。
    pub fn qa_row_count(&self) -> u64 {
        self.results.row_count()
    }

    /// QA 观测：结果区状态名（`RunState::name`，断言用）。
    pub fn qa_state(&self) -> &'static str {
        self.results.state().name()
    }

    /// QA 观测：首行首列文本（结果归属与数据前缀的断言用）。
    pub fn qa_first_cell(&self) -> Option<String> {
        self.results.first_cell_text()
    }

    /// 把结果区横向滚动位置回到最左（窗口最大化后调用）。
    pub fn scroll_to_first_column(&self) {
        self.results.scroll_to_first_column();
    }

    /// 滚动到第 `row` 行（0 起）。未加载时先记住目标并按批预取。
    pub fn scroll_to_row(self: &Rc<Self>, row: u32) {
        self.scroll_queue.borrow_mut().push_back(row);
        eprintln!("[qa] t=+{}ms 请求滚动到第 {row} 行", qa::elapsed_ms());
        self.ensure_scroll_target();
    }

    fn ensure_scroll_target(self: &Rc<Self>) {
        loop {
            let Some(&target) = self.scroll_queue.borrow().front() else {
                return;
            };
            if self.results.scroll_to_row(target) {
                self.scroll_queue.borrow_mut().pop_front();
                eprintln!(
                    "[qa] t=+{}ms 已滚动到第 {target} 行（已加载 {} 行）",
                    qa::elapsed_ms(),
                    self.results.row_count()
                );
                continue;
            }
            // 目标还没加载：像快速滚动一样继续预取；没有更多数据时如实报告。
            if matches!(self.results.state(), RunState::Streaming) {
                self.request_result_batch(false);
                return;
            }
            self.scroll_queue.borrow_mut().pop_front();
            eprintln!(
                "[qa] 目标行 {target} 超出已加载行数（{}），停止",
                self.results.row_count()
            );
        }
    }

    /// 导出 CSV（`Ctrl+Shift+E` 同一个入口；结果区菜单里还有 INSERT。主菜单「表」
    /// 已暂时隐藏，见改动确认单 #1 / #198）。
    pub fn export(self: &Rc<Self>) {
        crate::export_ui::begin(
            self.root.upcast_ref::<gtk::Widget>(),
            crate::export_ui::ExportSource::Query(Rc::clone(&self.results)),
            crate::export_ui::ExportKind::Csv,
        );
    }

    /// QA（`--qa-export`）：结果读完后按 `--qa-export` 的目标导出已加载行。
    ///
    /// 与用户点 EX 走同一个确认/写入路径（QA 只是自动点确认，不绕过范围与覆盖语义）；
    /// 每次执行只触发一次，避免分批到达时重复导出。
    fn maybe_qa_export(self: &Rc<Self>) {
        let Some(target) = crate::qa::export_path() else {
            return;
        };
        if self.qa_export_started.replace(true) {
            return;
        }
        let page = Rc::clone(self);
        let ordinal = self.ordinal.get();
        let revision = self.results.result_revision();
        glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
            if !page.owns_run(ordinal) || page.results.result_revision() != revision {
                return;
            }
            eprintln!(
                "[qa] t=+{}ms 触发导出查询结果（--qa-export）",
                qa::elapsed_ms()
            );
            crate::export_ui::begin_qa(
                page.root.upcast_ref::<gtk::Widget>(),
                crate::export_ui::ExportSource::Query(Rc::clone(&page.results)),
                target,
            );
        });
    }

    /// `Execute` 返回：语句摘要 + 首批行。
    pub fn show_started(
        self: &Rc<Self>,
        query_id: &str,
        statements: &[StatementView],
        rows: Vec<RowView>,
        delivery: (bool, u64, bool),
        warnings: Vec<String>,
        target: Option<QueryEditTarget>,
    ) {
        let (has_more, loaded, limited) = delivery;
        let results_count = statements
            .iter()
            .filter(|statement| statement.has_result_set)
            .count();
        self.cursor_open
            .set(has_more || results_count > 1 || limited);
        self.run_execution.set(ExecutionStatus::Reported);
        self.run_warnings.replace(warnings);
        let cancelling = self.state.get() == PageState::Cancelling
            && (has_more
                || statements
                    .iter()
                    .filter(|statement| statement.has_result_set)
                    .count()
                    > 1);
        self.query_id.replace(Some(query_id.to_owned()));
        self.qa_export_started.set(false);
        self.reset_edit();
        // #189：Execute 响应到达 → 显示结果区（含把手）。
        self.show_results();
        eprintln!(
            "[query] t=+{}ms 首批到达：{} 行，has_more={has_more}，query_id={query_id}",
            qa::elapsed_ms(),
            rows.len()
        );

        // v0.2.5：不再把「语句 1 … · 查询 query_xxx」常驻在结果区（用户要求去掉这些文字）。
        // 语句摘要仍写进日志，排障时查日志；界面只留真正需要说明的状态（失败 / 触顶 / 取消）。
        let statement = statements.first();
        self.results.set_detail("");
        eprintln!(
            "[query] 语句摘要：{} 项（query_id={query_id}）",
            statements.len()
        );

        // #190：多语句脚本 → 逐语句网格 + 结果集下拉（单语句路径保持现状）。
        if statements::is_multi(statements) {
            self.edit_note
                .replace(Some(l10n::t("tabs.query_edit_multi").to_owned()));
            self.start_multi(statements, rows, has_more, loaded);
            // #231：首批到达即终态（脚本已在服务端执行完，续拉只是取结果）。
            self.touch_run_finish();
            self.refresh_run_panels();
            self.apply_default_tab(false);
            if cancelling {
                self.retain_cancelling_state();
            }
            return;
        }

        // #231：单语句路径的逐语句日志 = 全量摘要（这里恒 0 或 1 条）；
        // 语句文本用编辑器脚本的完整 SQL（切分不一致时退回后端预览）。
        self.run_entries
            .replace(statements::entries_from_statements(
                statements,
                &self.results.statement(),
                self.statement_profile(),
                loaded,
                has_more,
            ));
        // #231：没有结果集的脚本不出现「结果」页签。
        self.results
            .set_results_tab_visible(statements.iter().any(|item| item.has_result_set));
        self.touch_run_finish();

        // A successful file run reports completion without delivering rows.
        // Feeding that receipt to append_rows would manufacture an empty SELECT.
        if self.is_sql_file_run() {
            self.results.set_state(
                RunState::NoResultSet,
                0,
                false,
                Some(l10n::t("tabs.sql_file_results_discarded")),
            );
            self.set_state(PageState::Complete, None);
            self.refresh_run_panels();
            self.apply_default_tab(false);
            self.ensure_scroll_target();
            return;
        }

        if let Some(statement) = statement {
            eprintln!(
                "[query] 语句 {}：{} 列（has_result_set={}）",
                statement.index + 1,
                statement.columns.len(),
                statement.has_result_set
            );
            self.results.set_columns(&statement.columns);
            if !statement.has_result_set {
                // UPDATE / INSERT 等：显示影响行数，绝不假装有结果集。
                self.results.set_state(
                    RunState::NoResultSet,
                    0,
                    false,
                    self.run_entries
                        .borrow()
                        .first()
                        .and_then(|entry| match entry.state {
                            SlotState::Affected(rows) => {
                                Some(statement_affected_note(statement.index + 1, rows))
                            }
                            _ => None,
                        })
                        .as_deref(),
                );
                self.set_state(
                    PageState::Complete,
                    Some(l10n::t("tabs.query_no_result_set")),
                );
                // #231：写语句落「消息」页；摘要六项就位（客户端计时口径）。
                self.refresh_run_panels();
                self.apply_default_tab(false);
                self.ensure_scroll_target();
                return;
            }
        }
        self.results.append_rows(rows, has_more, loaded);
        if !has_more {
            eprintln!("[query] t=+{}ms 结果读完，共 {loaded} 行", qa::elapsed_ms());
        }
        self.set_state(
            if has_more {
                PageState::Streaming
            } else {
                PageState::Complete
            },
            None,
        );
        // #231：消息/摘要落数据；默认页（有结果集 → 「结果」，单语句 SELECT 不变）。
        self.refresh_run_panels();
        self.apply_default_tab(false);
        self.ensure_scroll_target();
        self.install_edit_proof(target);
        if !has_more && !limited {
            self.maybe_qa_export();
        }
    }

    /// 后续批次到达（#190：`statement_index` 标明这批行属于哪条语句）。
    pub fn show_batch(
        self: &Rc<Self>,
        statement_index: u32,
        rows: Vec<RowView>,
        has_more: bool,
        loaded: u64,
        completion: (bool, std::time::Duration),
    ) {
        let (complete, elapsed) = completion;
        let cancelling = self.state.get() == PageState::Cancelling && !complete;
        self.fetch_in_flight.set(None);
        if complete {
            self.cursor_open.set(false);
        }
        self.record_read_time(elapsed);
        // #189：续批也是 Execute 响应链的一部分（隐藏态下首批之前不会到这里）。
        self.show_results();
        eprintln!(
            "[query] t=+{}ms 批次到达：语句 {}，{} 行，累计 {loaded}，has_more={has_more}",
            qa::elapsed_ms(),
            statement_index + 1,
            rows.len()
        );
        if self.multi.borrow().is_some() {
            self.multi_batch(statement_index, rows, has_more, loaded);
            if cancelling {
                self.retain_cancelling_state();
            } else {
                self.try_selected_first_batch();
            }
            return;
        }
        self.results.append_rows(rows, has_more, loaded);
        // #231：单语句续批——条目状态跟网格同步；完成（has_more=false）是终态。
        self.set_run_entry_state(statement_index, SlotState::Rows { loaded, has_more });
        self.set_state(
            if has_more {
                PageState::Streaming
            } else {
                PageState::Complete
            },
            None,
        );
        if cancelling {
            self.retain_cancelling_state();
        } else if !has_more {
            eprintln!("[query] t=+{}ms 结果读完，共 {loaded} 行", qa::elapsed_ms());
            self.maybe_qa_export();
        }
        self.refresh_run_panels();
        self.ensure_scroll_target();
        if self.awaiting_apply_release() {
            if complete {
                self.send_frozen_apply();
            } else if self.state.get() == PageState::Streaming {
                self.stop_remaining();
            }
        }
    }

    /// 已取消：保留已加载行，状态明确为 Cancelled。
    pub fn show_cancelled(self: &Rc<Self>, note: Option<&str>) {
        let elapsed = self
            .cancel_clicked_at
            .get()
            .map(|clicked| clicked.elapsed().as_millis());
        match elapsed {
            Some(millis) => eprintln!(
                "[query] t=+{}ms 状态=Cancelled（点击取消后 {millis} ms）",
                qa::elapsed_ms()
            ),
            None => eprintln!("[query] t=+{}ms 状态=Cancelled", qa::elapsed_ms()),
        }
        self.mark_cancelled(note);
        self.send_frozen_apply();
    }

    fn mark_cancelled(self: &Rc<Self>, note: Option<&str>) {
        self.fetch_in_flight.set(None);
        self.cursor_open.set(false);
        self.show_results();
        if self.run_execution.get() != ExecutionStatus::Reported {
            self.run_execution.set(ExecutionStatus::Cancelled);
            self.touch_run_finish();
        }
        self.stop_unread_results(RunState::Cancelled, note);
        self.set_state(PageState::Cancelled, note);
        self.refresh_run_panels();
    }

    /// 查询失败（保留已加载行）。
    ///
    /// 客户端结果集上限（`result.limit_reached`）走单独的 `Limited` 状态：它既不是
    /// 服务端错误，也不是取消，界面不能显示成「查询失败」（那会让用户去查 SQL）。
    pub fn show_failure(self: &Rc<Self>, failure: &QueryFailure) {
        eprintln!(
            "[query] t=+{}ms 查询失败：[{}]",
            qa::elapsed_ms(),
            failure.code()
        );
        if !self
            .snapshot
            .borrow()
            .as_ref()
            .is_some_and(|run| self.owns_run(run.ordinal))
        {
            self.reject_run(false);
            let message = failure.message();
            self.toolbar.show_notice(Some(&message));
            return;
        }
        self.run_execution.set(ExecutionStatus::Failed);
        self.run_failure_note.replace(Some(failure.message()));
        // #189：失败也是 Execute 响应：错误说明与已保留行要可见。
        self.show_results();
        if self.is_sql_file_run() {
            self.show_sql_file_failure(failure);
            return;
        }
        // #190：多语句脚本失败（trailing metadata 两键齐全，且至少有一条已执行）。
        // completed == 0 时无法与单语句失败区分，走单语句路径（现状不变）。
        if let Some(position) = failure.statement_position()
            && position.completed > 0
            && !statements::entries_from_failure(position, &self.results.statement()).is_empty()
        {
            self.run_failure_note.replace(Some(failure.message()));
            self.show_multi_failure(failure, position);
            self.set_state(PageState::Error, None);
            // #231：失败是终态；默认页落「消息」，错误行写进失败语句下面。
            self.touch_run_finish();
            self.refresh_run_panels();
            self.apply_default_tab(true);
            return;
        }
        let loaded = self.results.row_count();
        let is_limit = matches!(failure, QueryFailure::ResultLimit { .. });
        let state = if is_limit {
            RunState::Limited
        } else {
            RunState::Error
        };
        if is_limit {
            // 触顶不是失败：条目保持「N 行」，不写错误行（口径见 show_limited）。
            self.set_run_entry_state(
                0,
                SlotState::Rows {
                    loaded,
                    has_more: false,
                },
            );
        } else {
            self.run_entries.replace(
                failure
                    .statement_position()
                    .map_or_else(Vec::new, |position| {
                        statements::entries_from_failure(position, &self.results.statement())
                    }),
            );
            self.run_failure_note.replace(Some(failure.message()));
        }
        self.results
            .set_state(state, loaded, false, Some(&failure.message()));
        self.set_state(PageState::Error, Some(failure.headline()));
        // #231：失败 → 「消息」+ 错误行；触顶保持按内容选页（结果集仍在）。
        self.touch_run_finish();
        self.refresh_run_panels();
        self.apply_default_tab(!is_limit);
    }

    /// 达到客户端结果集上限：保留已接收的行，明确显示 `result.limit_reached`。
    ///
    /// 这不是服务端错误：界面用「已达客户端上限」而不是「查询失败」，执行按钮仍然可用
    /// （用户调大上限或改写 SQL 后可以直接再跑一条）。
    pub fn show_limited(
        self: &Rc<Self>,
        statement_index: u32,
        rows: Vec<RowView>,
        loaded: u64,
        stop: &crate::backend::query::LimitStop,
        delivery: (Option<std::time::Duration>, bool),
    ) {
        let (elapsed, has_more) = delivery;
        self.fetch_in_flight.set(None);
        if let Some(elapsed) = elapsed {
            self.record_read_time(elapsed);
        }
        let cancelling = self.state.get() == PageState::Cancelling;
        if !cancelling {
            self.set_state(PageState::Closing, None);
        }
        let failure = QueryFailure::ResultLimit { stop: stop.clone() };
        eprintln!(
            "[query] t=+{}ms 达到客户端结果集上限：语句 {}，已保留 {loaded} 行（{}），停止拉取 [{}]",
            qa::elapsed_ms(),
            statement_index + 1,
            stop.reason.label(),
            failure.code()
        );
        // #189：触顶也是 Execute 响应：已保留行与「已达客户端上限」要可见。
        self.show_results();
        if self.multi.borrow().is_some() {
            self.multi_limited(statement_index, rows, loaded, &failure, has_more);
            return;
        }
        self.results.append_rows_only(rows, loaded);
        self.results.set_state(
            RunState::Limited,
            loaded,
            has_more,
            Some(&failure.message()),
        );
        // #231：触顶是终态——条目按「N 行」记录（这不是失败，不写错误行）。
        self.set_run_entry_state(statement_index, SlotState::Rows { loaded, has_more });
        self.refresh_run_panels();
        self.ensure_scroll_target();
        self.maybe_qa_export();
    }

    pub fn set_reconnect_available(&self, available: bool) {
        if self.state.get() == PageState::Disconnected {
            self.toolbar.set_recovery_label(if available {
                "shell.error_disconnected_reconnect"
            } else {
                "shell.recovery_btn_restart"
            });
        }
    }

    /// 断连：保留已加载行，明确标注失连并禁用执行/取消。
    pub fn mark_disconnected(self: &Rc<Self>, reason: &str) {
        eprintln!("[query] 状态=Disconnected");
        // 会话没了就不能切库：选择器留在原位、可见但禁用，tooltip 说明原因。
        self.set_session_ready(false);
        let transaction_unsettled = self.transaction_gate().is_some();
        let batch_unsettled = self.last_batch.borrow_mut().take().is_some();
        self.set_transaction_open(false);
        self.pending_apply.replace(None);
        if transaction_unsettled || batch_unsettled {
            self.write_unconfirmed.set(true);
        }
        self.writing_insert.set(false);
        self.cursor_open.set(false);
        self.result_session_live.set(false);
        self.fetch_in_flight.set(None);
        self.close_requested.set(false);
        self.stop_unread_results(RunState::Disconnected, Some(reason));
        if self.run_execution.get() == ExecutionStatus::Pending {
            self.run_execution.set(ExecutionStatus::Unconfirmed);
        }
        self.disconnect_reason.replace(Some(reason.to_owned()));
        self.toolbar.show_recovery(Some(reason));
        self.set_state(
            PageState::Disconnected,
            Some(l10n::t("data_page.txn_disconnected_label")),
        );
        self.refresh_run_panels();
        self.discard_sql_file("dialogs.sql_file_target_changed");
    }

    // ---- #231：消息页 / 摘要页数据（客户端计时，决策 D3） ---------------

    /// 执行入口：记录提交时刻，清空上一轮的逐语句结论与错误文案。
    ///
    /// 消息 / 摘要控件本体由 `ResultsView::reset` 清空（与网格同一条重置路径），
    /// 这里只管页面侧的数据源。
    fn begin_run_panels(&self) {
        self.run_entries.replace(Vec::new());
        self.run_failure_note.replace(None);
        self.run_clock.replace(Some(RunClock {
            started_at: std::time::Instant::now(),
            started_text: wall_clock_text(),
            finished_at: None,
            finished_text: None,
        }));
        self.qa_probe_scheduled.set(false);
    }

    /// 到达终态（首批 / 完成 / 失败 / 取消 / 触顶）：记录结束时刻。
    ///
    /// 后到的终态覆盖先到的：首批之后完成到达时，结束时间取完成。
    fn touch_run_finish(&self) {
        let mut borrow = self.run_clock.borrow_mut();
        if let Some(clock) = borrow.as_mut().filter(|clock| clock.finished_at.is_none()) {
            clock.finished_at = Some(std::time::Instant::now());
            clock.finished_text = Some(wall_clock_text());
        }
    }

    fn statement_profile(&self) -> sqarvo_sql_analysis::Profile {
        let snapshot = self.snapshot.borrow();
        snapshot.as_ref().map_or_else(
            || sqarvo_sql_analysis::Profile::from_driver(None),
            |run| run.profile,
        )
    }

    fn record_read_time(&self, elapsed: std::time::Duration) {
        self.read_time.set(Some(
            self.read_time
                .get()
                .unwrap_or_default()
                .saturating_add(elapsed),
        ));
    }

    fn refresh_run_panels(self: &Rc<Self>) {
        let multi = self.multi.borrow();
        let single = self.run_entries.borrow();
        let entries = multi
            .as_ref()
            .map_or(single.as_slice(), |multi| multi.entries.as_slice());
        let note = self.run_failure_note.borrow();
        let warnings = self.run_warnings.borrow();
        let clock = self.run_clock.borrow();
        let snapshot = self.snapshot.borrow();
        let context = ReportContext {
            sql: snapshot.as_ref().map_or("", |run| run.sql.as_str()),
            error: note.as_deref(),
            warnings: &warnings,
            execution: self.run_execution.get(),
            started: clock.as_ref().map(|clock| clock.started_text.as_str()),
            finished: clock
                .as_ref()
                .and_then(|clock| clock.finished_text.as_deref()),
            execution_millis: clock.as_ref().and_then(|clock| {
                Some(
                    u64::try_from(
                        clock
                            .finished_at?
                            .duration_since(clock.started_at)
                            .as_millis(),
                    )
                    .unwrap_or(u64::MAX),
                )
            }),
            read_millis: self
                .read_time
                .get()
                .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
            read_status: Some(l10n::t(self.run_read_state().label_key())),
        };
        let messages = statements::message_log_text(entries, &context);
        self.results
            .set_messages_text(&self.with_sql_file_status(messages));
        self.results
            .set_summary(statements::summary_values(entries, &context));
        if let Some(multi) = multi.as_ref() {
            let details: Vec<_> = multi
                .result_sets
                .iter()
                .filter_map(|&index| {
                    let slot = multi.slots.get(index as usize)?;
                    Some(l10n::tf(
                        "tabs.results_picker_status",
                        &[
                            ("statement", (index + 1).to_string()),
                            ("rows", slot.loaded.to_string()),
                            (
                                "state",
                                l10n::t(
                                    ResultReadState::from_grid(slot.state, slot.has_more)
                                        .label_key(),
                                )
                                .to_owned(),
                            ),
                        ],
                    ))
                })
                .collect();
            self.results.set_result_picker_details(&details);
        }
        drop(multi);
        drop(single);
        self.schedule_qa_probe();
    }

    fn run_read_state(&self) -> ResultReadState {
        match self.state.get() {
            PageState::Running => ResultReadState::Waiting,
            PageState::Cancelling => ResultReadState::Cancelling,
            PageState::ExecuteUnconfirmed
            | PageState::CancelUnconfirmed
            | PageState::CloseUnconfirmed => ResultReadState::Unconfirmed,
            PageState::Closing => ResultReadState::Closing,
            PageState::Cancelled => ResultReadState::Cancelled,
            PageState::Disconnected => ResultReadState::Invalidated,
            PageState::Complete
                if self.is_sql_file_run()
                    && self.run_execution.get() == ExecutionStatus::Reported =>
            {
                ResultReadState::Discarded
            }
            _ if self.fetch_in_flight.get().is_some() => ResultReadState::Fetching,
            PageState::Streaming if self.cursor_open.get() => ResultReadState::Available,
            PageState::Complete
                if self.multi.borrow().as_ref().is_some_and(|run| {
                    run.slots
                        .iter()
                        .any(|slot| slot.state == RunState::Undelivered)
                }) =>
            {
                ResultReadState::Closed
            }
            PageState::Error if self.run_failure_note.borrow().is_some() => ResultReadState::Failed,
            PageState::Error if self.run_execution.get() == ExecutionStatus::Reported => {
                ResultReadState::Limited
            }
            _ => ResultReadState::from_grid(self.results.state(), self.results.has_more_flag()),
        }
    }

    /// 单语句路径：把本轮条目里某条语句的状态写回（防御：没有条目时不动）。
    fn set_run_entry_state(&self, index: u32, state: SlotState) {
        self.note_entry_state(index, state);
    }

    /// 把某条语句的状态写回条目（消息页据此写结论行；多语句与单语句同一路径）。
    fn note_entry_state(&self, index: u32, state: SlotState) {
        if let Some(entry) = self.run_entries.borrow_mut().get_mut(index as usize) {
            entry.state = state;
        }
        if let Some(multi) = self.multi.borrow_mut().as_mut()
            && let Some(entry) = multi.entries.get_mut(index as usize)
        {
            entry.state = state;
        }
    }

    /// 按 #231 规则落本轮默认页（只在 Execute 响应到达时调用；用户之后手动
    /// 切页不再被覆盖）。
    fn apply_default_tab(&self, failed: bool) {
        if self.results.user_selected_result_tab() {
            return;
        }
        let multi = self.multi.borrow();
        let single = self.run_entries.borrow();
        let entries = multi
            .as_ref()
            .map_or(single.as_slice(), |multi| multi.entries.as_slice());
        let mut tab = if self.is_sql_file_run() {
            ResultTab::Messages
        } else {
            default_tab_for(entries, failed)
        };
        // 「结果」页在没有结果集时整页隐藏（页签都不出现）：默认页规则不能把
        // 用户送到一个不可达的页。
        if tab == ResultTab::Results && !entries.iter().any(|entry| entry.has_result_set) {
            tab = ResultTab::Messages;
        }
        self.results.set_result_tab(tab);
        eprintln!(
            "[query] 页签默认落位：{}（语句 {} 条，失败={failed}）",
            tab.page_id(),
            entries.len()
        );
    }

    /// #231 QA 取证：布局稳定后打印一次页签版式测量（每轮一次）。
    ///
    /// 只在 QA 模式（`qa::enabled()`，即带了任何 `--qa-*` 参数）下发生，
    /// 纯只读测量，产品交互路径完全不参与。没有新增 QA 命令行开关：注册新
    /// 开关需要动 `main.rs` 的 GLib 选项表，超出本单授权文件范围。
    fn schedule_qa_probe(self: &Rc<Self>) {
        if !qa::enabled() || self.qa_probe_scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            let Some(page) = weak.upgrade() else {
                return;
            };
            eprintln!("[qa] 结果区版式：{}", page.results.qa_view_probe());
            eprintln!("[qa] 摘要取值：{}", page.results.qa_summary_text());
            page.qa_pick_result_set_once();
        });
    }

    /// QA（环境变量 `SQARVO_QA_PICK_RESULT_SET=<1 起的结果集序号>`）：走与用户
    /// 点选下拉**同一条路径**切一次结果集，并打印切换前后的网格行数。
    ///
    /// 只读取证 + 一次真实交互，不新增命令行开关（注册开关要动 `main.rs`）；
    /// 不设该环境变量时什么都不做。切换后第一次续拉是异步的，所以行数在
    /// 1.2 秒后再读一次。
    fn qa_pick_result_set_once(self: &Rc<Self>) {
        let Some(one_based) = qa::pick_result_set() else {
            return;
        };
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            let Some(page) = weak.upgrade() else {
                return;
            };
            let ordinal = one_based.saturating_sub(1);
            let before = page.results.row_count();
            page.select_result_set(ordinal);
            eprintln!(
                "[qa] 结果集切换：请求 结果 {one_based}（序号 {ordinal}），切换前网格 {} 行；下拉 {} 项 {:?} 选中 {:?}",
                before,
                page.results.result_set_count(),
                page.results.result_picker_items(),
                page.results.result_picker_selected(),
            );
            let weak = Rc::downgrade(&page);
            glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                eprintln!(
                    "[qa] 结果集切换后：网格 {} 行，当前页={}，下拉选中 {:?}",
                    page.results.row_count(),
                    page.results.result_tab().page_id(),
                    page.results.result_picker_selected(),
                );
                eprintln!(
                    "[qa] 结果区版式（切换后）：{}",
                    page.results.qa_view_probe()
                );
            });
        });
    }

    // ---- 多语句结果展示（#190） -------------------------------------------

    /// Execute 返回多条语句：建逐语句网格状态 + 结果集下拉，默认选第一个结果集。
    fn start_multi(
        self: &Rc<Self>,
        statements: &[StatementView],
        rows: Vec<RowView>,
        has_more: bool,
        loaded: u64,
    ) {
        let entries = statements::entries_from_statements(
            statements,
            &self.results.statement(),
            self.statement_profile(),
            loaded,
            has_more,
        );
        // 结果集语句（按脚本顺序）：下拉的「结果 1 / 结果 2 …」就是它们的编号。
        let result_sets = statements::result_set_indices(statements);
        // 默认呈现第一个结果集（编号 1）；一个结果集都没有时落语句 0 的占位页，
        // 且「结果」页签不出现（见 `set_results_tab_visible`）。
        let selected = result_sets.first().copied().unwrap_or(0);
        let first_result = result_sets.first().copied();
        let mut rows = rows;
        let mut slots = Vec::with_capacity(statements.len());
        for summary in statements {
            let store = RowStore::default();
            let mut truncated = 0;
            let (state, slot_loaded, slot_has_more, fetched, note) = if !summary.has_result_set {
                (
                    RunState::NoResultSet,
                    0,
                    false,
                    true,
                    entries
                        .get(summary.index as usize)
                        .and_then(|entry| match entry.state {
                            SlotState::Affected(rows) => {
                                Some(statement_affected_note(summary.index + 1, rows))
                            }
                            _ => None,
                        }),
                )
            } else if Some(summary.index) == first_result {
                // 第一个结果集语句的首批行随 Execute 到达，直接进它自己的行模型。
                let batch = std::mem::take(&mut rows);
                truncated = crate::results::count_truncated(&batch);
                store.append(batch);
                let state = if has_more {
                    RunState::Streaming
                } else if loaded == 0 {
                    RunState::Empty
                } else {
                    RunState::Complete
                };
                (state, loaded, has_more, true, None)
            } else {
                // Empty-token first delivery is valid even when no rows exist.
                (RunState::Idle, 0, false, false, None)
            };
            slots.push(StatementSlot {
                summary: Some(summary.clone()),
                store,
                presentation: ResultPresentation::default(),
                state,
                loaded: slot_loaded,
                has_more: slot_has_more,
                fetched,
                truncated,
                note,
            });
        }
        self.results
            .set_results_tab_visible(!result_sets.is_empty());
        self.results.set_result_sets(result_sets.len(), 0);
        self.multi.replace(Some(MultiState {
            entries,
            slots,
            result_sets: result_sets.clone(),
            selected,
            failure_code: None,
        }));
        eprintln!(
            "[query] 多语句：{} 条语句，{} 个结果集，默认呈现结果 1",
            statements.len(),
            result_sets.len()
        );
        self.apply_selected_slot();
        self.set_state(self.page_state_for_result(self.results.state()), None);
    }

    /// 多语句脚本失败：条目只能列到失败语句为止（失败响应不带摘要，也不保留
    /// 已执行语句的游标）。定稿版式下「结果」页签直接不出现——没有结果集可取，
    /// 消息页写错误行，摘要页给出「前 N 条已执行，第 M 条失败」。
    fn show_multi_failure(self: &Rc<Self>, failure: &QueryFailure, position: StatementPosition) {
        let line = format!(
            "{}：{}",
            statements::failure_status_line(position),
            failure.message()
        );
        eprintln!("[query] 多语句脚本失败：{line}");
        let entries = statements::entries_from_failure(position, &self.results.statement());
        let slots = entries
            .iter()
            .map(|entry| {
                let failed = entry.index == position.failed_index;
                StatementSlot {
                    summary: None,
                    store: RowStore::default(),
                    presentation: ResultPresentation::default(),
                    state: if failed {
                        RunState::Error
                    } else {
                        RunState::Undelivered
                    },
                    loaded: 0,
                    has_more: false,
                    fetched: true,
                    truncated: 0,
                    note: Some(if failed {
                        line.clone()
                    } else {
                        l10n::t("tabs.query_cursor_not_kept").to_owned()
                    }),
                }
            })
            .collect();
        self.results.set_results_tab_visible(false);
        self.results.set_result_sets(0, 0);
        self.multi.replace(Some(MultiState {
            entries,
            slots,
            result_sets: Vec::new(),
            selected: position.failed_index,
            failure_code: Some(failure.code().to_owned()),
        }));
        self.apply_selected_slot();
    }

    /// 用户在下拉里选了一个结果集（`ordinal` = 0 起的结果集序号）：
    /// 映射到语句下标后走同一条换入换出路径。
    fn can_switch_result_set(&self) -> bool {
        !matches!(
            self.state.get(),
            PageState::Running | PageState::Cancelling | PageState::CancelUnconfirmed
        ) && !self.close_requested.get()
    }

    fn select_result_set(self: &Rc<Self>, ordinal: usize) {
        if !self.can_switch_result_set() || !self.results.widget().is_mapped() {
            return;
        }
        let index = {
            let borrow = self.multi.borrow();
            let Some(multi) = borrow.as_ref() else {
                return;
            };
            let Some(index) = multi.result_sets.get(ordinal).copied() else {
                return;
            };
            if index == multi.selected {
                return;
            }
            index
        };
        self.results.set_user_result_tab(ResultTab::Results);
        self.select_statement(index);
    }

    /// 切换呈现的语句：把网格当前状态存回旧语句槽，再换入新语句的行模型。
    fn select_statement(self: &Rc<Self>, index: u32) {
        {
            let mut borrow = self.multi.borrow_mut();
            let Some(multi) = borrow.as_mut() else {
                return;
            };
            if index as usize >= multi.slots.len() {
                return;
            }
            if index == multi.selected {
                // 同一个结果集：下拉保持选中，不重复换模型。
                return;
            }
            // 行数据已在共享的行模型里；这里只回写状态 / 计数 / 截断数。
            let old = multi.selected as usize;
            if let Some(slot) = multi.slots.get_mut(old) {
                slot.presentation = self.results.capture_presentation();
            }
            multi.selected = index;
        }
        eprintln!(
            "[query] t=+{}ms 结果集切换：呈现语句 {}",
            qa::elapsed_ms(),
            index + 1
        );
        self.apply_selected_slot();
        self.try_selected_first_batch();
    }

    /// 把选中语句的网格状态呈现到结果区（换行模型 + 重建列 + 状态行）。
    fn apply_selected_slot(self: &Rc<Self>) {
        let (index, store, columns, state, loaded, has_more, truncated, note, presentation) = {
            let borrow = self.multi.borrow();
            let Some(multi) = borrow.as_ref() else {
                return;
            };
            let Some(slot) = multi.slots.get(multi.selected as usize) else {
                return;
            };
            (
                multi.selected,
                slot.store.clone(),
                slot.summary
                    .as_ref()
                    .map(|summary| summary.columns.clone())
                    .unwrap_or_default(),
                slot.state,
                slot.loaded,
                slot.has_more,
                slot.truncated,
                slot.note.clone(),
                slot.presentation.clone(),
            )
        };
        // 换出的旧模型仍被旧语句槽持有：已加载行不丢。
        let _old = self.results.swap_store(store);
        self.results.set_columns(&columns);
        self.results.set_truncated_cells(truncated);
        // #231：下拉选中跟当前呈现的结果集同步（结果集序号，不是语句下标）。
        if let Some(ordinal) = self
            .multi
            .borrow()
            .as_ref()
            .and_then(|multi| multi.result_sets.iter().position(|item| *item == index))
        {
            self.results.set_result_picker_selected(ordinal);
        }
        self.results
            .set_state(state, loaded, has_more, note.as_deref());
        // set_state 只在 note=Some 时写说明行；无备注的槽要显式清掉上一条语句
        // 留下的说明（例如首拉时的「正在拉取该语句的结果…」）。
        self.results.set_detail(note.as_deref().unwrap_or(""));
        self.results.restore_presentation(&presentation);
        eprintln!(
            "[query] 呈现语句 {}：state={}，loaded={loaded}，has_more={has_more}",
            index + 1,
            state.name()
        );
        self.sync_sql_summary();
        self.sync_execute_controls();
        self.sync_result_close();
        self.ensure_scroll_target();
    }

    /// #190：窗口状态栏的 SQL 摘要随选中语句回写。只在多语句模式调用——
    /// 单语句仍走 route_query 的事件文案，现状不变。
    fn sync_sql_summary(self: &Rc<Self>) {
        let borrow = self.multi.borrow();
        let Some(multi) = borrow.as_ref() else {
            return;
        };
        let Some(slot) = multi.slots.get(multi.selected as usize) else {
            return;
        };
        let number = multi.selected + 1;
        let text = match slot.state {
            RunState::Error => l10n::tf(
                "tabs.query_summary_failed",
                &[
                    ("number", number.to_string()),
                    (
                        "code",
                        multi.failure_code.as_deref().unwrap_or("error").to_owned(),
                    ),
                ],
            ),
            RunState::Undelivered => l10n::tf(
                "tabs.query_summary_undelivered",
                &[("number", number.to_string())],
            ),
            RunState::NoResultSet => match multi
                .entries
                .get(multi.selected as usize)
                .map(|entry| entry.state)
            {
                Some(SlotState::Affected(rows)) => l10n::tf_n(
                    "tabs.query_summary_affected",
                    i64::try_from(rows).unwrap_or(i64::MAX),
                    &[("number", number.to_string()), ("rows", rows.to_string())],
                ),
                _ => l10n::t("tabs.query_no_result_set").to_owned(),
            },
            RunState::Limited => l10n::tf_n(
                "tabs.query_summary_limited",
                i64::try_from(slot.loaded).unwrap_or(i64::MAX),
                &[
                    ("number", number.to_string()),
                    ("rows", slot.loaded.to_string()),
                ],
            ),
            _ => l10n::tf_n(
                "tabs.query_summary_returned",
                i64::try_from(slot.loaded).unwrap_or(i64::MAX),
                &[
                    ("number", number.to_string()),
                    ("rows", slot.loaded.to_string()),
                ],
            ),
        };
        (self.callbacks.sql_summary)(text);
    }

    fn try_selected_first_batch(self: &Rc<Self>) {
        self.request_result_batch(true);
    }

    fn request_result_batch(self: &Rc<Self>, first: bool) -> bool {
        if !self.cursor_open.get()
            || self.awaiting_apply_release()
            || self.fetch_in_flight.get().is_some()
            || self.state.get() != PageState::Streaming
            || self.layout_mode.get() == LayoutMode::Editor
            || self.results.result_tab() != ResultTab::Results
            || !self.results.widget().is_mapped()
            || (!first && !self.results.is_grid_visible())
        {
            return false;
        }
        let index = {
            let multi = self.multi.borrow();
            if let Some(multi) = multi.as_ref() {
                let Some(slot) = multi.slots.get(multi.selected as usize) else {
                    return false;
                };
                if !(if first {
                    !slot.fetched && slot.state == RunState::Idle
                } else {
                    slot.fetched && slot.has_more && slot.state == RunState::Streaming
                }) {
                    return false;
                }
                multi.selected
            } else {
                if first
                    || self.results.state() != RunState::Streaming
                    || !self.results.has_more_flag()
                {
                    return false;
                }
                0
            }
        };
        let sent = self
            .query_id
            .borrow()
            .as_ref()
            .is_some_and(|id| (self.callbacks.fetch)(self.ordinal.get(), id, index));
        if !sent {
            return false;
        }
        self.fetch_in_flight.set(Some(index));
        if first {
            if let Some(slot) = self
                .multi
                .borrow_mut()
                .as_mut()
                .and_then(|multi| multi.slots.get_mut(index as usize))
            {
                slot.state = RunState::Loading;
            }
            self.results.set_state(
                RunState::Loading,
                0,
                false,
                Some(l10n::t("tabs.query_state_fetching")),
            );
        }
        self.sync_execute_controls();
        self.sync_result_close();
        self.refresh_run_panels();
        true
    }

    /// 某条语句的批次到达：更新它的槽与逐语句条目；选中语句的行直接进网格。
    fn multi_batch(self: &Rc<Self>, index: u32, rows: Vec<RowView>, has_more: bool, loaded: u64) {
        let state = if has_more {
            RunState::Streaming
        } else if loaded == 0 {
            RunState::Empty
        } else {
            RunState::Complete
        };
        let (selected, store) = {
            let mut borrow = self.multi.borrow_mut();
            let Some(multi) = borrow.as_mut() else {
                return;
            };
            let Some(slot) = multi.slots.get_mut(index as usize) else {
                return;
            };
            slot.state = state;
            slot.loaded = loaded;
            slot.has_more = has_more;
            slot.fetched = true;
            slot.note = None;
            slot.truncated += crate::results::count_truncated(&rows);
            (multi.selected, slot.store.clone())
        };
        self.note_entry_state(index, SlotState::Rows { loaded, has_more });
        if index == selected {
            // 选中语句的行模型就是网格当前持有的那个：直接 append。
            self.results.append_rows(rows, has_more, loaded);
            self.results.set_detail("");
            self.sync_sql_summary();
            if !has_more {
                eprintln!(
                    "[query] t=+{}ms 语句 {} 结果读完，共 {loaded} 行",
                    qa::elapsed_ms(),
                    index + 1
                );
                self.maybe_qa_export();
            }
            self.ensure_scroll_target();
        } else {
            store.append(rows);
        }
        self.set_state(self.page_state_for_result(self.results.state()), None);
        self.refresh_run_panels();
    }

    /// 某条语句触顶：与批次同口径，状态明确为 Limited（不是「查询失败」）。
    fn multi_limited(
        self: &Rc<Self>,
        index: u32,
        rows: Vec<RowView>,
        loaded: u64,
        failure: &QueryFailure,
        has_more: bool,
    ) {
        self.stop_unread_results(RunState::Limited, Some(&failure.message()));
        let (selected, store) = {
            let mut borrow = self.multi.borrow_mut();
            let Some(multi) = borrow.as_mut() else {
                return;
            };
            let Some(slot) = multi.slots.get_mut(index as usize) else {
                return;
            };
            slot.state = RunState::Limited;
            slot.loaded = loaded;
            slot.has_more = has_more;
            slot.fetched = true;
            slot.note = Some(failure.message());
            slot.truncated += crate::results::count_truncated(&rows);
            (multi.selected, slot.store.clone())
        };
        self.note_entry_state(index, SlotState::Rows { loaded, has_more });
        if index == selected {
            self.results.append_rows_only(rows, loaded);
            self.results.set_state(
                RunState::Limited,
                loaded,
                has_more,
                Some(&failure.message()),
            );
            self.sync_sql_summary();
            self.ensure_scroll_target();
            self.maybe_qa_export();
        } else {
            store.append(rows);
        }
        // #231：某条语句触顶是终态；条目由 update_entry 保持「N 行」口径。
        self.refresh_run_panels();
    }

    /// Mark only unread results. Completed sibling grids and their presentation remain intact.
    fn stop_unread_results(&self, state: RunState, note: Option<&str>) {
        let mut multi = self.multi.borrow_mut();
        if let Some(multi) = multi.as_mut() {
            for (index, slot) in multi.slots.iter_mut().enumerate() {
                if (slot.has_more || !slot.fetched)
                    && slot.state != RunState::Limited
                    && slot
                        .summary
                        .as_ref()
                        .is_some_and(|summary| summary.has_result_set)
                {
                    slot.state = state;
                    slot.note = note.map(str::to_owned);
                    if index == multi.selected as usize {
                        self.results
                            .set_state(state, slot.loaded, slot.has_more, note);
                    }
                }
            }
        } else if !matches!(
            self.results.state(),
            RunState::Complete | RunState::Empty | RunState::NoResultSet | RunState::Limited
        ) {
            self.results.set_state(
                state,
                self.results.row_count(),
                self.results.has_more_flag(),
                note,
            );
        }
    }

    pub(crate) fn show_read_failure(
        self: &Rc<Self>,
        index: u32,
        elapsed: std::time::Duration,
        failure: &QueryFailure,
    ) {
        self.fetch_in_flight.set(None);
        self.record_read_time(elapsed);
        let note = failure.message();
        if self.run_execution.get() == ExecutionStatus::Pending {
            self.run_execution.set(ExecutionStatus::Unconfirmed);
            self.cursor_open.set(true);
            self.touch_run_finish();
        }
        self.run_failure_note.replace(Some(note.clone()));
        self.stop_unread_results(RunState::Undelivered, None);
        if let Some(multi) = self.multi.borrow_mut().as_mut() {
            if let Some(slot) = multi.slots.get_mut(index as usize) {
                slot.state = RunState::Error;
                slot.note = Some(note.clone());
                if multi.selected == index {
                    self.results.set_state(
                        RunState::Error,
                        slot.loaded,
                        slot.has_more,
                        Some(&note),
                    );
                }
            }
        } else {
            self.results.set_state(
                RunState::Error,
                self.results.row_count(),
                self.results.has_more_flag(),
                Some(&note),
            );
        }
        self.set_state(PageState::Closing, Some(&note));
        self.refresh_run_panels();
        self.apply_default_tab(true);
    }

    pub(crate) fn prior_cursor_closed(&self) {
        self.cursor_open.set(false);
        self.stop_unread_results(RunState::Undelivered, None);
        self.prior_state.set(PageState::Complete);
    }

    pub(crate) fn cursor_closed(self: &Rc<Self>) {
        self.cursor_open.set(false);
        if self.awaiting_apply_release() {
            if self.state.get() == PageState::Closing {
                self.set_state(Self::page_state_for(self.results.state()), None);
            }
            self.send_frozen_apply();
            return;
        }
        if self.close_requested.replace(false) {
            self.hide_closed_results();
        } else if matches!(
            self.state.get(),
            PageState::Closing | PageState::CloseUnconfirmed | PageState::Cancelling
        ) {
            self.set_state(PageState::Error, None);
            self.refresh_run_panels();
        }
    }

    pub(crate) fn cursor_close_failed(self: &Rc<Self>, failure: &QueryFailure) {
        self.close_requested.set(false);
        let applying = self.pending_apply.borrow_mut().take().is_some();
        let note = failure.message();
        self.results.set_detail(&note);
        self.set_state(PageState::CloseUnconfirmed, None);
        self.refresh_run_panels();
        if applying {
            self.apply_feedback(l10n::t("tabs.query_apply_unconfirmed"));
        }
    }

    fn page_state_for_result(&self, state: RunState) -> PageState {
        if self.cursor_open.get() {
            PageState::Streaming
        } else {
            Self::page_state_for(state)
        }
    }

    fn page_state_for(state: RunState) -> PageState {
        match state {
            RunState::Loading | RunState::Streaming => PageState::Streaming,
            RunState::Error | RunState::Limited => PageState::Error,
            RunState::ExecuteUnconfirmed => PageState::ExecuteUnconfirmed,
            RunState::Cancelled => PageState::Cancelled,
            RunState::Disconnected => PageState::Disconnected,
            _ => PageState::Complete,
        }
    }

    // ---- 查询结果编辑（v0.2.5） -------------------------------------------

    /// 执行开始：上一轮的编辑态作废（新查询的结果可能根本不是同一张表）。
    fn reset_edit(&self) {
        self.edit_note.replace(None);
        self.edit_evidence.replace(EditEvidence::Unverified);
        self.pending_apply.replace(None);
        self.last_batch.replace(None);
        self.writing_insert.set(false);
        self.write_unconfirmed.set(false);
        self.results.clear_edit();
    }

    /// 接线：结果区行选中变化时刷新状态栏。
    pub fn set_on_selection_changed(&self, callback: Rc<dyn Fn()>) {
        self.results.set_on_selection_changed(callback);
    }

    fn install_edit_proof(&self, target: Option<QueryEditTarget>) {
        let proof = target.and_then(|target| {
            let run = self.snapshot.borrow().clone()?;
            let object = target.object?;
            if object.session_id != run.session_id
                || object.catalog.is_empty()
                || target.columns.len() != self.results.column_views().len()
                || target.primary_key.is_empty()
            {
                return None;
            }
            let keys = target
                .primary_key
                .iter()
                .map(|key| target.columns.iter().position(|column| column.name == *key))
                .collect::<Option<Vec<_>>>()?;
            let mut columns: Vec<_> = target.columns.iter().map(TableColumn::from_meta).collect();
            for (part, index) in keys.iter().copied().enumerate() {
                columns[index].primary_key_position = u32::try_from(part + 1).ok();
            }
            let edit = Rc::new(ResultEdit::build(
                object.clone(),
                columns,
                target.primary_key,
                self.results.row_store(),
            ));
            edit.set_delete_allowed(target.can_delete);
            Some((
                edit,
                EditEvidence::Verified {
                    object,
                    key_columns: keys,
                },
            ))
        });
        if let Some((edit, evidence)) = proof {
            eprintln!("[query] 结果可编辑");
            self.edit_evidence.replace(evidence);
            self.results.enable_edit(edit);
            self.sync_edit_guard();
        } else {
            self.edit_evidence.replace(EditEvidence::Unsupported);
            self.edit_note
                .replace(Some(l10n::t("tabs.query_edit_no_proof").to_owned()));
        }
        (self.callbacks.state_changed)();
    }

    pub(crate) fn selection_summary(&self) -> (crate::data_page::SelectionMode, usize) {
        self.results.selection_summary()
    }

    pub(crate) fn detail_mode(&self) -> bool {
        self.results.detail_mode()
    }

    pub(crate) fn detail_row_number(&self) -> Option<u64> {
        self.results.detail_row_number()
    }

    pub(crate) fn awaiting_apply_release(&self) -> bool {
        self.pending_apply.borrow().is_some()
    }

    pub(crate) fn write_busy(&self) -> bool {
        self.confirming_apply.get()
            || self.awaiting_apply_release()
            || self.last_batch.borrow().is_some()
    }

    fn sync_edit_guard(&self) {
        self.results.suspend_edits(
            !self.session_ready.get()
                || !self.result_session_live.get()
                || self.transaction_read_only.get()
                || self.write_busy()
                || self.write_unconfirmed.get()
                || matches!(*self.edit_evidence.borrow(), EditEvidence::Unsupported)
                || matches!(
                    self.state.get(),
                    PageState::Running
                        | PageState::CloseUnconfirmed
                        | PageState::CancelUnconfirmed
                        | PageState::Disconnected
                ),
        );
    }

    fn edit_block_reason(&self) -> String {
        if let Some(reason) = self.disconnect_reason.borrow().as_deref() {
            return reason.to_owned();
        }
        if !self.session_ready.get() {
            return l10n::t("tabs.query_unbound").to_owned();
        }
        if let Some(reason) = self.edit_note.borrow().as_deref() {
            return reason.to_owned();
        }
        if self.transaction_read_only.get() {
            return crate::table_data::ReadOnlyCause::ReadOnlyTransaction.description();
        }
        if self.write_unconfirmed.get() {
            return l10n::t("data_page.edit_result_unknown").to_owned();
        }
        if let Some(reason) = self.result_close_reason() {
            return reason.to_owned();
        }
        if self.query_id.borrow().is_some() && !self.result_session_live.get() {
            return l10n::t("tabs.query_edit_detached").to_owned();
        }
        l10n::t("tabs.query_row_ops_readonly").to_owned()
    }

    fn apply_feedback(&self, note: &str) {
        self.results.set_detail(note);
        self.sync_result_close();
        self.sync_execute_controls();
        self.sync_connection_gate();
        self.apply_catalog_gate();
        (self.callbacks.state_changed)();
    }

    fn request_apply(self: &Rc<Self>) {
        if self.results.edits_suspended()
            || self.results.owns_non_inline_input()
            || self.state.get() == PageState::Cancelling
            || !self.results.finish_inline_input()
        {
            return;
        }
        let (Some(edit), Some(access)) = (self.results.edit(), self.result_access(0)) else {
            return;
        };
        let EditEvidence::Verified { object, .. } = access.edit else {
            return;
        };
        if !access.session_valid || object != edit.object {
            return;
        }
        let (batch, insert) = match edit.batch() {
            Ok(batch) => batch,
            Err(reason) => {
                self.apply_feedback(&reason);
                return;
            }
        };
        if batch.is_empty() && insert.is_none() {
            return;
        }
        let risk = edit.risk();
        let needs_stop = access.cursor_open && self.state.get() == PageState::Streaming;
        let mut options = SubmitOptions::changes(true);
        options.inserts.extend(insert);
        options
            .source_query_id
            .clone_from(&access.identity.query_id);
        let frozen = FrozenApply {
            identity: access.identity,
            object,
            batch,
            options,
        };
        if !needs_stop && !risk.needs_confirmation() {
            self.confirm_apply(frozen);
            return;
        }
        let mut body = risk.summary();
        if needs_stop {
            body = format!("{}\n{body}", l10n::t("tabs.query_apply_stop_body"));
        }
        if !frozen.options.inserts.is_empty() && !frozen.batch.is_empty() {
            body.push('\n');
            body.push_str(l10n::t("tabs.query_apply_mixed"));
        }
        let dialog = adw::AlertDialog::new(Some(l10n::t("tabs.query_apply_confirm")), Some(&body));
        dialog.add_response("cancel", l10n::t("tabs.close_btn_cancel"));
        dialog.add_response("apply", l10n::t("tabs.query_apply_confirm"));
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let page = Rc::downgrade(self);
        let frozen = RefCell::new(Some(frozen));
        self.confirming_apply.set(true);
        self.sync_edit_guard();
        dialog.connect_response(None, move |_, response| {
            if let Some(page) = page.upgrade() {
                page.confirming_apply.set(false);
                page.sync_edit_guard();
                if response == "apply"
                    && let Some(frozen) = frozen.borrow_mut().take()
                {
                    page.confirm_apply(frozen);
                }
                (page.callbacks.state_changed)();
            }
        });
        dialog.present(Some(&self.root));
    }

    fn confirm_apply(self: &Rc<Self>, frozen: FrozenApply) {
        self.pending_apply.replace(Some(frozen));
        self.sync_edit_guard();
        self.sync_execute_controls();
        // Freeze local writes and block new fetches. Let an already dispatched
        // batch settle before deciding whether a stop is needed.
        if self.fetch_in_flight.get().is_some() {
            return;
        }
        if !self.cursor_open.get() {
            self.send_frozen_apply();
        } else if self.state.get().enables_cancel() {
            self.stop_remaining();
        } else if !matches!(self.state.get(), PageState::Closing | PageState::Cancelling) {
            self.pending_apply.replace(None);
            self.sync_edit_guard();
            self.apply_feedback(l10n::t("tabs.query_apply_unconfirmed"));
        }
    }

    fn send_frozen_apply(&self) {
        if self.cursor_open.get() || self.fetch_in_flight.get().is_some() {
            return;
        }
        let Some(frozen) = self.pending_apply.borrow_mut().take() else {
            return;
        };
        let valid = !self.transaction_read_only.get()
            && self.session_ready.get()
            && self.result_access(0).is_some_and(|access| {
                access.session_valid
                    && access.identity.query_id == frozen.identity.query_id
                    && access.identity.statement_index == frozen.identity.statement_index
                    && access.identity.result_ordinal == frozen.identity.result_ordinal
                    && Arc::ptr_eq(&access.identity.run, &frozen.identity.run)
                    && self.owns_run(access.identity.run.ordinal)
                    && matches!(access.edit, EditEvidence::Verified { object, .. } if object == frozen.object)
            });
        if !valid {
            self.sync_edit_guard();
            self.apply_feedback(l10n::t("tabs.query_apply_unconfirmed"));
            return;
        }
        let inserting = !frozen.options.inserts.is_empty();
        self.writing_insert.set(inserting);
        let batch = if inserting {
            self.last_batch.replace(Some(frozen.batch));
            ChangeBatch::default()
        } else {
            self.last_batch.replace(Some(frozen.batch.clone()));
            frozen.batch
        };
        self.sync_edit_guard();
        self.dispatch_frozen_write(frozen.object, batch, frozen.options);
        self.sync_result_close();
        self.sync_execute_controls();
        (self.callbacks.state_changed)();
    }

    fn dispatch_frozen_write(&self, object: ObjectRef, batch: ChangeBatch, options: SubmitOptions) {
        if !(self.callbacks.apply_changes)(object, batch, options) {
            self.last_batch.replace(None);
            self.writing_insert.set(false);
            self.sync_edit_guard();
            self.apply_feedback(l10n::t("tabs.query_apply_unconfirmed"));
        }
    }

    /// Borrow shared storage for a specific result. Consumers must revalidate identity
    /// and evidence before writes; the current product edit guard remains independent.
    #[allow(
        dead_code,
        reason = "S23 uses read-only access while preparing incrementally edited rows"
    )]
    pub(crate) fn result_access(&self, result_ordinal: usize) -> Option<ResultAccess> {
        let run = self.snapshot.borrow().clone()?;
        let query_id = self.query_id.borrow().clone()?;
        let multi = self.multi.borrow();
        let (index, store, mut read, edit) = if let Some(multi) = multi.as_ref() {
            let index = *multi.result_sets.get(result_ordinal)?;
            let slot = multi.slots.get(index as usize)?;
            (
                index,
                slot.store.clone(),
                ResultReadState::from_grid(slot.state, slot.has_more),
                EditEvidence::Unsupported,
            )
        } else {
            if result_ordinal != 0 || self.results.column_views().is_empty() {
                return None;
            }
            (
                0,
                self.results.row_store(),
                ResultReadState::from_grid(self.results.state(), self.results.has_more_flag()),
                self.edit_evidence.borrow().clone(),
            )
        };
        if self.fetch_in_flight.get() == Some(index) {
            read = ResultReadState::Fetching;
        }
        if !self.result_session_live.get() {
            read = ResultReadState::Invalidated;
        }
        Some(ResultAccess::new(
            ResultIdentity {
                run,
                query_id,
                statement_index: index,
                result_ordinal,
            },
            read,
            edit,
            self.cursor_open.get(),
            self.result_session_live.get(),
            store,
        ))
    }

    /// Settle only the frozen batch for this result.
    pub fn on_table_event(self: &Rc<Self>, event: TableEvent) {
        match event {
            TableEvent::Applied(report) => self.on_applied(&report),
            TableEvent::Inserted(report) => self.on_inserted(&report),
            TableEvent::Failed(failure) if self.last_batch.borrow().is_some() => {
                self.last_batch.replace(None);
                self.writing_insert.set(false);
                self.write_unconfirmed
                    .set(failure.transaction_outcome_unconfirmed());
                if matches!(
                    failure,
                    crate::backend::table::TableFailure::ReadOnly { .. }
                ) {
                    self.transaction_read_only.set(true);
                    self.edit_note.replace(Some(failure.message()));
                }
                self.sync_edit_guard();
                let message = if self.write_unconfirmed.get() {
                    format!(
                        "{}\n{}",
                        l10n::t("tabs.query_edit_pending_unknown"),
                        failure.message()
                    )
                } else {
                    failure.message()
                };
                self.apply_feedback(&message);
            }
            TableEvent::Transaction(snapshot) => {
                let was_open = self.transaction_open.get();
                self.set_transaction_open(snapshot.transaction_id.is_some());
                self.transaction_read_only.set(
                    snapshot.read_only
                        || snapshot.state == crate::proto::services::v1::TransactionState::Failed
                        || (was_open && !self.transaction_open.get()),
                );
                self.sync_edit_guard();
            }
            _ => {}
        }
    }

    fn on_applied(&self, report: &ApplyReport) {
        let Some(batch) = self.last_batch.borrow_mut().take() else {
            return;
        };
        let Some(edit) = self.results.edit() else {
            return;
        };
        let touched = edit.dirty_indices();
        let failures = if report.cancelled {
            Vec::new()
        } else {
            edit.apply_results(&batch, &report.results)
        };
        self.results.after_batch(&touched);
        self.sync_edit_guard();
        if report.cancelled {
            self.apply_feedback(l10n::t("tabs.query_apply_rolled_back"));
            return;
        }
        let note = l10n::tf(
            "tabs.query_apply_report",
            &[
                ("rows", report.total_rows_affected.to_string()),
                ("left", edit.pending().to_string()),
            ],
        );
        let mut message = if self.transaction_open.get() {
            format!(
                "{note}
{}",
                l10n::t("tabs.query_apply_in_transaction")
            )
        } else {
            note
        };
        if let Some(failure) = failures.first() {
            message.push_str(&format!(
                "
{}",
                failure.message
            ));
        }
        self.apply_feedback(&message);
    }

    fn on_inserted(&self, report: &InsertReport) {
        if !self.writing_insert.replace(false) {
            return;
        }
        let Some(batch) = self.last_batch.borrow_mut().take() else {
            return;
        };
        let Some(edit) = self.results.edit() else {
            return;
        };
        if !report.committed() || report.inserted_rows != 1 {
            self.sync_edit_guard();
            let failures = report.failures();
            self.apply_feedback(
                failures
                    .first()
                    .map_or(l10n::t("tabs.query_insert_rolled_back"), |failure| {
                        failure.message.as_str()
                    }),
            );
            return;
        }
        edit.settle_insert();
        self.results.remove_insert_row();
        if !batch.is_empty() {
            let mut options = SubmitOptions::changes(true);
            options.source_query_id = self.query_id.borrow().clone().unwrap_or_default();
            self.last_batch.replace(Some(batch.clone()));
            self.dispatch_frozen_write(edit.object.clone(), batch, options);
        }
        self.sync_edit_guard();
        self.apply_feedback(l10n::t(if self.transaction_open.get() {
            "tabs.query_apply_in_transaction"
        } else {
            "tabs.query_inserted_local"
        }));
    }

    /// QA：把结果网格横向滚到 `px`（用于验证「重绘后回到首列」）。
    pub fn qa_hscroll(&self, px: f64) {
        self.results.qa_set_hscroll(px);
    }

    /// QA：按列名改一格（与双击编辑器同一条路径）。
    pub fn qa_edit_named(&self, row: usize, column: &str, text: &str) -> Result<(), String> {
        if self.results.edits_suspended() {
            return Err("本标签目前不可编辑".to_owned());
        }
        let edit = self
            .results
            .edit()
            .ok_or_else(|| "结果不可编辑".to_owned())?;
        let index = edit
            .columns
            .iter()
            .position(|meta| meta.name == column)
            .ok_or_else(|| format!("结果里没有列 {column}"))?;
        edit.set_text(row, index, text)?;
        self.results.after_edit(row);
        // 与双击编辑器同一条提示路径（QA 也必须走到状态栏重算，否则验不出真行为）。
        self.results.notify_state_changed();
        Ok(())
    }

    /// QA：给新行草稿填一格（与双击新行单元格同一条路径）。
    pub fn qa_insert_value(&self, column: &str, text: &str) -> Result<(), String> {
        if self.results.edits_suspended() {
            return Err("本标签目前不可编辑".to_owned());
        }
        let edit = self
            .results
            .edit()
            .ok_or_else(|| "结果不可编辑".to_owned())?;
        let index = edit
            .columns
            .iter()
            .position(|meta| meta.name == column)
            .ok_or_else(|| format!("结果里没有列 {column}"))?;
        edit.set_insert_text(index, text)?;
        if let Some(row) = self.results.insert_row_index() {
            self.results.after_edit(row);
        }
        self.results.notify_state_changed();
        Ok(())
    }

    /// QA：标删一行（与「删除行」同一个入口）。
    pub fn qa_delete_row(&self, row: usize) -> Result<(), String> {
        if self.results.edits_suspended() {
            return Err("本标签目前不可编辑".to_owned());
        }
        let edit = self
            .results
            .edit()
            .ok_or_else(|| "结果不可编辑".to_owned())?;
        edit.delete(&[row])?;
        self.results.after_edit(row);
        self.results.notify_state_changed();
        Ok(())
    }

    /// 当前查询页是否已进入失连态。
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.state.get() == PageState::Disconnected
    }

    /// 状态栏行操作可用性（查询标签：只有可编辑结果才亮）。
    #[must_use]
    pub fn row_ops(&self) -> RowOpsState {
        let mut ops = RowOpsState {
            add: false,
            delete: false,
            delete_needs_refresh: false,
            apply: false,
            undo: false,
            discard: false,
            refresh: false,
            cancel: false,
            begin_txn: false,
            commit_txn: false,
            rollback_txn: false,
            detail: false,
            reason: None,
        };
        ops.detail = self.results.detail_available();
        ops.discard = !self.write_busy()
            && (self.results.dirty_rows() > 0 || self.results.owns_local_editor());
        if !self.session_ready.get() {
            ops.reason = Some(self.edit_block_reason());
            return ops;
        }
        // 刷新与编辑无关：只要有执行过的语句就能重跑（用户反馈「刷新按钮没用」）。
        ops.refresh = !self.results.statement().trim().is_empty() && self.can_execute();
        // 状态栏、Stop 和 Esc 共用同一取消入口。
        ops.cancel = self.state.get().enables_cancel() && !self.awaiting_apply_release();
        let Some(edit) = self.results.edit() else {
            ops.reason = Some(self.edit_block_reason());
            return ops;
        };
        let dirty = edit.dirty_rows();
        let can_mutate = !self.results.edits_suspended() && !self.results.owns_transient_input();
        ops.add = can_mutate && edit.can_insert();
        ops.delete = can_mutate && self.results.delete_available();
        ops.apply = !self.results.edits_suspended()
            && !self.results.owns_non_inline_input()
            && self.state.get() != PageState::Cancelling
            && (dirty > 0 || self.results.has_inline_input());
        ops.undo = can_mutate && self.results.has_undo();
        if self.results.edits_suspended() {
            ops.reason = Some(self.edit_block_reason());
        } else if !ops.any() {
            ops.reason = Some(if edit.has_insert() {
                l10n::t("tabs.query_row_ops_empty_insert").to_owned()
            } else {
                l10n::t("tabs.query_row_ops_select").to_owned()
            });
        }
        ops
    }

    /// 行操作入口（查询标签）。
    pub fn perform_row_op(self: &Rc<Self>, op: RowOp) {
        let state = self.row_ops();
        let enabled = match op {
            RowOp::Add => state.add,
            RowOp::Delete => state.delete,
            RowOp::Apply => state.apply,
            RowOp::Discard => state.discard,
            RowOp::Refresh => state.refresh,
            RowOp::Cancel => state.cancel,
            RowOp::Undo => state.undo,
            RowOp::ToggleDetail => state.detail,
        };
        if !enabled {
            if matches!(op, RowOp::Add | RowOp::Delete | RowOp::Apply)
                && (self.results.edits_suspended() || self.results.edit().is_none())
            {
                self.apply_feedback(&self.edit_block_reason());
            }
            return;
        }
        match op {
            RowOp::Add => match self.results.begin_insert_row() {
                Ok(_) => {
                    self.results.reload_from_draft();
                    let note = l10n::t("tabs.query_insert_note").to_owned();
                    self.apply_feedback(&note);
                    (self.callbacks.state_changed)();
                }
                Err(reason) => {
                    eprintln!("[query] 新增行未开始：{reason}");
                    self.apply_feedback(&reason);
                }
            },
            RowOp::Delete => {
                let Some(edit) = self.results.edit() else {
                    return;
                };
                let rows = self.results.selected_rows();
                match edit.delete(&rows) {
                    Ok(count) => {
                        self.results.reload_from_draft();
                        let note = l10n::tf_n(
                            "tabs.query_deleted_marked",
                            i64::try_from(count).unwrap_or(i64::MAX),
                            &[("count", count.to_string())],
                        );
                        eprintln!("[query] {note}");
                        self.apply_feedback(&note);
                        (self.callbacks.state_changed)();
                    }
                    Err(reason) => {
                        eprintln!("[query] 标记删除失败：{reason}");
                        self.apply_feedback(&reason);
                    }
                }
            }
            RowOp::Apply => self.request_apply(),
            RowOp::Discard => self.confirm_discard(),
            RowOp::Refresh => {
                self.refresh_snapshot();
            }
            RowOp::Cancel => {
                // 状态栏动作和工具栏 Stop 走同一轮次的取消保护。
                self.request_cancel();
            }
            RowOp::Undo => self.results.undo_local(),
            RowOp::ToggleDetail => self.results.toggle_detail(),
        }
    }

    fn confirm_discard(self: &Rc<Self>) {
        let Some(edit) = self.results.edit() else {
            return;
        };
        let edit = Rc::downgrade(&edit);
        let page = Rc::downgrade(self);
        crate::data_page::confirm_discard_all(
            &self.root,
            l10n::t("tabs.query_discard_body"),
            move || {
                let (Some(page), Some(edit)) = (page.upgrade(), edit.upgrade()) else {
                    return;
                };
                if page.write_busy()
                    || !page.root.is_mapped()
                    || !page
                        .results
                        .edit()
                        .is_some_and(|current| Rc::ptr_eq(&current, &edit))
                {
                    return;
                }
                let touched = edit.dirty_indices();
                page.results.clear_grid_transients();
                edit.discard();
                page.results.remove_insert_row();
                page.results.after_batch(&touched);
                page.apply_feedback(l10n::t("data_page.discard_all"));
            },
        );
    }

    fn refresh_snapshot(self: &Rc<Self>) {
        let Some(snapshot) = self.snapshot.borrow().clone() else {
            return;
        };
        if !self.check_execute_guard() {
            return;
        }
        let run = move |page: &Rc<Self>| {
            page.submit_run(
                RunInput::Exact {
                    sql: snapshot.sql.clone(),
                    range: snapshot.range.clone(),
                },
                Some(&snapshot),
            );
        };
        if matches!(&*self.edit_evidence.borrow(), EditEvidence::Verified { .. }) {
            run(self);
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(l10n::t("tabs.query_refresh_confirm_title")),
            Some(l10n::t("tabs.query_refresh_confirm_body")),
        );
        dialog.add_response("cancel", l10n::t("tabs.close_btn_cancel"));
        dialog.add_response("run", l10n::t("tabs.query_refresh_confirm_title"));
        dialog.set_response_appearance("run", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let page = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "run"
                && let Some(page) = page.upgrade()
            {
                run(&page);
            }
        });
        dialog.present(Some(&self.root));
    }

    fn set_state(self: &Rc<Self>, state: PageState, _note: Option<&str>) {
        if self.state.get() == PageState::Cancelling && state == PageState::Streaming {
            self.results.set_state(
                RunState::Cancelling,
                self.results.row_count(),
                self.results.has_more_flag(),
                None,
            );
            return;
        }
        self.state.set(state);
        self.sync_edit_guard();
        self.results
            .set_result_switching_enabled(self.can_switch_result_set());
        self.sync_execute_controls();
        self.sync_result_close();
        self.sync_layout_controls();
        self.apply_catalog_gate();
        self.sync_connection_gate();
        // 状态一变（尤其是 Idle → Running）就要让状态栏重算：行 1 的「取消」按在途状态
        // 给值，晚一拍才刷新会让用户在长查询期间看到一枚点不动的取消。
        (self.callbacks.state_changed)();
    }

    fn result_close_reason(&self) -> Option<&'static str> {
        if self.write_busy() {
            return Some(l10n::t("tabs.query_apply_busy"));
        }
        match self.state.get() {
            PageState::Cancelling => Some(l10n::t("tabs.query_close_tip_cancelling")),
            PageState::ExecuteUnconfirmed => Some(l10n::t("tabs.query_state_execute_unconfirmed")),
            PageState::CancelUnconfirmed => {
                Some(l10n::t("tabs.query_close_tip_cancel_unconfirmed"))
            }
            PageState::Closing => Some(l10n::t("tabs.results_read_closing")),
            PageState::Running => Some(l10n::t("tabs.query_close_tip_running")),
            PageState::Streaming
                if self.fetch_in_flight.get().is_some()
                    || self.results.state() == RunState::Streaming =>
            {
                Some(l10n::t("tabs.query_close_tip_running"))
            }
            _ => None,
        }
    }

    fn sync_result_close(&self) {
        let close = self.results.close_button();
        let reason = self.result_close_reason();
        close.set_sensitive(reason.is_none());
        close.set_tooltip_text(Some(
            reason.unwrap_or_else(|| l10n::t("tabs.results_close_tip")),
        ));
        if let Some(reason) = reason {
            close.update_property(&[gtk::accessible::Property::Description(reason)]);
        } else {
            close.reset_property(gtk::AccessibleProperty::Description);
        }
    }

    fn set_layout_mode(&self, mode: LayoutMode) {
        if mode == LayoutMode::Results && !self.results_available.get() {
            return;
        }
        if self.layout_mode.replace(mode) != mode {
            self.apply_workspace_layout();
        }
        self.focus_workspace();
    }

    fn focus_workspace(&self) {
        if !self.root.is_mapped() {
            return;
        }
        if self.layout_mode.get() == LayoutMode::Results {
            if !self.results.focus_workspace() {
                self.toolbar.layout_button().grab_focus();
            }
        } else {
            self.focus_editor();
        }
    }

    /// A run makes results available immediately while preserving the selected focus mode.
    fn show_results(&self) {
        if !self.results_available.replace(true) {
            self.apply_workspace_layout();
            eprintln!("[query] 结果区可用");
        }
    }

    fn apply_workspace_layout(&self) {
        let mode = self.layout_mode.get();
        let show_results = self.results_available.get() && mode != LayoutMode::Editor;
        self.results.set_workspace_visible(show_results);
        self.results.widget().set_visible(show_results);
        self.editor
            .widget()
            .set_visible(mode != LayoutMode::Results);
        self.split.layout_changed();
        self.sync_layout_controls();
    }

    fn sync_layout_controls(&self) {
        let available = self.results_available.get();
        let mode = self.layout_mode.get();
        let status = (available && mode == LayoutMode::Editor).then(|| {
            l10n::t(if self.state.get().is_active() {
                "tabs.query_layout_running"
            } else {
                "tabs.query_layout_results_ready"
            })
        });
        self.toolbar.sync_layout(mode, available, status);
    }

    /// Read-only acceptance telemetry from the current product widgets and models.
    pub(crate) fn qa_editor_probe(&self) -> String {
        qa::sql_editor::describe(&self.editor)
    }

    /// Read-only acceptance telemetry from the current product widgets and models.
    pub(crate) fn qa_layout_probe(&self) -> String {
        let mode = match self.layout_mode.get() {
            LayoutMode::Split => "split",
            LayoutMode::Editor => "editor",
            LayoutMode::Results => "results",
        };
        let focus = self.root.root().and_then(|root| root.focus());
        let within = |widget: &gtk::Widget| {
            focus
                .as_ref()
                .is_some_and(|current| current == widget || current.is_ancestor(widget))
        };
        let focused = if self.split.has_focus() {
            "splitter"
        } else if within(self.editor.view().upcast_ref()) {
            "editor"
        } else if within(self.results.widget().upcast_ref()) {
            "results"
        } else if within(self.toolbar.layout_button().upcast_ref()) {
            "layout"
        } else {
            "other"
        };
        let buffer = self.editor.buffer();
        let caret = buffer.cursor_position();
        let (start, end) = buffer
            .selection_bounds()
            .map_or((caret, caret), |(start, end)| {
                (start.offset(), end.offset())
            });
        let scroll = self.editor.scroll().vadjustment();
        format!(
            "mode={mode} available={} focused={focused} width={} height={} selection_start={start} selection_end={end} caret={caret} editor_scroll={} editor_page={} editor_upper={} editor_status_h={} {} {} {} {}",
            u8::from(self.results_available.get()),
            self.root.width(),
            self.root.height(),
            scroll.value(),
            scroll.page_size(),
            scroll.upper(),
            self.editor.status_height(),
            self.split.qa_probe(),
            self.results.qa_layout_state(),
            self.toolbar.qa_dimensions(),
            self.editor.qa_panel_dimensions()
        )
    }

    /// QA 钩子：关闭结果区的丢弃确认自动应答（与数据页同一口径，只在 QA
    /// 参数下启用，不是产品路径的后门）。
    pub fn set_qa_auto_confirm(&self, enabled: bool) {
        self.qa_auto_confirm.set(enabled);
    }

    /// 密度档切换后重新计算列宽和原生分栏的有效分配。
    pub fn reapply_metrics(&self) {
        self.toolbar.reapply_metrics(self.layout_mode.get());
        self.editor.reapply_metrics();
        self.results
            .set_workspace_visible(self.results.widget().is_visible());
        self.results.reapply_toolbar_metrics();
        self.results.reapply_column_widths();
        self.split.layout_changed();
    }

    /// 结果区关闭按钮：执行中按钮置灰、这里也直接返回；有脏行先弹丢弃确认
    /// （与数据页 AlertDialog 同一口径：cancel/discard + destructive + 默认
    /// cancel + 只接受第一次 response），确认后才真正关闭。
    fn request_close_results(self: &Rc<Self>) {
        if !self.results_available.get() || self.result_close_reason().is_some() {
            return;
        }
        let dirty = self.results.dirty_rows();
        if dirty == 0 {
            self.do_close_results();
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(l10n::t("tabs.query_dlg_discard_title")),
            Some(&l10n::tf_n(
                "tabs.query_dlg_discard_body",
                i64::try_from(dirty).unwrap_or(i64::MAX),
                &[("dirty", dirty.to_string())],
            )),
        );
        dialog.add_response("cancel", l10n::t("tabs.close_btn_cancel"));
        dialog.add_response("discard", l10n::t("tabs.query_dlg_discard_btn"));
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        {
            let page = Rc::clone(self);
            // 只接受第一次 response（与数据页 confirm_batch 同一口径）。
            let handled = Rc::new(Cell::new(false));
            dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
                if handled.replace(true) {
                    return;
                }
                if response == "discard" {
                    eprintln!("[query] 关闭结果区：用户确认丢弃 {dirty} 行脏行");
                    page.do_close_results();
                } else {
                    eprintln!("[query] 关闭结果区：用户取消，结果区保留");
                }
            });
        }
        if self.qa_auto_confirm.get() {
            // 无人值守：仍然操作同一个对话框（自动点「放弃更改」），不绕过确认语义。
            let dialog_for_qa = dialog.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                eprintln!("[qa] 自动确认结果区丢弃对话框（无人值守）");
                crate::data_page::respond_dialog(&dialog_for_qa, "discard");
            });
        }
        dialog.present(Some(&self.root));
    }

    /// 真正关闭结果区：释放游标（Close RPC）→ 清 query_id → 重置编辑态 →
    /// 重置结果区 → 隐藏并让编辑器占满。编辑器里的 SQL 文本保留。
    fn do_close_results(self: &Rc<Self>) {
        if !self.results_available.get() || self.result_close_reason().is_some() {
            return;
        }
        if self.cursor_open.get() {
            self.close_requested.set(true);
            self.set_state(PageState::Closing, None);
            self.close_query();
            self.refresh_run_panels();
            return;
        }
        self.hide_closed_results();
    }

    fn hide_closed_results(self: &Rc<Self>) {
        self.query_id.replace(None);
        self.multi.replace(None);
        self.reset_edit();
        self.results.reset();
        self.results_available.set(false);
        if self.layout_mode.get() == LayoutMode::Results {
            self.layout_mode.set(LayoutMode::Split);
        }
        self.apply_workspace_layout();
        self.focus_workspace();
        // 断连后保持 Disconnected（不能把执行按钮误恢复成可用）。
        if !matches!(self.state.get(), PageState::Disconnected) {
            self.set_state(PageState::Idle, None);
        }
        eprintln!("[query] 结果区已关闭：游标已结算，编辑器占满整页");
    }

    /// A replacement session cannot edit or fetch from the previous session's results.
    pub fn release_results_session(&self) {
        self.close_query();
        self.cursor_open.set(false);
        self.fetch_in_flight.set(None);
        self.result_session_live.set(false);
        self.reset_edit();
        self.set_transaction_open(false);
        let state = self.results.state();
        self.results
            .set_state(state, self.results.row_count(), false, None);
        if let Some(multi) = self.multi.borrow_mut().as_mut() {
            for slot in &mut multi.slots {
                if slot.has_more || !slot.fetched {
                    slot.state = RunState::Disconnected;
                }
            }
        }
    }

    pub fn has_pending_result_edits(&self) -> bool {
        self.write_busy()
            || self.results.owns_transient_input()
            || self
                .results
                .edit()
                .is_some_and(|edit| edit.pending() > 0 || edit.has_insert())
    }

    pub(crate) fn completion_schema_epoch(&self) -> u64 {
        self.completion_schema_epoch.get()
    }

    pub(crate) fn invalidate_completion_schema(&self) {
        use sourceview5::prelude::ViewExt;
        self.completion_schema_epoch
            .set(self.completion_schema_epoch.get().wrapping_add(1));
        self.completion_view().completion().hide();
    }

    pub(crate) fn bind_completion_invalidation(
        &self,
        invalidate: impl Fn(&crate::tabs::structure::Change) -> bool + 'static,
    ) {
        self.completion_invalidation
            .replace(Some(Box::new(invalidate)));
    }

    pub(crate) fn invalidate_completion_scope(&self, change: &crate::tabs::structure::Change) {
        if self
            .completion_invalidation
            .borrow()
            .as_ref()
            .is_some_and(|invalidate| invalidate(change))
        {
            self.invalidate_completion_schema();
        }
    }

    pub(crate) fn structure_run(&self, ordinal: u64) -> Option<Arc<ExecutionSnapshot>> {
        self.snapshot
            .borrow()
            .as_ref()
            .filter(|run| run.ordinal == ordinal)
            .cloned()
    }

    pub(crate) fn invalidate_result_structure(&self) {
        self.edit_evidence.replace(EditEvidence::Unsupported);
        self.pending_apply.take();
        let reason = l10n::t("data_page.structure_stale");
        self.edit_note.replace(Some(reason.to_owned()));
        self.sync_edit_guard();
        self.apply_feedback(reason);
    }

    pub(crate) fn schema_edit_target(&self) -> Option<ObjectRef> {
        self.results.edit().map(|edit| edit.object.clone())
    }

    /// Identify the original editable result while its disconnected draft is retained.
    pub(crate) fn disconnected_edit_query_id(&self) -> Option<String> {
        if self.is_disconnected() && self.results.edit().is_some() {
            return self.query_id.borrow().clone();
        }
        None
    }

    pub(crate) fn schema_has_cursor(&self) -> bool {
        self.cursor_open.get() || self.has_active_query()
    }

    /// 页面离开时释放游标（调用方随后丢弃页面）。
    pub fn close_query(&self) {
        if self.cursor_open.get() {
            (self.callbacks.close)();
        }
    }
}

/// 库选择器要用的接线（`tabs.query.database_picker`）。
///
/// 选择器自己不知道会话、也不发 RPC：选中交给 tabs 去发 `SetSessionContext`，
/// 列表交给它按连接缓存。这样「谁拥有会话」只有一处（tabs.rs），选择器只管显示。
pub struct CatalogPickerCallbacks {
    /// 用户选了一个真实库名（占位项不会走到这里）。
    pub select: Rc<dyn Fn(&str)>,
    /// 需要可见库列表（首次需要时取一次，缓存由 tabs 侧持有）。
    pub request: Rc<dyn Fn()>,
}

/// 用户在一次选中里表达的是什么。
#[derive(Debug, Clone)]
enum PickerAction {
    /// 选中了一个具体库：交给 tabs 发 `SetSessionContext`。
    Choose(String),
    /// 选中了占位项（没有默认库 / 取不到库列表）：会话不动，只把显示回写真值。
    KeepCurrent,
}

/// 两枚选择器都**不带可见文字**（改动确认单 #7）：`None` 是唯一的取值，构造时据此
/// 决定要不要加一行 caption——没有第二处可以偷偷把「库」/「连接」写回界面。
const CATALOG_PICKER_CAPTION: Option<&str> = None;

/// 库选择器的可访问名：没有可见文字时，读屏与自动化靠它指认这枚控件。
const CATALOG_PICKER_A11Y: &str = "当前库";

/// 查询标签动作行左端的库选择器（原生 `GtkDropDown`）。
///
/// 三件事必须同时成立才是「如实显示」：
///
/// 1. 显示 = **服务端真值**（`GetSessionContext`），没有默认库时显示「未指定库」；
/// 2. 驱动没声明 `session_catalog_switch` 时整枚不渲染（能力级不可用，不留灰块）；
/// 3. 会话未就绪 / 事务打开时可见但禁用，tooltip 说明原因。
///
/// 可见文字不出现（`库` / `Schema` 这类层名只在 tooltip 与可访问名里），标签用可访问名
/// [`CATALOG_PICKER_A11Y`]。
pub struct CatalogPicker {
    root: gtk::Box,
    dropdown: gtk::DropDown,
    /// 模型里的真实库名（不含第 0 项占位）。
    items: RefCell<Vec<String>>,
    /// 第 0 项的文字：平时是「未指定库」，取不到列表时是那一行说明。
    placeholder: RefCell<String>,
    /// 程序改选中（回写真值）时不把变化当成用户意图。
    updating: Cell<bool>,
    /// 最近一次真值（回写与日志用）。
    truth: RefCell<Option<String>>,
    /// 层名（「库」/「Schema」）：只进 tooltip，不做可见文字。
    layer: Cell<CatalogKind>,
    /// 正在等确认的库：同一次切换在途时，重复的 `selected` 通知不再重复发 RPC
    /// （GTK 换模型与换选中会各发一次通知）。
    pending: RefCell<Option<String>>,
    callbacks: CatalogPickerCallbacks,
}

impl CatalogPicker {
    /// 组装（默认隐藏：渲染与否由能力位决定，见 [`CatalogPicker::set_capability`]）。
    pub fn new(callbacks: CatalogPickerCallbacks) -> Rc<Self> {
        let placeholder = l10n::t("tabs.picker_catalog_unspecified");
        let dropdown = gtk::DropDown::from_strings(&[placeholder]);
        use_compact_dropdown(&dropdown);
        // 可访问名（a11y.name = 「当前库」）：读屏与自动化都靠它指认这枚控件。
        dropdown.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.picker_catalog_a11y",
        ))]);
        dropdown.set_tooltip_text(Some(l10n::t("tabs.picker_catalog_tip")));

        let root = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
        root.set_valign(gtk::Align::Center);
        root.set_visible(false);
        // 没有可见文字（改动确认单 #7）：可见部分只有下拉框本身。
        if let Some(text) = CATALOG_PICKER_CAPTION {
            let caption = gtk::Label::new(Some(text));
            caption.add_css_class("dim-label");
            caption.add_css_class("caption");
            root.append(&caption);
        }
        root.append(&dropdown);
        let picker = Rc::new(Self {
            root,
            dropdown,
            items: RefCell::new(Vec::new()),
            placeholder: RefCell::new(placeholder.to_owned()),
            updating: Cell::new(false),
            truth: RefCell::new(None),
            layer: Cell::new(CatalogKind::Unknown),
            pending: RefCell::new(None),
            callbacks,
        });
        {
            let weak = Rc::downgrade(&picker);
            picker.dropdown.connect_selected_notify(move |_| {
                let Some(picker) = weak.upgrade() else {
                    return;
                };
                if picker.updating.get() {
                    return;
                }
                match picker.take_selection() {
                    Some(PickerAction::Choose(name)) => (picker.callbacks.select)(&name),
                    Some(PickerAction::KeepCurrent) => {
                        // 推迟一拍再回写真值并补一次列表请求：在 `selected` 信号里同步换
                        // 模型会让 GTK 重入（表现为下拉框自己打开 / 断言失败）。
                        let weak_restore = Rc::downgrade(&picker);
                        glib::idle_add_local_once(move || {
                            let Some(picker) = weak_restore.upgrade() else {
                                return;
                            };
                            picker.restore();
                            (picker.callbacks.request)();
                        });
                    }
                    None => {}
                }
            });
        }
        picker
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 当前显示的文字（日志与断言读它，不读状态变量）。
    #[must_use]
    pub fn display_text(&self) -> String {
        let selected = self.dropdown.selected();
        if selected == 0 {
            return self.placeholder.borrow().clone();
        }
        usize::try_from(selected)
            .ok()
            .and_then(|index| self.items.borrow().get(index - 1).cloned())
            .unwrap_or_else(|| self.placeholder.borrow().clone())
    }

    /// 层名（「库」/「Schema」）——由 `catalog_kind` 决定，不按驱动名硬编码。
    ///
    /// 只影响 tooltip 的措辞：界面上的可见文字已经没有了（改动确认单 #7）。
    pub fn set_layer(&self, kind: CatalogKind) {
        self.layer.set(kind);
    }

    /// 能力级可见性：驱动没声明 `session_catalog_switch` 时**整枚不渲染**。
    pub fn set_capability(&self, switchable: bool) {
        self.root.set_visible(switchable);
    }

    /// 写服务端真值并刷新显示；真值不在已取到的列表里时补进去，不编造其它条目。
    pub fn set_truth(&self, truth: Option<&str>) {
        // 切库的往返回来了（成功）：清掉在途标记。
        self.pending.replace(None);
        self.truth.replace(truth.map(ToOwned::to_owned));
        if let Some(truth) = truth
            && !self.items.borrow().iter().any(|item| item == truth)
        {
            self.items.borrow_mut().push(truth.to_owned());
        }
        self.rebuild();
    }

    /// 换上可见库列表（按连接缓存的那份）。列表为空时不算失败：显示「未指定库」即可。
    pub fn set_items(&self, items: &[String]) {
        self.items.replace(items.to_vec());
        self.placeholder
            .replace(l10n::t("tabs.picker_catalog_unspecified").to_owned());
        self.rebuild();
    }

    /// 取不到库列表：**不编造条目**，浮层里只留一行说明，按钮文字仍是真值。
    pub fn show_list_failure(&self, note: &str) {
        self.items.replace(Vec::new());
        self.placeholder.replace(l10n::tf(
            "tabs.picker_catalog_list_failed",
            &[("note", note.to_owned())],
        ));
        self.rebuild();
    }

    /// 可见但禁用 + 原因（会话未就绪 / 事务打开）。
    pub fn set_enabled(&self, enabled: bool, reason: Option<&str>) {
        self.dropdown.set_sensitive(enabled);
        match (enabled, reason) {
            (false, Some(reason)) => {
                self.dropdown
                    .update_property(&[gtk::accessible::Property::Description(reason)]);
                self.root.set_tooltip_text(Some(reason));
                self.dropdown.set_tooltip_text(Some(reason));
            }
            _ => {
                let truth = self
                    .truth
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| l10n::t("tabs.picker_catalog_unspecified").to_owned());
                let layer = self.layer.get().label();
                let text = l10n::tf(
                    "tabs.picker_catalog_truth_tip",
                    &[("layer", layer.to_owned()), ("truth", truth.clone())],
                );
                self.dropdown
                    .update_property(&[gtk::accessible::Property::Description(&text)]);
                self.root.set_tooltip_text(Some(&text));
                self.dropdown.set_tooltip_text(Some(&text));
            }
        }
    }

    /// QA：在下拉里选中某个库（走 `GtkDropDown::set_selected`，与用户点选同一条信号路径）。
    ///
    /// 未就绪 / 有事务时下拉是禁用的：如实返回「不可用」让脚本重试，不绕过硬门。
    pub fn qa_select(&self, catalog: &str) -> Result<(), String> {
        if !self.dropdown.get_sensitive() {
            return Err("库选择器当前不可用（会话未就绪或有未提交事务）".to_owned());
        }
        let position = self
            .items
            .borrow()
            .iter()
            .position(|item| item == catalog)
            .ok_or_else(|| format!("库列表里没有「{catalog}」（可能还没取到）"))?;
        let selected =
            u32::try_from(position + 1).map_err(|_| "库列表过长（超出下拉索引范围）".to_owned())?;
        self.dropdown.set_selected(selected);
        Ok(())
    }

    /// 把显示恢复成真值（失败回滚、以及占位项被选中时）。
    pub fn restore(&self) {
        // 切库失败 / 占位项被选中：显示回到真值，并允许重新选同一个库。
        self.pending.replace(None);
        self.rebuild();
    }

    /// 把「用户选中了哪一项」翻译成一个动作。
    ///
    /// 占位项（「未指定库」/「取不到库列表」）不是可选的目标：返回 [`PickerAction::KeepCurrent`]，
    /// 由调用方**推迟**把显示回写成真值——在 `selected` 信号里同步换模型会让 GTK 重入。
    fn take_selection(&self) -> Option<PickerAction> {
        let index = self.dropdown.selected();
        if index == 0 {
            eprintln!(
                "[tabs] 库选择器的占位项被选中：{}（保持会话当前库）",
                self.placeholder.borrow()
            );
            return Some(PickerAction::KeepCurrent);
        }
        let name = usize::try_from(index)
            .ok()
            .and_then(|index| self.items.borrow().get(index - 1).cloned())?;
        // 同一个库的切换已经在途：GTK 换模型 / 换选中会各发一次通知，别发两遍 RPC。
        if self.pending.borrow().as_deref() == Some(name.as_str()) {
            return None;
        }
        self.pending.replace(Some(name.clone()));
        Some(PickerAction::Choose(name))
    }

    /// 用「占位项 + 真实库」重建模型，并把选中落到真值上。
    fn rebuild(&self) {
        let placeholder = self.placeholder.borrow().clone();
        let items = self.items.borrow().clone();
        let truth = self.truth.borrow().clone();
        let mut names: Vec<String> = Vec::with_capacity(items.len() + 1);
        names.push(placeholder);
        names.extend(items.iter().cloned());
        let labels: Vec<&str> = names.iter().map(String::as_str).collect();
        let model = gtk::StringList::new(&labels);
        // 换模型会发 `selected` 通知：程序性改动期间不许当成用户意图。
        self.updating.set(true);
        self.dropdown.set_model(Some(&model));
        let selected = truth
            .as_deref()
            .and_then(|truth| items.iter().position(|item| item == truth))
            .map_or(0, |position| u32::try_from(position + 1).unwrap_or(0));
        self.dropdown.set_selected(selected);
        self.updating.set(false);
    }
}

/// 连接选择器的可访问名（没有可见文字时，读屏与自动化靠它指认这枚控件）。
const CONNECTION_PICKER_A11Y: &str = "当前连接";

/// 连接选择器的可见 caption 恒为 `None`（改动确认单 #7）。
const CONNECTION_PICKER_CAPTION: Option<&str> = None;

/// 动作行左端的两枚选择器：顺序即摆放顺序（**连接在前、库在后**），
/// 每一项是 `(可访问名, 可见 caption)`。
///
/// 两个 caption 都是 `None`：界面上的可见部分只有下拉框本身，名字留给读屏与自动化。
/// `SqlPage::new` 按同一顺序 append 这两枚控件；单测断言这张表（改回可见文字就会红）。
pub const ACTION_ROW_PICKERS: [(&str, Option<&str>); 2] = [
    (CONNECTION_PICKER_A11Y, CONNECTION_PICKER_CAPTION),
    (CATALOG_PICKER_A11Y, CATALOG_PICKER_CAPTION),
];

/// 连接选择器的接线（选中交给 tabs 重绑会话；选择器自己不持有会话）。
pub struct ConnectionPickerCallbacks {
    pub cancel: Rc<dyn Fn()>,
    /// 用户选了一条连接（参数是连接键，不是显示名）。
    pub select: Rc<dyn Fn(&str)>,
}

/// 查询标签动作行**最左端**的连接选择器（原生 `GtkDropDown`）。
///
/// 三件事：
///
/// 1. 列表 = 注册表里**已保存的连接**（键 + 显示名），不编造条目；
/// 2. 当前值 = 本标签**实际绑定**的连接（`TabKind::Query.connection_key` 上的覆盖值），
///    由 tabs 通过 [`ConnectionPicker::set_current`] 写进来——这里不自己推断；
/// 3. 选中同一条连接是 no-op（不重建会话），选中另一条交给 tabs 按固定顺序重绑。
pub struct ConnectionPicker {
    root: gtk::Box,
    dropdown: gtk::DropDown,
    cancel: gtk::Button,
    available: Cell<bool>,
    run_lock: Cell<Option<&'static str>>,
    /// `(连接键, 连接名)`：每一项都来自注册表，没有占位项。
    items: RefCell<Vec<(String, String)>>,
    /// 本标签实际绑定的连接键（只用于显示与「选的是不是同一条」的判断）。
    current: RefCell<Option<String>>,
    /// 程序改选中（重建模型 / 回写绑定）时不把变化当成用户意图。
    updating: Cell<bool>,
    /// 重绑在途：置灰并说明，避免连点出两轮重绑。
    pending: Cell<bool>,
    callbacks: ConnectionPickerCallbacks,
}

fn dropdown_popup_mapped(dropdown: &gtk::DropDown) -> bool {
    let mut child = dropdown.first_child();
    while let Some(widget) = child {
        if let Some(popup) = widget.downcast_ref::<gtk::Popover>() {
            return popup.is_mapped();
        }
        child = widget.next_sibling();
    }
    false
}

fn use_compact_dropdown(dropdown: &gtk::DropDown) {
    dropdown.add_css_class("table-tool-field");
    dropdown.add_css_class("sql-tool-picker");
    dropdown.add_css_class("query-control");
    // The popup keeps GTK's native selection and trailing check. Only the
    // collapsed label uses an ellipsizing factory.
    dropdown.set_list_factory(dropdown.factory().as_ref());
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let (Some(name), Some(label)) = (
                item.item().and_downcast::<gtk::StringObject>(),
                item.child().and_downcast::<gtk::Label>(),
            )
        {
            label.set_label(&name.string());
        }
    });
    dropdown.set_factory(Some(&factory));
}

impl ConnectionPicker {
    /// 组装（连接选择器一直渲染：查询标签总有绑定的一条连接）。
    pub fn new(callbacks: ConnectionPickerCallbacks) -> Rc<Self> {
        let dropdown = gtk::DropDown::new(None::<gtk::StringList>, None::<gtk::Expression>);
        use_compact_dropdown(&dropdown);
        dropdown.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "tabs.picker_connection_a11y",
        ))]);
        dropdown.set_tooltip_text(Some(l10n::t("tabs.picker_connection_tip")));
        // 会话未建立前也可以切：选中另一条会重绑本标签的会话。
        dropdown.set_sensitive(true);

        let root = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
        root.set_valign(gtk::Align::Center);
        // 没有可见文字（改动确认单 #7）：可见部分只有下拉框本身。
        if let Some(text) = CONNECTION_PICKER_CAPTION {
            let caption = gtk::Label::new(Some(text));
            caption.add_css_class("dim-label");
            caption.add_css_class("caption");
            root.append(&caption);
        }
        root.append(&dropdown);

        let cancel = gtk::Button::with_label(l10n::t("tabs.query_cancel_binding"));
        cancel.add_css_class("query-control");
        cancel.set_visible(false);
        let on_cancel = Rc::clone(&callbacks.cancel);
        cancel.connect_clicked(move |_| on_cancel());
        root.append(&cancel);

        let picker = Rc::new(Self {
            root,
            dropdown,
            cancel,
            available: Cell::new(true),
            run_lock: Cell::new(None),
            items: RefCell::new(Vec::new()),
            current: RefCell::new(None),
            updating: Cell::new(false),
            pending: Cell::new(false),
            callbacks,
        });
        {
            let weak = Rc::downgrade(&picker);
            picker.dropdown.connect_selected_notify(move |_| {
                let Some(picker) = weak.upgrade() else {
                    return;
                };
                if picker.updating.get() || picker.pending.get() {
                    return;
                }
                let Some(index) = usize::try_from(picker.dropdown.selected()).ok() else {
                    return;
                };
                let Some((key, _)) = index
                    .checked_sub(1)
                    .and_then(|i| picker.items.borrow().get(i).cloned())
                else {
                    picker.restore_after_selection();
                    return;
                };
                if picker.current.borrow().as_deref() == Some(key.as_str()) {
                    // 同一条连接 = no-op：不重建会话，也不发任何 RPC。
                    eprintln!("[tabs] 连接选择器选中了同一条连接 {key}：不重建会话");
                    return;
                }
                eprintln!("[tabs] 连接选择器选中 {key}");
                (picker.callbacks.select)(&key);
            });
        }
        picker
    }

    /// 根控件（动作行左端、库选择器之前）。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 当前显示的文字（日志与断言读它，不读状态变量）。
    #[must_use]
    pub fn display_text(&self) -> String {
        let selected = usize::try_from(self.dropdown.selected()).unwrap_or(usize::MAX);
        // 与 `rebuild` 用同一份条目（绑定值不在注册表里时会补一条，显示要跟着它）。
        let (options, _) = connection_options(
            self.items.borrow().as_slice(),
            self.current.borrow().as_deref(),
        );
        selected
            .checked_sub(1)
            .and_then(|index| options.get(index))
            .map_or_else(String::new, |(_, name)| name.clone())
    }

    /// 换上可选的连接（注册表里已保存的那些）。
    pub fn set_items(&self, items: &[(String, String)]) {
        if self.items.borrow().as_slice() == items {
            return;
        }
        self.items.replace(items.to_vec());
        self.rebuild();
    }

    /// 写「本标签实际绑定的连接」：显示跟着它走，不跟着用户点过什么走。
    pub fn set_current(&self, key: &str) {
        self.current.replace(Some(key.to_owned()));
        self.rebuild();
    }

    /// 把显示恢复成绑定值（重绑失败回滚用）。
    pub fn restore(&self) {
        self.rebuild();
    }

    /// 重绑在途：置灰 + 说明在做什么（成功 / 失败后由 tabs 解除）。
    /// Defer rebuilding the GTK model until the selection signal has returned.
    pub fn restore_after_selection(self: &Rc<Self>) {
        let picker = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(picker) = picker.upgrade() {
                picker.restore();
            }
        });
    }

    pub fn set_pending(&self, target: Option<&str>) {
        self.pending.set(target.is_some());
        self.update_sensitivity();
        if target.is_none() {
            self.set_cancellable(false);
        }
        if let Some(target) = target {
            let text = l10n::tf(
                "tabs.picker_connection_pending_tip",
                &[("target", target.to_owned())],
            );
            self.root.set_tooltip_text(Some(&text));
            self.dropdown.set_tooltip_text(Some(&text));
        } else {
            self.refresh_tooltip();
        }
    }

    pub fn set_cancellable(&self, cancellable: bool) {
        self.cancel.set_visible(cancellable && self.available.get());
    }

    pub fn set_available(&self, available: bool) {
        self.available.set(available);
        self.update_sensitivity();
        if !available {
            self.set_cancellable(false);
        }
    }

    fn set_run_lock(&self, lock: Option<&'static str>) {
        self.run_lock.set(lock);
        self.update_sensitivity();
        if !self.pending.get() {
            self.refresh_tooltip();
        }
    }

    fn update_sensitivity(&self) {
        self.dropdown.set_sensitive(
            self.available.get() && !self.pending.get() && self.run_lock.get().is_none(),
        );
    }

    /// QA：在下拉里选中某条连接（`GtkDropDown::set_selected`，与用户点选同一条信号路径）。
    ///
    /// 名字与键都接受（脚本里写名字更好读）；找不到就如实返回错误，不猜。
    pub fn qa_select(&self, connection: &str) -> Result<(), String> {
        if !self.dropdown.get_sensitive() {
            return Err("连接选择器当前不可用（正在切换连接）".to_owned());
        }
        let position = self
            .items
            .borrow()
            .iter()
            .position(|(key, name)| name == connection || key == connection)
            .ok_or_else(|| format!("连接列表里没有「{connection}」"))?;
        let selected = u32::try_from(position + 1).map_err(|_| "连接列表过长".to_owned())?;
        self.dropdown.set_selected(selected);
        Ok(())
    }

    fn refresh_tooltip(&self) {
        let text = if let Some(reason) = self.run_lock.get() {
            reason.to_owned()
        } else if self.display_text().is_empty() {
            l10n::t("tabs.picker_connection_tip").to_owned()
        } else {
            l10n::tf(
                "tabs.picker_connection_truth_tip",
                &[("name", self.display_text())],
            )
        };
        self.dropdown
            .update_property(&[gtk::accessible::Property::Description(&text)]);
        self.root.set_tooltip_text(Some(&text));
        self.dropdown.set_tooltip_text(Some(&text));
    }

    /// 用「键 + 显示名」重建模型，并把选中落到绑定值上。
    fn rebuild(&self) {
        let (options, selected) = connection_options(
            self.items.borrow().as_slice(),
            self.current.borrow().as_deref(),
        );
        let labels: Vec<&str> = std::iter::once(l10n::t("tabs.query_choose_connection"))
            .chain(options.iter().map(|(_, name)| name.as_str()))
            .collect();
        let model = gtk::StringList::new(&labels);
        self.updating.set(true);
        self.dropdown.set_model(Some(&model));
        self.dropdown
            .set_selected(if selected == gtk::INVALID_LIST_POSITION {
                0
            } else {
                selected + 1
            });
        self.updating.set(false);
        self.refresh_tooltip();
    }
}

/// 下拉的条目与选中下标（纯函数，单测覆盖「当前值跟随绑定」）。
///
/// 绑定值不在注册表列表里（连接已被删掉 / 注册表还没加载）时补一条**真名**（就是键本身），
/// 不编造别的条目，也不把下拉留空；没有绑定值时下标是 `GTK_INVALID_LIST_POSITION`。
#[must_use]
fn connection_options(
    items: &[(String, String)],
    current: Option<&str>,
) -> (Vec<(String, String)>, u32) {
    let mut options = items.to_vec();
    let Some(current) = current.filter(|key| !key.is_empty()) else {
        return (options, gtk::INVALID_LIST_POSITION);
    };
    if !options.iter().any(|(key, _)| key == current) {
        options.push((current.to_owned(), current.to_owned()));
    }
    let selected = options
        .iter()
        .position(|(key, _)| key == current)
        .and_then(|position| u32::try_from(position).ok())
        .unwrap_or(gtk::INVALID_LIST_POSITION);
    (options, selected)
}

/// 「语句 K 影响 N 行（无结果集）」：单语句与多语句两条路径共用同一句模板。
#[must_use]
fn statement_affected_note(index: u32, rows: u64) -> String {
    l10n::tf_n(
        "tabs.query_stmt_affected",
        i64::try_from(rows).unwrap_or(i64::MAX),
        &[("index", index.to_string()), ("rows", rows.to_string())],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_row_pickers_have_no_visible_text_and_connection_comes_first() {
        // 两枚都是原生下拉框，且都**没有可见文字**（改动确认单 #7）：界面里只剩控件本身，
        // 名字交给可访问性（读屏 / 自动化）——把任何一枚改回可见「库」「连接」都会让这条红。
        let [connection, catalog] = ACTION_ROW_PICKERS;
        assert_eq!(connection.0, "当前连接", "连接选择器的可访问名");
        assert_eq!(catalog.0, "当前库", "库选择器的可访问名");
        assert!(
            connection.1.is_none() && catalog.1.is_none(),
            "两枚选择器都不许带可见文字：{connection:?} / {catalog:?}"
        );
        assert_ne!(
            connection.0, catalog.0,
            "两枚控件的可访问名必须能区分（否则自动化指认不出是哪一枚）"
        );
        // 界面上挂出去的可访问名必须与这张表同源：把选择器换回未登记的字符串就会红。
        assert_eq!(
            l10n::t("tabs.picker_connection_a11y"),
            CONNECTION_PICKER_A11Y,
            "连接选择器的可访问名要落进 catalog"
        );
        assert_eq!(
            l10n::t("tabs.picker_catalog_a11y"),
            CATALOG_PICKER_A11Y,
            "库选择器的可访问名要落进 catalog"
        );
        // 顺序：连接在库前面（动作行最左端）。
        assert_eq!(ACTION_ROW_PICKERS[0].0, "当前连接");
        assert_eq!(ACTION_ROW_PICKERS[1].0, "当前库");
    }

    #[test]
    fn connection_picker_selection_follows_the_binding() {
        // 两条已保存连接：当前值 = 绑定值（不是列表第一项）。
        let items = vec![
            (
                "mariadb:127.0.0.1:53306".to_owned(),
                "本地 MariaDB".to_owned(),
            ),
            ("sqlite:/tmp/a.db".to_owned(), "临时 SQLite".to_owned()),
        ];
        let (options, selected) = connection_options(&items, Some("sqlite:/tmp/a.db"));
        assert_eq!(options.len(), 2, "不许给注册表之外的连接编造条目");
        assert_eq!(
            options[selected as usize].1, "临时 SQLite",
            "选中项必须是绑定值的显示名"
        );

        // 绑定值不在列表里（连接被删掉 / 注册表还没加载）：补一条真名，不摆假连接。
        let (options, selected) = connection_options(&items, Some("mariadb:127.0.0.1:53307"));
        assert_eq!(options.len(), 3);
        assert_eq!(options[selected as usize].0, "mariadb:127.0.0.1:53307");

        // 没有绑定值：下拉没有选中项（不是悄悄选第一条）。
        let (_, selected) = connection_options(&items, None);
        assert_eq!(selected, gtk::INVALID_LIST_POSITION);
    }

    #[test]
    fn status_bar_cancel_is_enabled_only_while_a_query_runs() {
        // 查询在途（Loading / Streaming）→ 状态栏的「取消」可点。
        assert!(PageState::Running.enables_cancel());
        assert!(PageState::Streaming.enables_cancel());
        // 空闲与各终态 → 置灰（tooltip 由状态栏按上下文说明原因）。
        for state in [
            PageState::Idle,
            PageState::Complete,
            PageState::Cancelled,
            PageState::Error,
            PageState::Disconnected,
        ] {
            assert!(
                !state.enables_cancel(),
                "{state:?} 不该让状态栏的「取消」可点"
            );
        }
    }

    #[test]
    fn default_tab_follows_the_231_rule() {
        let select = StatementEntry {
            index: 0,
            sql: "SELECT 1".to_owned(),
            previewed: false,
            has_result_set: true,
            state: SlotState::Rows {
                loaded: 1,
                has_more: false,
            },
            elapsed_millis: 1,
            result_ordinal: None,
            reliable_index: true,
        };
        let write = StatementEntry {
            index: 0,
            sql: "INSERT INTO t VALUES (1)".to_owned(),
            previewed: false,
            has_result_set: false,
            state: SlotState::Affected(1),
            elapsed_millis: 1,
            result_ordinal: None,
            reliable_index: true,
        };
        let failed = StatementEntry {
            index: 0,
            sql: String::new(),
            previewed: true,
            has_result_set: false,
            state: SlotState::Failed,
            elapsed_millis: 0,
            result_ordinal: None,
            reliable_index: true,
        };
        // 有任意结果集语句 → 「结果」（单语句 SELECT 行为不变）。
        assert_eq!(
            default_tab_for(std::slice::from_ref(&select), false),
            ResultTab::Results
        );
        // 混合脚本只要有一条结果集 → 「结果」。
        assert_eq!(
            default_tab_for(&[write.clone(), select.clone()], false),
            ResultTab::Results
        );
        // 全写语句 → 「消息」。
        assert_eq!(
            default_tab_for(std::slice::from_ref(&write), false),
            ResultTab::Messages
        );
        assert_eq!(
            default_tab_for(&[write, select.clone()], true),
            ResultTab::Messages,
            "执行失败永远落「消息」，哪怕脚本里有结果集语句"
        );
        // 空日志（防御路径：还没有任何逐语句结论）→ 「结果」，与单语句现状一致。
        assert_eq!(default_tab_for(&[], false), ResultTab::Results);
        // 失败场景条目不带结果集标记（响应里没有摘要）→ 同样落「消息」。
        assert_eq!(default_tab_for(&[failed], false), ResultTab::Messages);
    }

    #[test]
    fn result_tab_page_ids_round_trip() {
        for tab in [ResultTab::Messages, ResultTab::Summary, ResultTab::Results] {
            assert_eq!(ResultTab::from_page_id(tab.page_id()), tab);
        }
        // 未知页面 id 回落「结果」（与单语句默认一致），不 panic 也不空白。
        assert_eq!(ResultTab::from_page_id("nope"), ResultTab::Results);
    }
}
