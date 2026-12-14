//! 数据页（#48）：表列表 + 虚拟化数据网格 + 单元格编辑 + 批量提交/回滚 + 事务徽标。
//!
//! # 结构
//!
//! ```text
//! ┌ 表列表（MetadataService.ListNodes）┐ ┌ 数据页 ────────────────────────────┐
//! │ demo_items  表                      │ │ 提交 · 开始事务                    │
//! │ demo_notes  表                      │ │                                    │
//! └─────────────────────────────────────┘ │ ● ──── 漏斗 眼睛 导出▾       │
//!                                          │ GtkColumnView（虚拟化，cursor 翻页）│
//!                                          │ 逐行错误列表                       │
//!                                          └────────────────────────────────────┘
//! ```
//!
//! # 为什么复用 `GtkColumnView` + 自定义 `GListModel`
//!
//! 与 [`crate::results`] 同一套思路：只对可见行调用工厂的 `setup`/`bind`，
//! 行数据本身是 `Rc<RefCell<DataRow>>`，编辑只改数据并通知一行失效，
//! **不会**为每一行创建 widget。翻页由 cursor 驱动（界面只在接近末尾时请求下一页，
//! cursor 本身留在 worker，界面不解析）。
//!
//! # 编辑
//!
//! 双击单元格打开 `GtkPopover`：文本框 + 「设为 NULL」开关。空文本在文本列表示
//! 空字符串，在数值/时间列表示 NULL；要写 SQL NULL 必须勾选开关——二者绝不混淆。
//! 值按列类型转换（[`crate::table_data::parse_cell_input`]），失败原因就地展示。
//! 截断列、二进制/数组/未映射类型与只读表**不进入编辑态**，并给出原因。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Instant, SystemTime};

use adw::prelude::*;
use gtk::gio;
use gtk::glib;

use crate::backend::query::{CellStyle, CellView, format_cell};
use crate::backend::table::{
    ApplyReport, BrowseSpec, InsertReport, TableColumn, TableEntry, TableFailure, TableOpen,
    TableRow, TxnSnapshot,
};
use crate::backend::worker::{BeginOptions, SubmitOptions};
use crate::browse_view::{
    BrowseCapabilities, ColumnVisibility, Condition, Direction, FilterSet, Operator, PagerState,
    SortOrder, TotalInfo,
};
use crate::grid_style::{self, cell_text as grid_cell_text};
use crate::l10n;
use crate::layout::{Gap, Tier, current_tier, gap, metrics};
use crate::proto::common::v1::ColumnValue;
use crate::proto::services::v1::{
    ChangeOutcome, Filter, IsolationLevel, ObjectKind, ObjectRef, ReadOnlyReason, RowDelete,
    RowOrder, RowUpdate, SortKey, TotalKind, TransactionState,
};
use crate::submit_batch::{
    SubmitPhase, SubmitSnapshot, commit_button_label, status_line as submit_status_line,
};
use crate::table_data::{
    ChangeBatch, InsertDraft, InsertMode, IsolationOption, ReadOnlyCause, RiskAssessment,
    TableDraft, TransactionBadge, TxnStatus, begin_summary, edit_text, isolation_options,
};

pub(crate) mod clipboard;
pub(crate) mod editing;
mod history;
mod reconnect;
pub(crate) mod selection;

use editing::{ActiveEdit, FullEditor, FullValue};
use history::{Delta, History};

pub use selection::SelectionMode;
use selection::{EditTarget, GridSelection, RowId};

/// 数据页的状态（界面必须能分辨加载 / 空 / 错误 / 只读 / 断连）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataState {
    /// 还没打开表。
    Idle,
    /// 正在读取。
    Loading,
    /// 已加载（可编辑或只读）。
    Ready,
    /// 表存在但没有行。
    Empty,
    /// 读取/提交失败。
    Error,
    /// 已断开（保留已加载数据）。
    Disconnected,
}

/// 数据列的**最大**宽度：按内容自适应，长文本到此为止并省略（原固定宽度）。
/// 三档 200 / 250 / 300（`metrics.toml` 的 `column_width`）。
///
/// `Objects` 页的「表名」列同样取它作初值。
#[must_use]
pub(crate) fn column_width() -> i32 {
    metrics().column_width
}
const DIRTY_ROW_PREFIX: &str = "●";
const DELETED_ROW_PREFIX: &str = "×";
const GONE_ROW_PREFIX: &str = "!";
const INSERT_ROW_MARKER: &str = "+";

/// 事务徽标可能带的 CSS 类：同步徽标时先全部摘掉再加当前状态的那一个。
///
/// 单点定义：状态切换（`sync_badge`）与 QA 观察（[`DataPage::qa_observe`]）读同一份清单，
/// 不会出现「断言看到的是另一个类」。
const TXN_CSS_CLASSES: [&str; 5] = [
    "sqarvo-txn-commit",
    "sqarvo-txn-active",
    "sqarvo-txn-readonly",
    "sqarvo-txn-failed",
    "sqarvo-txn-disconnected",
];

/// 提交行变更的回调签名（`SubmitOptions` 同时携带风险确认与待插入的新行）。
pub type ApplyCallback = Rc<dyn Fn(Vec<RowUpdate>, Vec<RowDelete>, SubmitOptions)>;

/// QA 从控件上读回的可见状态（[`DataPage::qa_observe`]）。
///
/// 只读快照：字段来自真实控件（徽标、状态文案、按钮 `sensitive`），
/// 断言用它而不是直接读状态机字段，才能证明「界面被更新了」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPageObservation {
    /// 数据页状态。
    pub state: DataState,
    /// 事务徽标的可见文本。
    ///
    /// v0.2.3.2 起工具条上没有「自动提交」徽标：这里的取值来自**状态机**（`badge.label()`），
    /// 用于断言「状态是什么」；「界面上看得到什么」看 [`Self::status_row_txn`]。
    pub badge_text: String,
    /// 状态栏「事务」一栏的可见文本（没有事务时为空串；状态栏当前不渲染这一栏，
    /// 事务的**可见**表达在 [`Self::status_row_txn`]）。
    pub txn_visible: String,
    /// 表格工具条状态簇里那枚**常驻**事务徽标的实际文本（圆点不可见时为空串）。
    ///
    /// 与 `badge_text` 的区别：`badge_text` 是状态机的标签，这里读控件——断言
    /// 「用户真的看得到」，而不是「状态机算得对」。v0.2.4 起徽标文字收进状态圆点的
    /// tooltip，所以可见性看圆点（`status_dot.is_visible()`），文本仍取自 `txn_label`
    /// 这一份唯一来源：`--qa-expect-txn` 的比对口径不变（没有表时为空串，同以前）。
    pub status_row_txn: String,
    /// 状态圆点（代替上面两段文字的那个 7px 圆点）的 tooltip 原文。
    ///
    /// 由 `status_dot.tooltip_text()` 读回：两段文案与事务状态说明都在这一句里，
    /// 因此 tooltip 的内容也能被断言，不必靠截图去截 GTK 的浮层。
    pub status_dot_tooltip: String,
    /// 状态圆点是否处于「有未提交的更改」态（CSS class 实测，不是状态机字段）。
    pub status_dot_dirty: bool,
    /// 状态圆点是否处于「事务已打开」态（CSS class 实测；与 `status_dot_dirty` 互斥，
    /// 两者都 false 就是灰点）。
    pub status_dot_txn: bool,
    /// 徽标上带的 CSS 类（正常状态应恰好一个）。
    pub badge_classes: Vec<&'static str>,
    /// 「开始事务」是否可点（有未提交的更改时禁用）。
    pub begin_enabled: bool,
    /// 「开始事务」的 tooltip（禁用原因的可见出口）。
    pub begin_tooltip: String,
    /// 「提交事务」是否可点。
    pub commit_enabled: bool,
    /// 「回滚事务」是否可点。
    pub rollback_enabled: bool,
    /// 是否允许继续编辑。
    pub edits_allowed: bool,
    /// 「提交更改 / 取消提交」按钮的可见文案。
    pub commit_button_label: String,
    /// 状态行文本（提交/取消的进度与结果都在这句里）。
    pub status_text: String,
    /// 在途批次阶段（`idle` 表示没有批次）。
    pub submit_phase: SubmitPhase,
    /// 批次结束方式（在途或从未提交时为 `None`）。
    pub submit_outcome: Option<crate::submit_batch::SubmitOutcome>,
    /// 页码（1 起，offset 分页）。
    pub page_index: u64,
    /// 页数（总数未知时为 `None`）。
    pub page_count: Option<u64>,
    /// 总数文案（`共 N 行` / `约 N 行` / 未统计 / `None`）。
    pub total_text: Option<String>,
    /// 记录位置文案。
    pub position_text: String,
    /// 当前筛选/排序拼出的只读摘要。
    pub summary: String,
    /// 可见列下标（导出/复制口径）。
    pub visible_columns: Vec<usize>,
    /// 选中行数（`N selected`）。
    pub selected_count: usize,
    /// 排序键（列名 + 方向）。
    pub sort_keys: Vec<(String, i32)>,
    /// 已应用的筛选条件数。
    pub filter_conditions: usize,
}

/// QA 从列信息面板读回的一行（全部来自真实控件文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfoRowObservation {
    /// 列名（面板第一列）。
    pub name: String,
    /// 原始类型。
    pub type_label: String,
    /// 可空文案。
    pub nullable: String,
    /// 默认值文案。
    pub default_value: String,
    /// 字符集文案。
    pub charset: String,
    /// 排序规则文案。
    pub collation: String,
}

/// 关窗守卫里的一张表：该表标签上未提交的更改。
///
/// 只读快照（纯数据、不持控件），供 [`crate::tabs::TabSet::dirty_tab_summaries`] 汇总、
/// 关窗确认框逐表列出。口径与「关闭标签」确认一致：脏行（含标记删除）与「新增行」草稿
/// 都是未提交的更改，关窗都会丢。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyTabSummary {
    /// 表名（标签对应的表 / 视图显示名）。
    pub table: String,
    /// 已编辑、尚未提交的行数（不含标记删除）。
    pub updates: usize,
    /// 已标记删除、尚未提交的行数。
    pub deletes: usize,
    /// 是否有未提交的「新增行」草稿。
    pub insert: bool,
    pub unconfirmed_input: bool,
}

impl DirtyTabSummary {
    /// 确认框正文里的一行：`users：3 行未提交`、`orders：1 行标记删除`。
    #[must_use]
    pub fn line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.updates > 0 {
            parts.push(l10n::tf_n(
                "data_page.dirty_summary_updates",
                i64::try_from(self.updates).unwrap_or(i64::MAX),
                &[("count", self.updates.to_string())],
            ));
        }
        if self.deletes > 0 {
            parts.push(l10n::tf_n(
                "data_page.dirty_summary_deletes",
                i64::try_from(self.deletes).unwrap_or(i64::MAX),
                &[("count", self.deletes.to_string())],
            ));
        }
        if self.unconfirmed_input {
            parts.push(l10n::t("data_page.dirty_summary_unconfirmed").to_owned());
        }
        if self.insert {
            parts.push(l10n::t("data_page.dirty_summary_insert").to_owned());
        }
        l10n::tf(
            "data_page.dirty_summary_line",
            &[("table", self.table.clone()), ("parts", parts.join(" · "))],
        )
    }

    /// 未提交的行数（日志用；标记删除与新增行各算一行）。
    #[must_use]
    pub fn rows(&self) -> usize {
        self.updates + self.deletes + usize::from(self.insert)
    }
}

/// 状态栏「行操作」按钮组要触发的动作。
///
/// 与页内按钮一一对应，走的是同一条方法：状态栏只是同一个动作的第二个入口，
/// 不复制业务逻辑，也不引入第二套状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowOp {
    /// 新增行（插入草稿）。
    Add,
    /// 标记删除选中行。
    Delete,
    /// 应用已确认的本地草稿。
    Apply,
    /// 撤销最后一笔本地操作。
    Undo,
    /// 放弃更改。
    Discard,
    /// 重新读取当前表的有效页。
    Refresh,
    /// 取消在途提交批次。
    Cancel,
    /// 切换数据网格的展示形式（按行 / 单行「字段 · 值」详情）。
    ToggleDetail,
}

/// 行操作按钮的可用性（读数来自页内按钮自身，不重复判定）。
///
/// 状态栏与窗口动作用它决定置灰；`reason` 是**全部禁用**时的原因，
/// 供 tooltip 说明「为什么现在不能点」，而不是让按钮无声地灰着。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowOpsState {
    /// 新增行。
    pub add: bool,
    /// 删除选中行。
    pub delete: bool,
    /// 选中行缺少已提交后的行身份，需要刷新。
    pub delete_needs_refresh: bool,
    /// 提交更改。
    pub apply: bool,
    pub undo: bool,
    /// 放弃更改。
    pub discard: bool,
    /// 刷新当前表。
    pub refresh: bool,
    /// 取消在途批次。
    pub cancel: bool,
    /// 开始事务（隔离级别卡片）。
    pub begin_txn: bool,
    /// 提交事务。
    pub commit_txn: bool,
    /// 回滚事务。
    pub rollback_txn: bool,
    /// 「字段 / 值」视图可切换（有选中行；只读连接也允许——它只是看数据）。
    pub detail: bool,
    /// 禁用动作的公共原因，例如待处理输入或工作区不可用。
    pub reason: Option<String>,
}

impl RowOpsState {
    /// 是否有任何一项可点。
    #[must_use]
    pub fn any(&self) -> bool {
        self.add
            || self.delete
            || self.apply
            || self.undo
            || self.discard
            || self.refresh
            || self.cancel
            || self.begin_txn
            || self.commit_txn
            || self.rollback_txn
            || self.detail
    }
}

/// 分页器动作（首页 / 上页 / 下页 / 末页）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagerAction {
    /// 首页（offset 0）。
    First,
    /// 上一页。
    Previous,
    /// 下一页。
    Next,
    /// 末页（需要知道总数；未知时不可用）。
    Last,
}

impl PagerAction {
    /// 按钮 tooltip 的动词。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::First => l10n::t("data_page.pager_first"),
            Self::Previous => l10n::t("data_page.pager_previous"),
            Self::Next => l10n::t("data_page.pager_next"),
            Self::Last => l10n::t("data_page.pager_last"),
        }
    }
}

/// Provenance of the retained grid, captured together after a successful read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRead {
    pub summary: Rc<str>,
    pub driver: Option<String>,
    pub completed_at: Instant,
    pub wall_time: SystemTime,
}

/// 状态栏要展示的数据页摘要。
///
/// 全部字段来自已渲染的状态（按钮可用性 / 徽标文本 / 已加载行数），
/// 拿不到的字段就是 `None`：状态栏**不编造**总数、页码与耗时。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSnapshot {
    /// 数据页状态。
    pub state: DataState,
    /// 当前打开的表（未打开为 `None`）。
    pub table: Option<TableEntry>,
    /// 本页行数。
    pub rows: u64,
    /// 页码（1 起）。
    pub page_index: u64,
    /// 页数（总数未知时为 `None`）。
    pub page_count: Option<u64>,
    pub total_kind: TotalKind,
    /// A successfully read page remains displayed while a replacement is pending or fails.
    pub has_page: bool,
    pub browse_block_reason: Option<&'static str>,
    /// 总数文案（`共 N 行` / `约 N 行` / 未统计 / `None`）。
    pub total_text: Option<String>,
    /// 记录位置（`Record 1 of 1200 in page 1` / `第 1 页 · 共约 1200 行` …）。
    pub position_text: String,
    /// 选择模式与当前页的选中格数或行数。
    pub selection_mode: SelectionMode,
    pub selected_count: usize,
    /// 脏行数。
    pub dirty: usize,
    /// 待提交条数（脏行 + 新行草稿）。
    pub pending: usize,
    pub unconfirmed_input: bool,
    /// 事务徽标文案（与数据页徽标同一份文本）。
    pub txn_label: String,
    /// 行操作可用性。
    pub row_ops: RowOpsState,
    /// Last successful read of the data still in this grid.
    pub data_read: Option<DataRead>,
    pub data_read_stale: bool,
    /// 数据页状态行文本（提交/取消的进度与结果都在这句里）。
    pub status_text: String,
    /// 分页器可用性（首页 / 上页 / 下页 / 末页）。
    pub can_first: bool,
    /// 上一页可用。
    pub can_previous: bool,
    /// 下一页可用。
    pub can_next: bool,
    /// 末页可用（需要总数）。
    pub can_last: bool,
    /// 驱动是否支持排序/筛选/总数（false 时状态栏不显示总数入口）。
    pub sort_filter_total: bool,
    /// 数据网格当前是否在「单行详情（字段 / 值）」视图。
    pub detail_mode: bool,
    pub detail_row_number: Option<u64>,
}

/// 状态栏观察者：数据页每次刷新按钮/状态后回调一次。
pub type StatusObserver = Rc<dyn Fn(StatusSnapshot)>;

/// 数据页发给 worker 的命令（全部非阻塞）。
pub struct DataCallbacks {
    /// 跳到指定 offset（分页器的首页/上页/下页/末页）。
    pub browse_to: Rc<dyn Fn(u64)>,
    pub refresh_page: Rc<dyn Fn()>,
    pub refresh_structure: Rc<dyn Fn(ObjectRef, u64)>,
    /// 换排序 / 筛选（worker 会把 offset 清 0 再取第一页）。
    pub set_browse: Rc<dyn Fn(u64, ObjectRef, BrowseSpec)>,
    /// 提交行变更（updates / deletes / 风险确认）。
    pub apply: ApplyCallback,
    /// 取消在途的行变更批次（worker 侧幂等：重复调用不会重复发 RPC）。
    pub cancel_submit: Rc<dyn Fn()>,
    /// 开始事务（只读开关 + 隔离级别）。
    pub begin: Rc<dyn Fn(BeginOptions)>,
    /// 提交事务。
    pub commit_txn: Rc<dyn Fn()>,
    /// 回滚事务。
    pub rollback_txn: Rc<dyn Fn()>,
    /// 重新浏览当前表。
    pub reload: Rc<dyn Fn()>,
    /// 打开「重启 Sqarvo / 查看日志」对话框。
    pub backend_failure: Rc<dyn Fn()>,
    /// 表头（类型行）点击的列 → 右侧信息面板（#119）。
    pub on_column: Rc<dyn Fn(TableColumn, Option<TableEntry>)>,
}

/// 一行在网格里的可编辑数据。
pub(crate) struct DataRow {
    id: RowId,
    /// 行号（1 起）。
    number: u64,
    /// 显示单元格。
    cells: Vec<CellView>,
    /// 每列是否脏。
    dirty: Vec<bool>,
    /// 是否标记删除。
    deleted: bool,
    /// 删除已提交（行已不存在）。
    removed: bool,
    /// Last apply reported that the server could no longer find the row.
    missing: bool,
    /// 是否是「新增行」草稿（提交后才成为真正的行）。
    insert: bool,
}

struct DetailField {
    name: String,
    row: Rc<RefCell<DataRow>>,
    column: usize,
    value_label: glib::WeakRef<gtk::Label>,
}

mod data_row_store {
    use super::*;
    use gio::subclass::prelude::*;

    #[derive(Default)]
    pub struct DataRowStore {
        pub(crate) rows: RefCell<Vec<Rc<RefCell<DataRow>>>>,
        pub(crate) items: RefCell<Vec<Option<glib::Object>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DataRowStore {
        const NAME: &'static str = "SqarvoDataRowStore";
        type Type = super::DataRowStore;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for DataRowStore {}

    impl ListModelImpl for DataRowStore {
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
    /// 数据行模型：只持有数据，不持有 widget。
    pub struct DataRowStore(ObjectSubclass<data_row_store::DataRowStore>) @implements gio::ListModel;
}

impl Default for DataRowStore {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl DataRowStore {
    fn append(&self, rows: impl IntoIterator<Item = DataRow>) {
        let start = self.n_items();
        {
            let mut store = self.imp().rows.borrow_mut();
            for row in rows {
                store.push(Rc::new(RefCell::new(row)));
            }
        }
        let added = self.n_items().saturating_sub(start);
        if added > 0 {
            self.items_changed(start, 0, added);
        }
    }

    fn clear(&self) {
        let removed = self.n_items();
        self.imp().rows.borrow_mut().clear();
        self.imp().items.borrow_mut().clear();
        if removed > 0 {
            self.items_changed(0, removed, 0);
        }
    }

    /// 去掉最后一行（放弃「新增行」草稿时用：占位行不属于任何已加载数据）。
    fn drop_last(&self) {
        let removed = self.imp().rows.borrow_mut().pop();
        if removed.is_none() {
            return;
        }
        let index = self.n_items();
        self.imp().items.borrow_mut().pop();
        self.items_changed(index, 1, 0);
    }

    fn row(&self, index: usize) -> Option<Rc<RefCell<DataRow>>> {
        self.imp().rows.borrow().get(index).cloned()
    }

    fn notify_row(&self, index: usize) {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        if index < self.n_items() {
            // 丢掉缓存对象：GTK 的列表视图在 item 指针未变时不会重新 bind，
            // 同一位置换一个新 `BoxedAnyObject` 才能让编辑后的文本真正刷新。
            if let Some(slot) = self
                .imp()
                .items
                .borrow_mut()
                .get_mut(usize::try_from(index).unwrap_or(usize::MAX))
            {
                *slot = None;
            }
            self.items_changed(index, 1, 1);
        }
    }

    fn imp(&self) -> &data_row_store::DataRowStore {
        glib::subclass::prelude::ObjectSubclassIsExt::imp(self)
    }
}

/// QA 的列宽证据（#133）：同一列的固定宽度、表头自然宽度与内容测量宽度放在一起，
/// 断言与截图之外还有可复核的数字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnWidthObservation {
    /// 列名。
    pub name: String,
    /// `GtkColumnViewColumn::fixed_width()`（GTK 的 -1 = 按内容自适应）。
    pub fixed_width: i32,
    /// 表头标题控件的**自然宽度**（= GTK 的列宽测量值；`GtkColumnViewColumn` 没有公开的
    /// 宽度查询 API，所以从表头行读）。
    pub header_natural_width: i32,
    /// 按本页已加载行测出的最长文字宽度（像素，不含单元格内距）。
    pub content_width: i32,
}

/// 表头文案：`列名 · 原始类型`（类型为空时只有列名），排序标记跟在最后。
///
/// 表头合并成一行后，列名与原始类型同处一个 `GtkColumnViewColumn` 标题文本里，
/// 自动列宽与 `refresh_header_titles` 共用这一份拼法，量出来的宽度与实际显示一致。
fn detail_cell_factory(page: &Rc<DataPage>, is_value: bool) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let weak = Rc::downgrade(page);
    factory.connect_setup(move |_, item| {
        DataPage::setup_value_cell(item);
        if !is_value {
            return;
        }
        let Some(label) = DataPage::value_cell_label(item) else {
            return;
        };
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let page = weak.clone();
        let item = item.downgrade();
        let gesture = gtk::GestureClick::new();
        gesture.set_button(1);
        gesture.connect_pressed(move |gesture, presses, _, _| {
            if presses != 2 {
                return;
            }
            let (Some(page), Some(item)) = (page.upgrade(), item.upgrade()) else {
                return;
            };
            let Some(label) = DataPage::value_cell_label(item.upcast_ref()) else {
                return;
            };
            let Some(field) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let (id, column) = {
                let field = field.borrow::<DetailField>();
                let id = field.row.borrow().id;
                (id, field.column)
            };
            if page.detail_row.get() != Some(id) {
                return;
            }
            let Some(row) = page.resolve_detail_row(id) else {
                return;
            };
            gesture.set_state(gtk::EventSequenceState::Claimed);
            page.start_grid_editor(row, column, &label);
        });
        label.add_controller(gesture);
    });
    let weak = Rc::downgrade(page);
    factory.connect_bind(move |_, item| {
        let Some(label) = DataPage::value_cell_label(item) else {
            return;
        };
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(field) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let field = field.borrow::<DetailField>();
        if !is_value {
            label.set_text(&field.name);
            return;
        }
        let row = field.row.borrow();
        DataPage::bind_value_cell(&label, &row, field.column);
        field.value_label.set(Some(&label));
        if let Some(page) = weak.upgrade() {
            page.schedule_edit_viewport();
        }
    });
    let weak = Rc::downgrade(page);
    factory.connect_unbind(move |_, item| {
        let Some(label) = DataPage::value_cell_label(item) else {
            return;
        };
        if is_value {
            if let Some(field) = item
                .downcast_ref::<gtk::ListItem>()
                .and_then(gtk::ListItem::item)
                .and_downcast::<glib::BoxedAnyObject>()
            {
                field.borrow::<DetailField>().value_label.set(None);
            }
            if let Some(page) = weak.upgrade() {
                page.unmount_inline(Some(&label));
                page.schedule_edit_viewport();
            }
        }
        grid_style::reset_value(&label);
    });
    factory
}

pub(crate) fn confirm_discard_all(
    parent: &impl IsA<gtk::Widget>,
    body: &str,
    discard: impl Fn() + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(l10n::t("status_bar.discard_title")), Some(body));
    dialog.add_response("cancel", l10n::t("data_page.btn_cancel"));
    dialog.add_response("discard", l10n::t("status_bar.discard_confirm"));
    dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "discard" {
            discard();
        }
    });
    dialog.present(Some(parent));
}

fn header_title_text(column: &TableColumn, marker: &str) -> String {
    let base = if column.type_label.trim().is_empty() {
        column.name.clone()
    } else {
        format!("{} · {}", column.name, column.type_label)
    };
    if marker.is_empty() {
        base
    } else {
        format!("{base} {marker}")
    }
}

fn top_button(icon: &str, name: &str, text: Option<&str>) -> gtk::Button {
    let button = if let Some(text) = text {
        gtk::Button::builder()
            .child(&tool_label(icon, text, false))
            .build()
    } else {
        let button = crate::icons::button(icon, name);
        button.remove_css_class(crate::icons::BUTTON_CLASS);
        button.add_css_class("table-top-icon");
        button
    };
    button.add_css_class("table-top-action");
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(name));
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

fn tool_trigger(icon: &str, name: &str) -> gtk::Button {
    let button = top_button(icon, name, None);
    button.add_css_class("flat");
    button.add_css_class("table-tool-button");
    button.add_css_class("table-tool-trigger");
    button
}

fn tool_entry(icon: &str, name: &str, detail: Option<&str>) -> gtk::Button {
    let row = tool_label(icon, name, true);
    if let Some(detail) = detail {
        let extension = gtk::Label::new(Some(detail));
        extension.add_css_class("table-tool-caption");
        row.append(&extension);
        let next = gtk::Image::from_icon_name("go-next-symbolic");
        next.add_css_class("table-tool-glyph");
        next.add_css_class("table-tool-caption");
        row.append(&next);
    }
    let button = gtk::Button::builder().child(&row).build();
    button.add_css_class("flat");
    button.add_css_class("table-tool-button");
    button.add_css_class("table-tool-entry");
    let accessible_name = detail.map_or_else(|| name.to_owned(), |ext| format!("{name} ({ext})"));
    button.update_property(&[gtk::accessible::Property::Label(&accessible_name)]);
    button
}

fn tool_icon_button(icon: &str, label: &str) -> gtk::Button {
    let image = gtk::Image::from_icon_name(icon);
    image.add_css_class("table-tool-glyph");
    let button = gtk::Button::builder().child(&image).build();
    button.add_css_class("flat");
    button.add_css_class("table-tool-button");
    button.add_css_class("table-tool-icon");
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

fn tool_label(icon: &str, text: &str, expand: bool) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(metrics().icon_box);
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_hexpand(expand);
    if expand {
        image.set_pixel_size(-1);
        image.add_css_class("table-tool-glyph");
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    }
    row.append(&image);
    row.append(&label);
    row
}

/// Shared native popover frame. The header and footer stay available while its body scrolls.
fn tool_panel(tool: TopTool, state: Option<&gtk::Label>) -> (gtk::Popover, gtk::Box) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
    let header = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
    let title = tool_label(tool.icon(), tool.label(), true);
    title.set_hexpand(true);
    title.add_css_class("table-tool-title");
    header.append(&title);
    if let Some(state) = state {
        state.add_css_class("table-tool-caption");
        header.append(state);
    }
    let close = tool_icon_button("window-close-symbolic", l10n::t("data_page.top_close"));
    header.append(&close);
    card.append(&header);
    let popover = gtk::Popover::builder()
        .autohide(true)
        .position(gtk::PositionType::Bottom)
        .child(&card)
        .build();
    popover.add_css_class("table-tool-panel");
    popover.update_property(&[gtk::accessible::Property::Label(tool.label())]);
    let panel = popover.downgrade();
    close.connect_clicked(move |_| {
        if let Some(panel) = panel.upgrade() {
            panel.popdown();
        }
    });
    (popover, card)
}

fn tool_scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(metrics().column_list_max_height)
        .child(child)
        .build()
}

fn tool_footer() -> (gtk::Box, gtk::Label) {
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
    footer.add_css_class("table-tool-footer");
    let summary = gtk::Label::new(None);
    summary.add_css_class("table-tool-caption");
    summary.set_hexpand(true);
    summary.set_xalign(0.0);
    summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
    footer.append(&summary);
    (footer, summary)
}

fn tool_clear_action() -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("flat");
    button.add_css_class("table-tool-button");
    button.add_css_class("table-tool-secondary");
    button
}

fn tool_actions(card: &gtk::Box) -> (gtk::Label, gtk::Button, gtk::Button) {
    let (footer, summary) = tool_footer();
    let clear = tool_clear_action();
    clear.set_label(l10n::t("data_page.fs_clear"));
    let apply = gtk::Button::with_label(l10n::t("data_page.fs_apply"));
    apply.add_css_class("suggested-action");
    apply.add_css_class("table-tool-button");
    apply.add_css_class("table-tool-primary");
    footer.append(&clear);
    footer.append(&apply);
    card.append(&footer);
    (summary, clear, apply)
}

fn tool_add(name: &str) -> gtk::Button {
    let button = tool_entry("list-add-symbolic", name, None);
    button.remove_css_class("table-tool-entry");
    button.add_css_class("table-tool-add");
    button.set_halign(gtk::Align::Start);
    button
}

fn tool_dropdown(values: &[&str], selected: usize, tooltip: &str, field: bool) -> gtk::DropDown {
    let dropdown = gtk::DropDown::from_strings(values);
    dropdown.set_selected(u32::try_from(selected).unwrap_or(gtk::INVALID_LIST_POSITION));
    dropdown.set_tooltip_text(Some(tooltip));
    dropdown.set_hexpand(field);
    dropdown.add_css_class("table-tool-field");
    if field {
        // Use an ellipsized button label. The list retains the complete field names.
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_width_chars(5);
            label.set_max_width_chars(12);
            item.set_child(Some(&label));
        });
        factory.connect_bind(|_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let (Some(label), Some(value)) = (
                item.child().and_downcast::<gtk::Label>(),
                item.item().and_downcast::<gtk::StringObject>(),
            ) {
                label.set_label(value.string().as_str());
            }
        });
        dropdown.set_list_factory(dropdown.factory().as_ref());
        dropdown.set_factory(Some(&factory));
    }
    dropdown
}

fn tool_error() -> gtk::Label {
    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    error
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopTool {
    Filter,
    Sort,
    Columns,
    Export,
}

impl TopTool {
    const ALL: [Self; 4] = [Self::Filter, Self::Sort, Self::Columns, Self::Export];

    fn icon(self) -> &'static str {
        use crate::icons;
        match self {
            Self::Filter => icons::FILTER,
            Self::Sort => icons::SORT,
            Self::Columns => icons::COLUMNS,
            Self::Export => icons::EXPORT,
        }
    }

    fn label(self) -> &'static str {
        l10n::t(match self {
            Self::Filter => "data_page.fs_label",
            Self::Sort => "data_page.sort_label",
            Self::Columns => "data_page.cc_label",
            Self::Export => "data_page.export_label",
        })
    }
}

/// Candidate owned by this page until the worker acknowledges the same request.
struct PendingBrowse {
    request: u64,
    tool: TopTool,
    spec: BrowseSpec,
    filter: FilterSet,
    sort: SortOrder,
}

struct ConditionRow {
    container: gtk::Box,
    column: gtk::DropDown,
    operator: gtk::DropDown,
    value: gtk::Entry,
    explicit_blank: Option<Condition>,
}

/// 空清单的说明行：不加这一行的话，用户分不清「没有条件」和「没渲染出来」。
fn empty_hint(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label.add_css_class("table-tool-empty");
    label
}

/// 排序方向文案：`asc` / `desc`（SQL 词，不翻译、不加图标）。
/// 数据页。
pub struct DataPage {
    root: gtk::Box,
    /// 单行表格工具条，由事务、过程状态和工具入口组成。
    controls_row: gtk::Box,
    txn_group: gtk::Box,
    tool_group: gtk::Box,
    toolbar_allocation: gtk::DrawingArea,
    more_button: gtk::Button,
    more_panel: gtk::Popover,
    more_entries: Vec<gtk::Button>,
    active_tool: Cell<Option<TopTool>>,
    txn_indicator: gtk::Label,
    top_images: Vec<gtk::Image>,
    /// 工具条中间可缩放的过程状态，包含 spinner 与完整可访问消息。
    status_cluster: gtk::Box,
    /// 常驻**状态圆点**的命中区（24 × 24，§11）：tooltip 里是原来那两段文案。
    ///
    /// 它取代了工具条上「自动提交」与「脏行 N · 待提交 M 条」两段常驻文字：视觉只是
    /// 一枚 7px 的实心圆（`layout::STATUS_DOT_DIAMETER`，约漏斗墨迹的一半），
    /// 悬停读到「事务中 · 脏行 3 · 待提交 2 条」+ 状态说明。
    status_dot: gtk::Button,
    /// 圆点本体（视觉直径 7px、灰 / 棕 / 红三态挂 CSS class；不参与命中区计算）。
    status_dot_core: gtk::Box,
    /// 数据网格的滚动容器（布局自检按视口算，不按全部列的自然宽度）。
    grid_scroll: gtk::ScrolledWindow,
    grid_empty: gtk::Label,
    page_max_number: Cell<u64>,
    /// 表格区里的**视图切换栈**：`grid` = 按行浏览（默认），`detail` = 单行「字段 / 值」。
    view_stack: gtk::Stack,
    /// Detail rows reference fields in the same data row as the browsing grid.
    detail_store: gio::ListStore,
    /// 「字段 / 值」视图的表格（列在 `Rc<Self>` 建好后才挂：编辑回调要持有页面）。
    detail_grid: gtk::ColumnView,
    detail_scroll: gtk::ScrolledWindow,
    /// 当前字段/值视图的稳定行身份。
    detail_row: Cell<Option<RowId>>,
    /// 当前展示形式（false = 按行浏览，默认）。
    detail_mode: Cell<bool>,
    recovery: gtk::Button,
    status: gtk::Label,
    /// 脏行计数文案（`脏行 N · 待提交 M 条`）。
    ///
    /// 它**不再可见**：只作为唯一文案来源——状态圆点的 tooltip 由它拼出，QA 断言
    /// （`qa_observe().status_row_txn` 与「脏行」文案）也读它。控件仍在控件树里
    /// （挂在不可见的宿主盒里），只是不参与布局。
    dirty_label: gtk::Label,
    /// **常驻**事务徽标的文案源（自动提交 / 事务中 / 事务中（只读）/ 事务失败）。
    ///
    /// 事务状态是这一页的会话属性，用户不该靠「按钮少了一个」去反推。但从 v0.2.4
    /// 起它不再占可见文案：文案与 CSS 类照样更新，供状态圆点的 tooltip 与 QA 断言
    /// 读取（`qa_observe().status_row_txn` 读的还是这个控件的文本，所以断言路径不变）。
    txn_label: gtk::Label,
    spinner: gtk::Spinner,
    grid: gtk::ColumnView,
    /// 内容区：占位页 / 数据网格。
    content: gtk::Stack,
    placeholder: adw::StatusPage,
    /// Native projection of an explicit Rows selection.
    selection: gtk::MultiSelection,
    mixed: RefCell<GridSelection>,
    active_edit: RefCell<Option<ActiveEdit>>,
    input_revision: Cell<u64>,
    edit_viewport_pending: Cell<bool>,
    edit_parked_focus: Cell<bool>,
    full_edit_suspended: Cell<bool>,
    history: History,
    undo_action: gio::SimpleAction,
    write_outcome_unknown: Cell<bool>,
    syncing_selection: Cell<bool>,
    store: DataRowStore,
    errors: gtk::ListBox,
    errors_scroll: gtk::ScrolledWindow,
    buttons: DataButtons,
    readonly_check: gtk::CheckButton,
    draft: RefCell<Option<TableDraft>>,
    badge: RefCell<TransactionBadge>,
    state: Cell<DataState>,
    columns: RefCell<Vec<TableColumn>>,
    table: RefCell<Option<TableEntry>>,
    /// 已建的数据列对象（顺序 = `columns`；QA 用它把某列滚进可视区）。
    header_columns: RefCell<Vec<gtk::ColumnViewColumn>>,
    /// 只读原因（表级；只读事务由徽标另行判定）。
    read_only_cause: RefCell<Option<ReadOnlyCause>>,
    /// 是否还有更多页。
    has_more: Cell<bool>,
    /// 是否有一页在途。
    loading_page: Cell<bool>,
    /// 是否有 RPC 在途（提交/事务按钮忙碌态）。
    busy: Cell<bool>,
    /// 分页器状态（offset / 总数三态 / 本页行数）。
    pager: Cell<PagerState>,
    /// 排序状态（列头点击 / 筛选面板共用）。
    sort: RefCell<SortOrder>,
    /// 筛选条件（界面清单）。
    filter: RefCell<FilterSet>,
    /// 与 worker 最后成功的查询对应的完整筛选和排序。
    applied_browse: RefCell<BrowseSpec>,
    pending_browse: RefCell<Option<PendingBrowse>>,
    browse_request_id: Cell<u64>,
    structure_stale: Cell<bool>,
    reconnecting: Cell<bool>,
    reconnect_frozen: Cell<bool>,
    structure_missing: Cell<bool>,
    structure_request: Cell<Option<u64>>,
    checking_structure: Cell<bool>,
    retry_structure_at_current_offset: Cell<bool>,
    /// 驱动能力位（false 时隐藏排序/筛选/总数入口）。
    capabilities: Cell<BrowseCapabilities>,
    /// 列显隐只影响网格呈现，导出与整行复制仍使用完整字段。
    visibility: RefCell<ColumnVisibility>,
    /// 「CC」按钮：列显隐浮层。
    cc_button: gtk::Button,
    /// 列显隐浮层卡片。
    /// 列显隐弹层（挂在眼睛按钮上的 `GtkPopover`，与筛选面板同一形态）。
    cc_popover: gtk::Popover,
    /// 列显隐浮层里的复选控件（顺序 = `columns`）。
    cc_checks: RefCell<Vec<gtk::CheckButton>>,
    /// 列显隐浮层里的清单容器。
    cc_list: gtk::Box,
    cc_search: gtk::SearchEntry,
    cc_count: gtk::Label,
    cc_bulk: gtk::Button,
    cc_syncing: Cell<bool>,
    /// 「FS」按钮：筛选与排序面板。
    fs_button: gtk::Button,
    sort_button: gtk::Button,
    sort_panel: gtk::Popover,
    sort_state: gtk::Label,
    sort_summary: gtk::Label,
    sort_add: gtk::Button,
    sort_error: gtk::Label,
    fs_body: gtk::Box,
    sort_body: gtk::Box,
    fs_apply: gtk::Button,
    sort_apply: gtk::Button,
    fs_clear: gtk::Button,
    sort_clear: gtk::Button,
    sort_draft_ready: Cell<bool>,
    /// 筛选面板的 popover（挂在漏斗按钮上）。
    fs_popover: gtk::Popover,
    /// 筛选面板：错误提示。
    fs_error: gtk::Label,
    /// 筛选面板：已添加条件列表（普通 Box：行高 24，与对象树一致）。
    fs_conditions: gtk::Box,
    /// 筛选面板标题条右侧的状态文案（`已应用` / `有未应用的更改`）。
    fs_state: gtk::Label,
    fs_summary: gtk::Label,
    condition_rows: RefCell<Vec<ConditionRow>>,
    condition_empty: gtk::Label,
    tool_scrollers: [gtk::ScrolledWindow; 3],
    /// 排序区：排序键列表（同「条件列表」的密度）。
    fs_sort_list: gtk::Box,
    /// 面板草稿：排序键（点「应用」才写回 [`Self::sort`]）。
    fs_sort_draft: RefCell<SortOrder>,
    /// 表头上方的常驻徽标（只读 / 无主键 / 视图 / 无权限 / 未统计）。
    badges_row: gtk::Box,
    /// User widths retain their original density to avoid round-trip drift.
    user_widths: RefCell<Vec<Option<(i32, Tier)>>>,
    /// Widths measured from the current page and density, never from bound widgets.
    fitted_widths: RefCell<Vec<Option<i32>>>,
    /// Invalidates scheduled sizing when a newer page/density replaces it.
    sizing_generation: Cell<u64>,
    /// 正在由代码写 `fixed-width`（自动列宽 / 双击自适应）：`notify::fixed-width`
    /// 回调据此区分「用户拖的」与「我们设的」，不会把自动宽度记成用户宽度。
    applying_width: Cell<bool>,
    /// 上次记日志时的「开始事务被未提交更改挡住」条数（只在状态切换时打一行）。
    begin_blocked_logged: Cell<usize>,
    /// 当前是否因权限不足进入只读（错误码含 permission）。
    permission_denied: Cell<bool>,
    /// 正在提交的批次（用于把逐行结果映射回行号）。
    pending_batch: RefCell<Option<ChangeBatch>>,
    /// 在途提交批次的状态快照（worker 推来；按钮文案与「取消提交」入口都由它决定）。
    submit: RefCell<Option<SubmitSnapshot>>,
    /// 新行草稿（「新增行」之后存在；提交成功或放弃后清空）。
    insert: RefCell<Option<InsertDraft>>,
    /// 插入成功后才提交的脏行批次（一次「提交更改」里插入先行，避免半套写入）。
    /// Present from dispatch to settlement, even when there are no follow-up edits.
    pending_insert: RefCell<Option<ChangeBatch>>,
    /// 当前会话驱动 ID（隔离级别能力按驱动判定）。
    driver_id: RefCell<Option<String>>,
    transactions_supported: Cell<bool>,
    transaction_unconfirmed: Cell<bool>,
    previous_transaction_unconfirmed: Cell<bool>,
    /// 「开始事务」卡片（页内模态，见 [`DataPage::open_txn_chooser`]）。
    txn_card: gtk::Box,
    /// 卡片里的隔离级别选项容器（每次打开按驱动重建）。
    txn_options: gtk::Box,
    /// 卡片里的选项控件与当前选中级别。
    isolation_choices: RefCell<Vec<(IsolationLevel, gtk::CheckButton)>>,
    isolation_selected: Cell<IsolationLevel>,
    /// 卡片底部的确认按钮（QA 与用户都点它）。
    txn_confirm: gtk::Button,
    /// 卡片里的说明行（驱动能力 / 不可用原因）。
    txn_note: gtk::Label,
    /// QA：风险确认对话框自动点「确认提交」（仍走同一个对话框路径）。
    qa_auto_confirm: Cell<bool>,
    /// QA：一次运行只编排一次打开后的动作（重新浏览不能再插一行）。
    qa_steps_done: Cell<bool>,
    /// 状态栏观察者：数据页每次刷新按钮/状态后回调一次（六区域外壳用）。
    status_observer: RefCell<Option<StatusObserver>>,
    /// 最后一次成功读取数据的时间（状态栏「最后刷新」）。
    last_read: RefCell<Option<DataRead>>,
    browse_edit_proof: RefCell<String>,
    edit_reload_required: Cell<bool>,
    read_failed: Cell<bool>,
    /// 最近一次读取完成时的摘要（`本页 500 行 · 还有下一页` / `空表`）。
    ///
    /// 它**不占可见文案**（行数/页码/总数只在状态栏出现一次），只进状态栏那格
    /// 「记录位置」的 tooltip，用来解释数字的来历。
    last_load_note: RefCell<String>,
    /// 最近一次**已发生**的操作结果（「第 N 行已标记删除（提交前可撤销）」
    /// 「已放弃未提交的更改（含新增行）」）。
    ///
    /// 它**不占可见文案**（见 [`DataPage::note_action`]）：只拼进状态圆点的 tooltip
    /// 末段「最近一次操作：…」。这些句子回答的是「刚才那一下做了什么」，用户要复核
    /// 时悬停圆点即可；动作行上只留「正在…」这类有时效的消息与 warning / error。
    last_action_note: RefCell<String>,
    /// 当前打开着的行右键菜单（再次右键 / 关闭标签时先 popdown）。
    ///
    /// 菜单是**纯控件**（`GtkPopover` + 扁平按钮 + 悬停展开的二级 popover），
    /// 不挂 `gio::SimpleAction`：action 名要靠 `gio::Menu` 模型解析，一旦解析不到，
    /// 条目看着能点、点了什么都不发生（v0.2.5 首版就是这样失效的）。
    row_menu: RefCell<Option<Rc<crate::context_menu::ContextMenu>>>,
    clipboard: clipboard::ClipboardState,
    /// 当前菜单里的条目（文案 → 按钮）：QA 的 `--qa-row-menu-pick` 用它点同一个按钮。
    callbacks: DataCallbacks,
}

struct DataButtons {
    begin: gtk::Button,
    commit_txn: gtk::Button,
    rollback: gtk::Button,
    /// 导出菜单（v0.2.5：CSV / INSERT 语句 / 转储表三项）。
    ///
    /// 「撤销」「删除」两个文字按钮已从这一行删掉：两个动作仍在状态栏行操作组
    /// （`↶` / `−`），删除另有数据行右键菜单「删除行」。「提交更改」也已移除，
    /// 提交统一由状态栏行操作组「应用（✓）」承担，这一行只留事务动作。
    export: gtk::Button,
    export_panel: gtk::Popover,
    export_rows_buttons: [gtk::Button; 2],
    export_dump: gtk::Button,
}

impl DataPage {
    /// 构建数据页（不发起任何 RPC）。
    pub fn new(callbacks: DataCallbacks) -> Rc<Self> {
        install_css();

        let begin = top_button(
            crate::icons::TX_BEGIN,
            l10n::t("data_page.txn_begin"),
            Some(l10n::t("data_page.top_tx")),
        );
        begin.set_visible(false);
        let readonly_check = gtk::CheckButton::with_label(l10n::t("data_page.txn_readonly_check"));
        readonly_check.set_tooltip_text(Some(l10n::t("data_page.txn_readonly_check_tip")));
        let commit_txn = top_button(
            crate::icons::TX_COMMIT,
            l10n::t("data_page.txn_commit_btn"),
            Some(l10n::t("data_page.top_commit")),
        );
        let rollback = top_button(
            crate::icons::TX_ROLLBACK,
            l10n::t("data_page.txn_rollback_btn"),
            Some(l10n::t("data_page.top_rollback")),
        );
        rollback.add_css_class("flat");
        rollback.add_css_class("table-top-rollback");
        commit_txn.set_visible(false);
        rollback.set_visible(false);
        let txn_indicator = gtk::Label::new(Some(l10n::t("data_page.top_tx")));
        txn_indicator.set_visible(false);

        let [fs_button, sort_button, cc_button, export] =
            TopTool::ALL.map(|tool| tool_trigger(tool.icon(), tool.label()));
        let more_button = tool_trigger("view-more-symbolic", l10n::t("data_page.top_more"));
        for button in [&fs_button, &sort_button, &cc_button, &more_button] {
            button.set_visible(false);
        }
        let more_list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
        let more_panel = gtk::Popover::builder().child(&more_list).build();
        more_panel.add_css_class("table-tool-panel");
        more_panel.add_css_class("table-tool-more");
        more_panel.set_parent(&more_button);
        let more_entries: Vec<gtk::Button> = TopTool::ALL
            .into_iter()
            .map(|tool| {
                let item = tool_entry(tool.icon(), tool.label(), None);
                more_list.append(&item);
                item
            })
            .collect();
        let top_images = [&begin, &commit_txn, &rollback]
            .into_iter()
            .filter_map(|button| button.child()?.first_child()?.downcast::<gtk::Image>().ok())
            .chain(
                [&fs_button, &sort_button, &cc_button, &export, &more_button]
                    .into_iter()
                    .filter_map(|button| button.child()?.downcast::<gtk::Image>().ok()),
            )
            .collect();

        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);
        spinner.set_valign(gtk::Align::Center);

        let status = gtk::Label::new(Some(l10n::t("data_page.status_welcome")));
        status.set_xalign(0.0);
        status.add_css_class("caption");
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_single_line_mode(true);
        // 过程消息只是「这一刻在做什么」：放宽到 24 字（CJK）就够读，再长就让位给
        // 事务徽标与脏行计数——960×640 下这一行还要放 5 个动作按钮 + 3 个图标。
        status.set_max_width_chars(24);
        status.set_valign(gtk::Align::Center);

        // 「脏行 N · 待提交 M 条」：从 v0.2.4 起**不再可见**，只作状态圆点 tooltip 的
        // 文案来源（与 QA 断言读的同一份字符串）。仍按完整句子拼，不做省略号——
        // tooltip 没有宽度压力。
        let dirty_label = gtk::Label::new(Some(&l10n::tf_n(
            "data_page.dirty_plain",
            0,
            &[
                ("dirty", "0".to_owned()),
                ("pending", "0".to_owned()),
                ("insert_note", String::new()),
            ],
        )));
        dirty_label.set_xalign(0.0);
        dirty_label.add_css_class("dim-label");
        dirty_label.add_css_class("caption");
        dirty_label.set_valign(gtk::Align::Center);

        // 常驻事务徽标的文案源（四态），同样只进 tooltip。
        let txn_label = gtk::Label::new(Some(l10n::t("data_page.txn_autocommit")));
        txn_label.set_xalign(1.0);
        txn_label.add_css_class("caption");
        txn_label.set_visible(false);
        txn_label.set_valign(gtk::Align::Center);

        // 状态圆点（v0.2.4）：把上面两段常驻文字收成一枚实心小圆点。
        //
        // - 视觉：直径 `layout::STATUS_DOT_DIAMETER`（7px ≈ 漏斗墨迹 12×11 的一半），
        //   由 CSS 上色（`.sqarvo-status-dot`：灰 = 没有未提交的更改、也没有打开的事务；
        //   棕 = 事务已打开；accent 底 = 有脏行 / 新行）。
        // - 命中区：24 × 24（§11），视觉小、hover 区不小；tooltip 里是原来的两段
        //   文案 + 事务状态说明（`sync_status_dot` 实时刷新）。
        // - 不做成可点动作：`set_focusable(false)` 让它不进 Tab 序列，但仍在无障碍
        //   树里（`update_property(Label)` 与 tooltip 同一句），鼠标与读屏都拿得到状态。
        let status_dot_core = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        status_dot_core.add_css_class("sqarvo-status-dot");
        status_dot_core
            .set_size_request(metrics().status_dot_diameter, metrics().status_dot_diameter);
        status_dot_core.set_halign(gtk::Align::Center);
        status_dot_core.set_valign(gtk::Align::Center);
        let status_dot = gtk::Button::new();
        status_dot.add_css_class("flat");
        status_dot.add_css_class(crate::theme::STATUS_DOT_BUTTON_CLASS);
        status_dot.set_child(Some(&status_dot_core));
        status_dot.set_size_request(crate::layout::MIN_TARGET, crate::layout::MIN_TARGET);
        status_dot.set_valign(gtk::Align::Center);
        status_dot.set_focusable(false);
        status_dot.set_focus_on_click(false);
        status_dot.set_visible(false);

        // 常驻徽标行（#118 要求 10）：只读 / 无主键 / 视图 / 无权限 / 未统计。
        //
        // 放在表头之上、且**不随状态变化消失**：用户不用去看禁用的按钮猜为什么不能编辑。
        let badges_row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        badges_row.set_margin_start(gap(Gap::Xl));
        badges_row.set_margin_end(gap(Gap::Xl));
        badges_row.set_margin_bottom(gap(Gap::Xs));
        badges_row.set_visible(false);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, metrics().table_top_group_gap);
        controls.add_css_class("sqarvo-table-actions");
        let txn_group = gtk::Box::new(gtk::Orientation::Horizontal, metrics().table_top_item_gap);
        txn_group.set_valign(gtk::Align::Center);
        for widget in [
            begin.upcast_ref::<gtk::Widget>(),
            status_dot.upcast_ref(),
            txn_indicator.upcast_ref(),
            commit_txn.upcast_ref(),
            rollback.upcast_ref(),
        ] {
            txn_group.append(widget);
        }
        controls.append(&txn_group);

        let recovery = gtk::Button::with_label(l10n::t("shell.recovery_btn_restart"));
        recovery.add_css_class("flat");
        recovery.set_visible(false);
        let status_cluster = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(gap(Gap::Sm))
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        status_cluster.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.toolbar_status",
        ))]);
        status_cluster.add_css_class("sqarvo-table-status");
        status_cluster.set_hexpand(true);
        status_cluster.set_valign(gtk::Align::Center);
        status_cluster.append(&spinner);
        status_cluster.append(&status);
        status_cluster.append(&recovery);
        controls.append(&status_cluster);

        let tool_group = gtk::Box::new(gtk::Orientation::Horizontal, metrics().table_top_item_gap);
        for button in [&fs_button, &sort_button, &cc_button, &export, &more_button] {
            tool_group.append(button);
        }
        controls.append(&tool_group);
        // Use allocated workspace width for overflow without feeding the four-tool size
        // into the shell's minimum-width calculation.
        let toolbar_allocation = gtk::DrawingArea::new();
        toolbar_allocation.set_can_target(false);
        let toolbar = gtk::Overlay::new();
        toolbar.set_child(Some(&toolbar_allocation));
        toolbar.add_overlay(&controls);

        let errors = gtk::ListBox::new();
        errors.set_selection_mode(gtk::SelectionMode::None);
        errors.add_css_class("boxed-list");
        let errors_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .max_content_height(140)
            .min_content_height(60)
            .child(&errors)
            .build();
        errors_scroll.set_margin_start(gap(Gap::Xl));
        errors_scroll.set_margin_end(gap(Gap::Xl));
        errors_scroll.set_margin_bottom(gap(Gap::Sm));
        errors_scroll.set_visible(false);

        let store = DataRowStore::default();
        // GTK keeps its native row selection and accessibility model.
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let grid = grid_style::view(selection.clone());
        grid.set_tab_behavior(gtk::ListTabBehavior::Item);
        grid.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.grid_name",
        ))]);
        // 横向滚动条必须**常驻可见**：GTK4 默认的 overlay 滚动条会在指针离开后
        // 淡出，宽表在「默认窗口滚动到最右 → 最大化」后只剩几十像素可滚，用户既看
        // 不到条也回不到第一列（workspace-model §6 要求横向滚动条始终可用）。
        // 只在表格 / 结果容器上关闭 overlay，不影响侧栏、面板等系统惯例。
        let scroll = grid_style::viewport(&grid);

        // 表头只有一行：「列名 · 原始类型」（列宽自动按内容测量，见
        // `auto_size_columns`）。GTK 4.22 的 `GtkColumnView` 没有「每列表头控件」的
        // API，所以合并写在 `GtkColumnViewColumn::set_title` 的文本上，点击手势挂在
        // 布局后的标题按钮上（见 `refresh_header_tooltips`）。
        let grid_page = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        grid_page.set_vexpand(true);

        // 两种展示形式共用工作区；单行详情继续使用原有网格度量。
        let detail_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let detail_selection = gtk::NoSelection::new(Some(detail_store.clone()));
        let detail_grid = grid_style::view(detail_selection);
        detail_grid.set_tab_behavior(gtk::ListTabBehavior::Item);
        detail_grid.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.detail_grid_name",
        ))]);
        let detail_scroll = grid_style::viewport(&detail_grid);

        let view_stack = gtk::Stack::new();
        view_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        view_stack.set_transition_duration(120);
        view_stack.set_vexpand(true);
        let grid_empty = gtk::Label::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .visible(false)
            .css_classes(["dim-label"])
            .build();
        let grid_overlay = grid_style::frame(&scroll);
        grid_overlay.add_overlay(&grid_empty);
        view_stack.add_named(&grid_overlay, Some("grid"));
        view_stack.add_named(&grid_style::frame(&detail_scroll), Some("detail"));
        view_stack.set_visible_child_name("grid");
        grid_page.append(&view_stack);

        let placeholder = adw::StatusPage::builder()
            .title(l10n::t("data_page.placeholder_no_table"))
            .description(l10n::t("data_page.placeholder_no_table_desc"))
            .build();
        let placeholder_icon = gtk::Image::from_icon_name("x-office-spreadsheet-symbolic");
        placeholder_icon.set_pixel_size(metrics().empty_icon_px);
        placeholder.set_child(Some(&placeholder_icon));

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&placeholder, Some("placeholder"));
        stack.add_named(&grid_page, Some("grid"));
        stack.set_visible_child_name("placeholder");

        let (cc_popover, cc_card) = tool_panel(TopTool::Columns, None);
        let cc_search = gtk::SearchEntry::new();
        cc_search.add_css_class("table-tool-field");
        cc_search.set_placeholder_text(Some(l10n::t("data_page.cc_search")));
        cc_search.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.cc_search",
        ))]);
        let cc_list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
        let (cc_footer, cc_count) = tool_footer();
        let cc_bulk = tool_clear_action();
        cc_footer.append(&cc_bulk);
        cc_card.append(&cc_search);
        let cc_scroll = tool_scroll(&cc_list);
        cc_card.append(&cc_scroll);
        cc_card.append(&cc_footer);

        let fs_state = gtk::Label::new(None);
        let (fs_popover, fs_card) = tool_panel(TopTool::Filter, Some(&fs_state));
        let fs_add = tool_add(l10n::t("data_page.fs_add_condition"));
        let fs_conditions = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let fs_body = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let condition_empty = empty_hint(l10n::t("data_page.fs_conditions_empty"));
        fs_conditions.append(&condition_empty);
        let condition_scroll = tool_scroll(&fs_conditions);
        fs_body.append(&condition_scroll);
        fs_body.append(&fs_add);
        let fs_error = tool_error();
        fs_card.append(&fs_body);
        fs_card.append(&fs_error);
        let (fs_summary, fs_clear, fs_apply) = tool_actions(&fs_card);

        let sort_state = gtk::Label::new(None);
        let (sort_panel, sort_card) = tool_panel(TopTool::Sort, Some(&sort_state));
        let sort_add = tool_add(l10n::t("data_page.fs_add_sort"));
        let fs_sort_list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let sort_body = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let sort_scroll = tool_scroll(&fs_sort_list);
        sort_body.append(&sort_scroll);
        sort_body.append(&sort_add);
        let sort_error = tool_error();
        sort_card.append(&sort_body);
        sort_card.append(&sort_error);
        let (sort_summary, sort_clear, sort_apply) = tool_actions(&sort_card);

        let (export_panel, export_card) = tool_panel(TopTool::Export, None);
        let export_list = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
        let [csv, insert_export, export_dump] = [
            (
                ".csv",
                "data_page.top_export_csv",
                "data_page.export_menu_csv_desc",
            ),
            (
                ".sql",
                "data_page.top_export_insert",
                "data_page.export_menu_insert_desc",
            ),
            (
                ".sql",
                "data_page.top_export_dump",
                "data_page.export_menu_dump_desc",
            ),
        ]
        .map(|(extension, name, tip)| {
            let button = tool_entry(TopTool::Export.icon(), l10n::t(name), Some(extension));
            button.set_tooltip_text(Some(l10n::t(tip)));
            export_list.append(&button);
            button
        });
        export_card.append(&export_list);

        let overlay = gtk::Overlay::new();
        overlay.set_vexpand(true);
        overlay.set_child(Some(&stack));

        // 保留既有事务配置和隔离级别行为。选项可滚动，确认与取消保持可达。
        let txn_title = gtk::Label::new(Some(l10n::t("data_page.txn_begin")));
        txn_title.add_css_class("sqarvo-heading");
        txn_title.set_xalign(0.0);
        let txn_close = gtk::Button::from_icon_name("window-close-symbolic");
        txn_close.add_css_class("flat");
        txn_close.set_tooltip_text(Some(l10n::t("data_page.txn_cancel_tip")));
        let txn_header = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
        txn_header.append(&txn_title);
        txn_title.set_hexpand(true);
        txn_header.append(&txn_close);

        let txn_note = gtk::Label::new(None);
        txn_note.set_xalign(0.0);
        txn_note.set_wrap(true);
        txn_note.add_css_class("dim-label");
        txn_note.add_css_class("caption");

        let txn_options = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
        txn_options.set_margin_top(gap(Gap::Xs));

        let txn_confirm = gtk::Button::with_label(l10n::t("data_page.txn_begin"));
        txn_confirm.add_css_class("suggested-action");
        let txn_cancel = gtk::Button::with_label(l10n::t("data_page.btn_cancel"));
        let txn_buttons = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        txn_buttons.set_halign(gtk::Align::End);
        txn_buttons.append(&txn_cancel);
        txn_buttons.append(&txn_confirm);

        let txn_card = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        txn_card.add_css_class("sqarvo-column-info");
        txn_card.set_size_request(metrics().filter_panel_width, -1);
        txn_card.set_halign(gtk::Align::Center);
        txn_card.set_valign(gtk::Align::Start);
        // 让开窗口外壳（64）：事务卡片留在数据区中部，不钻到工具条下面。
        txn_card.set_margin_top(metrics().transaction_popover_top_margin);
        txn_card.set_visible(false);
        txn_card.append(&txn_header);
        txn_card.append(&readonly_check);
        let txn_body = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        txn_body.append(&txn_note);
        txn_body.append(&txn_options);
        txn_card.append(&tool_scroll(&txn_body));
        txn_card.append(&txn_buttons);
        overlay.add_overlay(&txn_card);

        let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        root.set_vexpand(true);
        root.set_valign(gtk::Align::Fill);
        root.append(&toolbar);
        root.append(&badges_row);
        root.append(&errors_scroll);
        root.append(&overlay);

        let page = Rc::new(Self {
            root,
            controls_row: controls,
            txn_group,
            tool_group,
            toolbar_allocation: toolbar_allocation.clone(),
            more_button,
            more_panel,
            more_entries,
            active_tool: Cell::new(None),
            txn_indicator,
            top_images,
            status_cluster: status_cluster.clone(),
            status_dot,
            status_dot_core,
            grid_scroll: scroll.clone(),
            grid_empty,
            page_max_number: Cell::new(0),
            view_stack,
            detail_store,
            detail_grid,
            detail_scroll,
            detail_row: Cell::new(None),
            detail_mode: Cell::new(false),
            recovery,
            status,
            dirty_label,
            txn_label,
            spinner,
            grid: grid.clone(),
            content: stack.clone(),
            placeholder: placeholder.clone(),
            selection: selection.clone(),
            mixed: RefCell::default(),
            active_edit: RefCell::new(None),
            input_revision: Cell::new(0),
            edit_viewport_pending: Cell::new(false),
            edit_parked_focus: Cell::new(false),
            full_edit_suspended: Cell::new(false),
            history: History::default(),
            undo_action: gio::SimpleAction::new("undo", None),
            write_outcome_unknown: Cell::new(false),
            syncing_selection: Cell::new(false),
            store,
            errors,
            errors_scroll,
            buttons: DataButtons {
                begin,
                commit_txn,
                rollback,
                export,
                export_panel,
                export_rows_buttons: [csv, insert_export],
                export_dump,
            },

            readonly_check,
            draft: RefCell::new(None),
            badge: RefCell::new(TransactionBadge::new()),
            state: Cell::new(DataState::Idle),
            columns: RefCell::new(Vec::new()),
            table: RefCell::new(None),
            header_columns: RefCell::new(Vec::new()),
            read_only_cause: RefCell::new(None),
            has_more: Cell::new(false),
            loading_page: Cell::new(false),
            busy: Cell::new(false),
            pager: Cell::new(PagerState::new(
                0,
                crate::backend::table::TABLE_PAGE_SIZE,
                TotalInfo::unknown(),
                false,
                0,
            )),
            sort: RefCell::new(SortOrder::new()),
            filter: RefCell::new(FilterSet::new()),
            applied_browse: RefCell::new(BrowseSpec::default()),
            pending_browse: RefCell::new(None),
            browse_request_id: Cell::new(0),
            structure_stale: Cell::new(false),
            reconnecting: Cell::new(false),
            reconnect_frozen: Cell::new(false),
            structure_missing: Cell::new(false),
            structure_request: Cell::new(None),
            checking_structure: Cell::new(false),
            retry_structure_at_current_offset: Cell::new(false),
            capabilities: Cell::new(BrowseCapabilities::none()),
            visibility: RefCell::new(ColumnVisibility::new()),
            cc_button: cc_button.clone(),
            cc_popover: cc_popover.clone(),
            cc_checks: RefCell::new(Vec::new()),
            cc_list,
            cc_search: cc_search.clone(),
            cc_count,
            cc_bulk: cc_bulk.clone(),
            cc_syncing: Cell::new(false),
            fs_button,
            sort_button,
            sort_panel,
            sort_state,
            sort_summary,
            sort_add: sort_add.clone(),
            sort_error,
            fs_body,
            sort_body,
            fs_apply: fs_apply.clone(),
            sort_apply: sort_apply.clone(),
            fs_clear: fs_clear.clone(),
            sort_clear: sort_clear.clone(),
            sort_draft_ready: Cell::new(false),
            fs_popover: fs_popover.clone(),
            fs_error: fs_error.clone(),
            fs_conditions: fs_conditions.clone(),
            fs_state,
            fs_summary,
            condition_rows: RefCell::new(Vec::new()),
            condition_empty,
            tool_scrollers: [cc_scroll, condition_scroll, sort_scroll],
            fs_sort_list: fs_sort_list.clone(),
            fs_sort_draft: RefCell::new(SortOrder::new()),
            badges_row: badges_row.clone(),
            user_widths: RefCell::new(Vec::new()),
            fitted_widths: RefCell::new(Vec::new()),
            sizing_generation: Cell::new(0),
            applying_width: Cell::new(false),
            begin_blocked_logged: Cell::new(0),
            permission_denied: Cell::new(false),
            pending_batch: RefCell::new(None),
            submit: RefCell::new(None),
            insert: RefCell::new(None),
            pending_insert: RefCell::new(None),
            driver_id: RefCell::new(None),
            transactions_supported: Cell::new(false),
            transaction_unconfirmed: Cell::new(false),
            previous_transaction_unconfirmed: Cell::new(false),
            txn_card: txn_card.clone(),
            txn_options: txn_options.clone(),
            isolation_choices: RefCell::new(Vec::new()),
            isolation_selected: Cell::new(IsolationLevel::Unspecified),
            txn_confirm: txn_confirm.clone(),
            txn_note: txn_note.clone(),
            qa_auto_confirm: Cell::new(false),
            qa_steps_done: Cell::new(false),
            status_observer: RefCell::new(None),
            last_read: RefCell::new(None),
            browse_edit_proof: RefCell::default(),
            edit_reload_required: Cell::new(false),
            read_failed: Cell::new(false),
            last_load_note: RefCell::new(String::new()),
            last_action_note: RefCell::new(String::new()),
            row_menu: RefCell::new(None),
            clipboard: clipboard::ClipboardState::default(),
            callbacks,
        });

        let weak = Rc::downgrade(&page);
        page.store.connect_items_changed(move |_, _, _, _| {
            if let Some(page) = weak.upgrade() {
                page.fitted_widths.borrow_mut().fill(None);
                page.update_grid_empty();
            }
        });

        // 按钮接线：与用户点击走同一条路径。
        {
            let page = Rc::clone(&page);
            page.buttons
                .begin
                .clone()
                .connect_clicked(move |_| page.begin_transaction());
        }
        {
            let page = Rc::clone(&page);
            page.buttons
                .commit_txn
                .clone()
                .connect_clicked(move |_| page.commit_transaction());
        }
        {
            let page = Rc::clone(&page);
            page.buttons
                .rollback
                .clone()
                .connect_clicked(move |_| page.rollback_transaction());
        }
        page.connect_top_toolbar();
        {
            let page = Rc::clone(&page);
            page.txn_confirm
                .clone()
                .connect_clicked(move |_| page.confirm_begin_transaction());
        }
        {
            let card = txn_card.clone();
            txn_cancel.connect_clicked(move |_| card.set_visible(false));
        }
        {
            let card = txn_card.clone();
            txn_close.connect_clicked(move |_| card.set_visible(false));
        }
        let weak = Rc::downgrade(&page);
        cc_search.connect_search_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.filter_column_choices();
            }
        });
        let weak = Rc::downgrade(&page);
        cc_bulk.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.toggle_all_columns();
            }
        });
        for (control, action) in [
            (fs_add, Self::add_filter_condition as fn(&Rc<Self>)),
            (sort_add, Self::add_sort_key),
        ] {
            let weak = Rc::downgrade(&page);
            control.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    action(&page);
                }
            });
        }
        for (tool, apply, clear) in [
            (TopTool::Filter, fs_apply, fs_clear),
            (TopTool::Sort, sort_apply, sort_clear),
        ] {
            let weak = Rc::downgrade(&page);
            apply.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    let _ = page.apply_browse_options(tool);
                }
            });
            let weak = Rc::downgrade(&page);
            clear.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.clear_browse_draft(tool);
                }
            });
        }
        {
            let recover = Rc::clone(&page.callbacks.backend_failure);
            page.recovery.connect_clicked(move |_| recover());
        }
        page.install_grid_selection();
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&page.undo_action);
        let weak = Rc::downgrade(&page);
        page.undo_action.connect_activate(move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.undo_local();
            }
        });
        page.add_grid_commands(&actions);
        page.root.insert_action_group("table-edit", Some(&actions));

        // 「字段 / 值」视图的两列在这里挂：cell 工厂要捕获 `Rc<Self>`（双击编辑
        // 走的是网格同一个 `open_editor`），而 `Rc<Self>` 在构造函数末尾才存在。
        {
            let column = gtk::ColumnViewColumn::new(
                Some(l10n::t("data_page.detail_col_field")),
                Some(detail_cell_factory(&page, false)),
            );
            column.set_fixed_width(metrics().table_grid_column_max);
            column.set_resizable(true);
            page.detail_grid.append_column(&column);
            let column = gtk::ColumnViewColumn::new(
                Some(l10n::t("data_page.value_label")),
                Some(detail_cell_factory(&page, true)),
            );
            column.set_resizable(true);
            page.detail_grid.append_column(&column);
            page.detail_grid
                .append_column(&grid_style::resize_sentinel());
        }

        // 表头只有一行（「列名 · 原始类型」），排序只在筛选与排序面板里改，
        // 点列头是「查看列属性」。滚动到底**不再**自动取下一页（#118）。
        page.update_buttons();
        page
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 布局自检目标：表格工具条（含状态簇）+ 数据网格视口。
    ///
    /// 表格按**滚动视口**检查（列的自然宽度允许横向滚动，不算裁切）；
    /// 视口自身的最小宽度必须小于等于实际分配宽度。
    pub fn audit_groups(&self) -> Vec<(&'static str, gtk::Widget)> {
        vec![
            (
                "表格工具条(行变更·事务·状态·次要动作)",
                self.controls_row.clone().upcast(),
            ),
            (
                "表格工具条 状态簇(spinner·消息·状态圆点)",
                self.status_cluster.clone().upcast(),
            ),
            ("表格 数据网格视口", self.grid_scroll.clone().upcast()),
        ]
    }

    /// QA 用：风险确认对话框自动确认。
    pub fn set_qa_auto_confirm(&self, value: bool) {
        self.qa_auto_confirm.set(value);
    }

    // ---- 列显隐（CC） / 筛选面板（FS） / 排序 / 分页（#118） ----

    /// 当前分页器状态（未打开表时为默认第一页）。
    #[must_use]
    pub fn pager_state(&self) -> PagerState {
        self.pager.get()
    }

    /// 总数三态。
    #[must_use]
    pub fn total_info(&self) -> TotalInfo {
        self.pager.get().total
    }

    /// 当前筛选/排序拼出的只读摘要。
    #[must_use]
    pub fn summary(&self) -> String {
        let Some(table) = self.table.borrow().clone() else {
            return String::new();
        };
        let columns = self.columns.borrow();
        let pager = self.pager.get();
        let session = crate::browse_view::BrowseSession {
            offset: pager.offset,
            page_size: pager.page_size,
            sort: self.sort.borrow().clone(),
            filter: self.filter.borrow().clone(),
            ordering: 0,
        };
        session.sql_summary(&table, &columns)
    }

    /// 可见列下标（复制与渲染共用这一份口径；行号列不在其中）。
    ///
    /// 导出（#120）**不受列显隐影响**：与 `CC` 的提示一致，隐藏列只影响渲染，
    /// 导出的 CSV 始终包含全部列，避免「看着少一列、文件里多一列」的意外丢列。
    #[must_use]
    fn column_is_visible(&self, column: usize) -> bool {
        self.visibility.borrow().is_visible(column)
    }

    pub fn visible_column_indices(&self) -> Vec<usize> {
        self.visibility
            .borrow()
            .visible_indices(self.columns.borrow().len())
    }

    /// 导出表头（全部列，不含行号列）。
    #[must_use]
    pub fn export_columns(&self) -> Vec<String> {
        self.columns
            .borrow()
            .iter()
            .map(|column| column.name.clone())
            .collect()
    }

    /// 当前表的对象引用（含 worker 填上的**本标签会话 ID**）。
    ///
    /// 整表导出要用它定位「哪一张表、哪个标签」：`ExportSource` 只带得到数据页，
    /// 带不到 `tab_id`，而一标签一会话，`session_id` 就是唯一的归属键。
    /// 只读访问器，不改变任何既有行为。
    #[must_use]
    pub fn table_reference(&self) -> Option<ObjectRef> {
        self.table
            .borrow()
            .as_ref()
            .map(|table| table.reference.clone())
    }

    /// 当前表所在连接的驱动 ID（SQL 方言按它选：MariaDB 用反引号、SQLite 用双引号）。
    #[must_use]
    pub fn driver_id(&self) -> Option<String> {
        self.driver_id.borrow().clone()
    }

    /// 当前表在 SQL 里的目标表描述（表名 + 方言）。
    fn sql_table(&self) -> Result<crate::export::SqlTable, String> {
        let Some(object) = self.table_reference() else {
            return Err(l10n::t("data_page.copy_no_table").to_owned());
        };
        let dialect =
            crate::export::SqlDialect::from_driver(self.driver_id().as_deref().unwrap_or(""));
        crate::export::SqlTable::from_object(&object, dialect)
            .ok_or_else(|| l10n::t("data_page.copy_no_table").to_owned())
    }

    /// 「字段 / 值」视图是否可用：选择能解析出有效行。
    ///
    /// 只读连接也允许——它只是换一种看法，不写库。
    #[must_use]
    fn detail_available(&self) -> bool {
        !self.has_active_edit()
            && self.draft.borrow().is_some()
            && (self.detail_mode() || self.selected_detail_row().is_some())
    }

    /// 当前是否在「字段 / 值」视图。
    #[must_use]
    pub fn detail_mode(&self) -> bool {
        self.detail_mode.get()
    }

    /// 切换数据网格的展示形式（状态栏分页器左侧那枚按钮 / `RowOp::ToggleDetail` 同一入口）。
    ///
    /// - 按行浏览 → 单行详情：当前选择必须能解析出有效的行。
    /// - 单行详情 → 按行浏览：随时可切回，不动数据、不动选中。
    pub fn toggle_detail_view(self: &Rc<Self>) {
        if self.guard_active_edit() {
            return;
        }
        if self.detail_mode.get() {
            self.set_detail_mode(false);
            self.note_action(l10n::t("data_page.detail_back"));
            return;
        }
        let Some(index) = self.selected_detail_row() else {
            self.set_status(l10n::t("data_page.detail_need_selection"), "warning");
            return;
        };
        self.fill_detail(index);
        self.set_detail_mode(true);
        eprintln!(
            "[data] 切换到「字段 / 值」视图：第 {} 行（{} 个字段）",
            index + 1,
            self.detail_store.n_items()
        );
    }

    /// 只切展示形式（不动数据）。换表 / 选中集清空时用它退回按行浏览。
    fn set_detail_mode(&self, on: bool) {
        if self.detail_mode.replace(on) == on {
            return;
        }
        self.invalidate_grid_editor();
        self.view_stack
            .set_visible_child_name(if on { "detail" } else { "grid" });
        // 只打真实切换结果：截图看不出「栈里哪一页在显示」时，这行是唯一能断言的证据。
        eprintln!(
            "[data] 展示形式：{}（栈当前页 {}）",
            if on { "字段 / 值" } else { "按行浏览" },
            self.view_stack.visible_child_name().unwrap_or_default()
        );
        if !on {
            self.detail_store.remove_all();
            self.detail_row.set(None);
        }
        self.notify_status();
    }

    /// Rebind each field to the same current row used by the browsing grid.
    fn fill_detail(&self, index: usize) {
        self.detail_row.set(self.grid_row_id(index));
        let Some(row) = self.store.row(index) else {
            self.detail_store.remove_all();
            return;
        };
        let columns = self.columns.borrow();
        let fields: Vec<_> = columns
            .iter()
            .enumerate()
            .map(|(column, spec)| {
                glib::BoxedAnyObject::new(DetailField {
                    name: spec.name.clone(),
                    row: Rc::clone(&row),
                    column,
                    value_label: glib::WeakRef::new(),
                })
            })
            .collect();
        self.detail_store
            .splice(0, self.detail_store.n_items(), &fields);
        if crate::qa::enabled() {
            let row = row.borrow();
            let summary: Vec<_> = columns
                .iter()
                .zip(&row.cells)
                .map(|(column, cell)| format!("{}={}", column.name, grid_cell_text(cell)))
                .collect();
            eprintln!("[data] 详情第 {} 行：{}", index + 1, summary.join(" · "));
        }
    }

    fn detail_value_label(&self, column: usize) -> Option<gtk::Label> {
        self.detail_store
            .item(u32::try_from(column).ok()?)
            .and_downcast::<glib::BoxedAnyObject>()?
            .borrow::<DetailField>()
            .value_label
            .upgrade()
    }

    /// QA：打开数据行右键菜单（`--qa-row-menu <行号>`）。选中该行后走用户同一条路径。
    pub fn qa_open_row_menu(self: &Rc<Self>, row: usize) -> Result<(), String> {
        if self.draft.borrow().is_none() {
            return Err("还没有打开表".to_owned());
        }
        let index = row.saturating_sub(1);
        let count = self.row_count();
        if index as u64 >= count {
            return Err(format!("第 {row} 行不存在（共 {count} 行）"));
        }
        self.select_only(index);
        self.show_grid_menu(40.0, 40.0);
        Ok(())
    }

    /// QA：点行右键菜单里的条目（`--qa-row-menu-pick <文案>`）。
    ///
    /// 用按钮自己的 `emit_clicked()`：与用户真点走同一个信号，不是绕过界面直接调业务方法
    /// （那正是 v0.2.5 首版「点了没反应」被绕过去的原因）。
    pub fn qa_pick_row_menu(&self, label: &str) -> Result<(), String> {
        let menu = self.row_menu.borrow().clone();
        let Some(menu) = menu else {
            return Err("右键菜单没有打开：无法选择条目".to_owned());
        };
        eprintln!("[qa] 点右键菜单条目「{label}」");
        menu.activate(label)
            .map_err(|error| format!("{error}（现有：{:?}）", menu.labels()))
    }

    /// 导出当前页的值快照（按草稿的**当前值**；已提交删除的行不再导出）。
    ///
    /// 一次最多一页（`TABLE_PAGE_SIZE` 行），导出期间刷新页面不会写出半新半旧的数据。
    #[must_use]
    pub fn export_values(&self) -> Vec<Vec<ColumnValue>> {
        self.draft.borrow().as_ref().map_or_else(Vec::new, |draft| {
            draft
                .rows()
                .iter()
                .filter(|row| !row.removed)
                .map(|row| row.current.clone())
                .collect()
        })
    }

    /// 当前页可导出的行数。
    #[must_use]
    pub fn export_row_count(&self) -> usize {
        self.draft.borrow().as_ref().map_or(0, |draft| {
            draft.rows().iter().filter(|row| !row.removed).count()
        })
    }

    /// 编辑态摘要：未提交编辑的行数 + 是否有「新增行」草稿。
    #[must_use]
    pub fn export_edit_summary(&self) -> (usize, bool) {
        let dirty = self
            .draft
            .borrow()
            .as_ref()
            .map_or(0, crate::table_data::TableDraft::dirty_rows);
        (dirty, self.insert.borrow().is_some())
    }

    /// 关窗守卫用的一次摘要：本页未提交的更改（`None` = 没有可丢失的编辑）。
    ///
    /// 口径与「关闭标签」确认一致（`dirty.max(pending)`）：脏行含标记删除，另加
    /// 「新增行」草稿——它是未提交的更改，关窗一样会丢。只读页 / 空页返回 `None`。
    #[must_use]
    pub fn dirty_tab_summary(&self) -> Option<DirtyTabSummary> {
        let (dirty, risk) = match self.draft.borrow().as_ref() {
            Some(draft) => (draft.dirty_rows(), draft.risk()),
            None => (
                0,
                RiskAssessment {
                    updates: 0,
                    deletes: 0,
                },
            ),
        };
        let insert = self.insert.borrow().is_some();
        let unconfirmed_input = self.has_active_edit();
        if dirty == 0 && !insert && !unconfirmed_input {
            return None;
        }
        Some(DirtyTabSummary {
            table: self.table.borrow().as_ref().map_or_else(
                || l10n::t("data_page.fallback_table").to_owned(),
                |table| table.display_name.clone(),
            ),
            updates: risk.updates,
            deletes: risk.deletes,
            insert,
            unconfirmed_input,
        })
    }

    /// 导出 CSV（`Ctrl+Shift+E` 同一个入口；工具条菜单里还有 INSERT 与转储。
    /// 主菜单「表」已暂时隐藏，见改动确认单 #1 / #198）。
    ///
    /// 快捷键保持「直接导出 CSV」：它是一条不需要先选格式的旧路径，用户已有的肌肉记忆
    /// 不该在 v0.2.5 变成「弹一个菜单」。
    pub fn export(self: &Rc<Self>) {
        crate::export_ui::begin(
            self.root.upcast_ref::<gtk::Widget>(),
            crate::export_ui::ExportSource::Table(Rc::clone(self)),
            crate::export_ui::ExportKind::Csv,
        );
    }

    /// 把显隐状态刷到网格列上（不改列模型、不丢数据）。
    fn sync_column_visibility(&self) {
        let visibility = self.visibility.borrow();
        for (index, column) in self.header_columns.borrow().iter().enumerate() {
            column.set_visible(visibility.is_visible(index));
        }
    }

    fn tool_button(&self, tool: TopTool) -> &gtk::Button {
        match tool {
            TopTool::Filter => &self.fs_button,
            TopTool::Sort => &self.sort_button,
            TopTool::Columns => &self.cc_button,
            TopTool::Export => &self.buttons.export,
        }
    }

    fn tool_popover(&self, tool: TopTool) -> &gtk::Popover {
        match tool {
            TopTool::Filter => &self.fs_popover,
            TopTool::Sort => &self.sort_panel,
            TopTool::Columns => &self.cc_popover,
            TopTool::Export => &self.buttons.export_panel,
        }
    }

    fn tool_available(&self, tool: TopTool) -> bool {
        match tool {
            TopTool::Filter => self.capabilities.get().filtering(),
            TopTool::Sort => self.capabilities.get().sorting(),
            TopTool::Columns => !self.columns.borrow().is_empty(),
            TopTool::Export => true,
        }
    }

    fn connect_top_toolbar(self: &Rc<Self>) {
        let panel = self.more_panel.downgrade();
        self.more_button.connect_clicked(move |button| {
            if let Some(panel) = panel.upgrade() {
                button.add_css_class("table-top-open");
                panel.popup();
            }
        });
        let weak = Rc::downgrade(self);
        self.more_panel.connect_closed(move |_| {
            if let Some(page) = weak.upgrade() {
                if page.active_tool.get().is_none() {
                    page.more_button.remove_css_class("table-top-open");
                }
                page.update_tool_overflow();
            }
        });
        for (tool, item) in TopTool::ALL.into_iter().zip(&self.more_entries) {
            let weak = Rc::downgrade(self);
            self.tool_button(tool).connect_clicked(move |button| {
                if let Some(page) = weak.upgrade() {
                    page.open_tool(tool, button);
                }
            });
            let weak = Rc::downgrade(self);
            item.connect_clicked(move |_| {
                let Some(page) = weak.upgrade() else { return };
                page.more_panel.popdown();
                let weak = Rc::downgrade(&page);
                glib::idle_add_local_once(move || {
                    if let Some(page) = weak.upgrade().filter(|page| page.root.is_mapped()) {
                        let anchor = if page.more_button.is_visible() {
                            &page.more_button
                        } else {
                            page.tool_button(tool)
                        };
                        page.open_tool(tool, anchor);
                    }
                });
            });
            let weak = Rc::downgrade(self);
            self.tool_popover(tool).connect_closed(move |_| {
                let Some(page) = weak.upgrade() else { return };
                if page.active_tool.get() == Some(tool) {
                    page.active_tool.set(None);
                }
                match tool {
                    TopTool::Filter => page.clear_condition_rows(),
                    TopTool::Sort => page.sort_draft_ready.set(false),
                    TopTool::Columns | TopTool::Export => {}
                }
                page.tool_button(tool).remove_css_class("table-top-open");
                page.more_button.remove_css_class("table-top-open");
                page.update_tool_overflow();
            });
        }
        for (button, kind) in [
            (
                &self.buttons.export_rows_buttons[0],
                crate::export_ui::ExportKind::Csv,
            ),
            (
                &self.buttons.export_rows_buttons[1],
                crate::export_ui::ExportKind::Insert,
            ),
            (
                &self.buttons.export_dump,
                crate::export_ui::ExportKind::Dump,
            ),
        ] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |button| {
                if let Some(page) = weak.upgrade().filter(|_| button.is_sensitive()) {
                    page.buttons.export_panel.popdown();
                    crate::export_ui::begin(
                        page.root.upcast_ref(),
                        crate::export_ui::ExportSource::Table(Rc::clone(&page)),
                        kind,
                    );
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.toolbar_allocation.connect_resize(move |_, width, _| {
            if let Some(page) = weak.upgrade() {
                page.update_panel_widths(&metrics(), width);
                page.update_tool_overflow();
            }
        });
        self.apply_top_metrics(&metrics());
        self.update_buttons();
    }

    fn open_tool(self: &Rc<Self>, tool: TopTool, anchor: &gtk::Button) {
        if !self.tool_available(tool)
            || !self.tool_button(tool).is_sensitive()
            || !anchor.is_mapped()
        {
            return;
        }
        let panel = self.tool_popover(tool);
        if self.active_tool.get() == Some(tool) {
            panel.popdown();
            return;
        }
        self.hide_tool_panels();
        match tool {
            TopTool::Filter => {
                self.reset_condition_rows();
                self.fs_error.set_visible(false);
            }
            TopTool::Sort => {
                self.sort_draft_ready.set(false);
                self.ensure_sort_draft();
                self.sort_error.set_visible(false);
                self.render_sort_keys();
            }
            TopTool::Columns => {
                self.cc_search.set_text("");
                self.filter_column_choices();
            }
            TopTool::Export => {}
        }
        self.update_filter_state();
        if panel.parent().as_ref() != Some(anchor.upcast_ref()) {
            if panel.parent().is_some() {
                panel.unparent();
            }
            panel.set_parent(anchor);
        }
        self.active_tool.set(Some(tool));
        anchor.add_css_class("table-top-open");
        panel.popup();
    }

    fn update_tool_overflow(&self) {
        let m = metrics();
        let width = self.toolbar_allocation.width();
        if width <= 0 || self.active_tool.get().is_some() || self.more_panel.is_visible() {
            return;
        }
        let txn = self.txn_group.measure(gtk::Orientation::Horizontal, -1).0;
        let message = self
            .status_cluster
            .measure(gtk::Orientation::Horizontal, -1)
            .0;
        let available = width - txn - message - 2 * (m.table_top_group_gap + m.table_top_padding);
        let button_width = |button: &gtk::Button| {
            button
                .measure(gtk::Orientation::Horizontal, -1)
                .0
                .max(m.table_top_button)
        };
        let widths = TopTool::ALL.map(|tool| button_width(self.tool_button(tool)));
        let more_width = button_width(&self.more_button);
        let mut direct = TopTool::ALL.map(|tool| self.tool_available(tool));
        let mut more = false;
        for index in (0..direct.len()).rev() {
            let shown = direct
                .iter()
                .zip(widths)
                .filter_map(|(visible, width)| visible.then_some(width));
            let needed = shown.fold(0, |size, width| size + width + m.table_top_item_gap)
                + if more {
                    more_width + m.table_top_item_gap
                } else {
                    0
                }
                - m.table_top_item_gap;
            if needed <= available {
                break;
            }
            if direct[index] {
                direct[index] = false;
                more = true;
            }
        }
        self.more_button.set_visible(more);
        for ((tool, direct), item) in TopTool::ALL.into_iter().zip(direct).zip(&self.more_entries) {
            let button = self.tool_button(tool);
            let overflowed = !direct && self.tool_available(tool);
            if overflowed && button.has_focus() {
                self.more_button.grab_focus();
            } else if direct && !more && self.more_button.has_focus() {
                button.set_visible(true);
                button.grab_focus();
            }
            button.set_visible(direct);
            item.set_visible(overflowed);
        }
    }

    fn update_panel_widths(&self, m: &crate::layout::Metrics, width: i32) {
        let available = if width > 0 {
            width
        } else {
            m.filter_panel_width
        };
        let panel_width = m
            .table_tool_panel_width
            .min((available - 2 * m.gap_px(Gap::Xl)).max(0));
        for tool in TopTool::ALL {
            if let Some(card) = self.tool_popover(tool).child() {
                card.set_size_request(panel_width, -1);
            }
        }
        self.txn_card
            .set_size_request(m.filter_panel_width.min(available), -1);
    }

    fn apply_top_metrics(&self, m: &crate::layout::Metrics) {
        self.update_panel_widths(m, self.toolbar_allocation.width());
        for scroll in &self.tool_scrollers {
            scroll.set_max_content_height(m.column_list_max_height);
        }
        self.toolbar_allocation
            .set_content_height(m.table_top_height);
        self.controls_row.set_spacing(m.table_top_group_gap);
        self.controls_row.set_margin_start(m.table_top_padding);
        self.controls_row.set_margin_end(m.table_top_padding);
        self.txn_group.set_spacing(m.table_top_item_gap);
        self.tool_group.set_spacing(m.table_top_item_gap);
        self.buttons
            .begin
            .set_size_request(m.table_top_tx_width, m.table_top_button);
        for button in [&self.buttons.commit_txn, &self.buttons.rollback] {
            button.set_size_request(-1, m.table_top_button);
        }
        for button in TopTool::ALL
            .map(|tool| self.tool_button(tool))
            .into_iter()
            .chain([&self.more_button])
        {
            button.set_size_request(m.table_top_button, m.table_top_button);
        }
        for image in &self.top_images {
            image.set_pixel_size(m.icon_box);
        }
        self.update_tool_overflow();
    }

    #[must_use]
    pub fn column_panel_widget(&self) -> Option<gtk::Popover> {
        self.cc_popover
            .is_visible()
            .then(|| self.cc_popover.clone())
    }

    fn publish_column_choices(self: &Rc<Self>) {
        while let Some(child) = self.cc_list.first_child() {
            self.cc_list.remove(&child);
        }
        self.cc_checks.borrow_mut().clear();
        for (index, column) in self.columns.borrow().iter().enumerate() {
            let check = gtk::CheckButton::new();
            check.add_css_class("table-tool-check");
            let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
            let name = gtk::Label::new(Some(&column.name));
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let kind = gtk::Label::new(Some(&column.type_label));
            kind.add_css_class("table-tool-caption");
            kind.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&name);
            row.append(&kind);
            check.set_child(Some(&row));
            check.set_active(self.visibility.borrow().is_visible(index));
            check.update_property(&[gtk::accessible::Property::Label(&column.name)]);
            check.set_tooltip_text(Some(&l10n::tf(
                "data_page.cc_check_tooltip",
                &[
                    ("name", column.name.clone()),
                    ("type", column.type_label.clone()),
                ],
            )));
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                if let Some(page) = weak.upgrade().filter(|page| !page.cc_syncing.get()) {
                    page.on_column_choice_toggled(index, check.is_active());
                }
            });
            self.cc_list.append(&check);
            self.cc_checks.borrow_mut().push(check);
        }
        self.filter_column_choices();
        self.update_columns_count();
    }

    fn filter_column_choices(&self) {
        let search = self.cc_search.text().to_lowercase();
        for (column, check) in self
            .columns
            .borrow()
            .iter()
            .zip(self.cc_checks.borrow().iter())
        {
            check.set_visible(
                column.name.to_lowercase().contains(&search)
                    || column.type_label.to_lowercase().contains(&search),
            );
        }
    }

    fn toggle_all_columns(self: &Rc<Self>) {
        let show = self.visibility.borrow().hidden_count() > 0;
        if !show && self.guard_active_edit() {
            return;
        }
        self.cc_syncing.set(true);
        for (index, check) in self.cc_checks.borrow().iter().enumerate() {
            self.visibility.borrow_mut().set_visible(index, show);
            check.set_active(show);
        }
        self.cc_syncing.set(false);
        self.publish_column_visibility();
    }

    fn update_columns_count(&self) {
        let total = self.columns.borrow().len();
        let hidden = self.visibility.borrow().hidden_count();
        let count = l10n::tf(
            "data_page.cc_count",
            &[
                ("shown", total.saturating_sub(hidden).to_string()),
                ("total", total.to_string()),
            ],
        );
        self.cc_count.set_text(&count);
        self.cc_bulk.set_label(l10n::t(if hidden > 0 {
            "data_page.cc_show_all"
        } else {
            "data_page.cc_show_none"
        }));
        let tip = format!("{}\n{count}", l10n::t("data_page.cc_tooltip"));
        self.set_tool_applied(TopTool::Columns, hidden > 0, &tip);
    }

    fn publish_column_visibility(self: &Rc<Self>) {
        self.change_grid_fields();
        self.sync_column_visibility();
        self.schedule_edit_viewport();
        self.refresh_header_tooltips();
        self.update_columns_count();
    }

    fn on_column_choice_toggled(self: &Rc<Self>, index: usize, active: bool) {
        if !active && self.active_edit_field() == Some(index) {
            self.guard_active_edit();
            self.cc_syncing.set(true);
            if let Some(check) = self.cc_checks.borrow().get(index) {
                check.set_active(true);
            }
            self.cc_syncing.set(false);
            return;
        }
        self.visibility.borrow_mut().set_visible(index, active);
        self.publish_column_visibility();
    }

    /// 打开筛选面板。草稿只在本面板关闭前保留。
    pub fn open_filter_panel(self: &Rc<Self>) {
        let anchor = if self.fs_button.is_visible() {
            &self.fs_button
        } else {
            &self.more_button
        };
        self.open_tool(TopTool::Filter, anchor);
    }

    pub fn close_filter_panel(&self) {
        self.fs_popover.popdown();
    }

    #[must_use]
    pub fn filter_panel_widget(&self) -> Option<gtk::Popover> {
        self.fs_popover
            .is_visible()
            .then(|| self.fs_popover.clone())
    }

    /// 切换或关闭工作区时关闭全部入口及未应用草稿。
    pub fn hide_tool_panels(&self) {
        self.more_panel.popdown();
        if let Some(tool) = self.active_tool.get() {
            self.tool_popover(tool).popdown();
        }
    }

    fn ensure_sort_draft(&self) {
        if !self.sort_draft_ready.replace(true) {
            self.fs_sort_draft.replace(self.sort.borrow().clone());
        }
    }

    fn reset_condition_rows(self: &Rc<Self>) {
        let applied = self.filter.borrow().clone();
        self.set_condition_rows(&applied);
    }

    fn clear_condition_rows(&self) {
        let rows = self.condition_rows.take();
        for row in rows {
            self.fs_conditions.remove(&row.container);
        }
        self.condition_empty.set_visible(true);
    }

    fn set_condition_rows(self: &Rc<Self>, conditions: &FilterSet) {
        self.clear_condition_rows();
        for condition in conditions.conditions() {
            self.append_condition_row(Some(condition));
        }
    }

    fn add_filter_condition(self: &Rc<Self>) {
        self.append_condition_row(None).grab_focus();
        self.condition_draft_changed();
    }

    fn append_condition_row(self: &Rc<Self>, condition: Option<&Condition>) -> gtk::Entry {
        let columns = self.columns.borrow();
        let names: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
        let selected = condition.map_or(0, |condition| {
            names
                .iter()
                .position(|name| *name == condition.column)
                .unwrap_or(usize::MAX)
        });
        let column = tool_dropdown(
            &names,
            selected,
            l10n::t("data_page.condition_column_tooltip"),
            true,
        );
        let operator = condition.map_or(Operator::Eq, |condition| condition.operator);
        let operators = tool_dropdown(
            &Operator::ALL.map(Operator::label),
            operator.index() as usize,
            l10n::t("data_page.fs_operator_tooltip"),
            false,
        );
        let value = gtk::Entry::new();
        value.add_css_class("table-tool-field");
        value.set_placeholder_text(Some(l10n::t("data_page.value_label")));
        value.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "data_page.value_label",
        ))]);
        value.set_width_chars(6);
        value.set_max_width_chars(12);
        value.set_hexpand(true);
        value.set_text(
            condition
                .and_then(|condition| condition.value.as_deref())
                .unwrap_or(""),
        );
        value.set_sensitive(operator.needs_value());

        let remove = tool_icon_button(
            "window-close-symbolic",
            l10n::t("data_page.condition_remove_tooltip"),
        );
        let container = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
        container.append(&column);
        container.append(&operators);
        container.append(&value);
        container.append(&remove);

        let page = Rc::downgrade(self);
        column.connect_selected_notify(move |_| {
            if let Some(page) = page.upgrade() {
                page.condition_draft_changed();
            }
        });
        let page = Rc::downgrade(self);
        let input = value.clone();
        operators.connect_selected_notify(move |dropdown| {
            let needs_value = Operator::from_index(dropdown.selected()).needs_value();
            input.set_sensitive(needs_value);
            if !needs_value {
                input.set_text("");
            }
            if let Some(page) = page.upgrade() {
                page.condition_draft_changed();
            }
        });
        let page = Rc::downgrade(self);
        value.connect_changed(move |_| {
            if let Some(page) = page.upgrade() {
                page.condition_draft_changed();
            }
        });
        let page = Rc::downgrade(self);
        value.connect_activate(move |_| {
            if let Some(page) = page.upgrade() {
                let result = page
                    .condition_draft(&page.columns.borrow())
                    .and_then(|draft| draft.to_proto(&page.columns.borrow()));
                if let Err(error) = result {
                    page.show_filter_error(&error);
                }
            }
        });
        let page = Rc::downgrade(self);
        let row = container.downgrade();
        remove.connect_clicked(move |_| {
            if let (Some(page), Some(row)) = (page.upgrade(), row.upgrade()) {
                page.remove_condition_row(&row);
            }
        });
        self.condition_rows.borrow_mut().push(ConditionRow {
            container: container.clone(),
            column,
            operator: operators,
            value: value.clone(),
            explicit_blank: condition
                .filter(|condition| {
                    condition
                        .value
                        .as_ref()
                        .is_some_and(|value| value.trim().is_empty())
                })
                .cloned(),
        });
        self.condition_empty.set_visible(false);
        self.fs_conditions.append(&container);
        value
    }

    fn remove_condition_row(&self, row: &gtk::Box) {
        let mut rows = self.condition_rows.borrow_mut();
        rows.retain(|condition| condition.container != *row);
        let empty = rows.is_empty();
        drop(rows);
        self.fs_conditions.remove(row);
        self.condition_empty.set_visible(empty);
        self.condition_draft_changed();
        if empty {
            self.note_action(l10n::t("data_page.filter_condition_removed"));
        }
    }

    fn condition_draft_changed(&self) {
        self.fs_error.set_visible(false);
        self.update_condition_state();
    }

    fn condition_draft(&self, columns: &[TableColumn]) -> Result<FilterSet, String> {
        let mut draft = FilterSet::new();
        for row in self.condition_rows.borrow().iter() {
            let column = row
                .column
                .selected_item()
                .and_downcast::<gtk::StringObject>()
                .ok_or_else(|| l10n::t("data_page.filter_error_no_columns").to_owned())?
                .string();
            let operator = Operator::from_index(row.operator.selected());
            let value = row.value.text();
            let explicit_blank = row.explicit_blank.as_ref().is_some_and(|condition| {
                condition.column == column
                    && condition.operator == operator
                    && condition.value.as_deref() == Some(value.as_str())
            });
            if operator.needs_value() && value.trim().is_empty() && !explicit_blank {
                let kind = columns.iter().find(|meta| meta.name == column);
                return Err(l10n::tf(
                    "data_page.filter_error_needs_value",
                    &[
                        ("operator", operator.label().to_owned()),
                        ("column", column.to_string()),
                        (
                            "type",
                            kind.map_or_else(String::new, |meta| meta.type_label.clone()),
                        ),
                    ],
                ));
            }
            draft.push(Condition {
                column: column.to_string(),
                operator,
                value: operator.needs_value().then(|| value.to_string()),
            });
        }
        Ok(draft)
    }

    fn add_sort_key(self: &Rc<Self>) {
        self.ensure_sort_draft();
        let first_unused = {
            let columns = self.columns.borrow();
            let draft = self.fs_sort_draft.borrow();
            columns
                .iter()
                .find(|column| !draft.keys().iter().any(|key| key.column == column.name))
                .map(|column| column.name.clone())
        };
        if let Some(column) = first_unused {
            self.set_sort_key(&column, Direction::Ascending);
        }
    }

    fn set_sort_key(self: &Rc<Self>, column: &str, direction: Direction) {
        self.fs_sort_draft.borrow_mut().set_key(column, direction);
        self.sort_error.set_visible(false);
        self.render_sort_keys();
        self.update_filter_state();
    }

    fn render_sort_keys(self: &Rc<Self>) {
        while let Some(child) = self.fs_sort_list.first_child() {
            self.fs_sort_list.remove(&child);
        }
        let keys = self.fs_sort_draft.borrow().keys().to_vec();
        let columns = self.columns.borrow();
        self.sort_add.set_sensitive(keys.len() < columns.len());
        if keys.is_empty() {
            self.fs_sort_list
                .append(&empty_hint(l10n::t("data_page.fs_sort_default")));
        }
        for (index, key) in keys.iter().enumerate() {
            let names: Vec<&str> = columns
                .iter()
                .map(|column| column.name.as_str())
                .filter(|name| {
                    *name == key.column || !keys.iter().any(|other| other.column == *name)
                })
                .collect();
            let current = names
                .iter()
                .position(|name| *name == key.column)
                .unwrap_or(usize::MAX);
            let column = tool_dropdown(
                &names,
                current,
                l10n::t("data_page.fs_sort_column_tooltip"),
                true,
            );
            let direction = tool_dropdown(
                &["ASC", "DESC"],
                usize::from(key.direction == Direction::Descending),
                l10n::t("data_page.fs_sort_direction_tooltip"),
                false,
            );
            let priority = gtk::Label::new(Some(&(index + 1).to_string()));
            priority.add_css_class("table-tool-caption");
            let up = tool_icon_button("go-up-symbolic", l10n::t("data_page.sort_move_up_tooltip"));
            up.set_sensitive(index > 0);
            let down = tool_icon_button(
                "go-down-symbolic",
                l10n::t("data_page.sort_move_down_tooltip"),
            );
            down.set_sensitive(index + 1 < keys.len());
            let remove = tool_icon_button(
                "window-close-symbolic",
                l10n::t("data_page.sort_remove_tooltip"),
            );

            let page = Rc::downgrade(self);
            column.connect_selected_notify(move |dropdown| {
                let Some(page) = page.upgrade() else { return };
                if let Some(name) = dropdown.selected_item().and_downcast::<gtk::StringObject>() {
                    page.change_sort_field(index, name.string().as_str());
                }
            });
            let page = Rc::downgrade(self);
            let name = key.column.clone();
            direction.connect_selected_notify(move |dropdown| {
                if let Some(page) = page.upgrade() {
                    let direction = if dropdown.selected() == 1 {
                        Direction::Descending
                    } else {
                        Direction::Ascending
                    };
                    page.fs_sort_draft.borrow_mut().set_key(&name, direction);
                    page.sort_error.set_visible(false);
                    page.update_filter_state();
                }
            });
            for (button, move_up) in [(&up, true), (&down, false)] {
                let page = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    if let Some(page) = page.upgrade() {
                        page.move_sort_key(index, move_up);
                    }
                });
            }
            let page = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(page) = page.upgrade() {
                    page.fs_sort_draft.borrow_mut().remove(index);
                    page.render_sort_keys();
                    page.update_filter_state();
                }
            });
            let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
            row.append(&priority);
            row.append(&column);
            row.append(&direction);
            row.append(&up);
            row.append(&down);
            row.append(&remove);
            self.fs_sort_list.append(&row);
        }
    }

    fn change_sort_field(self: &Rc<Self>, index: usize, column: &str) {
        let mut draft = SortOrder::new();
        for (position, key) in self.fs_sort_draft.borrow().keys().iter().enumerate() {
            draft.set_key(
                if position == index {
                    column
                } else {
                    &key.column
                },
                key.direction,
            );
        }
        self.fs_sort_draft.replace(draft);
        self.sort_error.set_visible(false);
        self.render_sort_keys();
        self.update_filter_state();
    }

    fn move_sort_key(self: &Rc<Self>, index: usize, up: bool) {
        {
            let mut draft = self.fs_sort_draft.borrow_mut();
            if up {
                draft.move_up(index);
            } else {
                draft.move_down(index);
            }
        }
        self.render_sort_keys();
        self.update_filter_state();
    }

    fn show_filter_error(&self, message: &str) {
        self.show_browse_error(TopTool::Filter, message);
    }

    fn show_browse_error(&self, tool: TopTool, message: &str) {
        let label = if tool == TopTool::Filter {
            &self.fs_error
        } else {
            &self.sort_error
        };
        label.set_text(message);
        label.set_visible(true);
    }

    fn set_tool_state(label: &gtk::Label, applied: bool) {
        let (text, tip) = if applied {
            (
                "data_page.fs_state_applied",
                "data_page.fs_state_applied_tooltip",
            )
        } else {
            (
                "data_page.fs_state_pending",
                "data_page.fs_state_pending_tooltip",
            )
        };
        label.set_text(l10n::t(text));
        label.set_tooltip_text(Some(l10n::t(tip)));
        set_class(label, "table-tool-modified", !applied);
    }

    fn update_condition_state(&self) {
        let applied = self.filter.borrow();
        let rows = self.condition_rows.borrow();
        let matches = rows.len() == applied.conditions().len()
            && rows
                .iter()
                .zip(applied.conditions())
                .all(|(row, condition)| {
                    row.operator.selected() == condition.operator.index()
                        && row.value.text().as_str() == condition.value.as_deref().unwrap_or("")
                        && row
                            .column
                            .selected_item()
                            .and_downcast::<gtk::StringObject>()
                            .is_some_and(|name| name.string().as_str() == condition.column)
                });
        Self::set_tool_state(&self.fs_state, matches);
    }

    fn update_filter_state(&self) {
        self.update_condition_state();
        Self::set_tool_state(
            &self.sort_state,
            *self.fs_sort_draft.borrow() == *self.sort.borrow(),
        );
        for (label, count, key) in [
            (
                &self.fs_summary,
                self.filter.borrow().conditions().len(),
                "data_page.fs_summary",
            ),
            (
                &self.sort_summary,
                self.sort.borrow().keys().len(),
                "data_page.sort_summary",
            ),
        ] {
            label.set_text(&l10n::tf_n(
                key,
                i64::try_from(count).unwrap_or(i64::MAX),
                &[("count", count.to_string())],
            ));
        }
        let filter = self.filter.borrow();
        let sort = self.sort.borrow();
        for (tool, count, summary, default) in [
            (
                TopTool::Filter,
                filter.conditions().len(),
                filter.describe(),
                "data_page.fs_tooltip",
            ),
            (
                TopTool::Sort,
                sort.keys().len(),
                sort.describe(),
                "data_page.sort_tip",
            ),
        ] {
            let tip = if count == 0 {
                l10n::t(default).to_owned()
            } else {
                l10n::tf(
                    "data_page.browse_applied_tip",
                    &[
                        ("title", tool.label().to_owned()),
                        ("count", count.to_string()),
                        ("summary", summary),
                    ],
                )
            };
            self.set_tool_applied(tool, count > 0, &tip);
        }
    }

    fn set_tool_applied(&self, tool: TopTool, applied: bool, tip: &str) {
        for button in [self.tool_button(tool), &self.more_entries[tool as usize]] {
            set_class(button, "table-top-applied", applied);
            button.set_tooltip_text(Some(tip));
        }
    }

    fn browse_block_reason(&self) -> Option<&'static str> {
        self.browse_block_reason_for(false)
    }

    fn browse_block_reason_for(&self, refresh: bool) -> Option<&'static str> {
        if self.reconnect_frozen.get() {
            return Some(l10n::t("data_page.reconnect_draft_frozen"));
        }
        if self.structure_stale.get() {
            return Some(l10n::t(self.structure_reason()));
        }
        if self.operation_in_flight() {
            return Some(l10n::t("data_page.txn_action_busy"));
        }
        if self.has_active_edit() {
            return Some(l10n::t("data_page.edit_pending"));
        }
        if self.pending_change_count() > 0 {
            return Some(l10n::t("data_page.pager_dirty_guard"));
        }
        if self.write_outcome_unknown.get() && !refresh {
            return Some(l10n::t("data_page.edit_result_unknown"));
        }
        if self.columns.borrow().is_empty()
            || !matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error
            )
            || matches!(
                self.badge.borrow().status(),
                TxnStatus::Failed { .. } | TxnStatus::Disconnected
            )
        {
            return Some(l10n::t("data_page.browse_rejected"));
        }
        None
    }

    fn apply_browse_options(self: &Rc<Self>, tool: TopTool) -> Result<(), String> {
        if let Some(reason) = self.browse_block_reason() {
            self.show_browse_error(tool, reason);
            return Err(reason.to_owned());
        }
        let Some(object) = self
            .table
            .borrow()
            .as_ref()
            .map(|table| table.reference.clone())
        else {
            return Err(l10n::t("data_page.browse_rejected").to_owned());
        };
        let mut spec = self.applied_browse.borrow().clone();
        let mut filter = self.filter.borrow().clone();
        let mut sort = self.sort.borrow().clone();
        let columns = self.columns.borrow();
        if tool == TopTool::Filter {
            filter = self
                .condition_draft(&columns)
                .inspect_err(|error| self.show_filter_error(error))?;
            spec.filter = filter
                .to_proto(&columns)
                .inspect_err(|error| self.show_filter_error(error))?;
        } else {
            self.ensure_sort_draft();
            sort = self.fs_sort_draft.borrow().clone();
            if let Some(unknown) = sort
                .keys()
                .iter()
                .find(|key| !columns.iter().any(|column| column.name == key.column))
            {
                let error = l10n::tf(
                    "data_page.sort_error_unknown_column",
                    &[("column", unknown.column.clone())],
                );
                self.show_browse_error(tool, &error);
                return Err(error);
            }
            spec.sort = sort.to_proto();
        }
        drop(columns);
        if !self.tool_available(tool) {
            return Err(l10n::t("data_page.browse_unsupported").to_owned());
        }
        let request = self.browse_request_id.get() + 1;
        self.browse_request_id.set(request);
        self.pending_browse.replace(Some(PendingBrowse {
            request,
            tool,
            spec: spec.clone(),
            filter,
            sort,
        }));
        self.fs_error.set_visible(false);
        self.sort_error.set_visible(false);
        self.set_loading_page(true);
        self.set_status(l10n::t("data_page.browse_pending"), "normal");
        (self.callbacks.set_browse)(request, object, spec);
        Ok(())
    }

    fn clear_browse_draft(self: &Rc<Self>, tool: TopTool) {
        if tool == TopTool::Filter {
            self.clear_condition_rows();
            self.fs_error.set_visible(false);
        } else {
            self.ensure_sort_draft();
            self.fs_sort_draft.borrow_mut().clear();
            self.sort_error.set_visible(false);
            self.render_sort_keys();
        }
        self.update_filter_state();
    }

    /// 分页器动作（状态栏按钮 / 快捷键）。
    pub fn navigate(self: &Rc<Self>, action: PagerAction) {
        if self.loading_page.get() {
            self.set_status(l10n::t("data_page.pager_still_loading"), "warning");
            return;
        }
        if self.dirty_guard() {
            return;
        }
        if let Some(reason) = self.browse_block_reason() {
            self.set_status(reason, "warning");
            return;
        }
        let pager = self.pager.get();
        let target = match action {
            PagerAction::First if pager.can_first() => Some(pager.first_offset()),
            PagerAction::Previous if pager.can_previous() => Some(pager.previous_offset()),
            PagerAction::Next if pager.can_next() => Some(pager.next_offset()),
            PagerAction::Last if pager.can_last() => pager.last_offset(),
            _ => None,
        };
        let Some(target) = target else {
            self.set_status(
                &l10n::tf(
                    "data_page.pager_unavailable",
                    &[("action", action.label().to_owned())],
                ),
                "warning",
            );
            return;
        };
        self.set_loading_page(true);
        self.set_status(
            &l10n::tf(
                "data_page.pager_reading",
                &[
                    ("target", target.to_string()),
                    ("action", action.label().to_owned()),
                ],
            ),
            "normal",
        );
        eprintln!(
            "[data] t=+{}ms 分页器：{} → offset {target}",
            crate::qa::elapsed_ms(),
            action.label()
        );
        (self.callbacks.browse_to)(target);
    }

    /// 有未提交更改时不允许翻页/排序/筛选（否则编辑会丢）。
    fn dirty_guard(&self) -> bool {
        if self.guard_active_edit() {
            return true;
        }
        let dirty = self
            .draft
            .borrow()
            .as_ref()
            .map_or(0, TableDraft::dirty_rows);
        let has_insert = self.insert.borrow().is_some();
        if dirty == 0 && !has_insert {
            return false;
        }
        self.set_status(l10n::t("data_page.pager_dirty_guard"), "warning");
        true
    }

    /// 一个可查询的「当前排序 + 筛选」快照（QA 与状态栏共用）。
    #[must_use]
    pub fn browse_request(&self) -> (Vec<SortKey>, Option<Filter>) {
        let spec = self.applied_browse.borrow();
        (spec.sort.clone(), spec.filter.clone())
    }

    // ---- 插入新行（#88） ----

    /// 待插入新行在网格里的位置（永远是最末一行；`None` 表示没有新行）。
    fn insert_index(&self) -> Option<usize> {
        if self.insert.borrow().is_none() {
            return None;
        }
        let count = self.store.n_items();
        if count == 0 {
            return None;
        }
        usize::try_from(count - 1).ok()
    }

    /// 「新增行」：构造空行草稿，并把占位行加到网格末尾（立即进入可编辑态）。
    ///
    /// 空行**默认全部省略**：有默认值的列显示数据库默认值原文，自增列留空——
    /// 「省略」就是交给数据库生成，这是自增列唯一正确的表达方式（写 0 是错的）。
    pub fn begin_insert(self: &Rc<Self>) {
        if self.guard_active_edit() || self.operation_in_flight() {
            return;
        }
        if self.is_read_only() {
            let reason = self
                .read_only_reason()
                .unwrap_or_else(|| l10n::t("data_page.insert_readonly").to_owned());
            self.set_status(&reason, "warning");
            return;
        }
        let columns = self.columns.borrow().clone();
        if columns.is_empty() {
            self.set_status(l10n::t("data_page.insert_no_table"), "warning");
            return;
        }
        if let Some(index) = self.insert_index() {
            self.reveal_insert(index);
            self.set_status(l10n::t("data_page.insert_exists"), "warning");
            return;
        }
        let draft = InsertDraft::new(columns);
        let summary = draft.summary();
        let warnings = draft.warnings();
        let all_omitted = draft.is_all_omitted();
        let row = self.allocate_grid_row();
        self.append_insert(row, draft);
        self.record_delta(vec![Delta::Added { row }]);
        if let Some(index) = self.insert_index() {
            self.reveal_insert(index);
        }
        eprintln!(
            "[data] t=+{}ms 新增行：{summary}{}",
            crate::qa::elapsed_ms(),
            if all_omitted {
                "（全部省略：直接提交即 INSERT DEFAULT VALUES，自增/默认值列由数据库填充）"
            } else {
                ""
            }
        );
        for warning in &warnings {
            eprintln!("[data] 新增行提示：{warning}");
        }
        self.note_action(&l10n::tf(
            "data_page.insert_started",
            &[("summary", summary)],
        ));
        self.update_dirty_label();
        self.update_buttons();
        self.qa_fill_insert();
    }

    fn reveal_insert(self: &Rc<Self>, index: usize) {
        let (Some(row), Ok(position)) = (self.grid_row_id(index), u32::try_from(index)) else {
            return;
        };
        self.select_only(index);
        self.grid
            .scroll_to(position, None, gtk::ListScrollFlags::NONE, None);

        // The virtual list can still be using the old end of the page after
        // append. Read the updated vertical bounds after the frame allocation.
        let page = Rc::downgrade(self);
        self.grid.add_tick_callback(move |_, _| {
            let page = page.clone();
            glib::idle_add_local_once(move || {
                if let Some(page) = page.upgrade()
                    && page.grid.is_mapped()
                    && page.insert_index() == Some(index)
                    && page.grid_row_id(index) == Some(row)
                {
                    let scroll = page.grid_scroll.vadjustment();
                    scroll.set_value((scroll.upper() - scroll.page_size()).max(scroll.lower()));
                }
            });
            glib::ControlFlow::Break
        });
    }

    fn append_insert(&self, row: RowId, draft: InsertDraft) {
        self.insert.replace(Some(draft));
        self.store.append(vec![DataRow {
            id: row,
            number: 0,
            cells: self.insert_cells(),
            dirty: Vec::new(),
            deleted: false,
            removed: false,
            missing: false,
            insert: true,
        }]);
    }

    fn restore_insert(&self, row: RowId, draft: InsertDraft) {
        self.restore_grid_draft_id(row);
        self.append_insert(row, draft);
    }

    /// 新行每一格的显示（省略态用 dim 样式 + 提示文案）。
    fn insert_cells(&self) -> Vec<CellView> {
        let guard = self.insert.borrow();
        let Some(draft) = guard.as_ref() else {
            return Vec::new();
        };
        (0..draft.cells().len())
            .map(|index| {
                let view = draft.view(index);
                if let InsertMode::Text(value) = &draft.cells()[index].mode
                    && let Ok(value) =
                        crate::table_data::parse_cell_input(value, &draft.columns()[index])
                {
                    return format_cell(&value);
                }
                CellView {
                    text: view.text,
                    style: if view.hint || matches!(draft.cells()[index].mode, InsertMode::Null) {
                        CellStyle::Null
                    } else {
                        CellStyle::Normal
                    },
                    tooltip: view.tooltip,
                    truncated: false,
                }
            })
            .collect()
    }

    /// 刷新新行在网格里的显示（改了一格之后只失效这一行）。
    fn refresh_insert_row(&self) {
        let Some(index) = self.insert_index() else {
            return;
        };
        let cells = self.insert_cells();
        let count = self.store.n_items();
        let Some(item) = self.store.item(u32::try_from(index).unwrap_or(u32::MAX)) else {
            return;
        };
        if let Ok(boxed) = item.downcast::<glib::BoxedAnyObject>() {
            let row = boxed.borrow::<Rc<RefCell<DataRow>>>().clone();
            drop(boxed);
            row.borrow_mut().cells = cells;
        }
        if index < usize::try_from(count).unwrap_or(0) {
            self.refresh_grid_row_binding(index);
        }
    }

    fn edit_insert(self: &Rc<Self>, column: usize, change: FullValue) -> Result<(), String> {
        let index = self
            .insert_index()
            .ok_or_else(|| l10n::t("data_page.insert_none").to_owned())?;
        if let Some(reason) = self.edit_block_reason(index, column) {
            return Err(reason);
        }
        let row = self
            .grid_row_id(index)
            .expect("the insert row has an identity");
        let mut guard = self.insert.borrow_mut();
        let draft = guard.as_mut().expect("the insert row has a draft");
        let previous = &draft.cells()[column].mode;
        let before_bytes = match previous {
            InsertMode::Text(text) => text.capacity(),
            _ => 0,
        };
        let after_bytes = match &change {
            FullValue::Text(text) => text.len(),
            _ => 0,
        };
        History::check_undo_size(std::mem::size_of::<Delta>() + before_bytes + after_bytes)?;
        let before = previous.clone();
        let shown = match &change {
            FullValue::Text(text) => {
                draft.set_explicit_text(column, text)?;
                text.as_str()
            }
            FullValue::Null => {
                draft.set_null(column)?;
                "NULL"
            }
            FullValue::Default => {
                draft.set_omit(column)?;
                "（省略）"
            }
        };
        let changed = before != draft.cells()[column].mode;
        drop(guard);
        if changed {
            self.record_delta(vec![Delta::InsertMode {
                row,
                column,
                before,
                after_bytes,
            }]);
            self.refresh_insert_row();
            self.after_insert_edit(column, shown);
        }
        Ok(())
    }

    fn apply_insert_text(self: &Rc<Self>, column: usize, text: &str) -> Result<(), String> {
        self.edit_insert(column, FullValue::Text(text.to_owned()))
    }

    fn apply_insert_null(self: &Rc<Self>, column: usize) -> Result<(), String> {
        self.edit_insert(column, FullValue::Null)
    }

    fn after_insert_edit(self: &Rc<Self>, column: usize, shown: &str) {
        let (name, summary) = {
            let guard = self.insert.borrow();
            let Some(draft) = guard.as_ref() else {
                return;
            };
            let name = draft
                .columns()
                .get(column)
                .map_or_else(|| column.to_string(), |column| column.name.clone());
            (name, draft.summary())
        };
        if crate::qa::enabled() {
            eprintln!(
                "[data] t=+{}ms 新行 {name} = {shown}（{}）",
                crate::qa::elapsed_ms(),
                summary
            );
            self.errors_scroll.set_visible(false);
            self.note_action(&summary);
        }
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 打开新行某列的编辑态（与已有行的编辑器分开：多了「省略」这一态）。
    fn open_insert_editor(
        self: &Rc<Self>,
        target: EditTarget,
        column: usize,
        anchor: &gtk::Widget,
    ) {
        let editor = {
            let draft = self.insert.borrow();
            let Some(draft) = draft.as_ref() else { return };
            let Some(spec) = draft.columns().get(column) else {
                return;
            };
            let Some(cell) = draft.cells().get(column) else {
                return;
            };
            let initial = cell.editor_initial();
            FullEditor {
                initial: initial.text,
                column: spec.clone(),
                initial_null: initial.is_null,
                initial_default: Some(initial.is_omit),
            }
        };
        let weak = Rc::downgrade(self);
        editor.present(self, target, anchor, move |value| {
            let page = weak
                .upgrade()
                .filter(|page| page.full_edit_matches(target))
                .ok_or_else(|| l10n::t("data_page.stale_edit_target").to_owned())?;
            let (_, column) = page.resolve_full_target(target)?;
            page.edit_insert(column, value)
        });
    }

    /// 构造待提交的 `InsertRow`（省略的列不出现在请求里）。
    fn build_insert_row(&self) -> Result<crate::proto::services::v1::InsertRow, String> {
        let guard = self.insert.borrow();
        let Some(draft) = guard.as_ref() else {
            return Err(l10n::t("data_page.insert_none").to_owned());
        };
        draft.to_row()
    }

    /// 提交新行：先发 `InsertRows`（整批原子），成功后再继续提交脏行。
    fn submit_insert(self: &Rc<Self>, batch: ChangeBatch, acknowledge_risk: bool) {
        let row = match self.build_insert_row() {
            Ok(row) => row,
            Err(message) => {
                self.set_status(&message, "error");
                return;
            }
        };
        let summary = self
            .insert
            .borrow()
            .as_ref()
            .map(InsertDraft::summary)
            .unwrap_or_default();
        eprintln!(
            "[data] 提交新行：{} 列显式（acknowledge_risk={acknowledge_risk}）· {summary}",
            row.values.len()
        );
        self.pending_insert.replace(Some(batch));
        self.pending_batch.replace(None);
        self.set_busy(true);
        self.set_status(l10n::t("data_page.inserting"), "normal");
        (self.callbacks.apply)(
            Vec::new(),
            Vec::new(),
            SubmitOptions {
                browse_edit_proof: self.browse_edit_proof.borrow().clone(),
                ..SubmitOptions::insert(vec![row], acknowledge_risk)
            },
        );
    }

    /// 插入结果：`rolled_back = true` 时明确告诉用户「整批已回滚、库里 0 行变化」，
    /// 并保留草稿行供修正重试；否则用返回的主键定位新行（不整表重刷）。
    pub fn show_inserted(self: &Rc<Self>, report: InsertReport) {
        let Some(batch) = self.pending_insert.take() else {
            return;
        };
        let pending_batch = (!batch.is_empty()).then_some(batch);
        self.set_busy(false);
        let failures = report.failures();
        self.show_failures(&failures);
        let status = report.status_line();

        if report.rolled_back {
            // 插入整批回滚：被挂起的脏行一条都不提交（否则用户以为「只有插入失败」）。
            if let Some(batch) = &pending_batch {
                eprintln!(
                    "[data] 插入整批回滚：暂不提交同时登记的 {} 条行变更（脏行保留）",
                    batch.len()
                );
            }
            let codes: Vec<String> = failures
                .iter()
                .map(|failure| failure.code.clone())
                .collect();
            eprintln!(
                "[data] 插入整批回滚：库里 0 行变化，逐行失败码 = {}",
                if codes.is_empty() {
                    "（服务端未给出）".to_owned()
                } else {
                    codes.join("、")
                }
            );
            // 过程消息承载完整信息；24 字上限只做视觉省略，悬停同一处文本给全文
            // （set_status → sync_status_tooltip）。不在工具条与编辑器之间新增横幅 / 逐行
            // 错误列表等元素；也不提供「重启 Sqarvo」（普通校验失败不是后端失效）。
            let codes_text = if codes.is_empty() {
                String::new()
            } else {
                l10n::tf(
                    "data_page.codes_suffix",
                    &[("codes", codes.join(l10n::t("data_page.list_separator")))],
                )
            };
            let full = report.not_null_column().map_or_else(
                || {
                    l10n::tf(
                        "data_page.insert_failed_rolled_back",
                        &[("codes", codes_text.clone())],
                    )
                },
                |column| {
                    l10n::tf(
                        "data_page.insert_failed_with_column",
                        &[("column", column), ("codes", codes_text.clone())],
                    )
                },
            );
            let full = if pending_batch.is_some() {
                l10n::tf(
                    "data_page.insert_failed_pending_changes",
                    &[("failure", full)],
                )
            } else {
                full
            };
            // show_failures 先前按通用规则填了逐行列表；插入失败不在这里占位。
            while let Some(child) = self.errors.first_child() {
                self.errors.remove(&child);
            }
            self.errors_scroll.set_visible(false);
            self.set_status(&full, "error");
            self.update_dirty_label();
            self.update_buttons();
            return;
        }

        // 成功：占位行转成真实行，并用返回的主键定位（不重新浏览整张表）。
        if !report.committed() {
            // 未回滚但净影响为 0（例如整批被单批上限钳制到一行都没执行）：
            // 既不能说「整批回滚」，更不能说「已插入」。
            eprintln!(
                "[data] 插入未产生净变化：语句成功 {} 行，净影响 0 行",
                report.inserted_rows
            );
            self.set_status(
                l10n::t("data_page.insert_no_net_change"),
                status.tone.css_class(),
            );
            self.update_dirty_label();
            self.update_buttons();
            return;
        }
        if let Some(row) = self
            .insert_index()
            .and_then(|index| self.grid_row_id(index))
        {
            self.history
                .forget_rows(&std::collections::BTreeSet::from([row]));
        }
        let key_label = report.key_label();
        self.finish_insert_row(report.inserted_key());
        self.set_status(
            &l10n::tf(
                "data_page.inserted_notice",
                &[(
                    "key",
                    key_label.as_ref().map_or_else(String::new, |label| {
                        l10n::tf("data_page.key_suffix", &[("label", label.clone())])
                    }),
                )],
            ),
            status.tone.css_class(),
        );
        eprintln!(
            "[data] t=+{}ms 新行已插入{}：净影响 {} 行（未整表重刷）",
            crate::qa::elapsed_ms(),
            key_label
                .as_ref()
                .map_or_else(String::new, |label| format!("（主键 {label}）")),
            report.total_rows_affected
        );
        self.update_dirty_label();
        self.update_buttons();
        if pending_batch.is_some() {
            // 同一次「提交更改」里还有脏行：插入已成功，继续提交它们（重新走风险判定）。
            eprintln!("[data] 插入成功：继续提交同时登记的脏行");
            self.request_commit();
        }
    }

    /// 把新行占位行转成真实行：单元格 = 返回的主键值 + 已提交的值 + 「数据库生成」提示。
    fn finish_insert_row(&self, key: Option<&crate::proto::services::v1::RowKey>) {
        let Some(index) = self.insert_index() else {
            return;
        };
        let cells = self.committed_insert_cells(key);
        if let Some(row) = self.store.row(index) {
            let number = self
                .pager
                .get()
                .offset
                .saturating_add(index as u64)
                .saturating_add(1);
            let mut row = row.borrow_mut();
            row.cells = cells;
            row.insert = false;
            row.number = number;
            row.dirty.clear();
            row.deleted = false;
            row.removed = false;
            self.page_max_number
                .set(self.page_max_number.get().max(number));
            self.size_row_number();
        }
        self.insert.replace(None);
        self.refresh_grid_row_binding(index);
        self.select_only(index);
        if let Ok(index) = u32::try_from(index) {
            self.grid
                .scroll_to(index, None, gtk::ListScrollFlags::NONE, None);
        }
    }

    fn committed_insert_cells(
        &self,
        key: Option<&crate::proto::services::v1::RowKey>,
    ) -> Vec<CellView> {
        let guard = self.insert.borrow();
        let Some(draft) = guard.as_ref() else {
            return Vec::new();
        };
        let mut cells = Vec::with_capacity(draft.columns().len());
        for (index, column) in draft.columns().iter().enumerate() {
            let from_key = key
                .and_then(|key| key.values.iter().find(|value| value.column == column.name))
                .and_then(|value| value.value.as_ref());
            let cell = match from_key {
                Some(value) => format_cell(value),
                None => match &draft.cells()[index].mode {
                    InsertMode::Text(text) => crate::table_data::parse_cell_input(text, column)
                        .map_or_else(
                            |_| CellView {
                                text: text.clone(),
                                style: CellStyle::Normal,
                                tooltip: l10n::t("data_page.committed_raw_tip").to_owned(),
                                truncated: false,
                            },
                            |value| format_cell(&value),
                        ),
                    InsertMode::Null => format_cell(&crate::table_data::null_value()),
                    // 省略的列由数据库填：界面**不猜**实际值，明确标成「数据库生成」。
                    InsertMode::Omit => CellView {
                        text: l10n::t("data_page.db_generated").to_owned(),
                        style: CellStyle::Null,
                        tooltip: l10n::t("data_page.db_generated_tip").to_owned(),
                        truncated: false,
                    },
                },
            };
            cells.push(cell);
        }
        cells
    }

    /// 清掉新行草稿与占位行（放弃更改 / 换表 / 断连）。
    fn clear_insert(&self) {
        if self.insert.borrow().is_none() {
            return;
        }
        self.insert.replace(None);
        self.drop_grid_draft();
        self.pending_insert.replace(None);
    }

    // ---- 开始事务：隔离级别（#88 / REQ-TXN-002） ----

    /// 打开「开始事务」卡片：按当前驱动重建选项，不可用的项禁用并附原因。
    ///
    /// 页内按钮与 `win.begin-txn` 动作（「表」菜单在 v0.2.4 已不再列它）都先走
    /// [`Self::begin_transaction`]（那里核「有未提交的更改不许开事务」），再落到这里；
    /// 隔离级别只在开始之前选。
    pub fn open_txn_chooser(self: &Rc<Self>) {
        if !self.buttons.begin.is_sensitive() {
            self.set_status(&self.begin_tooltip(), "warning");
            return;
        }
        self.render_isolation_options();
        self.txn_card.set_visible(true);
        if self.readonly_check.is_visible() {
            self.readonly_check.grab_focus();
        } else if let Some((_, default)) = self.isolation_choices.borrow().first() {
            default.grab_focus();
        }
    }

    /// 重建隔离级别选项（每次打开都重建：换库/换驱动后不能沿用旧能力表）。
    fn render_isolation_options(self: &Rc<Self>) {
        while let Some(child) = self.txn_options.first_child() {
            self.txn_options.remove(&child);
        }
        self.isolation_choices.borrow_mut().clear();

        let family = self
            .driver_id
            .borrow()
            .as_deref()
            .and_then(crate::backend::connection::DriverFamily::for_id);
        let options: Vec<IsolationOption> = isolation_options(family);
        let read_only_available =
            family != Some(crate::backend::connection::DriverFamily::SqlServer);
        self.readonly_check.set_visible(read_only_available);
        if !read_only_available {
            self.readonly_check.set_active(false);
        }
        let mut first: Option<gtk::CheckButton> = None;
        for option in &options {
            let label = if option.available {
                option.label.to_owned()
            } else {
                l10n::tf(
                    "data_page.iso_unavailable_suffix",
                    &[("label", option.label.to_owned())],
                )
            };
            let check = gtk::CheckButton::with_label(&label);
            check.set_sensitive(option.available);
            check.set_tooltip_text(Some(&option.note));
            match first.as_ref() {
                Some(first) => check.set_group(Some(first)),
                None => first = Some(check.clone()),
            }
            let note = gtk::Label::new(Some(&option.note));
            note.set_xalign(0.0);
            note.set_wrap(true);
            note.add_css_class("caption");
            note.add_css_class("dim-label");
            let line = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
            line.append(&check);
            line.append(&note);
            self.txn_options.append(&line);

            let selected = self.isolation_selected.get();
            check.set_active(option.available && option.level == selected);
            {
                let page = Rc::downgrade(self);
                let level = option.level;
                check.connect_toggled(move |check| {
                    if !check.is_active() {
                        return;
                    }
                    if let Some(page) = page.upgrade() {
                        page.isolation_selected.set(level);
                        eprintln!(
                            "[data] 隔离级别选中：{}",
                            crate::table_data::isolation_label(level)
                        );
                    }
                });
            }
            self.isolation_choices
                .borrow_mut()
                .push((option.level, check));
        }

        // 预选：优先用调用方指定的级别（QA / 上次选择），不可用则退回「默认」。
        let preferred = self.isolation_selected.get();
        let target = options
            .iter()
            .find(|option| option.level == preferred && option.available)
            .map_or(IsolationLevel::Unspecified, |option| option.level);
        self.isolation_selected.set(target);
        for (level, check) in self.isolation_choices.borrow().iter() {
            check.set_active(*level == target);
        }

        let available: Vec<&str> = options
            .iter()
            .filter(|option| option.available)
            .map(|option| option.label)
            .collect();
        let disabled: Vec<String> = options
            .iter()
            .filter(|option| !option.available)
            .map(|option| format!("{}（{}）", option.label, option.note))
            .collect();
        self.txn_note.set_text(&l10n::tf(
            "data_page.iso_avail_summary",
            &[
                ("available", available.len().to_string()),
                ("total", options.len().to_string()),
                ("list", available.join(l10n::t("data_page.list_separator"))),
            ],
        ));
        eprintln!(
            "[data] 隔离级别选项：可用 {} 项（{}）；禁用 {} 项（{}）",
            crate::table_data::supported_isolation_levels(family).len(),
            available.join("、"),
            disabled.len(),
            if disabled.is_empty() {
                "无".to_owned()
            } else {
                disabled.join("；")
            }
        );
    }

    /// 确认开始事务（卡片里的「开始事务」按钮）。
    fn confirm_begin_transaction(self: &Rc<Self>) {
        if !self.buttons.begin.is_sensitive() || !self.txn_card.is_visible() {
            return;
        }
        let isolation = self.isolation_selected.get();
        let available = self
            .isolation_choices
            .borrow()
            .iter()
            .find(|(level, _)| *level == isolation)
            .is_some_and(|(_, check)| check.is_sensitive());
        if !available {
            // 选到不支持的级别只可能来自程序错误：拒绝并发出一条明确的状态说明。
            self.set_status(
                &l10n::tf(
                    "data_page.iso_unavailable_choice",
                    &[(
                        "label",
                        crate::table_data::isolation_label(isolation).to_owned(),
                    )],
                ),
                "error",
            );
            return;
        }
        self.txn_card.set_visible(false);
        let read_only = self.readonly_check.is_active();
        let options = BeginOptions::new(read_only, isolation);
        eprintln!("[data] {}", begin_summary(read_only, isolation));
        self.set_busy(true);
        self.note_action(&begin_summary(read_only, isolation));
        (self.callbacks.begin)(options);
    }

    // ---- QA：插入行与隔离级别（#88） ----

    /// QA：点「新增行」。走状态栏行操作组的那条路径（`RowOp::Add` → `begin_insert`），
    /// 工具条上的按钮已删，QA 不该再假设它存在。
    pub fn qa_add_row(self: &Rc<Self>) {
        self.perform_row_op(RowOp::Add);
    }

    /// QA：给新行某列填值（`--qa-data-insert-set column:value`）。
    pub fn qa_insert_set(self: &Rc<Self>, column: &str, text: &str) -> Result<(), String> {
        if self.guard_active_edit() {
            return Err(l10n::t("data_page.edit_pending").to_owned());
        }
        let index = self.insert_column_index(column)?;
        self.apply_insert_text(index, text)
    }

    /// QA：把新行某列显式设为 NULL（`--qa-data-insert-null column`）。
    pub fn qa_insert_null(self: &Rc<Self>, column: &str) -> Result<(), String> {
        if self.guard_active_edit() {
            return Err(l10n::t("data_page.edit_pending").to_owned());
        }
        let index = self.insert_column_index(column)?;
        self.apply_insert_null(index)
    }

    fn insert_column_index(&self, column: &str) -> Result<usize, String> {
        self.insert
            .borrow()
            .as_ref()
            .and_then(|draft| {
                draft
                    .columns()
                    .iter()
                    .position(|candidate| candidate.name == column)
            })
            .ok_or_else(|| format!("新行里没有列 {column}（是否还没点「新增行」？）"))
    }

    /// QA：打开「开始事务」卡片（截图用，不真的开事务）。
    pub fn qa_isolation_dialog(self: &Rc<Self>) {
        if let Some(choice) = crate::qa::isolation_level() {
            self.isolation_selected.set(choice.level());
        }
        self.open_txn_chooser();
    }

    /// QA：点卡片里的「开始事务」。
    pub fn qa_isolation_confirm(self: &Rc<Self>) {
        if !self.txn_card.is_visible() {
            self.qa_isolation_dialog();
        }
        self.confirm_begin_transaction();
    }

    /// QA：打开后的动作编排（新增行 / 隔离级别卡片），一次运行只做一次。
    fn qa_schedule_show_open(self: &Rc<Self>) {
        if !crate::qa::enabled() || self.qa_steps_done.replace(true) {
            return;
        }
        if let Some(target) = crate::qa::export_path() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
                eprintln!(
                    "[qa] t=+{}ms 触发导出当前页（--qa-export）",
                    crate::qa::elapsed_ms()
                );
                crate::export_ui::begin_qa(
                    page.root.upcast_ref::<gtk::Widget>(),
                    crate::export_ui::ExportSource::Table(Rc::clone(&page)),
                    target,
                );
            });
        }
        // 单元格编辑器：走双击同一入口打开，供日期时间选择器的功能用例验收入口。
        if let Some((row, column)) = crate::qa::open_editor() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
                eprintln!(
                    "[qa] t=+{}ms 打开第 {row} 行第 {column} 列的编辑器（--qa-open-editor）",
                    crate::qa::elapsed_ms()
                );
                let anchor: gtk::Widget = page.grid.clone().upcast();
                page.open_editor(row, column, &anchor);
            });
        }
        // 行右键菜单：先开菜单，再（可选）点其中一个条目——两步都用用户同一个信号。
        if let Some(row) = crate::qa::row_menu() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(
                std::time::Duration::from_millis(1100),
                move || match page.qa_open_row_menu(row) {
                    Ok(()) => eprintln!("[qa] 已打开第 {row} 行的右键菜单"),
                    Err(reason) => eprintln!("[qa] 行右键菜单失败：{reason}"),
                },
            );
            if let Some(label) = crate::qa::row_menu_pick() {
                let page = Rc::clone(self);
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    match page.qa_pick_row_menu(&label) {
                        Ok(()) => eprintln!("[qa] 已点击行右键菜单条目「{label}」"),
                        Err(reason) => eprintln!("[qa] 点击行右键菜单失败：{reason}"),
                    }
                });
            }
        }
        // QA：切到「字段 / 值」视图（先选中第 N 行，再走用户同一个 toggle 入口）。
        if let Some(row) = crate::qa::detail_view() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                page.select_only(row.saturating_sub(1));
                eprintln!("[qa] 选中第 {row} 行并切换到「字段 / 值」视图");
                page.perform_row_op(RowOp::ToggleDetail);
            });
        }
        if crate::qa::data_insert() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                eprintln!("[qa] t=+{}ms 点击「新增行」", crate::qa::elapsed_ms());
                page.qa_add_row();
            });
        }
        if crate::qa::isolation_dialog() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
                eprintln!(
                    "[qa] t=+{}ms 打开「开始事务」的隔离级别选择",
                    crate::qa::elapsed_ms()
                );
                page.qa_isolation_dialog();
            });
        }
        if crate::qa::isolation_confirm() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(1_500), move || {
                eprintln!(
                    "[qa] t=+{}ms 点击卡片里的「开始事务」",
                    crate::qa::elapsed_ms()
                );
                page.qa_isolation_confirm();
            });
        }
    }

    /// QA：把新行的值按 `--qa-data-insert-set` / `--qa-data-insert-null` 填好。
    fn qa_fill_insert(self: &Rc<Self>) {
        if !crate::qa::enabled() {
            return;
        }
        let page = Rc::clone(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
            for (column, value) in crate::qa::data_insert_set() {
                match page.qa_insert_set(&column, &value) {
                    Ok(()) => eprintln!("[qa] 新行 {column} = {value}"),
                    Err(error) => eprintln!("[qa] 新行填值失败：{error}"),
                }
            }
            for column in crate::qa::data_insert_null() {
                match page.qa_insert_null(&column) {
                    Ok(()) => eprintln!("[qa] 新行 {column} = NULL"),
                    Err(error) => eprintln!("[qa] 新行设 NULL 失败：{error}"),
                }
            }
        });
    }

    /// QA：重新浏览后核对 `--qa-expect-row column=value`（不成立时退出码 3）。
    fn qa_check_expect_rows(self: &Rc<Self>) {
        let expectations = crate::qa::expect_rows();
        if expectations.is_empty() {
            return;
        }
        let page = Rc::clone(self);
        let mut attempts = 0;
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            attempts += 1;
            let summary = page.rows_summary();
            let mut missing = Vec::new();
            for (column, expected) in &expectations {
                let needle = format!("{column}={expected}");
                if !summary.iter().any(|line| line.contains(&needle)) {
                    missing.push(needle);
                }
            }
            if missing.is_empty() {
                eprintln!(
                    "[qa] 断言通过：重新浏览后找到 {}",
                    expectations
                        .iter()
                        .map(|(column, expected)| format!("{column}={expected}"))
                        .collect::<Vec<_>>()
                        .join("、")
                );
                return glib::ControlFlow::Break;
            }
            if attempts >= 20 {
                eprintln!(
                    "[qa] 断言失败：重新浏览后仍找不到 {}（已加载 {} 行）",
                    missing.join("、"),
                    page.row_count()
                );
                std::process::exit(3);
            }
            glib::ControlFlow::Continue
        });
    }

    // ---- 列信息（#119：交给右侧面板） ----

    /// 列名 → 数据列下标。
    fn column_index(&self, column: &str) -> Result<usize, String> {
        self.columns
            .borrow()
            .iter()
            .position(|candidate| candidate.name == column)
            .ok_or_else(|| format!("列 {column} 不在当前表的列清单里"))
    }

    /// 第 `index` 列的表头按钮（GTK 的 `GtkColumnViewTitle`，css 名 `button`）。
    ///
    /// 表头行是 `GtkColumnView` 的直接子控件（css 名 `header`），子节点顺序 = **可见**列
    /// 顺序，第 0 个是行号列：隐藏过列以后下标不能直接 +1，要按显隐折算成位置。
    /// 标题控件由 GTK 在布局时创建，布局前返回 `None`。
    fn header_title_widget(&self, index: usize) -> Option<gtk::Widget> {
        let position = {
            let visibility = self.visibility.borrow();
            if !visibility.is_visible(index) {
                return None;
            }
            (0..=index).filter(|i| visibility.is_visible(*i)).count()
        };
        let mut child = self.grid.first_child();
        let mut header = None;
        while let Some(widget) = child {
            if widget.css_name().as_str() == "header" {
                header = Some(widget);
                break;
            }
            child = widget.next_sibling();
        }
        let mut title = header?.first_child();
        let mut visible = 0;
        while let Some(widget) = title {
            title = widget.next_sibling();
            if widget.is_visible() && widget.accessible_role() == gtk::AccessibleRole::ColumnHeader
            {
                if visible == position {
                    return Some(widget);
                }
                visible += 1;
            }
        }
        None
    }

    /// Attach Inspector behavior to the native title without taking GTK's resize gesture.
    fn refresh_header_tooltips(self: &Rc<Self>) {
        for (index, column) in self.header_columns.borrow().iter().enumerate() {
            let Some(widget) = self.header_title_widget(index) else {
                continue;
            };
            let Some(title) = column.title() else {
                continue;
            };
            let tip = l10n::tf("data_page.header_tooltip", &[("title", title.to_string())]);
            widget.set_tooltip_text(Some(&tip));
            widget.update_property(&[
                gtk::accessible::Property::Label(&title),
                gtk::accessible::Property::Description(&tip),
            ]);
            if widget.has_css_class("sqarvo-grid-title") {
                continue;
            }
            widget.add_css_class("sqarvo-grid-title");
            if let Some(label) = widget
                .first_child()
                .and_then(|child| child.first_child())
                .and_downcast::<gtk::Label>()
            {
                label.set_single_line_mode(true);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_hexpand(true);
                label.set_xalign(0.0);
            }
            // GtkColumnViewTitle claims its own click sequence. Observe raw button
            // events in capture so Inspector and native resize can share the header.
            let pointer = gtk::EventControllerLegacy::new();
            pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
            let press = Cell::new(None);
            let page = Rc::downgrade(self);
            pointer.connect_event(move |controller, event| {
                let Some(widget) = controller.widget() else {
                    return glib::Propagation::Proceed;
                };
                let point = Self::header_event_point(&widget, event);
                let moved = |start: (i32, i32), end: (i32, i32)| {
                    widget.drag_check_threshold(start.0, start.1, end.0, end.1)
                };
                if event.event_type() == gtk::gdk::EventType::MotionNotify {
                    if press
                        .get()
                        .zip(point)
                        .is_some_and(|(start, end)| moved(start, end))
                    {
                        press.set(None);
                    }
                } else if event
                    .downcast_ref::<gtk::gdk::ButtonEvent>()
                    .is_some_and(|button| button.button() == gtk::gdk::BUTTON_PRIMARY)
                {
                    let body = point.filter(|&(x, y)| {
                        let guard = metrics().table_grid_resize_hit;
                        x >= guard && x < widget.width() - guard && y >= 0 && y < widget.height()
                    });
                    match event.event_type() {
                        gtk::gdk::EventType::ButtonPress => press.set(body),
                        gtk::gdk::EventType::ButtonRelease => {
                            if press
                                .take()
                                .zip(body)
                                .is_some_and(|(start, end)| !moved(start, end))
                                && let Some(page) = page.upgrade()
                                && page.header_title_widget(index).as_ref() == Some(&widget)
                            {
                                page.publish_column_info(index);
                            }
                        }
                        _ => {}
                    }
                }
                glib::Propagation::Proceed
            });
            widget.add_controller(pointer);
        }
    }

    fn header_event_point(widget: &gtk::Widget, event: &gtk::gdk::Event) -> Option<(i32, i32)> {
        let (x, y) = event.position()?;
        let native = widget.native()?;
        let (tx, ty) = native.surface_transform();
        let native = native.dynamic_cast::<gtk::Widget>().ok()?;
        let point = native.compute_point(
            widget,
            &gtk::graphene::Point::new((x + tx) as f32, (y + ty) as f32),
        )?;
        Some((point.x() as i32, point.y() as i32))
    }

    /// 把第 `index` 列交给信息面板（点列头与 QA 共用这一条路径）。
    fn publish_column_info(&self, index: usize) {
        let Some(column) = self.columns.borrow().get(index).cloned() else {
            return;
        };
        if crate::qa::enabled() {
            eprintln!(
                "[data] 点击列头：{}（第 {} 列）→ 信息面板",
                column.name,
                index + 1
            );
        } else {
            eprintln!("[data] 点击第 {} 列列头 → 信息面板", index + 1);
        }
        // 父表随列一起交给信息面板：主动刷新要知道重新查哪张表，结果集列则没有父表。
        let parent = self.table.borrow().clone();
        (self.callbacks.on_column)(column, parent);
    }

    // ---- QA：筛选 / 翻页 / 多选 / 列显隐（--qa-browse，#118） ----

    /// QA：填筛选面板并点「应用筛选」（走与用户同一条路径）。
    pub fn qa_apply_filter(
        self: &Rc<Self>,
        column: &str,
        operator: Operator,
        value: &str,
    ) -> Result<(), String> {
        self.column_index(column)?;
        self.reset_condition_rows();
        let condition = Condition {
            column: column.to_owned(),
            operator,
            value: operator.needs_value().then(|| value.to_owned()),
        };
        self.append_condition_row(Some(&condition));
        self.apply_browse_options(TopTool::Filter)
    }

    /// QA：走**面板的排序区**加一个排序键并应用（与点「添加排序 + 应用」同一条路径）。
    pub fn qa_apply_sort(
        self: &Rc<Self>,
        column: &str,
        direction: Direction,
    ) -> Result<(), String> {
        if !self.capabilities.get().sorting() {
            return Err("当前驱动不支持排序".to_owned());
        }
        self.column_index(column)?;
        self.ensure_sort_draft();
        self.set_sort_key(column, direction);
        self.apply_browse_options(TopTool::Sort)
    }

    /// QA：将焦点移到第 `index` 条筛选条件的表单控件。
    pub fn qa_edit_condition(self: &Rc<Self>, index: usize) -> Result<(), String> {
        if !self.fs_popover.is_visible() {
            self.open_filter_panel();
        }
        let rows = self.condition_rows.borrow();
        let row = rows
            .get(index)
            .ok_or_else(|| format!("没有第 {} 条筛选条件（当前 {} 条）", index + 1, rows.len()))?;
        if row.value.is_sensitive() {
            row.value.grab_focus();
        } else {
            row.operator.grab_focus();
        }
        Ok(())
    }

    /// QA：选中前 `count` 行（模拟 Ctrl 多选的结果）。
    pub fn qa_select_rows(&self, count: usize) -> Result<usize, String> {
        let available = usize::try_from(self.selection.n_items()).unwrap_or(0);
        if available == 0 {
            return Err("当前没有可多选的行".to_owned());
        }
        let count = count.min(available);
        self.select_grid_rows(0, count.checked_sub(1).unwrap_or(available));
        Ok(self.selected_rows().len())
    }

    /// QA：按列名设置显隐（只影响渲染）。
    pub fn qa_set_column_visible(
        self: &Rc<Self>,
        column: &str,
        visible: bool,
    ) -> Result<(), String> {
        let index = self.column_index(column)?;
        if !visible && self.active_edit_field() == Some(index) {
            return Err(l10n::t("data_page.edit_pending").to_owned());
        }
        self.cc_syncing.set(true);
        if let Some(check) = self.cc_checks.borrow().get(index) {
            check.set_active(visible);
        }
        self.cc_syncing.set(false);
        self.on_column_choice_toggled(index, visible);
        Ok(())
    }

    /// QA：确保目标列的列头控件已经存在（列在可视区外时先横向滚过去）。
    ///
    /// 列头控件由 GTK 在布局时创建；用户也是横向滚动才点得到视野外的列。列头已经
    /// 在时是空操作（不移动画面，截图布局保持原样）。
    pub fn qa_reveal_column_header(&self, column: &str) -> Result<(), String> {
        let index = self.column_index(column)?;
        if self.header_title_widget(index).is_some() {
            return Ok(());
        }
        let Some(column_object) = self.header_columns.borrow().get(index).cloned() else {
            return Err(format!("列 {column} 的表头尚未建立"));
        };
        self.grid
            .scroll_to(0, Some(&column_object), gtk::ListScrollFlags::NONE, None);
        eprintln!("[qa] 列 {column} 的列头在可视区外：已横向滚动到该列");
        Ok(())
    }

    /// QA：点**该列的表头**（与用户点击同一个入口）→ 该列交给信息面板。
    pub fn qa_open_column_info(&self, column: &str) -> Result<(), String> {
        let index = self.column_index(column)?;
        if self.header_title_widget(index).is_none() {
            return Err(format!(
                "列 {column} 的表头控件还没有（列在可视区外；先调用 qa_reveal_column_header）"
            ));
        }
        self.publish_column_info(index);
        Ok(())
    }

    /// 当前已加载行数。
    pub fn row_count(&self) -> u64 {
        u64::from(self.store.n_items())
    }

    /// 是否只读（表级或只读事务）。
    pub fn is_read_only(&self) -> bool {
        self.edit_reload_required.get()
            || self.reconnect_frozen.get()
            || self.structure_stale.get()
            || self.write_outcome_unknown.get()
            || self.read_only_cause.borrow().is_some()
            || !self.badge.borrow().edits_allowed()
    }

    pub(crate) fn write_outcome_unknown(&self) -> bool {
        self.write_outcome_unknown.get()
    }

    pub(crate) fn transaction_outcome_unknown(&self) -> bool {
        self.transaction_unconfirmed.get()
    }

    pub(crate) fn previous_transaction_outcome_unknown(&self) -> bool {
        self.previous_transaction_unconfirmed.get()
    }

    pub(crate) fn reconnect_draft_unverified(&self) -> bool {
        self.reconnecting.get() || self.reconnect_frozen.get()
    }

    pub(crate) fn close_draft_revision(&self) -> (u64, u64) {
        (self.history.revision.get(), self.input_revision.get())
    }

    fn note_input_change(&self) {
        self.input_revision
            .set(self.input_revision.get().wrapping_add(1));
    }

    pub(crate) fn workspace_close_block_reason(&self) -> Option<&'static str> {
        if self.pending_insert.borrow().is_some() {
            Some(l10n::t("data_page.inserting"))
        } else {
            self.busy
                .get()
                .then(|| l10n::t("data_page.txn_action_busy"))
        }
    }

    fn active_read_only_cause(&self) -> Option<ReadOnlyCause> {
        (*self.read_only_cause.borrow()).or_else(|| {
            matches!(
                self.badge.borrow().status(),
                TxnStatus::Active {
                    read_only: true,
                    ..
                }
            )
            .then_some(ReadOnlyCause::ReadOnlyTransaction)
        })
    }

    /// 只读原因的完整说明（可读性优先；没有只读时为 `None`）。
    pub fn read_only_reason(&self) -> Option<String> {
        if self.edit_reload_required.get() {
            return Some(l10n::t("data_page.transaction_reload_before_edit").to_owned());
        }
        if self.reconnect_frozen.get() && self.schema_has_pending_edits() {
            return Some(l10n::t("data_page.reconnect_draft_frozen").to_owned());
        }
        if self.structure_stale.get() {
            return Some(l10n::t(self.structure_reason()).to_owned());
        }
        if self.write_outcome_unknown.get() {
            return Some(l10n::t("data_page.edit_result_unknown").to_owned());
        }
        if let Some(cause) = self.active_read_only_cause() {
            return Some(cause.description());
        }
        match self.badge.borrow().status() {
            TxnStatus::Failed { .. } => Some(l10n::t("data_page.txn_failed_no_edit").to_owned()),
            TxnStatus::Disconnected => {
                Some(l10n::t("data_page.disconnected_edits_paused").to_owned())
            }
            _ => None,
        }
    }

    /// 进入「正在打开表」状态：清空旧数据（旧表的草稿不能带到新表上）。
    pub fn begin_open(&self, table: TableEntry) {
        self.structure_stale.set(false);
        self.structure_missing.set(false);
        self.structure_request.set(None);
        self.checking_structure.set(false);
        self.retry_structure_at_current_offset.set(false);
        // 换表 / 重新读取：详情视图讲的是上一屏的那一行，必须退回按行浏览。
        self.set_detail_mode(false);
        self.recovery.set_visible(false);
        self.errors_scroll.set_visible(false);
        self.replace_grid_page();
        self.clear_columns();
        self.draft.replace(None);
        self.pending_batch.replace(None);
        self.submit.replace(None);
        self.insert.replace(None);
        self.pending_insert.replace(None);
        // 换表 / 重新读取：上一屏的「最近一次操作」不再成立。
        self.last_action_note.replace(String::new());
        self.txn_card.set_visible(false);
        self.hide_tool_panels();
        self.pending_browse.replace(None);
        self.applied_browse.replace(BrowseSpec::default());
        self.filter.replace(FilterSet::new());
        self.sort.replace(SortOrder::new());
        self.visibility.borrow_mut().reset();
        self.sort_draft_ready.set(false);
        self.clear_condition_rows();
        self.columns.borrow_mut().clear();
        self.has_more.set(false);
        self.loading_page.set(true);
        self.pager.set(PagerState::new(
            0,
            crate::backend::table::TABLE_PAGE_SIZE,
            TotalInfo::unknown(),
            false,
            0,
        ));
        self.read_only_cause.replace(None);
        self.table.replace(Some(table.clone()));
        self.last_read.replace(None);
        self.read_failed.set(false);
        self.busy.set(false);
        self.set_state(DataState::Loading);
        self.placeholder
            .set_title(l10n::t("data_page.loading_title"));
        self.placeholder
            .set_description(Some(l10n::t("data_page.loading_desc")));
        self.content.set_visible_child_name("placeholder");
        self.status.set_text(l10n::t("data_page.loading_status"));
        self.update_dirty_label();
    }

    /// A page carries the same candidate ID the worker used to update its effective spec.
    pub fn show_browse(self: &Rc<Self>, open: TableOpen, request: Option<u64>) {
        if self.reconnecting.get() && request.is_none() {
            self.finish_reconnect(open);
            return;
        }
        if self.structure_stale.get() && !self.checking_structure.get() {
            if request.is_some() && request == self.structure_request.get() {
                self.structure_request.set(None);
                self.structure_stale.set(false);
                self.structure_missing.set(false);
                self.applied_browse.replace(BrowseSpec::default());
                self.filter.replace(FilterSet::new());
                self.sort.replace(SortOrder::new());
                self.sort_draft_ready.set(false);
                self.clear_condition_rows();
                self.show_open(open);
            }
            return;
        }
        if self
            .pending_browse
            .borrow()
            .as_ref()
            .map(|pending| pending.request)
            != request
            || self.state.get() == DataState::Disconnected
        {
            return;
        }
        if self.checking_structure.replace(false) {
            self.structure_stale.set(false);
            self.retry_structure_at_current_offset.set(false);
        }
        let applied = self.pending_browse.take();
        if let Some(pending) = &applied {
            self.applied_browse.replace(pending.spec.clone());
            self.filter.replace(pending.filter.clone());
            self.sort.replace(pending.sort.clone());
        }
        self.show_open(open);
        if let Some(pending) = applied {
            if self.active_tool.get() == Some(pending.tool) {
                match pending.tool {
                    TopTool::Filter => {
                        self.set_condition_rows(&pending.filter);
                    }
                    TopTool::Sort => {
                        self.fs_sort_draft.replace(pending.sort);
                        self.render_sort_keys();
                    }
                    TopTool::Columns | TopTool::Export => {}
                }
            }
            self.note_action(&l10n::tf(
                "data_page.filter_applied",
                &[
                    (
                        "condition_count",
                        self.filter.borrow().conditions().len().to_string(),
                    ),
                    ("sort_count", self.sort.borrow().keys().len().to_string()),
                ],
            ));
        }
        self.update_filter_state();
    }

    /// Failed browsing leaves the last page and effective spec intact.
    pub fn show_browse_failure(self: &Rc<Self>, failure: &TableFailure, request: Option<u64>) {
        if self.reconnecting.get() && request.is_none() {
            self.fail_reconnect(failure);
            return;
        }
        if self.structure_stale.get() && !self.checking_structure.get() {
            if request.is_some() && request == self.structure_request.get() {
                self.structure_request.set(None);
                self.set_loading_page(false);
                if failure.code().ends_with(".object_not_found") {
                    self.structure_missing.set(true);
                }
                self.show_failure(failure);
            }
            return;
        }
        if self
            .pending_browse
            .borrow()
            .as_ref()
            .map(|pending| pending.request)
            != request
            || self.state.get() == DataState::Disconnected
        {
            return;
        }
        self.read_failed.set(true);
        let structure_failed = self.checking_structure.replace(false);
        let failed = self.pending_browse.take();
        self.set_loading_page(false);
        let has_page = self.draft.borrow().is_some();
        if !has_page || failure.is_session_lost() || failure.is_transaction_failed() {
            self.show_failure(failure);
        } else if structure_failed || failure.code().ends_with(".object_not_found") {
            self.set_structure_stale(
                None,
                failure.code().ends_with(".object_not_found"),
                structure_failed && failure.code() == "sqlite.busy",
            );
            self.set_status(&failure.message(), "error");
        } else {
            let message = l10n::tf(
                "data_page.browse_old_result",
                &[("error", failure.message())],
            );
            self.set_status(&message, "error");
        }
        if let Some(pending) = failed.filter(|pending| self.active_tool.get() == Some(pending.tool))
        {
            // Reopening while the request was pending rebuilt from the applied spec.
            // Restore the failed candidate whenever its panel is still open.
            match pending.tool {
                TopTool::Filter => {
                    self.set_condition_rows(&pending.filter);
                }
                TopTool::Sort => {
                    self.fs_sort_draft.replace(pending.sort);
                    self.render_sort_keys();
                }
                TopTool::Columns | TopTool::Export => {}
            }
            self.show_browse_error(pending.tool, &failure.message());
        }
        self.update_filter_state();
    }

    /// Replace the rendered page. Reuse the native columns when their schema is unchanged
    /// so view visibility, order and manual widths survive a successful query.
    fn show_open(self: &Rc<Self>, open: TableOpen) {
        self.edit_reload_required.set(false);
        self.browse_edit_proof
            .replace(open.browse_edit_proof.clone());
        self.write_outcome_unknown.set(false);
        let same_columns = self
            .table
            .borrow()
            .as_ref()
            .is_some_and(|table| table.reference == open.table.reference)
            && *self.columns.borrow() == open.columns
            && !self.header_columns.borrow().is_empty();
        self.set_detail_mode(false);
        self.replace_grid_page();
        self.insert.replace(None);
        self.pending_insert.replace(None);
        self.driver_id.replace(open.driver_id.clone());
        self.capabilities
            .set(BrowseCapabilities::from_names(&open.capabilities));
        self.transactions_supported.set(
            open.capabilities
                .iter()
                .any(|capability| capability == "transactions"),
        );
        self.sync_badge();
        self.table.replace(Some(open.table.clone()));
        if !same_columns {
            self.columns.replace(open.columns.clone());
            self.visibility.borrow_mut().reset();
            self.build_columns(&open.columns);
            self.publish_column_choices();
        }
        self.change_grid_fields();
        self.sync_column_visibility();
        self.refresh_header_titles();
        self.refresh_header_tooltips();
        self.update_filter_state();
        self.recovery.set_visible(false);

        // 浏览协议对视图和无主键表返回相同的无主键原因，按对象类型显示说明。
        let pg_system_catalog = open.read_only
            && open.driver_id.as_deref() == Some(crate::backend::database_scope::DRIVER_ID)
            && matches!(
                open.table.reference.schema.as_str(),
                "pg_catalog" | "information_schema"
            );
        let read_only_cause = match ReadOnlyCause::from_browse_reason(open.read_only_reason) {
            Some(ReadOnlyCause::ConnectionReadOnly) => Some(ReadOnlyCause::ConnectionReadOnly),
            _ if pg_system_catalog => Some(ReadOnlyCause::SystemCatalog),
            Some(ReadOnlyCause::DriverUnsupported)
                if open
                    .capabilities
                    .iter()
                    .any(|capability| capability == "row_editing") =>
            {
                Some(ReadOnlyCause::ServerReadOnly)
            }
            Some(ReadOnlyCause::NoPrimaryKey)
                if matches!(
                    open.table.kind,
                    ObjectKind::View | ObjectKind::MaterializedView
                ) =>
            {
                Some(ReadOnlyCause::View)
            }
            cause => cause.or_else(|| open.read_only.then_some(ReadOnlyCause::ServerReadOnly)),
        };
        self.read_only_cause.replace(read_only_cause);

        let read_only_text = read_only_cause.map(ReadOnlyCause::description);
        let draft = TableDraft::new(
            open.columns.clone(),
            open.primary_key(),
            &open.rows,
            read_only_text.clone(),
        );
        self.draft.replace(Some(draft));

        let rows: Vec<DataRow> = open
            .rows
            .iter()
            .map(|row| DataRow::from_table_row(self.allocate_grid_row(), row))
            .collect();
        let count = rows.len();
        self.page_max_number
            .set(rows.last().map_or(0, |row| row.number));
        self.store.append(rows);
        self.size_row_number();
        for (index, entry) in self.user_widths.borrow().iter().enumerate() {
            if let Some(entry) = *entry {
                let width = grid_style::manual_width_for_tier(entry, current_tier());
                self.set_column_width(index, width);
                self.log_column_width(index, width, "保留");
            }
        }
        self.auto_size_columns();
        self.has_more.set(open.has_more);
        self.loading_page.set(false);
        self.busy.set(false);
        let total = TotalInfo::from_proto(open.total_kind, open.total_rows, open.total_skipped);
        self.pager.set(PagerState::new(
            open.offset,
            open.page_size,
            total,
            open.has_more,
            count as u64,
        ));
        self.update_badges(&open, total);

        if crate::qa::enabled()
            && let Some(text) = self.read_only_reason()
        {
            eprintln!("[data] 只读原因：{text}");
        }
        // 表一旦打开就一律走网格：0 行时表头照常绘制，只是没有数据行。
        // 空表若改走占位页，GtkColumnView 不被 realize，新增行的草稿行会被挡住看不见
        // （用户实测空表 group_info1）；「回到顶部」的 scroll_to 另在 scroll_to_top 按
        // 0 行守卫，避免 gtk_column_view_scroll_to 的 `pos < n_items` 断言。
        self.grid_empty.set_label(&self.empty_grid_message());
        self.content.set_visible_child_name("grid");
        self.last_read.replace(Some(DataRead {
            summary: self.summary().into(),
            driver: self.driver_id(),
            completed_at: Instant::now(),
            wall_time: SystemTime::now(),
        }));
        self.read_failed.set(false);
        self.set_state(if count == 0 {
            DataState::Empty
        } else {
            DataState::Ready
        });
        // 翻页后回到顶部（offset 分页的约定：新一页从第一行开始看）。
        self.scroll_to_top();
        self.set_status("", "normal");
        self.set_status_ready(open.has_more);
        self.update_dirty_label();
        self.update_buttons();

        eprintln!(
            "[data] 数据页已就绪：offset={}，{} 行，列 {}，只读={}，可编辑={}，总数文案={:?}",
            open.offset,
            count,
            open.columns.len(),
            open.read_only,
            self.draft
                .borrow()
                .as_ref()
                .is_some_and(TableDraft::editable),
            total.text()
        );
        if crate::qa::enabled() {
            self.log_rows(&format!("offset {}", open.offset), &open.rows);
        }
        self.qa_schedule_show_open();
    }

    /// 滚回顶部（翻页后必须回到第一行）。
    fn scroll_to_top(&self) {
        if let Some(adjustment) = self.grid.vadjustment() {
            adjustment.set_value(adjustment.lower());
        }
        // 空表 0 行时 GtkColumnView 没有位置 0 可滚，scroll_to(0) 会触发
        // `pos < n_items` 断言；位置归零由上面的 vadjustment 已经完成。
        if self.store.n_items() > 0 {
            self.grid
                .scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// 表头上方的常驻徽标：只读 / 无主键 / 视图 / 无权限 / 未统计 / 驱动不支持排序。
    fn update_badges(&self, open: &TableOpen, total: TotalInfo) {
        while let Some(child) = self.badges_row.first_child() {
            self.badges_row.remove(&child);
        }
        let mut chips: Vec<(String, &'static str, String)> = Vec::new();
        if open.read_only {
            chips.push((
                l10n::t("data_page.badge_readonly").to_owned(),
                "sqarvo-badge-readonly",
                self.read_only_cause.borrow().map_or_else(
                    || l10n::t("data_page.badge_readonly_fallback").to_owned(),
                    |cause| cause.description(),
                ),
            ));
        }
        if matches!(
            open.table.kind,
            ObjectKind::View | ObjectKind::MaterializedView
        ) {
            chips.push((
                open.table.kind_label().to_owned(),
                "sqarvo-badge-view",
                l10n::t("data_page.badge_view_tip").to_owned(),
            ));
        } else if open.read_only_reason == ReadOnlyReason::NoPrimaryKey {
            chips.push((
                l10n::t("data_page.badge_no_primary_key").to_owned(),
                "sqarvo-badge-nokey",
                l10n::t("data_page.badge_no_primary_key_tip").to_owned(),
            ));
        }
        if self.permission_denied.get() {
            chips.push((
                l10n::t("data_page.badge_no_permission").to_owned(),
                "sqarvo-badge-permission",
                l10n::t("data_page.badge_no_permission_tip").to_owned(),
            ));
        }
        if total.skipped {
            chips.push((
                l10n::t("data_page.badge_total_skipped").to_owned(),
                "sqarvo-badge-total",
                l10n::t("data_page.badge_total_skipped_tip").to_owned(),
            ));
        }
        if !self.capabilities.get().sort_filter_total {
            chips.push((
                l10n::t("data_page.badge_no_sort_filter").to_owned(),
                "sqarvo-badge-limited",
                l10n::t("data_page.badge_no_sort_filter_tip").to_owned(),
            ));
        }
        for (text, class, tooltip) in chips {
            let label = gtk::Label::new(Some(&text));
            label.add_css_class("pill");
            label.add_css_class(class);
            label.set_tooltip_text(Some(&tooltip));
            label.update_property(&[gtk::accessible::Property::Description(&tooltip)]);
            self.badges_row.append(&label);
        }
        self.badges_row
            .set_visible(self.badges_row.first_child().is_some());
    }

    /// 行变更提交结果：成功的行变干净，失败行逐行列出错误码与原因。
    pub fn show_applied(self: &Rc<Self>, report: ApplyReport) {
        self.set_busy(false);
        let batch = self.pending_batch.borrow_mut().take();
        let reply_matches = self
            .submit
            .borrow()
            .as_ref()
            .and_then(|snapshot| snapshot.query_id.as_deref())
            .is_none_or(|expected| expected == report.query_id);
        let targets_len = batch.as_ref().map_or(0, |batch| batch.targets.len());
        let valid_coverage = if report.cancelled {
            report.total_rows_affected == 0
        } else {
            let replied: std::collections::BTreeSet<_> = report
                .results
                .iter()
                .map(|result| result.change_index as usize)
                .collect();
            let executed = targets_len.checked_sub(report.deferred_changes as usize);
            replied.len() == report.results.len()
                && executed.is_some_and(|count| replied.iter().copied().eq(0..count))
        };
        if !reply_matches || !valid_coverage {
            self.history.clear();
            self.write_outcome_unknown.set(true);
            self.set_status(l10n::t("data_page.edit_result_unknown"), "error");
            self.update_buttons();
            return;
        }
        if !report.cancelled && !report.browse_edit_proof.is_empty() {
            self.browse_edit_proof
                .replace(report.browse_edit_proof.clone());
        }
        let targets = batch
            .as_ref()
            .map(|batch| batch.targets.clone())
            .unwrap_or_default();
        let failures = if report.cancelled {
            // 取消 = 整批回滚（ADR 0018）：库里的净变化为零，界面也不能把本批的行
            // 当成「已提交」。保留脏行与编辑文本，用户点击「提交更改」即可重试；
            // 不调用 apply_results，即使服务端异常回传了部分逐行结果也不采信。
            Vec::new()
        } else {
            match (batch.as_ref(), self.draft.borrow_mut().as_mut()) {
                (Some(batch), Some(draft)) => {
                    draft.apply_results(batch, &report.results, self.requires_browse_row_refresh())
                }
                _ => Vec::new(),
            }
        };
        if !report.cancelled {
            let confirmed_or_changed = report
                .results
                .iter()
                .filter_map(|result| {
                    let target = targets.get(result.change_index as usize)?;
                    let outcome = ChangeOutcome::try_from(result.outcome)
                        .unwrap_or(ChangeOutcome::Unspecified);
                    (outcome != ChangeOutcome::Conflict || result.rows_affected > 0)
                        .then(|| self.grid_row_id(target.row))
                        .flatten()
                })
                .collect();
            self.history.forget_rows(&confirmed_or_changed);
            if report.results.iter().any(|result| {
                ChangeOutcome::try_from(result.outcome).is_err()
                    || result.outcome == ChangeOutcome::Unspecified as i32
                    || result.outcome == ChangeOutcome::Conflict as i32 && result.rows_affected > 0
            }) || report.results.len() + report.deferred_changes as usize != targets.len()
            {
                self.history.clear();
                self.write_outcome_unknown.set(true);
            }
        }
        // 只让本批涉及的行失效，避免为整表逐行发通知。
        if !report.cancelled {
            for result in &report.results {
                let Some(target) = targets.get(result.change_index as usize) else {
                    continue;
                };
                if let Some(row) = self.store.row(target.row) {
                    match ChangeOutcome::try_from(result.outcome) {
                        Ok(ChangeOutcome::RowNotFound) => row.borrow_mut().missing = true,
                        Ok(ChangeOutcome::Applied) => row.borrow_mut().missing = false,
                        _ => {}
                    }
                }
            }
            for target in &targets {
                self.refresh_row(target.row);
            }
        }
        self.sync_selection_detail();
        self.show_failures(&failures);

        let dirty = self
            .draft
            .borrow()
            .as_ref()
            .map_or(0, TableDraft::dirty_rows);
        let status = report.status_line(failures.len(), dirty);
        if self.write_outcome_unknown.get() {
            self.set_status(l10n::t("data_page.edit_result_unknown"), "error");
        } else if !report.cancelled && (report.clamped || report.deferred_changes > 0) {
            let detail = l10n::tf_n(
                "data_page.clamped_notice",
                i64::from(report.deferred_changes),
                &[
                    ("affected", report.total_rows_affected.to_string()),
                    ("deferred", report.deferred_changes.to_string()),
                ],
            );
            self.set_status(
                &format!("{} · {detail}", status.text),
                status.tone.css_class(),
            );
        } else {
            self.set_status(&status.text, status.tone.css_class());
        }
        // 提交落定：「已标记删除 N 行」这类结果已兑现（或被逐行失败取代），
        // 不再写进圆点 tooltip——那里只放当前这一屏还成立的结果。
        if !report.cancelled {
            self.last_action_note.replace(String::new());
        }
        eprintln!(
            "[data] 提交完成：影响 {} 行，逐行失败 {}，钳制={}，未执行 {}，已取消={}，已执行 {} 条，剩余脏行 {}",
            report.total_rows_affected,
            failures.len(),
            report.clamped,
            report.deferred_changes,
            report.cancelled,
            report.executed_changes,
            dirty
        );
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 表数据 / 事务失败：分类展示；事务失败态只允许回滚。
    pub fn show_failure(self: &Rc<Self>, failure: &TableFailure) {
        if failure.is_session_lost() {
            self.loading_page.set(false);
            self.pending_browse.replace(None);
        }
        self.set_busy(false);
        eprintln!("[data] 操作失败：[{}]", failure.code());
        // 权限不足：表头上方常驻「无权限」徽标（不是只靠一句状态行）。
        if failure.code().contains("permission")
            || failure.detail().contains("denied")
            || failure.detail().contains("Permission")
        {
            self.permission_denied.set(true);
            if let Some(table) = self.table.borrow().clone() {
                let total = self.pager.get().total;
                let open = TableOpen {
                    browse_edit_proof: String::new(),
                    table,
                    columns: self.columns.borrow().clone(),
                    rows: Vec::new(),
                    has_more: false,
                    read_only: self.is_read_only(),
                    read_only_reason: match *self.read_only_cause.borrow() {
                        Some(ReadOnlyCause::NoPrimaryKey) => ReadOnlyReason::NoPrimaryKey,
                        Some(ReadOnlyCause::ConnectionReadOnly) => {
                            ReadOnlyReason::ConnectionReadOnly
                        }
                        Some(ReadOnlyCause::DriverUnsupported) => ReadOnlyReason::DriverUnsupported,
                        Some(_) => ReadOnlyReason::Unspecified,
                        None => ReadOnlyReason::Unspecified,
                    },
                    ordering: RowOrder::Unspecified,
                    driver_id: self.driver_id.borrow().clone(),
                    capabilities: Vec::new(),
                    offset: self.pager.get().offset,
                    page_size: self.pager.get().page_size,
                    total_rows: total.rows,
                    total_kind: total.kind as i32,
                    total_skipped: total.skipped,
                };
                self.update_badges(&open, total);
            }
        }
        if failure.requires_confirmation() {
            // 服务端阈值判定与本地不一致（例如服务端策略更严）：重新走同一个确认对话框。
            let batch = self.pending_batch.borrow().clone();
            if let Some(batch) = batch {
                let detail = failure.detail();
                self.confirm_batch(batch, &detail, true);
                return;
            }
        }
        let sent = self.pending_batch.borrow_mut().take().is_some();
        let inserting = self.pending_insert.take().is_some();
        if (sent || inserting)
            && (failure.transaction_outcome_unconfirmed()
                || matches!(failure, TableFailure::RowsAffectedMismatch { .. }))
        {
            self.history.clear();
            self.write_outcome_unknown.set(true);
        }
        if failure.is_transaction_failed() {
            self.badge.borrow_mut().fail();
            self.sync_badge();
        }
        if matches!(
            failure,
            TableFailure::ReadOnly { .. } | TableFailure::NoPrimaryKey { .. }
        ) {
            let cause = if matches!(failure, TableFailure::NoPrimaryKey { .. }) {
                ReadOnlyCause::NoPrimaryKey
            } else if matches!(
                self.badge.borrow().status(),
                TxnStatus::Active {
                    read_only: true,
                    ..
                }
            ) {
                ReadOnlyCause::ReadOnlyTransaction
            } else {
                ReadOnlyCause::ServerReadOnly
            };
            self.read_only_cause.replace(Some(cause));
        } else if matches!(failure, TableFailure::CursorInvalid { .. }) {
            self.has_more.set(false);
        }
        // 只有会话失效/后端不可用才提供「重启 Sqarvo」；无主键、只读、行已删除等
        // 普通失败给一次性说明即可，重启后端并不能解决这些失败。
        if failure.is_session_lost() {
            self.show_recovery(&failure.message());
        }
        if self.write_outcome_unknown.get() {
            self.set_status(l10n::t("data_page.edit_result_unknown"), "error");
        } else {
            self.set_status(&failure.message(), "error");
        }
        if !matches!(self.state.get(), DataState::Disconnected) {
            self.set_state(DataState::Error);
        }
        self.update_buttons();
    }

    /// 事务状态变化。
    pub fn show_transaction(self: &Rc<Self>, snapshot: &TxnSnapshot) {
        self.set_busy(false);
        let previous = self.badge.borrow().clone();
        let previous_active = previous.can_commit() || previous.can_rollback();
        {
            let mut badge = self.badge.borrow_mut();
            let failed = matches!(snapshot.state, TransactionState::Failed);
            badge.restore(
                snapshot.transaction_id.as_deref(),
                snapshot.read_only,
                failed,
            );
        }
        self.sync_badge();
        let current = self.badge.borrow().clone();
        eprintln!(
            "[data] 事务状态：{:?} → {}",
            previous.status(),
            current.label()
        );
        let active = current.can_commit() || current.can_rollback();
        let pg_began = !previous_active
            && active
            && self.driver_id.borrow().as_deref()
                == Some(crate::backend::database_scope::DRIVER_ID);
        if previous_active && !active || pg_began {
            self.edit_reload_required.set(true);
            // 提交/回滚完成：放弃尚未提交的界面更改（回滚时它们已不可能生效），
            // 再重新浏览当前表，界面显示数据库的真实状态。
            let discarded = self
                .draft
                .borrow()
                .as_ref()
                .map_or(0, TableDraft::dirty_rows);
            if discarded > 0 {
                eprintln!("[data] 事务结束后丢弃 {discarded} 行未提交的界面更改");
            }
            if let Some(draft) = self.draft.borrow_mut().as_mut() {
                draft.discard();
                draft.invalidate_keys();
            }
            self.pending_batch.replace(None);
            self.history.clear();
            self.clear_insert();
            // 事务结束后这些界面更改已丢弃：「已标记删除 N 行」之类的结果不再成立。
            self.last_action_note.replace(String::new());
            self.reload();
        }
        // 事务状态**不再**写可见过程消息（v0.2.4）：原来这里 `set_status("事务状态：{label}")`
        // 会在动作行上留下「事务状态：事务中」/「事务状态：自动提交」两句文字，与圆点重复。
        // 现在状态只在两处表达——状态圆点的颜色（打开 = 棕，见 `sync_status_dot`）+ 它的
        // tooltip（首段 `label()`、次段状态说明，失败态写「事务失败（只能回滚）」/「事务失败：
        // 只能回滚」）。这里不调 `set_status`，也就不会覆盖掉别的路径（读取 / 提交批次 / 错误）
        // 正在显示的过程消息。
        //
        // 唯一要擦的是事务动作自己写的在途提示（`confirm_begin_transaction` 的 `begin_summary`
        // 写「开始事务：…」，提交 / 回滚确认回调写「正在提交事务…」「正在回滚事务…」）：事务
        // 状态落定后它们就过期了，以前靠上面那句「事务状态：」盖掉，现在没人盖，会长期停在动作
        // 行上。口径同 `finish_load` 擦「正在读取…」——只按前缀认领这三句，错误与其它进度消息
        // 一律不动。
        for prefix in [
            l10n::t("data_page.txn_claim_begin"),
            l10n::t("data_page.txn_claim_commit"),
            l10n::t("data_page.txn_claim_rollback"),
        ] {
            if self.status.text().starts_with(prefix) {
                self.set_status("", "normal");
                break;
            }
        }
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 断连后禁用写入，并保留事务回执是否明确的事实。
    pub fn mark_disconnected(self: &Rc<Self>, reason: &str, transaction_unconfirmed: bool) {
        if self.pending_insert.take().is_some() || self.pending_batch.borrow().is_some() {
            self.write_outcome_unknown.set(true);
        }
        let unconfirmed = self.transaction_unconfirmed.get()
            || transaction_unconfirmed
            || self.badge.borrow().can_rollback();
        self.transaction_unconfirmed.set(unconfirmed);
        self.reconnecting.set(false);
        self.note_input_change();
        self.txn_card.set_visible(false);
        self.hide_tool_panels();
        self.pending_browse.replace(None);
        self.structure_request.set(None);
        self.checking_structure.set(false);
        self.loading_page.set(false);
        self.set_busy(false);
        self.pending_batch.replace(None);
        // worker 已清空在途登记（断连清理）：界面不能再显示「取消提交」。
        self.submit.replace(None);
        self.badge.borrow_mut().disconnect();
        self.sync_badge();
        self.has_more.set(false);
        self.set_state(DataState::Disconnected);
        self.history.clear();
        self.invalidate_grid_targets();
        let text = if unconfirmed {
            l10n::tf(
                "data_page.txn_unconfirmed_notice",
                &[("reason", reason.to_owned())],
            )
        } else {
            l10n::tf(
                "data_page.disconnect_plain",
                &[("reason", reason.to_owned())],
            )
        };
        let text = if self.pending_change_count() > 0 {
            format!("{text} {}", l10n::t("data_page.disconnect_draft_kept"))
        } else {
            text
        };
        let text = if self.write_outcome_unknown.get() {
            format!("{text} {}", l10n::t("data_page.edit_result_unknown"))
        } else {
            text
        };
        let text = if self.has_active_edit() {
            format!("{text} {}", l10n::t("data_page.edit_disconnected_kept"))
        } else {
            text
        };
        let text = if self.previous_transaction_unconfirmed.get() {
            format!("{text} {}", l10n::t("data_page.previous_txn_unconfirmed"))
        } else {
            text
        };
        self.show_recovery(&text);
        self.update_dirty_label();
        let loaded = self.row_count();
        self.set_status(
            &l10n::tf_n(
                "data_page.disconnected_status",
                i64::try_from(loaded).unwrap_or(i64::MAX),
                &[("rows", loaded.to_string())],
            ),
            "warning",
        );
        self.update_buttons();
    }

    /// Retire this workspace's input and local history on an approved tab close.
    pub(crate) fn retire_editing(&self) {
        self.retire_clipboard();
        self.history.clear();
        self.cancel_active_edit();
    }

    fn confirm_discard(self: &Rc<Self>) {
        if !self.discard_available() {
            return;
        }
        let page = Rc::downgrade(self);
        let object = self.table_reference();
        let last_read = self
            .last_read
            .borrow()
            .as_ref()
            .map(|read| read.completed_at);
        confirm_discard_all(&self.root, l10n::t("status_bar.discard_body"), move || {
            if let Some(page) = page.upgrade()
                && page.table_reference() == object
                && page
                    .last_read
                    .borrow()
                    .as_ref()
                    .map(|read| read.completed_at)
                    == last_read
                && page.root.is_mapped()
                && page.discard_available()
            {
                page.discard_changes();
            }
        });
    }

    /// Discard local changes after the caller obtains user confirmation.
    pub fn discard_changes(self: &Rc<Self>) {
        if self.operation_in_flight() {
            return;
        }
        self.cancel_active_edit();
        self.history.clear();
        if let Some(draft) = self.draft.borrow_mut().as_mut() {
            draft.discard();
        }
        self.pending_batch.replace(None);
        // 新行草稿也是「未提交的更改」：一起放弃（占位行随之从网格移除）。
        let had_insert = self.insert.borrow().is_some();
        self.clear_insert();
        let count = self.store.n_items();
        for index in 0..usize::try_from(count).unwrap_or(0) {
            self.refresh_row(index);
        }
        self.sync_selection_detail();
        self.errors_scroll.set_visible(false);
        // 结果（不是「正在…」）收进状态圆点的 tooltip：放弃是立刻生效的事实，
        // 脏行计数与圆点颜色已经说明「现在没有未提交的更改」。
        self.note_action(l10n::t(if had_insert {
            "data_page.discard_all_with_insert"
        } else {
            "data_page.discard_all"
        }));
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 重新加载当前表（提交/回滚后刷新真实数据）。
    pub fn reload(self: &Rc<Self>) {
        if self.reconnect_frozen.get() {
            self.refresh_current_page();
            return;
        }
        if self.structure_stale.get() {
            self.retry_structure();
            return;
        }
        if !self.dirty_guard()
            && self.table.borrow().is_some()
            && matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error
            )
            && !self.operation_in_flight()
        {
            self.set_loading_page(true);
            self.set_status(l10n::t("data_page.browse_pending"), "normal");
            (self.callbacks.reload)();
        }
    }

    fn refresh_current_page(self: &Rc<Self>) {
        if self.reconnect_frozen.get() {
            if self.refresh_available() {
                self.reconnecting.set(true);
                self.set_loading_page(true);
                self.set_status(l10n::t("data_page.browse_pending"), "normal");
                (self.callbacks.refresh_page)();
            }
            return;
        }
        if self.structure_stale.get() {
            self.retry_structure();
            return;
        }
        if !self.dirty_guard() {
            if let Some(reason) = self.refresh_block_reason() {
                self.set_status(reason, "warning");
                return;
            }
            if self.draft.borrow().is_none() {
                // Initial read failed. Retry the normal opening read, including metadata.
                self.reload();
                return;
            }
            self.checking_structure.set(true);
            self.set_loading_page(true);
            self.set_status(l10n::t("data_page.browse_pending"), "normal");
            (self.callbacks.refresh_page)();
        }
    }

    /// QA：重放「服务端返回 `transaction.failed`」这一条失败路径。
    ///
    /// 调用的正是 [`Self::show_failure`]——真实 RPC 错误回来时用的同一个处理器，
    /// 因此徽标切换、提交按钮禁用、只允许回滚都走真实代码；只有错误来源是注入的。
    /// 之所以要注入：一个 GUI 进程只有一条数据库会话，而服务端的失败态来自死锁
    /// （`transaction.failed`）这类必须由第二条会话制造的竞态，单会话无法确定性复现。
    pub fn qa_inject_transaction_failure(self: &Rc<Self>, detail: &str) {
        self.show_failure(&TableFailure::TransactionFailed {
            message: detail.to_owned(),
        });
    }

    /// QA：重放「批次被取消」的结果（`--qa-data-replay-cancelled`）。
    ///
    /// **这不是真的取消**（#89 之后真实取消走 `--qa-data-cancel-after-ms` 与
    /// [`Self::request_cancel_submit`]）。保留它的唯一用途是回归**渲染**：构造一个与
    /// proto 同形的 `cancelled` 响应（`results` 为空、`total_rows_affected = 0`），
    /// 走**同一个** `show_applied`，验证状态行不会退化成「已提交 0 行」、脏行不被清空。
    pub fn qa_replay_cancelled(self: &Rc<Self>) {
        let (batch, changes) = {
            let draft = self.draft.borrow();
            let Some(draft) = draft.as_ref() else {
                self.set_status(l10n::t("data_page.st_no_table"), "warning");
                return;
            };
            // 半个批次：与取消「在行边界生效、已执行若干条」的真实形态一致。
            let changes = draft.risk().total();
            (draft.build_batch(), changes)
        };
        if batch.is_empty() {
            self.set_status(l10n::t("data_page.no_pending_changes"), "warning");
            return;
        }
        let executed_changes = u32::try_from(changes / 2).unwrap_or(0);
        eprintln!(
            "[qa] 重放取消结果：请求 {changes} 条变更，executed_changes={executed_changes}（未发出 CancelRowChanges）"
        );
        self.pending_batch.replace(Some(batch));
        self.set_busy(true);
        self.set_status(l10n::t("data_page.st_submitting"), "normal");
        let query_id = self
            .submit
            .borrow()
            .as_ref()
            .and_then(|snapshot| snapshot.query_id.clone())
            .unwrap_or_else(|| "query_qa-replay".to_owned());
        self.show_applied(ApplyReport {
            results: Vec::new(),
            total_rows_affected: 0,
            clamped: false,
            deferred_changes: 0,
            cancelled: true,
            executed_changes,
            query_id,
            browse_edit_proof: String::new(),
        });
    }

    /// QA 观察点：从控件读回徽标、状态及按钮可用性。
    ///
    /// 断言必须基于渲染结果而不是状态机内部字段：状态机单测已经覆盖字段，
    /// 这里要证明的是「界面真的跟着变了」。
    pub fn qa_observe(&self) -> DataPageObservation {
        DataPageObservation {
            state: self.state.get(),
            badge_text: self.badge.borrow().label(),
            txn_visible: self.status_snapshot().txn_label,
            status_row_txn: if self.status_dot.is_visible() {
                // 文案仍读 `txn_label`（唯一来源），可见性看**状态圆点**：徽标本身
                // 已经不占布局（挂在不可见的文案宿主里），圆点才是用户看得到的那一个。
                self.txn_label.text().to_string()
            } else {
                String::new()
            },
            status_dot_tooltip: self
                .status_dot
                .tooltip_text()
                .map(|text| text.to_string())
                .unwrap_or_default(),
            status_dot_dirty: self
                .status_dot_core
                .has_css_class(crate::theme::STATUS_DOT_DIRTY_CLASS),
            status_dot_txn: self
                .status_dot_core
                .has_css_class(crate::theme::STATUS_DOT_TXN_CLASS),
            badge_classes: {
                let badge = self.badge.borrow();
                TXN_CSS_CLASSES
                    .into_iter()
                    .filter(|class| badge.css_classes().contains(class))
                    .collect()
            },
            begin_enabled: self.buttons.begin.is_sensitive(),
            begin_tooltip: self
                .buttons
                .begin
                .tooltip_text()
                .map(|text| text.to_string())
                .unwrap_or_default(),
            commit_enabled: self.buttons.commit_txn.is_sensitive(),
            rollback_enabled: self.buttons.rollback.is_sensitive(),
            edits_allowed: self.badge.borrow().edits_allowed(),
            // QA 观测量：工具条「提交」按钮已移除，文案改由纯函数按同一口径计算
            // （`--qa-expect-submit button=` 仍可断言在途文案，不依赖控件是否渲染）。
            commit_button_label: commit_button_label(
                self.submit.borrow().as_ref(),
                self.pending_change_count(),
            ),
            status_text: self.status_or_load_note(),
            submit_phase: self
                .submit
                .borrow()
                .as_ref()
                .map_or(SubmitPhase::Idle, |snapshot| snapshot.phase),
            submit_outcome: self
                .submit
                .borrow()
                .as_ref()
                .and_then(|snapshot| snapshot.outcome),
            page_index: self.pager_state().page_index(),
            page_count: self.pager_state().page_count(),
            total_text: self.total_info().text(),
            position_text: self.pager_state().position_text(),
            summary: self.summary(),
            visible_columns: self.visible_column_indices(),
            selected_count: self.selected_rows().len(),
            sort_keys: {
                let (sort, _) = self.browse_request();
                sort.into_iter()
                    .map(|key| (key.column, key.direction))
                    .collect()
            },
            filter_conditions: {
                let (_, filter) = self.browse_request();
                filter.map_or(0, |filter| filter.conditions.len())
            },
        }
    }

    /// 登记状态栏观察者，并立刻推送一次当前快照。
    ///
    /// 观察者只读快照（不反向改数据页），因此可以在其中安全地更新状态栏与菜单。
    pub fn set_status_observer(&self, observer: StatusObserver) {
        *self.status_observer.borrow_mut() = Some(observer);
        self.notify_status();
    }

    /// 推送一次状态栏快照（按钮可用性 / 徽标 / 行数变化后调用）。
    fn notify_status(&self) {
        // 先把观察者克隆出来再调用：回调里更新控件不会与这里的借用相交。
        let observer = self.status_observer.borrow().clone();
        if let Some(observer) = observer {
            observer(self.status_snapshot());
        }
    }

    /// 已成功载入且尚有效的当前表与行数。
    #[must_use]
    pub fn loaded_table_rows(&self) -> Option<(TableEntry, usize)> {
        // 完成装载后才有草稿模型（空表和只读表也有）；重新打开时会先清除它。
        if self.structure_stale.get()
            || self.state.get() == DataState::Disconnected
            || self.draft.borrow().is_none()
        {
            return None;
        }
        let table = self.table.borrow().clone()?;
        Some((
            table,
            usize::try_from(self.row_count()).unwrap_or(usize::MAX),
        ))
    }

    pub(crate) fn status_read(&self) -> (Option<DataRead>, bool) {
        let stale = self.read_failed.get()
            || self.structure_stale.get()
            || self.state.get() == DataState::Disconnected;
        (self.last_read.borrow().clone(), stale)
    }

    /// 当前数据页摘要（状态栏与菜单的读数）。
    #[must_use]
    pub fn status_snapshot(&self) -> StatusSnapshot {
        let pager = self.pager.get();
        let capabilities = self.capabilities.get();
        let (selection_mode, selected_count) = self.selection_summary();
        let browse_block_reason = self.browse_block_reason();
        let can_navigate = browse_block_reason.is_none();
        let (data_read, data_read_stale) = self.status_read();
        StatusSnapshot {
            state: self.state.get(),
            table: self.table.borrow().clone(),
            rows: self.row_count(),
            page_index: pager.page_index(),
            page_count: pager.page_count(),
            total_kind: pager.total.kind,
            has_page: data_read.is_some(),
            browse_block_reason,
            total_text: capabilities.totals().then(|| pager.total.text()).flatten(),
            position_text: if pager.rows == 0 {
                self.empty_grid_message()
            } else {
                pager.position_text()
            },
            selection_mode,
            selected_count,
            dirty: self
                .draft
                .borrow()
                .as_ref()
                .map_or(0, TableDraft::dirty_rows),
            pending: self.pending_change_count(),
            unconfirmed_input: self.has_active_edit(),
            // 没有事务时不报「自动提交」：状态栏只在真的有事务时出现事务一栏。
            txn_label: {
                let badge = self.badge.borrow();
                match badge.status() {
                    TxnStatus::AutoCommit => String::new(),
                    _ => badge.label(),
                }
            },
            row_ops: self.row_ops_state(),
            data_read,
            data_read_stale,
            status_text: self.status_or_load_note(),
            can_first: can_navigate && pager.can_first(),
            can_previous: can_navigate && pager.can_previous(),
            can_next: can_navigate && pager.can_next(),
            can_last: can_navigate && pager.can_last(),
            sort_filter_total: capabilities.sort_filter_total,
            detail_mode: self.detail_mode(),
            detail_row_number: self
                .detail_row
                .get()
                .and_then(|id| self.resolve_detail_row(id))
                .and_then(|index| self.store.row(index))
                .and_then(|row| {
                    let row = row.borrow();
                    (!row.insert).then_some(row.number)
                }),
        }
    }

    pub(crate) fn structure_is_missing(&self) -> bool {
        self.structure_missing.get()
    }

    fn structure_reason(&self) -> &'static str {
        if self.structure_missing.get() {
            "data_page.structure_missing"
        } else if self.retry_structure_at_current_offset.get() {
            "data_page.structure_refresh_locked"
        } else {
            "data_page.structure_stale"
        }
    }

    /// Keep the displayed rows and drafts until a fresh open is both allowed and verified.
    pub(crate) fn invalidate_structure(&self, renamed: Option<&ObjectRef>, missing: bool) {
        self.set_structure_stale(renamed, missing, false);
    }

    fn set_structure_stale(
        &self,
        renamed: Option<&ObjectRef>,
        missing: bool,
        retry_current_page: bool,
    ) {
        self.structure_stale.set(true);
        self.structure_missing.set(missing);
        self.structure_request.set(None);
        self.checking_structure.set(false);
        self.retry_structure_at_current_offset
            .set(retry_current_page);
        self.pending_browse.take();
        if let Some(target) = renamed
            && let Some(table) = self.table.borrow_mut().as_mut()
        {
            table.display_name.clone_from(&target.name);
            table.reference.catalog.clone_from(&target.catalog);
            table.reference.schema.clone_from(&target.schema);
            table.reference.name.clone_from(&target.name);
        }
        self.set_loading_page(false);
        if self.state.get() == DataState::Loading {
            self.set_state(DataState::Error);
            self.placeholder.set_title(l10n::t(self.structure_reason()));
            self.placeholder.set_description(None);
        }
        self.set_status(l10n::t(self.structure_reason()), "warning");
        self.update_buttons();
    }

    pub(crate) fn retry_structure(&self) {
        if self.structure_refresh_blocked() {
            return;
        }
        if self.retry_structure_at_current_offset.get() {
            // A locked read establishes no structural change. Keep editing blocked while
            // retrying BrowseTable and its fresh primary-key lookup at the current offset.
            self.checking_structure.set(true);
            self.set_loading_page(true);
            self.set_status(l10n::t("data_page.browse_pending"), "normal");
            (self.callbacks.refresh_page)();
            return;
        }
        let Some(target) = self.table_reference() else {
            return;
        };
        let request = self.browse_request_id.get().wrapping_add(1);
        self.browse_request_id.set(request);
        self.structure_request.set(Some(request));
        self.set_loading_page(true);
        (self.callbacks.refresh_structure)(target, request);
    }

    fn structure_refresh_blocked(&self) -> bool {
        self.structure_missing.get()
            || self.schema_has_pending_edits()
            || self.schema_has_activity()
            || self.state.get() == DataState::Disconnected
    }

    pub(crate) fn schema_has_pending_edits(&self) -> bool {
        self.pending_change_count() > 0
            || self.has_active_edit()
            || self.write_outcome_unknown.get()
    }

    pub(crate) fn schema_has_activity(&self) -> bool {
        self.badge.borrow().can_rollback() || self.operation_in_flight() || self.loading_page.get()
    }

    fn apply_available(&self) -> bool {
        !self.operation_in_flight()
            && !self
                .submit
                .borrow()
                .as_ref()
                .is_some_and(SubmitSnapshot::is_in_flight)
            && !self.write_outcome_unknown.get()
            && !self.is_read_only()
            && matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error
            )
            && (self.inline_target().is_some()
                || !self.has_active_edit() && self.pending_change_count() > 0)
    }

    /// 行操作可用性：页内仍有按钮的动作读自身 `sensitive`，没有按钮的动作走显式谓词。
    ///
    /// 显式谓词：①「新增行」；②「重新读取」；③「撤销」「删除」（v0.2.5 起工具条按钮
    /// 已删）；④「应用 / 提交」（工具条「提交更改」亦已删，统一由状态栏承担，
    /// 见 [`Self::apply_available`]）。
    #[must_use]
    pub fn row_ops_state(&self) -> RowOpsState {
        let delete = self.delete_available();
        let state = RowOpsState {
            add: self.add_row_available(),
            delete,
            delete_needs_refresh: !delete && self.delete_needs_refresh(),
            apply: self.apply_available(),
            undo: self.undo_available(),
            discard: self.discard_available(),
            refresh: self.refresh_available(),
            cancel: self
                .submit
                .borrow()
                .as_ref()
                .is_some_and(SubmitSnapshot::can_cancel),
            begin_txn: self.buttons.begin.is_sensitive(),
            commit_txn: self.buttons.commit_txn.is_sensitive(),
            rollback_txn: self.buttons.rollback.is_sensitive(),
            detail: self.detail_available(),
            reason: None,
        };
        if self.has_active_edit() {
            RowOpsState {
                reason: Some(l10n::t("data_page.edit_pending").to_owned()),
                ..state
            }
        } else if self.operation_in_flight() {
            RowOpsState {
                reason: Some(l10n::t("data_page.row_ops_busy").to_owned()),
                ..state
            }
        } else if let Some(reason) = self.read_only_reason() {
            RowOpsState {
                reason: Some(reason),
                ..state
            }
        } else if state.any() {
            state
        } else {
            RowOpsState {
                reason: Some(self.row_ops_reason()),
                ..state
            }
        }
    }

    /// Active refresh shares the paging guards and can retry a failed initial read.
    pub(crate) fn refresh_available(&self) -> bool {
        self.refresh_block_reason().is_none()
    }

    fn refresh_block_reason(&self) -> Option<&'static str> {
        if self.reconnect_frozen.get() && !self.is_disconnected() {
            return if self.has_active_edit() || self.pending_change_count() > 0 {
                Some(l10n::t("data_page.reconnect_draft_frozen"))
            } else {
                self.operation_in_flight()
                    .then(|| l10n::t("data_page.row_ops_busy"))
            };
        }
        if self.structure_stale.get() {
            return self
                .structure_refresh_blocked()
                .then(|| l10n::t(self.structure_reason()));
        }
        if self.table.borrow().is_some()
            && self.draft.borrow().is_none()
            && self.state.get() == DataState::Error
            && !self.operation_in_flight()
            && !self.write_outcome_unknown.get()
            && !matches!(
                self.badge.borrow().status(),
                TxnStatus::Failed { .. } | TxnStatus::Disconnected
            )
        {
            return None;
        }
        self.browse_block_reason_for(true)
    }

    /// 「新增行」能否进入。
    ///
    /// 工具条上已没有这个按钮（v0.2.4 删除）：它是状态栏行操作组 `+` 与 `win.add-row` 的
    /// 唯一可用性来源，所以判定必须显式写在这里，不能再读某个按钮的 `sensitive`。
    fn add_row_available(&self) -> bool {
        let editing_enabled = !self.is_read_only()
            && matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error
            );
        editing_enabled
            && self.insert.borrow().is_none()
            && !self.operation_in_flight()
            && !self.has_active_edit()
    }

    /// Discard can also resolve input retained after a disconnect or lost write outcome.
    #[must_use]
    pub fn discard_available(&self) -> bool {
        !self.operation_in_flight()
            && matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error | DataState::Disconnected
            )
            && (self.pending_change_count() > 0 || self.has_active_edit())
    }

    /// 「删除选中行」是否可用（状态栏 `−` 与数据行右键菜单「删除行」共用）。
    #[must_use]
    pub fn delete_available(&self) -> bool {
        let editing_enabled = !self.is_read_only()
            && matches!(
                self.state.get(),
                DataState::Ready | DataState::Empty | DataState::Error
            );
        editing_enabled
            && !self.has_active_edit()
            && !self.operation_in_flight()
            && self
                .selected_rows()
                .into_iter()
                .any(|index| self.row_is_deletable(index))
    }

    fn row_is_deletable(&self, index: usize) -> bool {
        self.draft
            .borrow()
            .as_ref()
            .and_then(|draft| draft.rows().get(index))
            .is_some_and(|row| !row.removed && !row.key.is_empty())
            && self
                .store
                .row(index)
                .is_some_and(|row| !row.borrow().missing)
    }

    fn requires_browse_row_refresh(&self) -> bool {
        use crate::backend::database_scope::{DRIVER_ID as POSTGRESQL, SQL_SERVER};
        matches!(
            self.driver_id.borrow().as_deref(),
            Some("mysql" | POSTGRESQL | SQL_SERVER)
        )
    }

    fn delete_needs_refresh(&self) -> bool {
        !self.is_read_only()
            && !self.has_active_edit()
            && !self.operation_in_flight()
            && self.draft.borrow().as_ref().is_some_and(|draft| {
                self.selected_rows().into_iter().any(|index| {
                    draft
                        .rows()
                        .get(index)
                        .is_some_and(|row| !row.removed && row.key.is_empty())
                })
            })
    }

    /// 为什么行操作一个都不能点（状态栏 tooltip 用，按当前状态给具体原因）。
    fn row_ops_reason(&self) -> String {
        match self.state.get() {
            DataState::Idle => l10n::t("data_page.st_no_table").to_owned(),
            DataState::Loading => l10n::t("data_page.row_ops_loading").to_owned(),
            DataState::Disconnected => l10n::t("data_page.row_ops_disconnected").to_owned(),
            DataState::Error if self.draft.borrow().is_none() => {
                l10n::t("data_page.row_ops_read_failed").to_owned()
            }
            _ if self.busy.get() => l10n::t("data_page.row_ops_busy").to_owned(),
            _ => {
                if let Some(reason) = self.read_only_reason() {
                    reason
                } else if self.draft.borrow().is_none() {
                    l10n::t("data_page.st_no_table").to_owned()
                } else {
                    l10n::t("data_page.no_pending_changes").to_owned()
                }
            }
        }
    }

    /// 执行一个行操作：与页内按钮调用的是同一个方法。
    pub fn perform_row_op(self: &Rc<Self>, op: RowOp) {
        match op {
            RowOp::Add => self.begin_insert(),
            RowOp::Delete => self.delete_selected_row(),
            RowOp::Apply => self.on_commit_clicked(),
            RowOp::Undo => self.undo_local(),
            RowOp::Discard => self.confirm_discard(),
            RowOp::Refresh => self.refresh_current_page(),
            RowOp::Cancel => self.request_cancel_submit(),
            // 展示形式切换不改数据、不受脏行守卫限制：它只是换一种看法。
            RowOp::ToggleDetail => self.toggle_detail_view(),
        }
    }

    /// worker 推来的在途批次状态：按钮文案、状态行与「取消提交」入口都跟着它走。
    ///
    /// 只有 worker 会改登记：界面只消费快照，不自己发明批次状态。
    pub fn show_submit(&self, snapshot: SubmitSnapshot) {
        eprintln!(
            "[data] 批次状态：phase={}，query_id={}，变更 {} 条，已执行 {} 条",
            snapshot.phase.name(),
            snapshot.query_id.as_deref().unwrap_or("（无）"),
            snapshot.changes,
            snapshot.executed_changes
        );
        if let Some((text, tone)) = submit_status_line(&snapshot) {
            self.set_status(&text, tone);
        }
        self.submit.replace(Some(snapshot));
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 表数据页 Apply 只提交本地草稿，批次取消走独立 Stop。
    pub fn on_commit_clicked(self: &Rc<Self>) {
        if !self.apply_available()
            || self.inline_target().is_some() && self.finish_inline().is_err()
        {
            return;
        }
        if self.apply_available() && !self.has_active_edit() {
            self.request_commit();
        }
    }

    /// 待提交条数（脏行 + 新行草稿）：与「提交（N）」文案里的 N 同一口径。
    fn pending_change_count(&self) -> usize {
        let changes = self
            .draft
            .borrow()
            .as_ref()
            .map_or(0, |draft| draft.risk().total());
        changes + usize::from(self.insert.borrow().is_some())
    }

    /// 点「取消提交」：只切本地状态并转给 worker，置位取消令牌在服务端完成。
    ///
    /// 幂等：没有在途批次、或已经请求过取消，都只记一行日志（不发 RPC、不改界面）。
    pub fn request_cancel_submit(self: &Rc<Self>) {
        let Some(snapshot) = self.submit.borrow().clone() else {
            eprintln!("[data] 没有在途批次，忽略取消提交");
            return;
        };
        if !snapshot.can_cancel() {
            eprintln!(
                "[data] 批次 {} 当前状态 {} 不可取消，忽略",
                snapshot.short_id(),
                snapshot.phase.name()
            );
            return;
        }
        eprintln!(
            "[data] t=+{}ms 点击「取消提交」：批次 {}（{} 条变更）",
            crate::qa::elapsed_ms(),
            snapshot.short_id(),
            snapshot.changes
        );
        self.set_status(
            &l10n::tf(
                "data_page.st_cancel_requested",
                &[("batch", snapshot.short_id().to_owned())],
            ),
            "normal",
        );
        // 取消请求已发出：本地先把批次翻到 Cancelling，这样状态栏「应用」立即置灰、
        // 第二次点击也因 can_cancel() 为 false 而幂等，不必等服务端回推阶段。
        if let Some(snapshot) = self.submit.borrow_mut().as_mut() {
            snapshot.phase = SubmitPhase::Cancelling;
        }
        self.notify_status();
        (self.callbacks.cancel_submit)();
    }

    /// 提交按钮入口：先做风险判定，必要时弹确认对话框。
    ///
    /// 有新行时插入先行（`InsertRows` 整批原子），成功后才提交脏行；插入失败则
    /// 一条脏行都不提交——避免「插入失败了，但别处的修改已经写进去」这种半套状态。
    pub fn request_commit(self: &Rc<Self>) {
        if self.guard_active_edit() || self.operation_in_flight() {
            return;
        }
        if self.is_read_only() {
            let reason = self
                .read_only_reason()
                .unwrap_or_else(|| l10n::t("data_page.commit_readonly").to_owned());
            self.set_status(&reason, "warning");
            return;
        }
        let batch = {
            let draft = self.draft.borrow();
            let Some(draft) = draft.as_ref() else {
                self.set_status(l10n::t("data_page.st_no_table"), "warning");
                return;
            };
            draft.build_batch()
        };
        let has_insert = self.insert.borrow().is_some();
        if batch.is_empty() && !has_insert {
            self.set_status(l10n::t("data_page.no_pending_changes"), "warning");
            return;
        }
        if has_insert {
            // 本地类型校验先跑一遍：送不出去的行不该发 RPC（服务端错误码留给真实冲突）。
            if let Err(message) = self.build_insert_row() {
                self.set_status(&message, "error");
                return;
            }
        }
        let risk = self.draft.borrow().as_ref().map_or(
            RiskAssessment {
                updates: 0,
                deletes: 0,
            },
            TableDraft::risk,
        );
        let total = risk.total() + usize::from(has_insert);
        if risk.needs_confirmation() || total > crate::table_data::RISK_CONFIRMATION_ROWS {
            let mut summary = risk.summary();
            if has_insert {
                summary.push_str(l10n::t("data_page.risk_insert_note"));
            }
            self.confirm_batch(batch, &summary, false);
        } else if has_insert {
            self.submit_insert(batch, false);
        } else {
            self.submit_batch(batch, false);
        }
    }

    /// 风险确认对话框：> 100 行或含删除时必须经过它。
    fn confirm_batch(self: &Rc<Self>, batch: ChangeBatch, summary: &str, from_server: bool) {
        let dialog = adw::AlertDialog::new(Some(l10n::t("data_page.risk_title")), Some(summary));
        dialog.add_response("cancel", l10n::t("data_page.btn_cancel"));
        dialog.add_response("confirm", l10n::t("data_page.risk_btn_confirm"));
        dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        {
            let page = Rc::clone(self);
            let batch = batch.clone();
            let revision = self.close_draft_revision();
            // 只接受第一次 response：某些版本在程序化触发 response 后还会以
            // close_response（cancel）再发一次，重复处理会既提交又打出「取消」。
            let handled = Rc::new(Cell::new(false));
            dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
                if handled.replace(true) || page.close_draft_revision() != revision {
                    return;
                }
                if response == "confirm" {
                    if page.guard_active_edit() || page.operation_in_flight() || page.is_read_only()
                    {
                        return;
                    }
                    eprintln!("[data] 风险确认：用户点击确认提交");
                    if page.insert.borrow().is_some() {
                        page.submit_insert(batch.clone(), true);
                    } else {
                        page.submit_batch(batch.clone(), true);
                    }
                } else {
                    eprintln!("[data] 风险确认：用户取消，未提交");
                    page.set_status(l10n::t("data_page.risk_cancelled_noop"), "warning");
                }
            });
        }
        if self.qa_auto_confirm.get() {
            // 无人值守：仍然操作同一个对话框（自动点「确认提交」），不绕过确认语义。
            let dialog_for_qa = dialog.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                eprintln!("[qa] 自动确认风险对话框（无人值守）");
                respond_dialog(&dialog_for_qa, "confirm");
            });
        }
        eprintln!(
            "[data] 风险确认对话框：{}（服务端要求={from_server}）",
            batch.len()
        );
        dialog.present(Some(&self.root));
    }

    fn submit_batch(self: &Rc<Self>, batch: ChangeBatch, acknowledge_risk: bool) {
        let updates = batch.updates.clone();
        let deletes = batch.deletes.clone();
        eprintln!(
            "[data] 提交批次：{} 更新 / {} 删除（acknowledge_risk={acknowledge_risk}）",
            updates.len(),
            deletes.len()
        );
        self.pending_batch.replace(Some(batch));
        self.set_busy(true);
        self.set_status(l10n::t("data_page.st_submitting"), "normal");
        // QA：`--qa-data-cancel-after-ms` 的计时**从这里开始**（提交真正发出的那一刻），
        // 不是从进程启动或点击按钮算起——中间还有风险确认对话框要等。
        if let Some(millis) = crate::qa::data_cancel_after_ms() {
            let page = Rc::clone(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(millis), move || {
                eprintln!(
                    "[qa] t=+{}ms 提交已发出 {millis}ms，点击「取消提交」",
                    crate::qa::elapsed_ms()
                );
                page.qa_cancel_submit();
            });
        }
        (self.callbacks.apply)(
            updates,
            deletes,
            SubmitOptions {
                browse_edit_proof: self.browse_edit_proof.borrow().clone(),
                ..SubmitOptions::changes(acknowledge_risk)
            },
        );
    }

    /// 标记删除选中行（Ctrl/Shift 多选 → 批量语义，提交前可撤销）。
    pub fn delete_selected_row(self: &Rc<Self>) {
        if self.guard_active_edit() {
            return;
        }
        if self.is_read_only() {
            let reason = self
                .read_only_reason()
                .unwrap_or_else(|| l10n::t("data_page.delete_readonly").to_owned());
            self.set_status(&reason, "warning");
            return;
        }
        if self.operation_in_flight() {
            return;
        }
        let mut selected = self.selected_rows();
        if selected.is_empty() {
            self.set_status(l10n::t("data_page.select_row_hint"), "warning");
            return;
        }
        if selected.len() == 1 && self.insert_index() == selected.first().copied() {
            self.set_status(l10n::t("data_page.insert_row_delete_hint"), "warning");
            return;
        }
        if !self.delete_available() {
            return;
        }
        selected.retain(|index| self.row_is_deletable(*index));
        let mut deleted = 0usize;
        let mut first_error: Option<String> = None;
        let mut deltas = Vec::new();
        for index in selected.iter().rev() {
            let result = match self.draft.borrow_mut().as_mut() {
                Some(draft) => {
                    let before = draft.rows()[*index].deleted;
                    draft.delete_row(*index).map(|()| before)
                }
                None => Err(l10n::t("data_page.st_no_table").to_owned()),
            };
            match result {
                Ok(before) => {
                    if !before && let Some(row) = self.grid_row_id(*index) {
                        deltas.push(Delta::Deleted { row, before });
                    }
                    self.refresh_row(*index);
                    deleted += 1;
                }
                Err(error) => first_error = Some(error),
            }
        }
        self.record_delta(deltas);
        if let Some(error) = first_error {
            self.set_status(&error, "warning");
        } else if deleted == 1 {
            // 结果（不是「正在…」）收进状态圆点的 tooltip，可见过程消息清空：
            // 标记删除是立刻生效的事实，不需要在动作行上一直占着位置。
            let note = self.delete_note(selected[0]);
            self.note_action(&note);
        } else {
            self.note_action(&l10n::tf_n(
                "data_page.deleted_marked",
                i64::try_from(deleted).unwrap_or(i64::MAX),
                &[("deleted", deleted.to_string())],
            ));
        }
        eprintln!(
            "[data] t=+{}ms 标记删除：请求 {} 行，成功 {deleted} 行",
            crate::qa::elapsed_ms(),
            selected.len()
        );
        self.update_dirty_label();
        self.update_buttons();
    }

    /// 单行「已标记删除」的结果文案。
    ///
    /// 用户点「删除」（`delete_selected_row` 的单行分支）与 QA 的
    /// `--qa-data-delete-row`（`qa_delete_row`）共用同一句：状态圆点 tooltip 里读到的
    /// 就是用户在界面上会看到的那一句，不会出现两套措辞。
    fn delete_note(&self, index: usize) -> String {
        let number = self
            .draft
            .borrow()
            .as_ref()
            .and_then(|draft| draft.rows().get(index))
            .map_or(index + 1, |row| usize::try_from(row.number).unwrap_or(0));
        l10n::tf("data_page.delete_note", &[("number", number.to_string())])
    }

    /// Resolve explicit Rows members in the order of the currently loaded page.
    #[must_use]
    pub fn selected_rows(&self) -> Vec<usize> {
        self.selected_grid_rows()
    }

    /// 只选中一行（清掉其它选择）。
    fn select_only(&self, index: usize) {
        self.select_grid_rows(index, index);
    }

    /// 开始事务（先选隔离级别，见 [`Self::open_txn_chooser`]）。
    ///
    /// 有未提交的更改（脏行 / 标记删除 / 新行草稿）时**不允许**开事务：置灰只是
    /// 表面，这里再核一次，菜单动作、快捷键与 QA 走同一条命令都拦得住。
    pub fn begin_transaction(self: &Rc<Self>) {
        if self.guard_active_edit() {
            return;
        }
        let pending = self.pending_change_count();
        if pending > 0 {
            self.set_status(
                &l10n::tf_n(
                    "data_page.begin_tip_pending",
                    i64::try_from(pending).unwrap_or(i64::MAX),
                    &[("pending", pending.to_string())],
                ),
                "warning",
            );
            return;
        }
        if !self.badge.borrow().can_begin() {
            self.set_status(l10n::t("data_page.txn_already_open_disc"), "warning");
            return;
        }
        // 先选隔离级别再发 RPC：不支持的级别在这里就禁用（#88 / REQ-TXN-002）。
        self.open_txn_chooser();
    }

    /// 提交事务（有脏行时拒绝，先提交更改或放弃）。
    pub fn commit_transaction(self: &Rc<Self>) {
        if self.write_outcome_unknown.get() {
            self.set_status(l10n::t("data_page.edit_result_unknown"), "warning");
            return;
        }
        if self.guard_active_edit() {
            return;
        }
        if !self.badge.borrow().can_commit() {
            let reason = match self.badge.borrow().status() {
                TxnStatus::Failed { .. } => l10n::t("data_page.txn_failed_rollback_only"),
                _ => l10n::t("data_page.txn_none_commit"),
            };
            self.set_status(reason, "warning");
            return;
        }
        let pending = self.pending_change_count();
        if pending > 0 {
            self.set_status(
                &l10n::tf_n(
                    "data_page.commit_txn_dirty",
                    i64::try_from(pending).unwrap_or(i64::MAX),
                    &[("dirty", pending.to_string())],
                ),
                "warning",
            );
            return;
        }
        if self.operation_in_flight() {
            return;
        }
        self.set_busy(true);
        self.set_status(l10n::t("data_page.txn_committing"), "normal");
        (self.callbacks.commit_txn)();
    }

    /// 回滚事务（未提交的更改会被丢弃）。
    pub fn rollback_transaction(self: &Rc<Self>) {
        if self.guard_active_edit() {
            return;
        }
        if !self.badge.borrow().can_rollback() {
            self.set_status(l10n::t("data_page.txn_none_rollback"), "warning");
            return;
        }
        if self.operation_in_flight() {
            return;
        }
        let dirty = self.pending_change_count();
        let message = if dirty > 0 {
            l10n::tf_n(
                "data_page.rollback_confirm_dirty",
                i64::try_from(dirty).unwrap_or(i64::MAX),
                &[("dirty", dirty.to_string())],
            )
        } else {
            l10n::t("data_page.rollback_confirm_fallback").to_owned()
        };
        let dialog = adw::AlertDialog::new(
            Some(l10n::t("data_page.rollback_dialog_title")),
            Some(&message),
        );
        dialog.add_response("cancel", l10n::t("data_page.btn_cancel"));
        dialog.add_response("rollback", l10n::t("data_page.btn_rollback"));
        dialog.set_response_appearance("rollback", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        {
            let page = Rc::clone(self);
            let handled = Rc::new(Cell::new(false));
            dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
                if handled.replace(true) {
                    return;
                }
                if response == "rollback"
                    && !page.guard_active_edit()
                    && page.buttons.rollback.is_sensitive()
                {
                    page.set_busy(true);
                    page.set_status(l10n::t("data_page.txn_rolling_back"), "normal");
                    (page.callbacks.rollback_txn)();
                }
            });
        }
        if self.qa_auto_confirm.get() {
            let dialog_for_qa = dialog.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                respond_dialog(&dialog_for_qa, "rollback");
            });
        }
        dialog.present(Some(&self.root));
    }

    // ---- 单元格编辑 ----

    /// 打开单元格编辑态（双击进入；QA 通过 `qa_edit` 走同一转换函数）。
    fn open_editor(self: &Rc<Self>, row: usize, column: usize, anchor: &gtk::Widget) {
        if self.guard_active_edit() {
            return;
        }
        if let Some(reason) = self.edit_block_reason(row, column) {
            self.set_status(&reason, "warning");
            return;
        }
        let Some(target) = self.capture_edit_target(row, column) else {
            return;
        };
        if self.insert_index() == Some(row) {
            self.open_insert_editor(target, column, anchor);
            return;
        }
        let editor = {
            let draft = self.draft.borrow();
            let Some(draft) = draft.as_ref() else { return };
            let Some(spec) = draft.columns().get(column) else {
                return;
            };
            let Some(value) = draft
                .rows()
                .get(row)
                .and_then(|row| row.current.get(column))
            else {
                return;
            };
            FullEditor {
                initial: edit_text(value),
                column: spec.clone(),
                initial_null: value.kind == crate::proto::common::v1::ValueKind::Null as i32,
                initial_default: None,
            }
        };
        let weak = Rc::downgrade(self);
        editor.present(self, target, anchor, move |value| {
            let page = weak
                .upgrade()
                .filter(|page| page.full_edit_matches(target))
                .ok_or_else(|| l10n::t("data_page.stale_edit_target").to_owned())?;
            let (row, column) = page.resolve_full_target(target)?;
            match value {
                FullValue::Text(text) => page.apply_cell_text(row, column, &text),
                FullValue::Null => page.apply_cell_null(row, column),
                FullValue::Default => Err(l10n::t("data_page.stale_edit_target").to_owned()),
            }
        });
    }

    /// 为什么这个单元格不能编辑（可编辑时为 `None`）。
    fn edit_block_reason(&self, row: usize, column: usize) -> Option<String> {
        if self.write_outcome_unknown.get() {
            return self.read_only_reason();
        }
        if self.operation_in_flight() {
            return Some(l10n::t("data_page.txn_action_busy").to_owned());
        }
        let draft = self.draft.borrow();
        let Some(draft) = draft.as_ref() else {
            return Some(l10n::t("data_page.st_no_table").to_owned());
        };
        if let Some(reason) = draft.read_only_reason() {
            return Some(reason.to_owned());
        }
        if !self.badge.borrow().edits_allowed() {
            return Some(
                self.read_only_reason()
                    .unwrap_or_else(|| l10n::t("data_page.state_no_edit").to_owned()),
            );
        }
        let Some(spec) = draft.columns().get(column) else {
            return Some(l10n::t("data_page.column_missing").to_owned());
        };
        if let Some(reason) = spec.type_not_editable_reason() {
            return Some(reason);
        }
        let Some(draft_row) = draft.rows().get(row) else {
            // 新行的占位行不在 `TableDraft` 里：允许编辑，其它越界下标仍然拒绝。
            if self.insert_index() == Some(row) {
                return None;
            }
            return Some(l10n::t("data_page.row_missing").to_owned());
        };
        let grid_row = self.store.row(row);
        if draft_row.removed || grid_row.as_ref().is_some_and(|row| row.borrow().missing) {
            return Some(l10n::t("data_page.row_removed").to_owned());
        }
        if draft_row.key.is_empty() {
            return Some(l10n::t("data_page.row_refresh_before_edit").to_owned());
        }
        if draft_row.deleted {
            return Some(l10n::t("data_page.row_marked_deleted").to_owned());
        }
        // 截断列禁止编辑：提交被截断的值会写坏数据（table_data.truncated_value）。
        let truncated = grid_row.is_some_and(|row| {
            row.borrow()
                .cells
                .get(column)
                .is_some_and(|cell| cell.truncated)
        });
        if truncated {
            return Some(l10n::tf(
                "data_page.truncated_no_edit",
                &[("column", spec.name.clone())],
            ));
        }
        None
    }

    fn apply_cell_text(
        self: &Rc<Self>,
        row: usize,
        column: usize,
        text: &str,
    ) -> Result<(), String> {
        self.stage_cell_text(row, column, text)?;
        self.publish_cell_edit(row, column);
        Ok(())
    }

    fn apply_cell_null(self: &Rc<Self>, row: usize, column: usize) -> Result<(), String> {
        self.stage_cell(row, column, None)?;
        self.publish_cell_edit(row, column);
        Ok(())
    }

    fn publish_cell_edit(&self, row: usize, column: usize) {
        self.refresh_row(row);
        if crate::qa::enabled() {
            let (number, column_name, text) = {
                let draft = self.draft.borrow();
                let Some(draft) = draft.as_ref() else {
                    return;
                };
                let number = draft
                    .rows()
                    .get(row)
                    .map_or_else(|| u64::try_from(row + 1).unwrap_or(0), |row| row.number);
                let column_name = draft
                    .columns()
                    .get(column)
                    .map_or_else(|| column.to_string(), |column| column.name.clone());
                let text = draft
                    .rows()
                    .get(row)
                    .and_then(|row| row.current.get(column))
                    .map_or_else(|| "NULL".to_owned(), display_value);
                (number, column_name, text)
            };
            eprintln!(
                "[data] t=+{}ms 修改第 {number} 行 {column_name} = {text}（脏行 {}）",
                crate::qa::elapsed_ms(),
                self.draft
                    .borrow()
                    .as_ref()
                    .map_or(0, TableDraft::dirty_rows)
            );
        }
        self.errors_scroll.set_visible(false);
        self.update_dirty_label();
        self.update_buttons();
    }

    /// QA：按列名修改单元格（`--qa-data-edit row:column:value`）。
    pub fn qa_edit_named(
        self: &Rc<Self>,
        row: usize,
        column: &str,
        text: &str,
    ) -> Result<(), String> {
        if self.guard_active_edit() {
            return Err(l10n::t("data_page.edit_pending").to_owned());
        }
        let index = self
            .draft
            .borrow()
            .as_ref()
            .and_then(|draft| {
                draft
                    .columns()
                    .iter()
                    .position(|candidate| candidate.name == column)
            })
            .ok_or_else(|| format!("列 {column} 不存在"))?;
        self.apply_cell_text(row, index, text)
    }

    /// QA：滚动到第 `row` 行（0 起）；未加载时返回 `false`（调用方可继续翻页）。
    pub fn qa_scroll_to_row(&self, row: u32) -> bool {
        if u64::from(row) >= self.row_count() {
            return false;
        }
        self.grid
            .scroll_to(row, None, gtk::ListScrollFlags::NONE, None);
        true
    }

    /// QA：把已加载行的当前值逐行打印（提交/回滚后核对真实数据）。
    pub fn qa_log_rows(&self) {
        for line in self.rows_summary() {
            eprintln!("[data] {line}");
        }
    }

    /// QA 显式指定数据行时，经同一选择和删除命令标记草稿。
    pub fn qa_delete_row(self: &Rc<Self>, row: usize) -> Result<(), String> {
        if self.is_read_only() {
            return Err(self
                .read_only_reason()
                .unwrap_or_else(|| l10n::t("data_page.delete_readonly").to_owned()));
        }
        if self.selection_summary().0 == SelectionMode::Cells {
            return Err(l10n::t("data_page.select_row_hint").to_owned());
        }
        if self.operation_in_flight() {
            return Err(l10n::t("data_page.txn_action_busy").to_owned());
        }
        if !self.row_is_deletable(row) {
            return Err(l10n::t("data_page.row_missing").to_owned());
        }
        self.select_only(row);
        self.delete_selected_row();
        Ok(())
    }

    /// QA：点「提交更改」。
    pub fn qa_commit(self: &Rc<Self>) {
        self.request_commit();
    }

    /// QA：中止在途提交（工具条「提交」按钮已移除，没有可 emit 的 `clicked` 信号；
    /// 直接走状态栏「取消」的同一条取消路径）。
    pub fn qa_cancel_submit(self: &Rc<Self>) {
        self.request_cancel_submit();
    }

    /// QA：点「开始事务」（先打开卡片再确认，与用户点击走同一条路径）。
    pub fn qa_begin(self: &Rc<Self>, read_only: bool) {
        self.readonly_check.set_active(read_only);
        if let Some(choice) = crate::qa::isolation_level() {
            self.isolation_selected.set(choice.level());
        }
        self.qa_isolation_dialog();
        self.confirm_begin_transaction();
    }

    /// QA：点「回滚事务」。
    pub fn qa_rollback(self: &Rc<Self>) {
        self.rollback_transaction();
    }

    /// QA：重新读取当前表；登记了 `--qa-expect-row` 时随后断言。
    pub fn qa_reload(self: &Rc<Self>) {
        self.reload();
        self.qa_check_expect_rows();
    }

    /// 已加载行的展示文本（QA 日志与证据用）。
    pub fn rows_summary(&self) -> Vec<String> {
        let draft = self.draft.borrow();
        let Some(draft) = draft.as_ref() else {
            return Vec::new();
        };
        draft
            .rows()
            .iter()
            .map(|row| {
                let pairs: Vec<String> = draft
                    .columns()
                    .iter()
                    .enumerate()
                    .map(|(index, column)| {
                        let value = row
                            .current
                            .get(index)
                            .map_or_else(|| "NULL".to_owned(), display_value);
                        format!("{}={value}", column.name)
                    })
                    .collect();
                format!("第 {} 行 {}", row.number, pairs.join(" "))
            })
            .collect()
    }

    fn log_rows(&self, label: &str, rows: &[TableRow]) {
        let columns = self.columns.borrow();
        for row in rows.iter().take(5) {
            let pairs: Vec<String> = columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    let text = row
                        .cells
                        .get(index)
                        .map_or_else(|| "NULL".to_owned(), |cell| cell.text.clone());
                    format!("{}={text}", column.name)
                })
                .collect();
            eprintln!("[data] {label} 第 {} 行 {}", row.number, pairs.join(" "));
        }
        if rows.len() > 5 {
            eprintln!("[data] {label}：另有 {} 行未逐行打印", rows.len() - 5);
        }
    }

    // ---- 网格 ----

    fn build_columns(self: &Rc<Self>, columns: &[TableColumn]) {
        self.clear_columns();
        self.user_widths.replace(vec![None; columns.len()]);
        self.fitted_widths.replace(vec![None; columns.len()]);

        let number_factory = gtk::SignalListItemFactory::new();
        number_factory.connect_setup(|_, list_item| {
            let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            list_item.set_child(Some(&grid_style::number_label()));
        });
        let page = Rc::downgrade(self);
        number_factory.connect_bind(move |_, list_item| {
            let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(label) = list_item
                .child()
                .and_then(|child| child.downcast::<gtk::Label>().ok())
            else {
                return;
            };
            let Some(item) = list_item
                .item()
                .and_then(|object| object.downcast::<glib::BoxedAnyObject>().ok())
            else {
                label.set_text("");
                return;
            };
            let row = item.borrow::<Rc<RefCell<DataRow>>>().clone();
            drop(item);
            let row = row.borrow();
            label.remove_css_class("sqarvo-dirty");
            label.remove_css_class("sqarvo-deleted");
            let number = row.number.to_string();
            let (text, tooltip, class) = if row.removed || row.missing {
                (
                    format!("{GONE_ROW_PREFIX}{number}"),
                    l10n::tf(
                        "data_page.row_removed_tooltip",
                        &[("number", number.clone())],
                    ),
                    "sqarvo-deleted",
                )
            } else if row.insert {
                (
                    INSERT_ROW_MARKER.to_owned(),
                    l10n::t("data_page.row_insert_tooltip").to_owned(),
                    "sqarvo-dirty",
                )
            } else if row.deleted {
                (
                    format!("{DELETED_ROW_PREFIX}{number}"),
                    l10n::tf(
                        "data_page.row_deleted_tooltip",
                        &[("number", number.clone())],
                    ),
                    "sqarvo-deleted",
                )
            } else if row.dirty.iter().any(|dirty| *dirty) {
                (
                    format!("{DIRTY_ROW_PREFIX}{number}"),
                    l10n::tf("data_page.row_dirty_tooltip", &[("number", number.clone())]),
                    "sqarvo-dirty",
                )
            } else {
                (
                    number.clone(),
                    l10n::tf("data_page.row_number_tooltip", &[("number", number)]),
                    "",
                )
            };
            label.set_text(&text);
            if !class.is_empty() {
                label.add_css_class(class);
            }
            label.set_tooltip_text(Some(&tooltip));
            label.update_property(&[gtk::accessible::Property::Description(&tooltip)]);
            if let Some(page) = page.upgrade() {
                page.bind_grid_selection(&label, row.id, None);
            }
        });
        let page = Rc::downgrade(self);
        number_factory.connect_unbind(move |_, item| {
            if let Some(label) = Self::grid_item_label(item) {
                if let Some(page) = page.upgrade() {
                    page.unbind_grid_selection(&label);
                }
                label.set_text("");
                label.set_tooltip_text(None);
                label.remove_css_class("sqarvo-dirty");
                label.remove_css_class("sqarvo-deleted");
                label.reset_property(gtk::AccessibleProperty::Description);
            }
        });
        let number_column = gtk::ColumnViewColumn::new(Some("#"), Some(number_factory));
        number_column.set_fixed_width(metrics().table_grid_row_number_width);
        number_column.set_resizable(false);
        self.grid.append_column(&number_column);

        for (index, column) in columns.iter().enumerate() {
            let factory = self.cell_factory(index);
            let view_column = gtk::ColumnViewColumn::new(Some(&column.name), Some(factory));
            view_column.set_expand(false);
            view_column.set_resizable(true);
            view_column.set_fixed_width(metrics().table_grid_column_min);
            let page = Rc::downgrade(self);
            view_column.connect_fixed_width_notify(move |column| {
                if let Some(page) = page.upgrade() {
                    page.on_column_width_changed(index, column);
                }
            });
            self.grid.append_column(&view_column);
            self.header_columns.borrow_mut().push(view_column);
        }
        self.grid.append_column(&grid_style::resize_sentinel());
    }

    fn on_column_width_changed(self: &Rc<Self>, index: usize, column: &gtk::ColumnViewColumn) {
        if self.applying_width.get() {
            return;
        }
        let width = column.fixed_width();
        if width >= 0 {
            self.record_user_width(index, width, "用户调整");
            return;
        }
        // A native double-click first resets fixed-width to -1. Resolve the full
        // page fit after GTK finishes handling the gesture, on the same column.
        let generation = self.sizing_generation.get();
        let page = Rc::downgrade(self);
        let column = column.downgrade();
        glib::idle_add_local_once(move || {
            if let (Some(page), Some(column)) = (page.upgrade(), column.upgrade())
                && column.fixed_width() == -1
                && page.sizing_generation.get() == generation
                && page.header_columns.borrow().get(index) == Some(&column)
                && let Some(width) = page.fitted_width(index)
            {
                page.set_column_width(index, width);
                page.record_user_width(index, width, "双击自适应");
            }
        });
    }

    fn record_user_width(&self, index: usize, width: i32, action: &str) {
        self.user_widths.borrow_mut()[index] = Some((width, current_tier()));
        self.log_column_width(index, width, action);
    }

    fn log_column_width(&self, index: usize, width: i32, action: &str) {
        if crate::qa::enabled()
            && let Some(column) = self.columns.borrow().get(index)
        {
            eprintln!("[data] 列宽变化：{} 列宽={width}（{action}）", column.name);
        }
    }

    fn set_column_width(&self, index: usize, width: i32) {
        if let Some(column) = self.header_columns.borrow().get(index) {
            self.applying_width.set(true);
            column.set_fixed_width(width);
            self.applying_width.set(false);
        }
    }

    fn size_row_number(&self) {
        let Some(column) = self
            .grid
            .columns()
            .item(0)
            .and_downcast::<gtk::ColumnViewColumn>()
        else {
            return;
        };
        let max_number = self.page_max_number.get();
        // Reserve the widest possible marker for this page, even if nothing is dirty yet.
        let width = grid_style::row_number_width(
            &self.grid,
            &metrics(),
            [
                INSERT_ROW_MARKER.to_owned(),
                format!("{DIRTY_ROW_PREFIX}{max_number}"),
                format!("{DELETED_ROW_PREFIX}{max_number}"),
                format!("{GONE_ROW_PREFIX}{max_number}"),
            ],
        );
        column.set_fixed_width(width);
    }

    /// Yield between columns so wide schemas do not hold the UI thread for a full page scan.
    fn auto_size_columns(self: &Rc<Self>) {
        self.fitted_widths.borrow_mut().fill(None);
        let generation = self.sizing_generation.get().wrapping_add(1);
        self.sizing_generation.set(generation);
        let mut index = 0;
        let weak = Rc::downgrade(self);
        glib::idle_add_local(move || {
            let Some(page) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if page.sizing_generation.get() != generation
                || index >= page.header_columns.borrow().len()
            {
                return glib::ControlFlow::Break;
            }
            if page.user_widths.borrow()[index].is_none()
                && let Some(width) = page.fitted_width(index)
            {
                page.set_column_width(index, width);
                page.log_column_width(index, width, "自动适配");
            }
            index += 1;
            glib::ControlFlow::Continue
        });
    }

    /// Apply new metrics to existing controls, keeping the source of each manual width.
    pub(crate) fn reapply_metrics(self: &Rc<Self>, old: Tier, new: Tier) {
        let m = crate::layout::Metrics::for_tier(new);
        self.apply_top_metrics(&m);
        self.status_dot.set_size_request(m.min_target, m.min_target);
        self.status_dot_core
            .set_size_request(m.status_dot_diameter, m.status_dot_diameter);
        if let Some(field_column) = self
            .detail_grid
            .columns()
            .item(0)
            .and_downcast::<gtk::ColumnViewColumn>()
            && field_column.fixed_width()
                == crate::layout::Metrics::for_tier(old).table_grid_column_max
        {
            field_column.set_fixed_width(m.table_grid_column_max);
        }
        self.size_row_number();
        for (index, entry) in self.user_widths.borrow().iter().enumerate() {
            if let Some(entry) = *entry {
                let width = grid_style::manual_width_for_tier(entry, new);
                self.set_column_width(index, width);
                if crate::qa::enabled() {
                    self.log_column_width(index, width, &format!("密度 {}", new.id()));
                }
            }
        }
        self.auto_size_columns();
    }

    fn fitted_width(&self, index: usize) -> Option<i32> {
        if let Some(width) = self.fitted_widths.borrow().get(index).copied().flatten() {
            return Some(width);
        }
        let title = self.header_columns.borrow().get(index)?.title()?;
        let measure = grid_style::ColumnMeasure::new(&self.grid, metrics());
        let title_width = measure.header(&title);
        let widest = if title_width >= measure.limit() {
            title_width
        } else {
            title_width.max(self.widest_cell_text(index, measure.limit(), &measure))
        };
        let width = measure.fit(widest);
        self.fitted_widths.borrow_mut()[index] = Some(width);
        Some(width)
    }

    fn widest_cell_text(
        &self,
        index: usize,
        limit: i32,
        measure: &grid_style::ColumnMeasure,
    ) -> i32 {
        let mut widest = 0;
        // Read the plain model without materializing GTK objects for unbound rows.
        for row in self.store.imp().rows.borrow().iter() {
            if let Some(cell) = row.borrow().cells.get(index) {
                widest = widest.max(measure.cell(cell));
                if widest >= limit {
                    break;
                }
            }
        }
        widest
    }

    /// 第 `index` 列的**自然宽度**（读 GTK 表头行里对应标题控件的 measure 结果）。
    ///
    /// `GtkColumnViewTitle` 的 measure 会把 CSS padding 加回去，所以固定宽度列的
    /// natural 恰好等于 `fixed-width`（实测 200 → 200，300 → 300）；它给双击自适应
    /// 与 QA 断言用，不参与常规布局。
    fn header_column_natural_width(&self, index: usize) -> Option<i32> {
        let title = self.header_title_widget(index)?;
        let (_, natural, _, _) = title.measure(gtk::Orientation::Horizontal, -1);
        Some(natural)
    }

    /// QA `--qa-column-width`：把某列宽度设成指定值。
    ///
    /// 走与用户拖拽列边界**同一个属性**（`GtkColumnViewColumn::set_fixed_width`，
    /// GTK 的 `update_column_resize` 也是这一句），不是测试专用的旁路。
    pub fn qa_set_column_width(&self, column: &str, width: i32) -> Result<(), String> {
        if width <= 0 {
            return Err(format!("列宽必须是正数，实际：{width}"));
        }
        let index = self.column_index(column)?;
        let view_column = self
            .header_columns
            .borrow()
            .get(index)
            .cloned()
            .ok_or_else(|| format!("列 {column} 的表头列还没建立"))?;
        view_column.set_fixed_width(width);
        Ok(())
    }

    /// QA：截图时刻的列宽证据（分配宽度，不是刚写进去的 `size_request`）。
    pub fn qa_observe_column_widths(&self) -> Vec<ColumnWidthObservation> {
        let names: Vec<String> = self
            .columns
            .borrow()
            .iter()
            .map(|column| column.name.clone())
            .collect();
        names
            .iter()
            .enumerate()
            .map(|(index, name)| ColumnWidthObservation {
                name: name.clone(),
                fixed_width: self
                    .header_columns
                    .borrow()
                    .get(index)
                    .map_or(-1, gtk::ColumnViewColumn::fixed_width),
                header_natural_width: self.header_column_natural_width(index).unwrap_or(0),
                content_width: self.widest_cell_text(
                    index,
                    i32::MAX,
                    &grid_style::ColumnMeasure::new(&self.grid, metrics()),
                ),
            })
            .collect()
    }

    /// 把横向滚动位置回到最左（窗口最大化后调用）。
    ///
    /// 只改滚动位置，不重新请求数据：重新浏览会丢编辑态，也可能在窄溢出时把
    /// 用户留在最后一列。
    pub fn scroll_to_first_column(&self) {
        let adjustment = self.grid_scroll.hadjustment();
        if adjustment.value() > adjustment.lower() {
            adjustment.set_value(adjustment.lower());
        }
    }

    /// 刷新表头：`列名 · 原始类型` + 排序标记（`↑` / `↓` / `↑2`）。
    ///
    /// 表头只有一行：列名与原始类型在同一个标题文本里（类型为空时只显示列名）。
    fn refresh_header_titles(&self) {
        let columns = self.columns.borrow().clone();
        let columns_view = self.header_columns.borrow().clone();
        for (index, column) in columns.iter().enumerate() {
            let Some(view_column) = columns_view.get(index) else {
                continue;
            };
            let marker = self.sort.borrow().marker(&column.name).text();
            let title = header_title_text(column, &marker);
            view_column.set_title(Some(title.as_str()));
        }
    }
    fn grid_item_label(item: &glib::Object) -> Option<gtk::Label> {
        item.downcast_ref::<gtk::ListItem>()?.child().and_downcast()
    }

    fn setup_value_cell(item: &glib::Object) {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let host = gtk::Overlay::builder()
            .child(&grid_style::value_label())
            .build();
        item.set_child(Some(&host));
    }

    fn value_cell_label(item: &glib::Object) -> Option<gtk::Label> {
        item.downcast_ref::<gtk::ListItem>()?
            .child()
            .and_downcast::<gtk::Overlay>()?
            .child()
            .and_downcast()
    }

    fn bind_value_cell(label: &gtk::Label, row: &DataRow, column: usize) {
        let Some(cell) = row.cells.get(column) else {
            label.set_text("");
            return;
        };
        grid_style::bind_value(
            label,
            cell,
            row.dirty.get(column).copied().unwrap_or(false),
            row.removed || row.missing || row.deleted,
        );
    }

    fn cell_factory(self: &Rc<Self>, column_index: usize) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| Self::setup_value_cell(item));
        let page = Rc::downgrade(self);
        factory.connect_bind(move |_, item| {
            let Some(label) = Self::value_cell_label(item) else {
                return;
            };
            let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(item) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
                label.set_text("");
                return;
            };
            let row = item.borrow::<Rc<RefCell<DataRow>>>();
            let row = row.borrow();
            Self::bind_value_cell(&label, &row, column_index);
            if row.cells.get(column_index).is_some()
                && let Some(page) = page.upgrade()
            {
                page.bind_grid_selection(&label, row.id, Some(column_index));
                page.schedule_edit_viewport();
            }
        });
        let page = Rc::downgrade(self);
        factory.connect_unbind(move |_, item| {
            if let Some(label) = Self::value_cell_label(item) {
                if let Some(page) = page.upgrade() {
                    page.unmount_inline(Some(&label));
                    page.unbind_grid_selection(&label);
                    page.schedule_edit_viewport();
                }
                grid_style::reset_value(&label);
            }
        });
        factory
    }

    fn clear_columns(&self) {
        // 列没了，已实现的数据列表头对象与表头按钮也一起失效（刷新/换表后不会点到旧列）。
        self.header_columns.borrow_mut().clear();
        self.user_widths.borrow_mut().clear();
        self.fitted_widths.borrow_mut().clear();
        self.sizing_generation
            .set(self.sizing_generation.get().wrapping_add(1));
        let model = self.grid.columns();
        while model.n_items() > 0 {
            let Some(column) = model
                .item(0)
                .and_then(|object| object.downcast::<gtk::ColumnViewColumn>().ok())
            else {
                break;
            };
            self.grid.remove_column(&column);
        }
    }

    /// 刷新一行的显示（编辑 / 删除标记变化后调用）。
    fn refresh_row(&self, index: usize) {
        let (cells, dirty, deleted, removed) = {
            let draft = self.draft.borrow();
            let Some(draft) = draft.as_ref() else {
                return;
            };
            let Some(row) = draft.rows().get(index) else {
                return;
            };
            let cells: Vec<CellView> = draft
                .columns()
                .iter()
                .enumerate()
                .map(|(column, _)| {
                    row.current.get(column).map_or_else(
                        || CellView {
                            text: "NULL".to_owned(),
                            style: CellStyle::Null,
                            tooltip: String::new(),
                            truncated: false,
                        },
                        format_cell,
                    )
                })
                .collect();
            (cells, row.dirty.clone(), row.deleted, row.removed)
        };
        let count = self.store.n_items();
        let Some(item) = self.store.item(u32::try_from(index).unwrap_or(u32::MAX)) else {
            return;
        };
        if let Ok(boxed) = item.downcast::<glib::BoxedAnyObject>() {
            let row = boxed.borrow::<Rc<RefCell<DataRow>>>().clone();
            drop(boxed);
            {
                let mut row = row.borrow_mut();
                row.cells = cells;
                row.dirty = dirty;
                row.deleted = deleted;
                row.removed = removed;
            }
        }
        if index < usize::try_from(count).unwrap_or(0) {
            self.refresh_grid_row_binding(index);
        }
    }

    // ---- 状态 / 翻页 ----

    fn empty_grid_message(&self) -> String {
        let offset = self.pager.get().offset;
        if offset > 0 {
            l10n::tf(
                "data_page.no_data_offset",
                &[("offset", offset.to_string())],
            )
        } else if self.applied_browse.borrow().filter.is_some() {
            l10n::t("data_page.grid_no_matches").to_owned()
        } else {
            l10n::t("data_page.grid_no_rows").to_owned()
        }
    }

    fn update_grid_empty(&self) {
        self.grid_empty
            .set_visible(self.state.get() == DataState::Empty && self.store.n_items() == 0);
    }

    fn set_state(&self, state: DataState) {
        self.state.set(state);
        self.update_grid_empty();
        self.spinner
            .set_visible(matches!(state, DataState::Loading));
        if matches!(state, DataState::Loading) {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    /// 状态栏 tooltip 用的文案：有临时消息就说消息，没有就说最近一次读取的摘要。
    ///
    /// 工具条下那行只显示消息；行数摘要不占可见文案，但仍要能被状态栏 tooltip
    /// 解释「这 500 行是从哪来的」。
    fn status_or_load_note(&self) -> String {
        let text = self.status.text().to_string();
        if text.trim().is_empty() {
            self.last_load_note.borrow().clone()
        } else {
            text
        }
    }

    fn set_status(&self, text: &str, kind: &str) {
        self.status.set_text(text);

        for class in ["error", "warning", "success", "dim-label"] {
            self.status.remove_css_class(class);
        }
        match kind {
            "error" => self.status.add_css_class("error"),
            "warning" => self.status.add_css_class("warning"),
            "success" => self.status.add_css_class("success"),
            _ => {}
        }
        // 过程消息受 24 字上限省略；悬停给全文。只读原因优先（解释为什么禁用）。
        self.sync_status_tooltip();
        // 状态行也是状态栏要展示的内容：文案一变就推送一次快照。
        self.notify_status();
    }

    /// 过程消息的悬浮全文：正常显示当前文案（被省略时也有全文），
    /// 只读态则改为解释原因；两者都取 `status` 的完整文本，不依赖可见的省略形式。
    fn sync_status_tooltip(&self) {
        let message = self.status.text();
        let tooltip = match self.read_only_reason() {
            Some(reason) if !message.is_empty() => format!("{message}\n{reason}"),
            Some(reason) => reason,
            None => message.to_string(),
        };
        self.status
            .set_tooltip_text((!tooltip.is_empty()).then_some(tooltip.as_str()));
        self.status
            .update_property(&[gtk::accessible::Property::Description(&tooltip)]);
    }

    /// 一次**已经发生**的操作结果（不是「正在…」）：收进状态圆点的 tooltip，
    /// 可见过程消息保持为空。
    ///
    /// 判断口径（判断依据写在这里，改口径先改这一处）：
    /// - **收进圆点**：事实已经发生、且用户不需要当场行动的操作结果——「第 N 行已标记删除
    ///   （提交前可撤销）」「已放弃未提交的更改（含新增行）」，以及普通提示（筛选应用 /
    ///   清空「筛选与排序已应用…」「条件与排序已清空…」、新增行开始「新行：…」、新行单元格
    ///   改动摘要、开始事务「开始事务：…」）。它们回答「刚才那一下做了什么」，用户想复核
    ///   时悬停圆点即可；留在动作行上只是占位，还把 960 宽下有限的过程消息位挤掉。
    /// - **保持可见**：「正在提交…」这类进行中消息（价值在时效，说完就该消失），
    ///   以及 warning / error（用户必须立刻看到原因）——它们不走这个入口，照旧
    ///   `set_status(text, kind)`。
    /// - **圆点不存在时**（没有打开的表，`sync_status_dot` 按 `table.is_some()` 决定
    ///   圆点可见性）不凭空造可见文案：只记一行日志，界面保持原样（例如
    ///   「请选择左侧的表开始浏览」不该被擦掉）。
    ///
    /// 注记会在换表 / 重新读取（`begin_open`）、提交落定（`show_applied`）与事务结束
    /// 丢弃草稿（`show_transaction`）时清空：它只描述**当前这一屏还成立**的结果。
    fn note_action(&self, text: &str) {
        self.last_action_note.replace(text.to_owned());
        if self.table.borrow().is_some() {
            // 圆点在：tooltip 会带上「最近一次操作」，可见过程消息清空。
            self.set_status("", "normal");
            self.sync_status_dot();
        } else if crate::qa::enabled() {
            eprintln!("[data] 操作结果（无状态圆点，只记日志）：{text}");
        } else {
            eprintln!("[data] 操作完成（无状态圆点）");
        }
    }

    fn set_status_ready(&self, has_more: bool) {
        self.loading_page.set(false);
        let rows = self.row_count();
        let suffix = if has_more {
            l10n::t("data_page.more_suffix")
        } else {
            ""
        };
        // 行数 / 页码 / 总数只在状态栏出现一次（行 1 分页器 + 行 2 记录位置）。
        // 状态簇里只放**本次操作的临时消息**：读取完成时擦掉「正在读取…」，
        // 摘要只写进 last_load_note（状态栏 tooltip），不占可见文案。
        self.last_load_note.replace(if rows == 0 {
            self.empty_grid_message()
        } else {
            l10n::tf_n(
                "data_page.page_rows",
                i64::try_from(rows).unwrap_or(i64::MAX),
                &[("rows", rows.to_string()), ("suffix", suffix.to_owned())],
            )
        });
        if self
            .status
            .text()
            .starts_with(l10n::t("data_page.loading_prefix"))
        {
            self.set_status("", "normal");
        }
    }

    fn operation_in_flight(&self) -> bool {
        self.busy.get() || self.loading_page.get()
    }

    fn set_loading_page(&self, loading: bool) {
        self.loading_page.set(loading);
        self.update_spinner();
        self.update_buttons();
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.update_spinner();
        self.update_buttons();
    }

    fn update_spinner(&self) {
        let spinning = self.operation_in_flight();
        self.spinner.set_visible(spinning);
        if spinning {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    fn update_dirty_label(&self) {
        let has_insert = self.insert.borrow().is_some();
        let (dirty, risk) = match self.draft.borrow().as_ref() {
            Some(draft) => (draft.dirty_rows(), draft.risk()),
            None => (
                0,
                RiskAssessment {
                    updates: 0,
                    deletes: 0,
                },
            ),
        };
        let insert_note = if has_insert {
            l10n::t("data_page.dirty_note_new_row")
        } else {
            ""
        };
        let count = i64::try_from(dirty).unwrap_or(i64::MAX);
        let text = if risk.deletes > 0 {
            l10n::tf_n(
                "data_page.dirty_with_deletes",
                count,
                &[
                    ("dirty", dirty.to_string()),
                    ("pending", risk.total().to_string()),
                    ("deletes", risk.deletes.to_string()),
                    ("insert_note", insert_note.to_owned()),
                ],
            )
        } else {
            l10n::tf_n(
                "data_page.dirty_plain",
                count,
                &[
                    ("dirty", dirty.to_string()),
                    ("pending", risk.total().to_string()),
                    ("insert_note", insert_note.to_owned()),
                ],
            )
        };
        self.dirty_label.set_text(&text);
        self.dirty_label.set_tooltip_text(Some(&text));
        // 常驻事务徽标与脏行计数同一行：换表 / 首次打开时也要立刻出现（不等状态变化）。
        self.sync_txn_label();
        self.sync_status_tooltip();
        // 提交 / 取消文案由 QA 观测量按批次状态计算（见 status_snapshot），不在这里拼给按钮。
    }

    /// 「开始事务」的 tooltip：有一种不可用原因就说清哪一种（有未提交更改优先，
    /// 因为那是最容易踩到的）。按钮与状态栏 / 菜单读的是同一份判定。
    fn begin_tooltip(&self) -> String {
        if self.has_active_edit() {
            return l10n::t("data_page.edit_pending").to_owned();
        }
        if self.write_outcome_unknown.get() {
            return l10n::t("data_page.edit_result_unknown").to_owned();
        }
        let pending = self.pending_change_count();
        if self.operation_in_flight() {
            return l10n::t("data_page.txn_action_busy").to_owned();
        }
        if pending > 0 {
            return l10n::tf_n(
                "data_page.begin_tip_pending",
                i64::try_from(pending).unwrap_or(i64::MAX),
                &[("pending", pending.to_string())],
            );
        }
        match self.badge.borrow().status() {
            TxnStatus::AutoCommit => l10n::t("data_page.begin_tip_autocommit").to_owned(),
            TxnStatus::Disconnected => l10n::t("data_page.txn_begin_disconnected").to_owned(),
            _ => l10n::t("data_page.begin_tip_open").to_owned(),
        }
    }

    fn update_buttons(&self) {
        let busy = self.operation_in_flight();
        let pending = self.pending_change_count();
        let badge = self.badge.borrow();
        let disconnected = matches!(self.state.get(), DataState::Disconnected)
            || matches!(badge.status(), TxnStatus::Disconnected);

        // 「开始事务」在有待提交内容时禁用（不是靠点了之后报错）：脏行必须先提交或
        // 放弃，否则事务里混着上一轮的界面草稿，提交/回滚的语义会说不清。
        self.buttons.begin.set_sensitive(
            self.table.borrow().is_some()
                && self.transactions_supported.get()
                && badge.can_begin()
                && !disconnected
                && !busy
                && pending == 0
                && !self.has_active_edit()
                && !self.write_outcome_unknown.get(),
        );
        self.buttons
            .begin
            .set_tooltip_text(Some(&self.begin_tooltip()));
        if self.begin_blocked_logged.replace(pending) != pending {
            if pending > 0 {
                eprintln!("[data] 开始事务已禁用：{}", self.begin_tooltip());
            } else {
                eprintln!("[data] 开始事务恢复可用（没有未提交的更改）");
            }
        }
        self.buttons.commit_txn.set_sensitive(
            badge.can_commit()
                && pending == 0
                && !busy
                && !self.has_active_edit()
                && !self.write_outcome_unknown.get(),
        );
        self.buttons
            .rollback
            .set_sensitive(badge.can_rollback() && !busy && !self.has_active_edit());
        let commit_tip = if matches!(badge.status(), TxnStatus::Failed { .. }) {
            l10n::t("data_page.txn_failed_rollback_only")
        } else if self.has_active_edit() {
            l10n::t("data_page.edit_pending")
        } else if self.write_outcome_unknown.get() {
            l10n::t("data_page.edit_result_unknown")
        } else if pending > 0 {
            l10n::t("data_page.pager_dirty_guard")
        } else if busy {
            l10n::t("data_page.txn_action_busy")
        } else {
            l10n::t("data_page.txn_commit_btn_tip")
        };
        self.buttons.commit_txn.set_tooltip_text(Some(commit_tip));
        self.buttons
            .rollback
            .set_tooltip_text(Some(l10n::t(if busy {
                "data_page.txn_action_busy"
            } else {
                "data_page.txn_rollback_btn_tip"
            })));
        drop(badge);
        // 提交入口只剩状态栏行操作组「应用（✓）」：其可用性由 [`Self::apply_available`]
        // 给出（在途可点即取消、取消中不可点、其余按可编辑 + 有待提交变更 + 不忙），
        // 末尾 `notify_status()` 推给状态栏。这里不再维护页内提交按钮的状态。
        // v0.2.5：「撤销」「删除」两个按钮已从这一行删掉（动作仍在状态栏行操作组，
        // 删除另有数据行右键菜单）。它们的可用性由 [`Self::discard_available`] /
        // [`Self::delete_available`] 这两个谓词表达，状态栏与菜单读同一份判定。
        let has_columns = !self.columns.borrow().is_empty();
        let export_rows = self.export_row_count();
        let snapshot = crate::export_ui::supports_table_snapshot(
            self.driver_id().as_deref().unwrap_or_default(),
        );
        let dump = snapshot && self.table.borrow().is_some() && has_columns && !disconnected;
        self.buttons.export_dump.set_visible(snapshot);
        self.buttons
            .export
            .set_sensitive(!busy && (export_rows > 0 || dump));
        self.buttons.export_dump.set_sensitive(!busy && dump);
        for button in &self.buttons.export_rows_buttons {
            button.set_sensitive(!busy && export_rows > 0);
            if export_rows == 0 {
                button.set_tooltip_text(Some(l10n::t("data_page.export_no_rows")));
            } else {
                let key = if button == &self.buttons.export_rows_buttons[0] {
                    "data_page.export_menu_csv_desc"
                } else {
                    "data_page.export_menu_insert_desc"
                };
                button.set_tooltip_text(Some(l10n::t(key)));
            }
        }
        self.buttons.export.set_tooltip_text(Some(&l10n::tf_n(
            "data_page.export_tooltip_rows",
            i64::try_from(export_rows).unwrap_or(i64::MAX),
            &[("export_rows", export_rows.to_string())],
        )));
        self.fs_button.set_sensitive(has_columns && !disconnected);
        self.sort_button.set_sensitive(has_columns && !disconnected);
        self.cc_button.set_sensitive(has_columns);
        let browse_reason = self.browse_block_reason();
        for (apply, clear, body) in [
            (&self.fs_apply, &self.fs_clear, &self.fs_body),
            (&self.sort_apply, &self.sort_clear, &self.sort_body),
        ] {
            apply.set_sensitive(browse_reason.is_none());
            apply.set_tooltip_text(browse_reason);
            clear.set_sensitive(!self.loading_page.get());
            body.set_sensitive(!self.loading_page.get());
        }
        for (tool, item) in TopTool::ALL.into_iter().zip(&self.more_entries) {
            item.set_sensitive(self.tool_button(tool).is_sensitive());
            item.set_tooltip_text(self.tool_button(tool).tooltip_text().as_deref());
        }
        self.update_tool_overflow();
        // 只读原因一旦成立，状态行 tooltip 给出具体原因（不是靠置灰暗示）；
        // 否则悬浮过程消息本身看全文（被 24 字上限省略时）。同一份口径见 sync_status_tooltip。
        self.undo_action.set_enabled(self.undo_available());
        self.sync_status_tooltip();
        // 按钮可用性由显式谓词给出，统一推给状态栏行操作组与窗口动作。
        self.notify_status();
    }

    /// 同步状态簇里**常驻**事务徽标的文案（自动提交 / 事务中 / 事务中（只读）/ 事务失败）。
    ///
    /// 文案与 [`TransactionBadge::label`] 完全同一份，不在这里另拼一句：状态变化
    /// （`sync_badge`）与打开表（`update_dirty_label`）都调它，所以文案常驻、不靠一次性
    /// 消息留下痕迹。v0.2.4 起这段文字不再可见（收进状态圆点的 tooltip），CSS 类仍挂在
    /// 标签上，供调试与后续样式路径查看。
    fn sync_txn_label(&self) {
        let badge = self.badge.borrow();
        let text = badge.label();
        self.txn_label.set_text(&text);
        self.txn_indicator.set_tooltip_text(Some(&text));
        self.txn_indicator
            .update_property(&[gtk::accessible::Property::Label(&text)]);
        for class in TXN_CSS_CLASSES {
            self.txn_label.remove_css_class(class);
        }
        for class in badge.css_classes() {
            self.txn_label.add_css_class(class);
        }
        self.sync_status_dot();
    }

    /// 刷新状态圆点：颜色（灰 / 棕 / 红）与 tooltip（原来的两段文案 + 事务状态说明，
    /// 必要时再接一行「最近一次操作：…」，见 [`DataPage::note_action`]）。
    ///
    /// 文案来源仍是 `txn_label` / `dirty_label`（两者只从可见布局里摘出，文本照常更新），
    /// 所以 tooltip、QA 断言、状态栏三处读的是**同一份字符串**：tooltip 不会说「脏行 3」
    /// 而断言读到 2。
    ///
    /// 颜色口径（互斥三态，优先级自上而下）：
    /// 1. 有待提交内容（脏行 / 标记删除 / 新行草稿）→ `@accent_bg_color`
    ///    （与「新增」的 suggested-action 同一个 token，Yaru 下就是橙红）；
    /// 2. 事务已打开（读写 / 只读 / 失败态，即 `can_commit() || can_rollback()`）→
    ///    `@warning_color`（状态行 `.warning` 文字用的同一个 token，Yaru 浅色下 #9f4700）。
    ///    「事务状态：事务中」这句可见文字已经撤掉，事务在不在只靠这枚棕色圆点 + tooltip；
    /// 3. 其余（自动提交 / 已断开）→ 灰点。
    ///
    /// 两枚 class 每次都显式落定（add 的那一路同时 remove 另一枚），所以脏行与事务
    /// 同时刷新时不会留下上一态的 class。
    fn sync_status_dot(&self) {
        let txn = self.txn_label.text().to_string();
        let dirty = self.dirty_label.text().to_string();
        // 事务状态的一句话解释：原来挂在事务徽标的 tooltip 上，现在并进圆点的 tooltip，
        // 语义不丢（徽标文案本身已经是「事务中（只读）」这样的完整短语）。
        // 面向用户的文案不写 ADR 编号（出处见 docs/decisions/0017）；自动提交这一句
        // 原来带的「（ADR 0017）」已去掉，只保留行为本身。
        let note = match self.badge.borrow().status() {
            TxnStatus::AutoCommit => l10n::t("data_page.dot_note_autocommit"),
            TxnStatus::Active {
                read_only: true, ..
            } => l10n::t("data_page.dot_note_readonly_txn"),
            TxnStatus::Active { .. } => l10n::t("data_page.dot_note_active"),
            TxnStatus::Failed { .. } => l10n::t("data_page.dot_note_failed"),
            TxnStatus::Disconnected if self.transaction_unconfirmed.get() => {
                l10n::t("data_page.txn_unconfirmed")
            }
            TxnStatus::Disconnected => l10n::t("data_page.txn_disconnected_rolled_back"),
        };
        // 第一行 = 原来的两段常驻文案（「事务中 · 脏行 3 · 待提交 2 条」），
        // 第二行 = 事务状态说明，第三行 = 最近一次已发生的操作结果（有才写）。
        // 没有表时不显示圆点，tooltip 也就不存在（同徽标口径）。
        let action = self.last_action_note.borrow().clone();
        let tooltip = if action.trim().is_empty() {
            format!("{txn} · {dirty}\n{note}")
        } else {
            format!(
                "{txn} · {dirty}\n{note}\n{}",
                l10n::tf("data_page.dot_last_action", &[("action", action)])
            )
        };
        let tooltip = if self.previous_transaction_unconfirmed.get() {
            format!(
                "{tooltip}\n{}",
                l10n::t("data_page.previous_txn_unconfirmed")
            )
        } else {
            tooltip
        };
        self.status_dot.set_tooltip_text(Some(&tooltip));
        self.status_dot
            .update_property(&[gtk::accessible::Property::Label(&tooltip)]);
        // 失败态也能回滚，所以「事务打开」= 能提交或能回滚；自动提交 / 已断开都不算。
        let txn_open = {
            let badge = self.badge.borrow();
            badge.can_commit() || badge.can_rollback()
        };
        let failed = matches!(self.badge.borrow().status(), TxnStatus::Failed { .. })
            || self.transaction_unconfirmed.get()
            || self.previous_transaction_unconfirmed.get();
        set_class(&self.status_dot_core, "failed", failed);
        let (dirty_on, txn_on) = if failed {
            (false, false)
        } else if self.pending_change_count() > 0 {
            (true, false)
        } else {
            (false, txn_open)
        };
        for (class, on) in [
            (crate::theme::STATUS_DOT_DIRTY_CLASS, dirty_on),
            (crate::theme::STATUS_DOT_TXN_CLASS, txn_on),
        ] {
            if on {
                self.status_dot_core.add_css_class(class);
            } else {
                self.status_dot_core.remove_css_class(class);
            }
        }
        self.status_dot.set_visible(self.table.borrow().is_some());
    }

    fn sync_badge(&self) {
        let badge = self.badge.borrow();
        // 事务控制行按状态互斥显示：没有事务时只看到「开始事务」，有事务（含失败态）
        // 时只看到「提交事务 / 回滚事务」。
        let status = badge.status();
        let in_transaction = matches!(status, TxnStatus::Active { .. } | TxnStatus::Failed { .. });
        self.txn_indicator.set_visible(in_transaction);
        self.buttons
            .begin
            .set_visible(self.transactions_supported.get() && !in_transaction);
        self.buttons.commit_txn.set_visible(in_transaction);
        self.buttons.rollback.set_visible(in_transaction);
        self.buttons
            .begin
            .set_tooltip_text(Some(&self.begin_tooltip()));
        self.sync_txn_label();
        self.sync_status_tooltip();
    }

    fn show_recovery(&self, text: &str) {
        self.recovery.set_tooltip_text(Some(text));
        self.recovery
            .update_property(&[gtk::accessible::Property::Description(text)]);
        self.recovery.set_visible(true);
    }

    pub fn show_warning(&self, text: &str) {
        self.set_status(text, "warning");
    }

    fn show_failures(&self, failures: &[crate::table_data::RowFailure]) {
        while let Some(child) = self.errors.first_child() {
            self.errors.remove(&child);
        }
        if failures.is_empty() {
            self.errors_scroll.set_visible(false);
            return;
        }
        for failure in failures {
            let row = gtk::Label::new(Some(&l10n::tf(
                "data_page.failure_line",
                &[
                    ("number", failure.number.to_string()),
                    ("code", failure.code.clone()),
                    ("message", failure.message.clone()),
                ],
            )));
            row.set_xalign(0.0);
            row.set_wrap(true);
            row.add_css_class("caption");
            row.set_selectable(true);
            row.set_margin_top(gap(Gap::Xs));
            row.set_margin_bottom(gap(Gap::Xs));
            row.set_margin_start(gap(Gap::Md));
            row.set_margin_end(gap(Gap::Md));
            self.errors.append(&row);
        }
        self.errors_scroll.set_visible(true);
    }
}

impl DataRow {
    fn from_table_row(id: RowId, row: &TableRow) -> Self {
        Self {
            id,
            number: row.number,
            cells: row.cells.clone(),
            dirty: vec![false; row.cells.len()],
            deleted: false,
            removed: false,
            missing: false,
            insert: false,
        }
    }
}

/// 以编程方式触发 `AdwAlertDialog` 的 response 信号。
///
/// 无人值守验证用：仍然走对话框自己的 response 路径（与用户点击按钮同一个信号），
/// 不是绕过确认直接提交。查询标签关闭结果区的丢弃确认（#189）也复用这一条。
pub(crate) fn respond_dialog(dialog: &adw::AlertDialog, response: &str) {
    let value = glib::Value::from(response);
    dialog.emit_by_name::<()>("response", &[&value]);
    // 程序化触发不一定走「点击后自动收起」的内部路径；仍可见时显式关闭，
    // 否则模态对话框会挡住窗口关闭（无人值守运行会挂到外部超时）。
    if dialog.is_visible() {
        dialog.close();
    }
}

/// 值的一行展示（错误/日志用；NULL 明确写 NULL）。
fn display_value(value: &ColumnValue) -> String {
    format_cell(value).text
}

/// 设置按钮可用性，并在不可用时摘掉建议/破坏性染色 class（#113/#116 遗留）。
///
/// insensitive 的 `suggested-action` / `destructive-action` 在 Adwaita 下仍带粉/红底，
/// 用户会以为按钮还能点。传空 `class` 表示该按钮没有染色 class。
fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, enabled: bool) {
    if enabled {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

thread_local! {
    /// 数据页附加样式的 provider（切档时用同一个句柄重载）。
    static STYLE_PROVIDER: std::cell::RefCell<Option<gtk::CssProvider>> =
        const { std::cell::RefCell::new(None) };
}

/// 数据页附加样式表（尺寸取当前档位的度量）。
fn stylesheet() -> String {
    // 尺寸只从当前档位的度量取（#159 / #160）；1px 描边 / 分隔线与阴影模糊值不随档位缩放。
    let m = metrics();
    format!(
        r#"
        /* 强调底（脏行单元格 / 事务徽标 / 列信息 focus / 表头 hover / View 徽标）
           已搬到 `theme::stylesheet`：色值只在那一处按 token 定义，这里只留语义色
           （脏 / 删除 / 警告 / 错误）与排版，不再出现任何 accent 派生底色。 */
        .sqarvo-dirty {{ color: @accent_color; font-weight: {fw_heading}; }}
        .sqarvo-deleted {{ color: @error_color; font-weight: {fw_heading}; }}
        .sqarvo-dirty-indicator {{ font-family: monospace; }}
        .sqarvo-txn-active {{ background: alpha(@warning_color, 0.30); font-weight: {fw_title}; }}
        .sqarvo-txn-readonly {{ background: alpha(@warning_color, 0.30); }}
        .sqarvo-txn-failed {{ background: alpha(@error_color, 0.30); font-weight: {fw_title}; }}
        .sqarvo-txn-disconnected {{ background: alpha(@error_color, 0.20); }}
        .sqarvo-column-info {{
            background-color: @theme_bg_color;
            border-radius: {radius_lg}px;
            padding: {gap_xl}px;
            /* 阴影只负责「浮在表格上方」的层次；1px 描边在 `theme::stylesheet` 里
               （#161：暗底下这条黑阴影看不见，边界改由 `@sqarvo_overlay` 承担，
               色值只从那里的 token 取）。 */
            box-shadow: 0 8px 24px alpha(black, 0.25);
        }}
        .sqarvo-column-header {{ padding: 0 {gap_md}px; min-height: {column_header_min_height}px; }}
        /* #118：表头上方的常驻徽标 */
        .sqarvo-badge-readonly {{ background: alpha(@warning_color, 0.25); }}
        .sqarvo-badge-nokey {{ background: alpha(@warning_color, 0.18); }}
        /* `.sqarvo-badge-view` 的底色在 theme.rs（浅档 + 配对前景） */
        .sqarvo-badge-permission {{ background: alpha(@error_color, 0.25); }}
        .sqarvo-badge-total {{ background: alpha(@warning_color, 0.20); }}
        .sqarvo-badge-limited {{ background: alpha(currentColor, 0.10); }}
        /* 置灰的建议/破坏性按钮不带染色底（#113/#116 遗留） */
        button.suggested-action:disabled,
        button.destructive-action:disabled {{
            background: none;
            color: alpha(currentColor, 0.5);
        }}
        "#,
        radius_lg = m.radius_lg,
        fw_heading = m.font_weight_heading,
        fw_title = m.font_weight_title,
        gap_xl = m.gap_px(Gap::Xl),
        gap_md = m.gap_px(Gap::Md),
        column_header_min_height = m.column_header_min_height,
    )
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
    provider.load_from_string(&stylesheet());
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    STYLE_PROVIDER.with(|slot| *slot.borrow_mut() = Some(provider));
}

/// 切档时重载数据页附加样式（同一个 provider）。
pub(crate) fn reload_css() {
    let css = stylesheet();
    STYLE_PROVIDER.with(|slot| {
        if let Some(provider) = slot.borrow().as_ref() {
            provider.load_from_string(&css);
        }
    });
}

#[cfg(test)]
mod top_toolbar_tests {
    use super::*;

    fn test_page() -> Rc<DataPage> {
        test_page_with_reload(Rc::new(|| {}))
    }

    fn test_page_with_reload(reload: Rc<dyn Fn()>) -> Rc<DataPage> {
        DataPage::new(DataCallbacks {
            browse_to: Rc::new(|_| {}),
            refresh_page: Rc::new(|| {}),
            refresh_structure: Rc::new(|_, _| {}),
            set_browse: Rc::new(|_, _, _| {}),
            apply: Rc::new(|_, _, _| {}),
            cancel_submit: Rc::new(|| {}),
            begin: Rc::new(|_| {}),
            commit_txn: Rc::new(|| {}),
            rollback_txn: Rc::new(|| {}),
            reload,
            backend_failure: Rc::new(|| {}),
            on_column: Rc::new(|_, _| {}),
        })
    }

    fn edit_fixture() -> TableOpen {
        let mut field = TableColumn::from_meta(&crate::proto::common::v1::ColumnMeta {
            name: "value".to_owned(),
            r#type: Some(crate::proto::common::v1::ColumnType {
                kind: crate::proto::common::v1::ColumnTypeKind::ColumnTypeText as i32,
                ..Default::default()
            }),
            ..Default::default()
        });
        field.primary_key_position = Some(1);
        let value = crate::table_data::parse_cell_input("first", &field).unwrap();
        TableOpen {
            browse_edit_proof: String::new(),
            table: TableEntry {
                reference: ObjectRef {
                    session_id: "test-session-first".to_owned(),
                    name: "first_table".to_owned(),
                    ..Default::default()
                },
                display_name: "first_table".to_owned(),
                kind: ObjectKind::Table,
            },
            columns: vec![field],
            rows: vec![TableRow {
                number: 1,
                cells: vec![format_cell(&value)],
                edit_texts: vec!["first".to_owned()],
                values: vec![value],
            }],
            has_more: false,
            read_only: false,
            read_only_reason: ReadOnlyReason::Unspecified,
            ordering: RowOrder::Unspecified,
            driver_id: Some("sqlite".to_owned()),
            capabilities: Vec::new(),
            offset: 0,
            page_size: 500,
            total_rows: 1,
            total_kind: 0,
            total_skipped: false,
        }
    }

    fn wait_for_toolbar(predicate: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + std::time::Duration::from_secs(4);
        context.block_on(async {
            while !predicate() {
                assert!(
                    Instant::now() < deadline,
                    "toolbar did not reach the expected state"
                );
                glib::timeout_future(std::time::Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn editing_atomic_preview_restore_and_uncertain_result() {
        gtk::test_synced(|| {
            use history::CellCandidate;

            adw::init().unwrap();
            crate::icons::install();
            let page = test_page();
            let open = edit_fixture();
            let window = gtk::Window::builder().child(page.widget()).build();
            page.show_browse(open.clone(), None);
            window.present();
            wait_for_toolbar(|| page.grid.is_mapped());
            let target = page.capture_candidate_target(0, 0).unwrap();
            let cand = |text| CellCandidate { target, text };
            let text = || edit_text(&page.draft.borrow().as_ref().unwrap().rows()[0].current[0]);
            assert!(
                page.validate_cell_candidates([
                    cand(Some("would-change")),
                    cand(Some("duplicate"))
                ])
                .is_err()
            );
            assert_eq!(text(), "first");
            assert!(page.validate_cell_candidates([cand(None)]).is_err());
            page.visibility.borrow_mut().set_visible(0, false);
            page.change_grid_fields();
            assert!(
                page.validate_cell_candidates([cand(Some("stale layout"))])
                    .is_err()
            );
            page.visibility.borrow_mut().set_visible(0, true);
            page.change_grid_fields();
            let target = page.capture_candidate_target(0, 0).unwrap();
            let cand = |text| CellCandidate { target, text };
            let preview = page
                .validate_cell_candidates([cand(Some("staged"))])
                .unwrap();
            assert_eq!(edit_text(preview.preview().next().unwrap().1), "first");
            page.apply_cell_candidates(preview).unwrap();
            assert_eq!(text(), "staged");
            assert!(
                page.validate_cell_candidates([cand(Some("stale draft revision"))])
                    .is_err()
            );
            let target = page.capture_candidate_target(0, 0).unwrap();
            let cand = |text| CellCandidate { target, text };

            let preview = page
                .validate_cell_candidates([cand(Some("obsolete"))])
                .unwrap();
            page.revert_cell(0, 0);
            assert_eq!(text(), "first");
            assert!(page.apply_cell_candidates(preview).is_err());
            page.undo_local();
            assert_eq!(text(), "staged");
            page.select_only(0);
            page.delete_selected_row();
            assert!(page.draft.borrow().as_ref().unwrap().rows()[0].deleted);
            page.revert_row(0);
            assert_eq!(text(), "first");
            page.undo_local();
            assert!(page.draft.borrow().as_ref().unwrap().rows()[0].deleted);
            page.undo_local();
            assert!(!page.draft.borrow().as_ref().unwrap().rows()[0].deleted);

            page.begin_insert();
            let index = page.insert_index().unwrap();
            let row = page.grid_row_id(index).unwrap();
            page.edit_insert(0, FullValue::Text("local insert".to_owned()))
                .unwrap();
            page.revert_row(index);
            assert!(page.insert_index().is_none());
            page.undo_local();
            assert_eq!(page.grid_row_id(index), Some(row));
            assert_eq!(
                page.insert.borrow().as_ref().unwrap().cells()[0].mode,
                InsertMode::Text("local insert".to_owned())
            );
            page.undo_local();
            assert_eq!(
                page.insert.borrow().as_ref().unwrap().cells()[0].mode,
                InsertMode::Omit
            );
            page.undo_local();
            assert!(page.insert_index().is_none());

            // Confirmed cancellation preserves pending local operations. Transport
            // failure after sending the next batch has no such proof.
            page.qa_replay_cancelled();
            assert!(page.undo_available());
            let batch = page.draft.borrow().as_ref().unwrap().build_batch();
            page.pending_batch.replace(Some(batch));
            page.show_failure(&TableFailure::Other {
                code: "deadline_exceeded".to_owned(),
                message: "injected missing write acknowledgement".to_owned(),
            });
            assert_eq!(text(), "staged");
            assert!(page.write_outcome_unknown.get());
            assert!(!page.undo_available());
            page.undo_local();
            assert_eq!(text(), "staged");
            page.discard_changes();
            assert!(!page.undo_available());
            assert!(page.write_outcome_unknown.get());
            page.show_browse(open, None);
            assert!(!page.write_outcome_unknown.get());
            window.close();
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn editing_typed_json_keeps_full_editor_on_workspace_unmap() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            crate::icons::install();
            let page = test_page();
            let raw = "{\n  \"typed\": true\n}";
            let mut open = edit_fixture();
            open.columns[0].kind = crate::proto::common::v1::ColumnTypeKind::ColumnTypeJson;
            open.columns[0].type_label = "JSON".to_owned();
            let value = crate::table_data::parse_cell_input(raw, &open.columns[0]).unwrap();
            open.rows[0].cells = vec![format_cell(&value)];
            open.rows[0].values = vec![value];
            open.rows[0].edit_texts = vec![raw.to_owned()];
            let stack = gtk::Stack::new();
            stack.add_named(page.widget(), Some("table"));
            stack.add_named(&gtk::Label::new(Some("other workspace")), Some("other"));
            let window = gtk::Window::builder().child(&stack).build();
            page.show_browse(open, None);
            window.present();
            wait_for_toolbar(|| page.grid.is_mapped());
            page.open_editor(0, 0, page.grid.upcast_ref());
            let popover = match page.active_edit.borrow().as_ref().unwrap() {
                ActiveEdit::Full { popover, .. } => popover.clone(),
                _ => panic!("typed JSON must use the complete editor"),
            };
            let card = popover.child().unwrap();
            let mut child = card.first_child();
            let mut buffer = None;
            while let Some(widget) = child {
                if let Some(scroll) = widget.downcast_ref::<gtk::ScrolledWindow>()
                    && let Some(view) = scroll.child().and_downcast::<gtk::TextView>()
                {
                    buffer = Some(view.buffer());
                    break;
                }
                child = widget.next_sibling();
            }
            let buffer = buffer.expect("typed JSON must use GtkTextView");
            assert_eq!(
                buffer.text(&buffer.start_iter(), &buffer.end_iter(), true),
                raw
            );
            let staged_text = "{\n  \"kept\": 5\n}";
            buffer.set_text(staged_text);
            stack.set_visible_child_name("other");
            wait_for_toolbar(|| !page.grid.is_mapped());
            assert!(page.has_active_edit());
            stack.set_visible_child_name("table");
            wait_for_toolbar(|| page.grid.is_mapped() && popover.is_mapped());
            assert_eq!(
                buffer.text(&buffer.start_iter(), &buffer.end_iter(), true),
                staged_text
            );
            page.cancel_active_edit();
            assert_eq!(
                edit_text(&page.draft.borrow().as_ref().unwrap().rows()[0].current[0]),
                raw
            );
            window.close();
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn stale_grid_commands_reject_reused_positions() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            crate::icons::install();
            let page = test_page();
            let other = test_page();
            let mut open = edit_fixture();
            let root = gtk::Stack::new();
            root.add_named(page.widget(), Some("first"));
            root.add_named(other.widget(), Some("other"));
            let window = gtk::Window::builder()
                .default_width(960)
                .default_height(600)
                .child(&root)
                .build();
            page.show_browse(open.clone(), None);
            other.show_browse(open.clone(), None);
            window.present();
            wait_for_toolbar(|| page.grid.is_mapped());

            page.select_only(0);
            let edit = page.capture_edit_target(0, 0).unwrap();
            let row_menu = clipboard::GridContext::capture(&page).unwrap();
            assert_eq!(page.resolve_edit_target(edit), Ok((0, 0)));
            assert!(row_menu.check(&page).is_ok());
            assert!(row_menu.check(&other).is_err());

            page.show_grid_menu(40.0, 40.0);
            assert!(page.row_menu.borrow().is_some());
            let scroll = page.grid_scroll.vadjustment();
            scroll.set_upper(scroll.page_size() + 20.0);
            scroll.set_value(5.0);
            assert!(page.row_menu.borrow().is_none());
            assert!(row_menu.check(&page).is_err());
            let row_menu = clipboard::GridContext::capture(&page).unwrap();

            root.set_visible_child_name("other");
            wait_for_toolbar(|| other.grid.is_mapped() && !page.grid.is_mapped());
            assert!(other.resolve_edit_target(edit).is_err());
            assert!(row_menu.check(&page).is_err());
            root.set_visible_child_name("first");
            wait_for_toolbar(|| page.grid.is_mapped());
            assert_eq!(page.selected_rows(), vec![0]);
            assert!(page.resolve_edit_target(edit).is_err());
            assert!(row_menu.check(&page).is_err());

            let edit = page.capture_edit_target(0, 0).unwrap();
            let row_menu = clipboard::GridContext::capture(&page).unwrap();
            page.visibility.borrow_mut().set_visible(0, false);
            page.change_grid_fields();
            assert_eq!(page.selected_rows(), vec![0]);
            assert!(page.resolve_edit_target(edit).is_err());
            assert!(row_menu.check(&page).is_err());

            let edit = page.capture_edit_target(0, 0).unwrap();
            let row_menu = clipboard::GridContext::capture(&page).unwrap();
            open.table.reference.session_id = "test-session-replaced".to_owned();
            page.show_browse(open, None);
            page.select_only(0);
            assert_eq!(page.selected_rows(), vec![0]);
            assert!(page.resolve_edit_target(edit).is_err());
            assert!(row_menu.check(&page).is_err());
            page.visibility.borrow_mut().set_visible(0, true);
            page.change_grid_fields();
            let target = page.capture_candidate_target(0, 0).unwrap();
            let receipt = page
                .validate_cell_candidates([history::CellCandidate {
                    target,
                    text: Some("attempted after read-only"),
                }])
                .unwrap();
            page.show_transaction(&TxnSnapshot {
                transaction_id: Some("test-read-only".to_owned()),
                read_only: true,
                state: TransactionState::Active,
            });
            assert!(page.apply_cell_candidates(receipt).is_err());
            assert_eq!(page.pending_change_count(), 0);
            window.close();
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn settlement_blocks_row_actions_until_a_fresh_browse() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let reloaded = Rc::new(Cell::new(0));
            let call_count = Rc::clone(&reloaded);
            let page = test_page_with_reload(Rc::new(move || call_count.set(call_count.get() + 1)));
            let mut fixture = edit_fixture();
            fixture.driver_id = Some("postgresql".to_owned());
            page.show_browse(fixture.clone(), None);
            page.select_only(0);
            assert!(page.row_is_deletable(0));

            // Retain the displayed transaction snapshot if its automatic reload fails.
            page.show_transaction(&TxnSnapshot {
                transaction_id: Some("synthetic-transaction".to_owned()),
                read_only: false,
                state: TransactionState::Active,
            });
            assert!(
                page.loading_page.get(),
                "PostgreSQL must reload as soon as a transaction opens"
            );
            assert_eq!(reloaded.get(), 1);
            assert!(!page.add_row_available());
            page.show_browse(fixture.clone(), None);
            page.select_only(0);
            assert!(page.badge.borrow().can_rollback());
            assert!(page.add_row_available());
            assert!(page.row_is_deletable(0));
            assert!(page.capture_edit_target(0, 0).is_some());

            page.show_transaction(&TxnSnapshot::none());
            assert_eq!(reloaded.get(), 2);
            page.show_browse(fixture.clone(), None);
            page.show_transaction(&TxnSnapshot {
                transaction_id: Some("synthetic-fixed-snapshot".to_owned()),
                read_only: false,
                state: TransactionState::Active,
            });
            let mut fixed_snapshot_page = fixture.clone();
            fixed_snapshot_page.read_only = true;
            fixed_snapshot_page.read_only_reason = ReadOnlyReason::DriverUnsupported;
            page.show_browse(fixed_snapshot_page, None);
            assert!(!page.add_row_available());
            page.show_transaction(&TxnSnapshot::none());
            page.show_browse_failure(
                &TableFailure::Other {
                    code: "synthetic.read_timeout".to_owned(),
                    message: "synthetic read timeout".to_owned(),
                },
                None,
            );
            assert!(!page.row_is_deletable(0));
            assert!(!page.add_row_available());
            assert!(!page.delete_available());
            assert_eq!(
                page.read_only_reason().as_deref(),
                Some(l10n::t("data_page.transaction_reload_before_edit"))
            );

            page.show_browse(fixture, None);
            page.select_only(0);
            assert!(page.row_is_deletable(0));
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn postgresql_system_catalog_explains_object_read_only() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let page = test_page();
            let mut table = edit_fixture();
            table.driver_id = Some("postgresql".to_owned());
            table.table.reference.schema = "pg_catalog".to_owned();
            table.table.reference.name = "pg_am".to_owned();
            table.read_only = true;
            table.read_only_reason = ReadOnlyReason::DriverUnsupported;
            table.capabilities.push("row_editing".to_owned());
            page.show_browse(table, None);
            assert_eq!(
                *page.read_only_cause.borrow(),
                Some(ReadOnlyCause::SystemCatalog)
            );
            assert_eq!(
                page.read_only_reason(),
                Some(ReadOnlyCause::SystemCatalog.description())
            );
            assert!(!page.add_row_available());
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn workspace_root_starts_with_the_existing_toolbar() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let page = test_page();
            let first = page.root.first_child().unwrap();
            assert_eq!(Some(first.clone()), page.controls_row.parent());
            assert_eq!(first.next_sibling(), Some(page.badges_row.clone().upcast()));
            assert_eq!(page.recovery.parent(), page.status.parent());
            assert!(!page.recovery.is_visible());
            page.show_recovery("synthetic session loss");
            assert!(page.recovery.is_visible());
            assert_eq!(page.root.first_child(), Some(first));
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn native_more_reuses_each_tool_and_its_anchor() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            crate::icons::install();
            let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
            for icon in TopTool::ALL.map(TopTool::icon).into_iter().chain([
                crate::icons::TX_BEGIN,
                crate::icons::TX_COMMIT,
                crate::icons::TX_ROLLBACK,
            ]) {
                assert!(theme.has_icon(icon), "missing symbolic resource: {icon}");
            }
            for icon in TopTool::ALL.map(TopTool::icon) {
                let resolved = theme.lookup_icon(
                    icon,
                    &[],
                    metrics().icon_box,
                    1,
                    gtk::TextDirection::None,
                    gtk::IconLookupFlags::empty(),
                );
                let expected = format!(
                    "resource://{}/scalable/actions/{icon}.svg",
                    crate::icons::RESOURCE_PATH
                );
                assert_eq!(resolved.file().unwrap().uri().as_str(), expected);
                assert!(
                    resolved.is_symbolic(),
                    "{icon} must use symbolic recoloring"
                );
            }
            let page = test_page();
            for (tool, entry) in TopTool::ALL.into_iter().zip(&page.more_entries) {
                let header = page
                    .tool_popover(tool)
                    .child()
                    .unwrap()
                    .first_child()
                    .unwrap();
                let title = header.first_child().unwrap();
                for image in [
                    page.tool_button(tool).child(),
                    entry.child().and_then(|row| row.first_child()),
                    title.first_child(),
                ] {
                    let image = image.and_downcast::<gtk::Image>().unwrap();
                    assert_eq!(image.icon_name().as_deref(), Some(tool.icon()));
                }
            }
            for button in page
                .buttons
                .export_rows_buttons
                .iter()
                .chain([&page.buttons.export_dump])
            {
                let image = button
                    .child()
                    .and_then(|row| row.first_child())
                    .and_downcast::<gtk::Image>()
                    .unwrap();
                assert_eq!(image.icon_name().as_deref(), Some(TopTool::Export.icon()));
            }
            page.show_browse(
                TableOpen {
                    browse_edit_proof: String::new(),
                    table: TableEntry {
                        reference: ObjectRef::default(),
                        display_name: "fixture".to_owned(),
                        kind: ObjectKind::Table,
                    },
                    columns: vec![TableColumn::from_meta(
                        &crate::proto::common::v1::ColumnMeta {
                            name: "fixture_column".to_owned(),
                            ..Default::default()
                        },
                    )],
                    rows: Vec::new(),
                    has_more: false,
                    read_only: true,
                    read_only_reason: ReadOnlyReason::DriverUnsupported,
                    ordering: RowOrder::Unspecified,
                    driver_id: Some("sqlite".to_owned()),
                    capabilities: vec![
                        BrowseCapabilities::CAPABILITY.to_owned(),
                        "transactions".to_owned(),
                    ],
                    offset: 0,
                    page_size: 500,
                    total_rows: 0,
                    total_kind: 0,
                    total_skipped: false,
                },
                None,
            );
            // Constrain the window's content to the toolbar to exercise its real narrow
            // allocation independently of the shell's supported window minimum.
            page.content.set_visible(false);
            page.badges_row.set_visible(false);
            let window = gtk::Window::builder()
                .default_width(192)
                .default_height(144)
                .child(&page.root)
                .build();
            window.present();
            let previous = crate::layout::current_tier();
            let mut tier = previous;
            for next in [
                crate::layout::Tier::Compact,
                crate::layout::Tier::Comfortable,
                crate::layout::Tier::Large,
            ] {
                crate::layout::set_current_tier(next);
                page.reapply_metrics(tier, next);
                tier = next;
                wait_for_toolbar(|| page.more_button.is_mapped());
                for (tool, entry) in TopTool::ALL.into_iter().zip(&page.more_entries) {
                    let direct = page.tool_button(tool);
                    let anchor = if direct.is_mapped() {
                        direct.emit_clicked();
                        direct
                    } else {
                        page.more_button.emit_clicked();
                        wait_for_toolbar(|| entry.is_mapped());
                        entry.emit_clicked();
                        &page.more_button
                    };
                    let panel = page.tool_popover(tool);
                    wait_for_toolbar(|| panel.is_mapped());
                    assert_eq!(panel.parent().as_ref(), Some(anchor.upcast_ref()));
                    assert_eq!(
                        TopTool::ALL
                            .into_iter()
                            .filter(|&tool| page.tool_popover(tool).is_mapped())
                            .count(),
                        1
                    );
                    panel.popdown();
                    wait_for_toolbar(|| !panel.is_mapped());
                }
            }
            crate::layout::set_current_tier(previous);
            page.reapply_metrics(tier, previous);
            let column = page.header_columns.borrow()[0].clone();
            page.user_widths
                .replace(vec![Some((column.fixed_width(), previous))]);
            page.toggle_all_columns();
            assert!(!column.is_visible());
            page.toggle_all_columns();
            assert!(column.is_visible());
            assert_eq!(page.header_columns.borrow()[0], column);
            assert!(page.user_widths.borrow()[0].is_some());
            page.capabilities.set(BrowseCapabilities::none());
            page.update_buttons();
            assert!(!page.fs_button.is_visible());
            assert!(!page.sort_button.is_visible());
            assert!(page.cc_button.is_sensitive());
            page.show_transaction(&TxnSnapshot {
                transaction_id: Some("fixture-transaction".to_owned()),
                read_only: false,
                state: TransactionState::Failed,
            });
            assert!(page.buttons.commit_txn.is_visible());
            assert!(!page.buttons.commit_txn.is_sensitive());
            assert!(page.buttons.rollback.is_sensitive());
            page.mark_disconnected("fixture: missing reply", true);
            assert!(!page.buttons.begin.is_sensitive());
            assert!(
                page.status_dot
                    .tooltip_text()
                    .unwrap()
                    .contains(l10n::t("data_page.txn_unconfirmed"))
            );
            window.close();
        });
    }
}
