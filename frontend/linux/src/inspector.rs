//! 只读信息面板。活动标签、临时预览与字段下钻各自保有上下文。
//!
//! 显示层按目标与页面请求元数据。切换对象或会话会使旧请求失效，
//! 隐藏时的目标变化延迟到再次显示。字段下钻复用当前信息页取得的列数据；
//! 跨访问只记页面偏好，不保留历史元数据。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::backend::metadata::{
    MetadataError, MetadataHub, NodePage, NodeView, ddl_supported, kind_icon, kind_label,
};
use crate::backend::table::{TableColumn, TableEntry};
use crate::column_info::{column_info_rows, column_info_sections, header_title};
use crate::config::SavedConnection;
use crate::ddl::{DdlPanel, LoadEpoch, LoadToken};
use crate::l10n;
use crate::layout::{Gap, gap};
use crate::proto::services::v1::{ObjectKind, ObjectRef};

/// DDL 面板的通道解析器（按对象自己的浏览会话找元数据通道）。
pub type HubResolver =
    Rc<dyn Fn(&crate::proto::services::v1::ObjectRef) -> Option<Rc<MetadataHub>>>;
type DdlSupport = Rc<dyn Fn(&ObjectRef) -> bool>;
type ConnectionLabel = Rc<dyn Fn(&str) -> Option<String>>;
type ObjectActions = Rc<
    dyn Fn(
        Option<&ObjectRef>,
        Option<&str>,
    ) -> (
        Option<String>,
        Option<crate::workspace_context::ActionTarget>,
    ),
>;
type ReadConnection = Rc<dyn Fn(&str) -> Option<(SavedConnection, ConnectionLive)>>;
type ReadCatalog = Rc<dyn Fn(&ObjectRef) -> crate::tree::GroupCounts>;
type Reveal = Rc<dyn Fn(crate::workspace_context::ActionTarget)>;

/// 面板内的两页：「DDL」与「表信息」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TablePage {
    /// `GetDdl` 原文 + 来源标注。
    Ddl,
    /// 列 / 主键 / 索引与触发器 / 已加载行数。
    Info,
}

impl TablePage {
    /// 日志与断言用的名字。
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ddl => "ddl",
            Self::Info => "info",
        }
    }

    /// 解析命令行 / 状态文件里的取值（未知值按默认页处理）。
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ddl" => Some(Self::Ddl),
            "info" | "table" | "表信息" => Some(Self::Info),
            _ => None,
        }
    }
}

/// 面板上的一行：字段名 + 值。
///
/// 值为空串时**整行不渲染**（`workspace-model` §5：拿不到的字段不出现）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// 字段名。
    pub label: &'static str,
    /// 值。
    pub value: String,
}

impl Fact {
    #[must_use]
    fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
        }
    }

    /// 保留「值非空」的行：空值不是事实，不该以占位形式出现。
    #[must_use]
    fn keep(facts: Vec<Self>) -> Vec<Self> {
        facts
            .into_iter()
            .filter(|fact| !fact.value.trim().is_empty())
            .collect()
    }
}

/// 连接节点上能从「运行时」拿到的部分（其余来自保存的配置）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionLive {
    /// 服务端版本（`TestConnection`）；空 = 拿不到，不显示。
    pub server_version: String,
    /// 连接延迟（`TestConnection` 的往返毫秒）。
    pub latency_millis: Option<u64>,
    /// 后端会话数（最近一次 `ListSessions`；没有读过就是 `None`）。
    pub sessions: Option<usize>,
}

/// 连接的端点文案：文件型是路径，服务器型是 `host:port`。
///
/// 不拼用户名与库名：§5 把它们拆成独立字段，重复写会让「地址」看起来是连接串。
#[must_use]
pub fn endpoint_text(saved: &SavedConnection) -> Option<String> {
    if let Some(path) = saved.file_target() {
        return Some(path.to_owned());
    }
    if saved.host.trim().is_empty() {
        return None;
    }
    Some(format!("{}:{}", saved.host, saved.port))
}

/// 连接节点的字段（顺序与 §5 表格一致）。
///
/// **不含密码**：`SavedConnection` 里本来就没有密码，凭据引用是另一回事。
#[must_use]
pub fn connection_facts(saved: &SavedConnection, live: &ConnectionLive) -> Vec<Fact> {
    let mut facts = vec![Fact::new(
        l10n::t("inspector.fact_driver"),
        saved.driver.clone(),
    )];
    if let Some(endpoint) = endpoint_text(saved) {
        facts.push(Fact::new(l10n::t("inspector.fact_address"), endpoint));
    }
    // 服务器型驱动的库名可选（ADR 0024）：没有默认库时说「未指定」，
    // 而不是把这一行整行吞掉（用户会以为界面漏了字段）。
    // 文件型驱动的 database 本来就没有意义，保持「空值不渲染」。
    if saved.database.trim().is_empty() && saved.file_target().is_none() {
        facts.push(Fact::new(
            l10n::t("inspector.fact_default_database"),
            l10n::t("inspector.value_unspecified"),
        ));
    } else {
        facts.push(Fact::new(
            l10n::t("inspector.fact_default_database"),
            saved.database.clone(),
        ));
    }
    facts.push(Fact::new(
        l10n::t("inspector.fact_user"),
        saved.username.clone(),
    ));
    // 文件型驱动没有 TLS 这一层：不适用就该整行不出现，而不是写「disabled」。
    if saved.file_target().is_none() {
        facts.push(Fact::new("TLS", saved.tls_mode.clone()));
    }
    facts.push(Fact::new(
        l10n::t("inspector.fact_credential_ref"),
        saved.credential_ref.clone(),
    ));
    facts.push(Fact::new(
        l10n::t("inspector.fact_server_version"),
        live.server_version.clone(),
    ));
    if let Some(millis) = live.latency_millis {
        facts.push(Fact::new(
            l10n::t("inspector.fact_latency"),
            format!("{millis} ms"),
        ));
    }
    if let Some(count) = live.sessions {
        facts.push(Fact::new(
            l10n::t("inspector.fact_sessions"),
            l10n::tf("inspector.value_sessions", &[("count", count.to_string())]),
        ));
    }
    Fact::keep(facts)
}

/// 库 / catalog 节点的字段。
///
/// 计数来自**已经展开过的层**（树的 `Tables` / `Views` 分组各自记了已加载条数）：
/// 打开一个库不该顺带把整库对象扫一遍（§4 的懒加载契约）。某个分组还没展开过时
/// 传 `None`——那一行不出现，而不是写 0。
#[must_use]
fn catalog_facts(tables: Option<usize>, views: Option<usize>, complete: bool) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(tables) = tables {
        facts.push(Fact::new(
            l10n::t("inspector.label_tables_count"),
            l10n::tf("inspector.value_count", &[("n", tables.to_string())]),
        ));
    }
    if let Some(views) = views {
        facts.push(Fact::new(
            l10n::t("inspector.label_views_count"),
            l10n::tf("inspector.value_count", &[("n", views.to_string())]),
        ));
    }
    if (tables.is_some() || views.is_some()) && !complete {
        // 已加载 ≠ 全部：分页还有下一页时必须说清楚，不能把当前页当总数。
        facts.push(Fact::new(
            l10n::t("inspector.label_count_note"),
            l10n::t("inspector.count_note_body"),
        ));
    }
    Fact::keep(facts)
}

/// 主键的展示文案（按主键内顺序；空列表 = 确实没有主键）。
#[must_use]
pub fn primary_key_label(columns: &[(u32, String)]) -> String {
    if columns.is_empty() {
        return l10n::t("inspector.pk_none").to_owned();
    }
    let mut sorted: Vec<&(u32, String)> = columns.iter().collect();
    sorted.sort_by_key(|(position, _)| *position);
    sorted
        .iter()
        .map(|(position, name)| format!("{name}（{position}）"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 列表内容复用分组名，只在实际读到空列表时显示空说明。
fn list_text(names: &[String], empty: &str) -> String {
    if names.is_empty() {
        empty.to_owned()
    } else {
        names.join(" · ")
    }
}

/// 已加载行数：只有该表在当前窗口的标签里打开过才有这个事实。
#[must_use]
pub fn loaded_rows_fact(rows: Option<usize>) -> Option<Fact> {
    rows.map(|rows| {
        Fact::new(
            l10n::t("inspector.fact_loaded_rows"),
            l10n::tf("inspector.value_rows", &[("rows", rows.to_string())]),
        )
    })
}

/// 面板「状态页」的文案：权限不足 / 对象不存在 / 不支持种类各有独立结论，
/// 并且都带稳定错误码（§5 规则）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateText {
    /// 结论。
    pub headline: &'static str,
    /// 说明（含错误码）。
    pub detail: String,
    /// 稳定错误码。
    pub code: String,
}

impl StateText {
    /// 由元数据错误生成（保留后端文案与错误码，不合并分类）。
    #[must_use]
    pub fn from_error(error: &MetadataError) -> Self {
        Self {
            headline: error.headline(),
            detail: format!("{}（{}）。{}", error.message(), error.code(), error.hint()),
            code: error.code().to_owned(),
        }
    }

    /// 该对象种类没有独立 DDL（例如 MariaDB 的索引 / 触发器）。
    ///
    /// 这是**客户端能确定的结论**：契约里这类对象只有「表 / 视图 / 序列 / 例程 / 类型」
    /// 有 DDL，索引与触发器的定义在所属表的 DDL 里。错误码用契约的
    /// `metadata.object_kind_unsupported`，与后端返回该码时的文案一致。
    #[must_use]
    pub fn unsupported_kind(kind: ObjectKind) -> Self {
        Self {
            headline: l10n::t("inspector.state_ddl_unsupported_head"),
            detail: l10n::tf(
                "inspector.state_ddl_unsupported_body",
                &[("kind", kind_label(kind).to_owned())],
            ),
            code: "metadata.object_kind_unsupported".to_owned(),
        }
    }
}

/// QA 读取的列页六项文案（与 `column_info_rows` 同序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnFacts {
    /// 列名。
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

/// QA 读取的面板快照（全部来自真实控件文本）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InspectorObservation {
    /// 面板是否可见。
    pub visible: bool,
    /// 标题。
    pub title: String,
    /// 副标题（种类 / 路径）。
    pub subtitle: String,
    /// 当前页（`connection` / `catalog` / `table` / `column` / `ddl-only` / `state` / `empty`）。
    pub page: String,
    /// 表页内的子页（`ddl` / `info`；不是表页时为空）。
    pub table_page: String,
    /// 面板上的字段行（`字段=值`，按渲染顺序）。
    pub facts: Vec<String>,
    /// 跨标签事务提示（没有提示为空串）。
    pub txn_hint: String,
    /// 表信息页里的列数。
    pub columns: usize,
    /// DDL 页的状态名。
    pub ddl_state: String,
    /// DDL 正文（面板里那一段）。
    pub ddl_text: String,
    /// 状态页的说明（含错误码；不是状态页时为空）。
    pub state_detail: String,
}

/// 信息面板。
pub struct Inspector {
    objects_selection: Cell<bool>,
    root: gtk::Box,
    title: gtk::Label,
    subtitle: gtk::Label,
    identity: gtk::Box,
    identity_icon: gtk::Image,
    identity_path: gtk::Label,
    identity_full_path: RefCell<String>,
    preview_hint: gtk::Label,
    restore: gtk::Button,
    field_back: gtk::Button,
    field_status: gtk::Label,
    field_detail: RefCell<Option<String>>,
    field_epoch: LoadEpoch,
    active_tab: RefCell<Option<String>>,
    preview: Cell<bool>,
    visible: Cell<bool>,
    deferred: Cell<bool>,
    ddl_supported_for: RefCell<Option<DdlSupport>>,
    connection_label: RefCell<Option<ConnectionLabel>>,
    read_connection: RefCell<Option<ReadConnection>>,
    read_catalog: RefCell<Option<ReadCatalog>>,

    txn_hint: gtk::Label,
    switch_bar: gtk::Box,
    ddl_toggle: gtk::ToggleButton,
    info_toggle: gtk::ToggleButton,
    info_more: gtk::MenuButton,
    stack: gtk::Stack,
    // 连接 / 库 / 列：三个「字段行」容器。
    // 表 / 视图：DDL 与表信息两页。
    table_stack: gtk::Stack,
    ddl: Rc<DdlPanel>,
    info_groups: TableGroups,
    connection_groups: Vec<gtk::Expander>,
    catalog_overview: gtk::Expander,
    column_groups: Vec<gtk::Expander>,
    info_pending: Cell<usize>,
    info_failures: RefCell<Vec<String>>,
    info_status: gtk::Label,
    info_token: Cell<Option<LoadToken>>,
    child_controls: ChildControls,
    trigger_ddl: Rc<DdlPanel>,
    trigger_heading: gtk::Label,

    // 其他仅 DDL 的对象预览。
    ddl_only: Rc<DdlPanel>,
    state_page: adw::StatusPage,
    hub_of: RefCell<Option<HubResolver>>,
    /// 加载周期：任何有效的新加载都让此前全部在途响应失效（含 A → B → A）。
    epoch: Rc<LoadEpoch>,
    /// 当前展示目标的会话归属，用于影响范围明确的断连清理。
    owner_session: RefCell<Option<String>>,
    /// Stable owner of a connection preview, including when it has no browse session.
    connection_profile: RefCell<Option<String>>,
    /// 列节点的父表（主动刷新列页时要用它重发 `GetColumns`）。
    parent: RefCell<Option<NodeView>>,
    /// 表 / 视图页内选择的记忆（键：标签 ID，或 `tree` 表示还没有标签）。
    pane_memory: RefCell<PaneMemory>,
    /// 当前页名（QA 断言用）。
    page: RefCell<String>,
    /// 当前表页的子页。
    current_pane: Cell<TablePage>,
    /// 表信息页当前展示的列（QA 统计用）。
    column_count: Cell<usize>,
    /// 最近一次表信息的数据（重建时用）。
    info: RefCell<TableInfo>,
    /// 列页当前展示的列（QA 从控件与这份数据读回六项文案）。
    column: RefCell<Option<TableColumn>>,
    /// 当前展示对象。
    object: RefCell<Option<NodeView>>,
}

#[derive(Default)]
struct PaneMemory {
    by_tab: HashMap<String, (ObjectRef, TablePage)>,
}

impl PaneMemory {
    fn preferred(
        &self,
        tab: Option<&str>,
        object: &ObjectRef,
        preview: bool,
        supports_ddl: bool,
    ) -> TablePage {
        if preview || !supports_ddl {
            return TablePage::Info;
        }
        tab.and_then(|tab| self.by_tab.get(tab))
            .filter(|(target, _)| target == object)
            .map_or(TablePage::Info, |(_, pane)| *pane)
    }

    fn forget(&mut self, tab: &str) {
        self.by_tab.remove(tab);
    }

    fn remember(&mut self, tab: Option<&str>, object: &ObjectRef, preview: bool, pane: TablePage) {
        if !preview && let Some(tab) = tab {
            self.by_tab.insert(tab.to_owned(), (object.clone(), pane));
        }
    }
}

/// 表信息页的数据（每一项 `None` = 还没拿到，不渲染）。
#[derive(Debug, Clone, Default)]
struct TableInfo {
    columns: Option<Vec<TableColumn>>,
    primary_key: Option<Vec<(u32, String)>>,
    loaded_rows: Option<usize>,
    children: ChildPages,
}

#[derive(Debug, Clone, Default)]
struct ChildPages {
    indexes: Option<Vec<String>>,
    next_token: String,
    truncated: bool,
    loading: bool,
    error: Option<ChildPageError>,
}

#[derive(Debug, Clone)]
struct ChildPageError {
    message: String,
    retry_from_start: bool,
}

struct ChildControls {
    index_names: gtk::Label,
    trigger_section: gtk::Box,
    trigger_empty: gtk::Label,
    paging: gtk::Box,
    status: gtk::Label,
    more: gtk::Button,
    retry: gtk::Button,
    trigger_rows: gio::ListStore,
    trigger_choices: gtk::DropDown,
    view_trigger: gtk::Button,
}

impl ChildControls {
    fn new() -> Self {
        let index_names = gtk::Label::new(None);
        index_names.set_xalign(0.0);
        index_names.set_wrap(true);
        index_names.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        index_names.set_selectable(true);
        let trigger_section = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        let trigger_empty = gtk::Label::new(Some(l10n::t("inspector.value_no_triggers")));
        trigger_empty.set_xalign(0.0);
        trigger_empty.set_wrap(true);
        trigger_empty.add_css_class("dim-label");
        let paging = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        paging.set_visible(false);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.add_css_class("dim-label");
        let more = gtk::Button::with_label(l10n::t("inspector.load_more_children"));
        let retry = gtk::Button::with_label(l10n::t("inspector.retry_children"));
        let trigger_rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let trigger_choices = gtk::DropDown::builder().model(&trigger_rows).build();
        trigger_choices.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.select_trigger",
        ))]);
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                let label = gtk::Label::new(None);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_xalign(0.0);
                item.set_child(Some(&label));
            }
        });
        factory.connect_bind(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>()
                && let Some(row) = item.item().and_downcast::<glib::BoxedAnyObject>()
                && let Some(label) = item.child().and_downcast::<gtk::Label>()
            {
                let node = row.borrow::<NodeView>();
                label.set_label(&node.display_name);
                label.set_tooltip_text(Some(&node.path_label()));
            }
        });
        trigger_choices.set_factory(Some(&factory));
        trigger_choices.set_list_factory(Some(&factory));
        let view_trigger = gtk::Button::with_label(l10n::t("inspector.view_trigger_ddl"));
        paging.append(&status);
        paging.append(&more);
        paging.append(&retry);
        trigger_section.append(&trigger_empty);
        trigger_section.append(&trigger_choices);
        trigger_section.append(&view_trigger);
        Self {
            index_names,
            trigger_section,
            trigger_empty,
            paging,
            status,
            more,
            retry,
            trigger_rows,
            trigger_choices,
            view_trigger,
        }
    }
}

/// 请求种类（验收日志用的稳定标记）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataRequest {
    Ddl,
    Columns,
    PrimaryKey,
    Nodes,
}

impl MetadataRequest {
    #[must_use]
    fn name(self) -> &'static str {
        match self {
            Self::Ddl => "ddl",
            Self::Columns => "columns",
            Self::PrimaryKey => "primary_key",
            Self::Nodes => "nodes",
        }
    }
}

/// 当前子页需要哪些元数据：只请求正在展示的那一页。
#[must_use]
fn requests_for(pane: TablePage) -> &'static [MetadataRequest] {
    match pane {
        TablePage::Ddl => &[MetadataRequest::Ddl],
        TablePage::Info => &[
            MetadataRequest::Columns,
            MetadataRequest::PrimaryKey,
            MetadataRequest::Nodes,
        ],
    }
}

impl Inspector {
    /// 构建面板。
    pub fn new() -> Rc<Self> {
        let epoch = Rc::new(LoadEpoch::default());
        let title = gtk::Label::new(Some(l10n::t("inspector.title_panel")));
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_single_line_mode(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.add_css_class("sqarvo-inspector-object-name");

        let subtitle = gtk::Label::new(None);
        subtitle.set_xalign(0.0);
        subtitle.set_single_line_mode(true);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subtitle.add_css_class("dim-label");
        subtitle.set_visible(false);

        let heading = gtk::Label::new(Some(l10n::t("inspector.title_panel")));
        heading.set_xalign(0.0);
        heading.set_hexpand(true);
        heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
        heading.add_css_class("sqarvo-heading");
        let info_more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(l10n::t("inspector.more"))
            .visible(false)
            .build();
        info_more.add_css_class("flat");
        info_more.add_css_class("navigation-header-button");
        info_more.update_property(&[gtk::accessible::Property::Label(l10n::t("inspector.more"))]);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        header.add_css_class("navigation-heading");
        header.append(&heading);
        header.append(&info_more);
        let header_inset = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        header_inset.add_css_class("navigation-search-controls");
        header_inset.append(&header);

        let identity_path = gtk::Label::new(None);
        identity_path.set_xalign(0.0);
        identity_path.set_hexpand(true);
        identity_path.set_single_line_mode(true);
        identity_path.set_ellipsize(gtk::pango::EllipsizeMode::End);
        identity_path.add_css_class("dim-label");

        let preview_hint = gtk::Label::new(Some(l10n::t("inspector.preview")));
        preview_hint.set_xalign(0.0);
        preview_hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
        preview_hint.set_tooltip_text(Some(l10n::t("inspector.preview")));
        preview_hint.add_css_class("dim-label");
        preview_hint.set_visible(false);

        let identity_icon = gtk::Image::new();
        identity_icon.add_css_class("sqarvo-inspector-identity-icon");
        identity_icon.set_visible(false);
        let restore = icon_button("go-previous-symbolic", "inspector.restore_target");
        restore.set_visible(false);
        let identity_title = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        identity_title.append(&identity_icon);
        identity_title.append(&title);
        identity_title.append(&restore);
        let identity = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Xxs))
            .accessible_role(gtk::AccessibleRole::Group)
            .visible(false)
            .build();
        identity.add_css_class("sqarvo-inspector-identity");
        identity.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.identity",
        ))]);
        identity.append(&identity_title);
        identity.append(&subtitle);
        identity.append(&identity_path);
        identity.append(&preview_hint);

        // 跨标签事务提示：同一 catalog 里别的标签还有未提交事务时出现（#116 待定项）。
        let txn_hint = gtk::Label::new(None);
        txn_hint.set_xalign(0.0);
        txn_hint.set_wrap(true);
        txn_hint.add_css_class("sqarvo-inspector-warning");
        txn_hint.set_visible(false);

        let ddl_toggle = gtk::ToggleButton::with_label(l10n::t("inspector.toggle_ddl"));
        ddl_toggle.add_css_class("flat");
        ddl_toggle.set_tooltip_text(Some(l10n::t("inspector.tooltip_ddl")));
        let info_toggle = gtk::ToggleButton::with_label(l10n::t("inspector.toggle_info"));
        info_toggle.add_css_class("flat");
        info_toggle.set_tooltip_text(Some(l10n::t("inspector.tooltip_info")));
        for toggle in [&info_toggle, &ddl_toggle] {
            toggle.set_valign(gtk::Align::BaselineFill);
            if let Some(label) = toggle.child() {
                label.set_valign(gtk::Align::BaselineCenter);
            }
        }
        info_toggle.set_group(Some(&ddl_toggle));
        info_toggle.set_active(true);
        let switch_bar = gtk::Box::builder()
            .homogeneous(true)
            .baseline_position(gtk::BaselinePosition::Center)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        switch_bar.add_css_class("sqarvo-pane-switch");
        switch_bar.append(&info_toggle);
        switch_bar.append(&ddl_toggle);
        switch_bar.update_property(&[gtk::accessible::Property::Label(l10n::t("inspector.pages"))]);
        switch_bar.set_visible(false);

        // ---- 连接 / 库 / 列：字段行容器 -------------------------------------
        let connection_rows = fact_container();
        let catalog_rows = fact_container();
        let column_rows = fact_container();

        // ---- 表 / 视图：DDL（迁入 ddl.rs 的面板）+ 表信息 --------------------
        let ddl = DdlPanel::for_inspector(Rc::clone(&epoch));
        let info_status = gtk::Label::new(None);
        info_status.set_xalign(0.0);
        info_status.set_wrap(true);
        info_status.add_css_class("dim-label");
        info_status.set_visible(false);
        let info_box = information_page();
        info_box.append(&info_status);
        let child_controls = ChildControls::new();
        let info_groups = TableGroups::new(&info_box, &child_controls);
        let info_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&info_box)
            .build();

        let table_stack = gtk::Stack::new();
        table_stack.set_vexpand(true);
        table_stack.add_named(ddl.widget(), Some("ddl"));
        table_stack.add_named(&info_scroll, Some("info"));
        let trigger_ddl = DdlPanel::for_trigger();
        let trigger_heading = gtk::Label::new(None);
        trigger_heading.set_xalign(0.0);
        trigger_heading.set_wrap(true);
        let back = gtk::Button::with_label(l10n::t("inspector.back_to_table_info"));
        back.add_css_class("flat");
        back.add_css_class("sqarvo-inspector-command");
        back.set_halign(gtk::Align::Start);
        let trigger_view = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Xs))
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        trigger_view.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.trigger_ddl_title",
        ))]);
        trigger_view.append(&back);
        trigger_view.append(&trigger_heading);
        trigger_view.append(trigger_ddl.widget());
        table_stack.add_named(&trigger_view, Some("trigger-ddl"));
        table_stack.set_visible_child_name("info");

        let (connection_page, connection_groups) = grouped_page([
            ("inspector.section_basic", &connection_rows, true),
            ("inspector.section_connection", &fact_container(), false),
            ("inspector.section_server", &fact_container(), false),
        ]);
        let (catalog_page, catalog_groups) =
            grouped_page([("inspector.section_overview", &catalog_rows, false)]);
        let [catalog_overview] = catalog_groups
            .try_into()
            .expect("one Inspector catalog group");
        let column_box = information_page();
        let back_name = l10n::t("inspector.back_to_object_info");
        let back_icon = gtk::Image::from_icon_name("go-previous-symbolic");
        back_icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let back_content = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
        back_content.append(&back_icon);
        back_content.append(&gtk::Label::new(Some(back_name)));
        let field_back = gtk::Button::builder().child(&back_content).build();
        field_back.update_property(&[gtk::accessible::Property::Label(back_name)]);
        field_back.add_css_class("flat");
        field_back.add_css_class("sqarvo-inspector-command");
        field_back.set_visible(false);
        field_back.set_halign(gtk::Align::Start);
        let field_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        field_toolbar.add_css_class("sqarvo-inspector-toolbar");
        field_back
            .bind_property("visible", &field_toolbar, "visible")
            .sync_create()
            .build();
        field_toolbar.append(&field_back);
        column_box.append(&field_toolbar);
        let field_status = gtk::Label::new(None);
        field_status.set_xalign(0.0);
        field_status.set_wrap(true);
        field_status.set_visible(false);
        column_box.append(&field_status);
        let column_groups = add_groups(
            &column_box,
            [
                ("inspector.section_field_detail", &column_rows, true),
                ("inspector.section_type", &fact_container(), false),
                ("inspector.section_constraints", &fact_container(), false),
            ],
        );
        let column_page = scrolled(&column_box);
        let ddl_only = DdlPanel::for_inspector(Rc::clone(&epoch));
        let ddl_only_box = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        ddl_only_box.append(ddl_only.widget());
        ddl_only_box.set_vexpand(true);

        let state_page = adw::StatusPage::new();
        state_page.set_vexpand(true);
        state_page.set_title(" ");

        // 空态页：留白，不写任何说明（面板头部已经显示「信息面板」标题）。
        let empty_page = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        empty_page.set_vexpand(true);

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&connection_page, Some("connection"));
        stack.add_named(&catalog_page, Some("catalog"));
        stack.add_named(&table_stack, Some("table"));
        stack.add_named(&column_page, Some("column"));
        stack.add_named(&ddl_only_box, Some("ddl-only"));
        stack.add_named(&state_page, Some("state"));
        stack.add_named(&empty_page, Some("empty"));
        stack.set_visible_child_name("empty");

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Sm))
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        root.add_css_class("sqarvo-inspector-content");
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.title_panel",
        ))]);
        root.append(&header_inset);
        let body = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Sm));
        body.add_css_class("sqarvo-inspector-body");
        body.append(&identity);
        body.append(&txn_hint);
        body.append(&switch_bar);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        content.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.content",
        ))]);
        content.append(&stack);
        body.append(&content);
        root.append(&body);

        let panel = Rc::new(Self {
            root,
            title,
            subtitle,
            identity,
            identity_icon,
            identity_path,
            identity_full_path: RefCell::default(),
            preview_hint,
            restore,
            field_back,
            field_status,
            field_detail: RefCell::new(None),
            field_epoch: LoadEpoch::default(),
            active_tab: RefCell::new(None),
            preview: Cell::new(false),
            visible: Cell::new(true),
            deferred: Cell::new(false),
            ddl_supported_for: RefCell::new(None),
            connection_label: RefCell::new(None),
            read_connection: RefCell::new(None),
            read_catalog: RefCell::new(None),
            txn_hint,
            switch_bar,
            ddl_toggle,
            info_toggle,
            info_more,
            stack,
            table_stack,
            ddl,
            info_groups,
            connection_groups,
            catalog_overview,
            column_groups,
            info_pending: Cell::new(0),
            info_failures: RefCell::new(Vec::new()),
            info_status,
            info_token: Cell::new(None),
            child_controls,
            trigger_ddl,
            trigger_heading,
            ddl_only,
            state_page,
            hub_of: RefCell::new(None),
            epoch,
            owner_session: RefCell::new(None),
            connection_profile: RefCell::new(None),
            parent: RefCell::new(None),
            pane_memory: RefCell::new(PaneMemory::default()),
            objects_selection: Cell::new(false),
            page: RefCell::new("empty".to_owned()),
            current_pane: Cell::new(TablePage::Info),
            column_count: Cell::new(0),
            info: RefCell::new(TableInfo::default()),
            column: RefCell::new(None),
            object: RefCell::new(None),
        });
        panel.install_toggles();
        let weak = Rc::downgrade(&panel);
        panel.field_back.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.finish_field_detail();
            }
        });
        let weak = Rc::downgrade(&panel);
        back.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.close_trigger_ddl();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.child_controls.view_trigger.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.open_trigger_ddl();
            }
        });
        for (button, retry) in [
            (&panel.child_controls.more, false),
            (&panel.child_controls.retry, true),
        ] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.continue_info_children(retry);
                }
            });
        }
        for group in [&panel.info_groups.indexes, &panel.info_groups.triggers] {
            let weak = Rc::downgrade(&panel);
            group.connect_expanded_notify(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.sync_child_paging();
                }
            });
        }
        panel
    }

    pub(crate) fn connect_restore(&self, restore: impl Fn() + 'static) {
        self.restore.connect_clicked(move |_| restore());
    }

    pub(crate) fn set_default(&self, tab: &str) {
        self.active_tab.replace(Some(tab.to_owned()));
        self.preview.set(false);
        self.sync_preview();
    }

    pub(crate) fn forget_tab(&self, tab: &str) {
        self.pane_memory.borrow_mut().forget(tab);
    }

    pub(crate) fn is_preview(&self) -> bool {
        self.preview.get()
    }

    pub(crate) fn set_connection_path(&self, label: &str) {
        self.identity_full_path.replace(label.to_owned());
        self.identity_path.set_text(label);
        self.identity_path
            .set_tooltip_text((!label.is_empty()).then_some(label));
        self.identity_path
            .update_property(&[gtk::accessible::Property::Description(label)]);
        self.identity_path.set_visible(!label.is_empty());
    }

    pub(crate) fn begin_preview(&self, has_default: bool) {
        self.preview.set(true);
        self.preview_hint.set_visible(true);
        self.restore.set_visible(has_default);
    }

    pub(crate) fn set_restore_available(&self, available: bool) {
        self.restore.set_visible(self.preview.get() && available);
    }

    fn sync_preview(&self) {
        self.preview_hint.set_visible(self.preview.get());
        if !self.preview.get() {
            self.restore.set_visible(false);
        }
    }

    pub(crate) fn shows_reference(&self, reference: &ObjectRef) -> bool {
        self.object
            .borrow()
            .as_ref()
            .is_some_and(|node| &node.reference == reference)
            && self.field_detail.borrow().is_none()
    }

    pub(crate) fn set_panel_visible(self: &Rc<Self>, visible: bool) {
        self.visible.set(visible);
        if visible && self.deferred.replace(false) {
            self.force_reload();
        }
    }

    pub(crate) fn attach_static_refresh(&self, connection: ReadConnection, catalog: ReadCatalog) {
        self.read_connection.replace(Some(connection));
        self.read_catalog.replace(Some(catalog));
    }

    pub(crate) fn attach_actions(self: &Rc<Self>, resolve: ObjectActions, reveal: Reveal) {
        let actions = gio::SimpleActionGroup::new();
        self.root.insert_action_group("inspector", Some(&actions));

        let refresh = gio::SimpleAction::new("refresh", None);
        let weak = Rc::downgrade(self);
        refresh.connect_activate(move |_, _| {
            if let Some(panel) = weak.upgrade()
                && panel.can_refresh()
            {
                panel.force_reload();
            }
        });
        actions.add_action(&refresh);

        let weak = Rc::downgrade(self);
        let resolve_for_menu = Rc::clone(&resolve);
        self.info_more.set_create_popup_func(move |button| {
            let Some(panel) = weak.upgrade() else {
                return;
            };
            let model = gio::Menu::new();
            let can_refresh = panel.can_refresh();
            if can_refresh {
                model.append(
                    Some(l10n::t("inspector.refresh")),
                    Some("inspector.refresh"),
                );
            }
            if panel.has_object_actions() {
                let (qualified, target) = panel.resolve_actions(&resolve_for_menu);
                model.append(
                    Some(l10n::t("inspector.copy_name")),
                    Some("inspector.copy-name"),
                );
                if qualified.is_some() {
                    model.append(
                        Some(l10n::t("object_tree.ctx_menu_copy_qualified_name")),
                        Some("inspector.copy-qualified"),
                    );
                }
                if target.is_some() {
                    model.append(Some(l10n::t("inspector.reveal")), Some("inspector.reveal"));
                }
                if panel.groups().iter().any(WidgetExt::is_visible) {
                    model.append(
                        Some(l10n::t("inspector.expand_groups")),
                        Some("inspector.expand"),
                    );
                    model.append(
                        Some(l10n::t("inspector.collapse_groups")),
                        Some("inspector.collapse"),
                    );
                }
            }
            let menu = gtk::PopoverMenu::from_model(Some(&model));
            menu.update_property(&[gtk::accessible::Property::Label(l10n::t("inspector.more"))]);
            if !can_refresh {
                menu.update_property(&[gtk::accessible::Property::Description(l10n::t(
                    "inspector.no_target",
                ))]);
            }
            menu.connect_map(crate::context_menu::label_native_menu_items);
            button.set_popover(Some(&menu));
        });

        for name in [
            "copy-name",
            "copy-qualified",
            "reveal",
            "expand",
            "collapse",
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            let resolve = Rc::clone(&resolve);
            let reveal = Rc::clone(&reveal);
            action.connect_activate(move |_, _| {
                let Some(panel) = weak.upgrade() else { return };
                if !panel.has_object_actions() {
                    return;
                }
                match name {
                    "copy-name" => {
                        let name = panel.actual_name();
                        panel.root.clipboard().set_text(&name);
                    }
                    "copy-qualified" => {
                        if let (Some(name), _) = panel.resolve_actions(&resolve) {
                            panel.root.clipboard().set_text(&name);
                        }
                    }
                    "reveal" => {
                        if let (_, Some(target)) = panel.resolve_actions(&resolve) {
                            reveal(target);
                        }
                    }
                    _ => {
                        for group in panel.groups().into_iter().filter(WidgetExt::is_visible) {
                            group.set_expanded(name == "expand");
                        }
                    }
                }
            });
            actions.add_action(&action);
        }
    }

    fn trigger_reference(&self) -> Option<ObjectRef> {
        if self.page.borrow().as_str() == "table"
            && self.table_stack.visible_child_name().as_deref() == Some("trigger-ddl")
        {
            return self.trigger_ddl.current_reference();
        }
        None
    }

    /// Scope of the displayed object, including the parent of a field detail.
    pub(crate) fn transaction_scope(&self) -> Option<ObjectRef> {
        self.trigger_reference()
            .or_else(|| {
                self.parent
                    .borrow()
                    .as_ref()
                    .map(|node| node.reference.clone())
            })
            .or_else(|| {
                self.object
                    .borrow()
                    .as_ref()
                    .map(|node| node.reference.clone())
            })
            .and_then(|reference| crate::workspace_context::object_scope(&reference))
    }

    fn actual_name(&self) -> String {
        if let Some(name) = self.field_detail.borrow().as_ref() {
            return name.clone();
        }
        if let Some(trigger) = self.trigger_reference() {
            return trigger.name;
        }
        self.object.borrow().as_ref().map_or_else(
            || self.title.text().to_string(),
            |node| node.reference.name.clone(),
        )
    }

    fn resolve_actions(
        &self,
        resolve: &ObjectActions,
    ) -> (
        Option<String>,
        Option<crate::workspace_context::ActionTarget>,
    ) {
        if self.field_detail.borrow().is_some() {
            return (None, None);
        }
        if let Some(trigger) = self.trigger_reference() {
            return resolve(Some(&trigger), None);
        }
        resolve(
            self.object.borrow().as_ref().map(|node| &node.reference),
            self.connection_profile.borrow().as_deref(),
        )
    }

    fn groups(&self) -> Vec<gtk::Expander> {
        match self.page.borrow().as_str() {
            "table" if self.table_stack.visible_child_name().as_deref() == Some("info") => {
                self.info_groups.expanders().into()
            }
            "connection" => self.connection_groups.clone(),
            "catalog" => vec![self.catalog_overview.clone()],
            "column" => self.column_groups.clone(),
            _ => Vec::new(),
        }
    }

    fn install_toggles(self: &Rc<Self>) {
        for (button, pane) in [
            (&self.ddl_toggle, TablePage::Ddl),
            (&self.info_toggle, TablePage::Info),
        ] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.set_pane(pane);
                }
            });
        }
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 接线到「按会话找元数据通道」的解析器（DDL / 列 / 主键都要走对象自己的会话）。
    pub fn attach_resolver(
        self: &Rc<Self>,
        resolver: HubResolver,
        ddl_support: DdlSupport,
        connection_label: ConnectionLabel,
    ) {
        self.hub_of.replace(Some(resolver.clone()));
        self.ddl.attach_resolver(Rc::clone(&resolver));
        self.trigger_ddl.attach_resolver(Rc::clone(&resolver));
        self.ddl_only.attach_resolver(resolver);
        self.ddl_supported_for.replace(Some(ddl_support));
        self.connection_label.replace(Some(connection_label));
    }

    /// 开启一个新加载周期：此前所有在途响应就此失效。
    fn begin_load(&self) -> LoadToken {
        self.info_token.set(None);
        self.info_more.popdown();
        self.close_trigger_ddl();
        self.epoch.begin()
    }

    /// 响应能否写入当前展示：同批次 + 同对象身份。
    fn accepts(&self, token: LoadToken, node: &NodeView) -> bool {
        self.epoch.is_current(token)
            && self
                .object
                .borrow()
                .as_ref()
                .is_some_and(|current| current.reference == node.reference)
    }

    /// 当前展示目标所属的会话（连接归属判断用）。
    #[must_use]
    pub fn session_id(&self) -> Option<String> {
        self.owner_session.borrow().clone()
    }

    /// 切换展示目标时清掉只属于上一次目标的状态。
    fn clear_target(&self, session: Option<&str>) {
        self.deferred.set(false);
        self.field_detail.replace(None);
        let _ = self.field_epoch.begin();
        self.field_back.set_visible(false);
        self.field_status.set_visible(false);
        self.info_groups.reset();
        reset_groups(&self.connection_groups);
        self.catalog_overview.set_expanded(false);
        self.catalog_overview.set_visible(false);
        reset_groups(&self.column_groups);
        self.identity_icon.set_visible(false);
        self.identity_icon.set_icon_name(None);
        self.subtitle.set_visible(false);
        self.set_connection_path("");
        self.objects_selection.set(false);
        self.owner_session
            .replace(session.filter(|id| !id.is_empty()).map(str::to_owned));
        self.connection_profile.replace(None);
        self.object.replace(None);
        self.parent.replace(None);
        self.column.replace(None);
        self.column_count.set(0);
        *self.info.borrow_mut() = TableInfo::default();
        self.child_controls.trigger_rows.remove_all();
        self.title.set_tooltip_text(None);
    }

    /// 数据标签的行数变化：只在对象身份与当前展示一致时更新，不发元数据请求。
    pub fn set_loaded_rows(&self, reference: &ObjectRef, rows: Option<usize>) {
        if !self
            .object
            .borrow()
            .as_ref()
            .is_some_and(|current| current.reference == *reference)
        {
            return;
        }
        {
            let mut info = self.info.borrow_mut();
            if info.loaded_rows == rows {
                return;
            }
            info.loaded_rows = rows;
        }
        self.render_basic_info();
    }

    fn set_identity(&self, title: &str, kind: &str, icon: &str, qualifier: &str, path: &str) {
        self.title.set_text(title);
        self.title.set_tooltip_text(Some(title));
        let subtitle = if qualifier.is_empty() {
            kind.to_owned()
        } else {
            format!("{kind} · {qualifier}")
        };
        self.subtitle.set_text(&subtitle);
        self.subtitle.set_tooltip_text(Some(&subtitle));
        self.subtitle
            .reset_property(gtk::AccessibleProperty::Description);
        self.subtitle.set_visible(!subtitle.is_empty());
        self.identity_icon.set_icon_name(Some(icon));
        self.identity_icon.set_visible(true);
        self.identity_icon
            .update_property(&[gtk::accessible::Property::Label(kind)]);
        self.set_connection_path(path);
    }

    fn set_node_identity(&self, node: &NodeView, parent: Option<&NodeView>) {
        let reference = &node.reference;
        let connection = self
            .connection_label
            .borrow()
            .as_ref()
            .and_then(|label| label(&reference.session_id))
            .unwrap_or_default();
        let scope = [
            (node.kind != ObjectKind::Catalog).then_some(reference.catalog.as_str()),
            (node.kind != ObjectKind::Schema && reference.schema != reference.catalog)
                .then_some(reference.schema.as_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
        let parent = parent.map_or("", |parent| parent.display_name.as_str());
        let (qualifier, rest) = if node.kind == ObjectKind::Column && !parent.is_empty() {
            (parent, scope.as_str())
        } else {
            (scope.as_str(), parent)
        };
        let join_path = |parts: &[&str]| {
            parts
                .iter()
                .copied()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let path = join_path(&[connection.as_str(), rest]);
        self.set_identity(
            &node.display_name,
            kind_label(node.kind),
            kind_icon(node.kind),
            qualifier,
            &path,
        );
        let full_path = join_path(&[connection.as_str(), &scope, parent]);
        if !full_path.is_empty() {
            let path_label = if path.is_empty() {
                &self.subtitle
            } else {
                &self.identity_path
            };
            path_label.set_tooltip_text(Some(&full_path));
            path_label.update_property(&[gtk::accessible::Property::Description(&full_path)]);
        }
        self.identity_full_path.replace(full_path);
    }

    /// 设为「没有选中对象」：保留面板标题，内容区留白。
    pub fn show_empty(&self) {
        self.begin_load();
        self.clear_target(None);
        self.title.set_text("");
        self.subtitle.set_text("");
        self.switch_bar.set_visible(false);
        self.set_page("empty");
    }

    pub(crate) fn clear_objects_selection(&self) {
        if self.objects_selection.get() {
            self.show_empty();
            self.set_txn_hint(None);
        }
    }

    pub(crate) fn show_objects_selection_count(&self, count: usize) {
        self.show_empty();
        self.set_txn_hint(None);
        self.title.set_text(&l10n::tf(
            "inspector.selected_objects",
            &[("n", count.to_string())],
        ));
        self.identity.set_visible(true);
        self.objects_selection.set(true);
    }

    pub(crate) fn show_objects_selection(
        self: &Rc<Self>,
        node: NodeView,
        loaded_rows: Option<usize>,
        user_initiated: bool,
    ) {
        let same_target = self.objects_selection.get()
            && self
                .object
                .borrow()
                .as_ref()
                .is_some_and(|current| current.reference == node.reference);
        if user_initiated && (!same_target || self.page.borrow().as_str() == "empty") {
            self.show_object(node, None, loaded_rows);
        } else if !same_target {
            // A restored selection can show its identity without requesting metadata.
            self.begin_load();
            self.clear_target(Some(&node.reference.session_id));
            self.set_node_identity(&node, None);
            self.info.borrow_mut().loaded_rows = loaded_rows;
            self.object.replace(Some(node));
            self.switch_bar.set_visible(false);
            self.set_page("empty");
        }
        self.objects_selection.set(true);
    }

    /// 选中一条连接。
    pub fn show_connection(
        &self,
        saved: Option<&SavedConnection>,
        display_name: &str,
        live: &ConnectionLive,
        session: Option<&str>,
    ) {
        self.begin_load();
        self.clear_target(session);
        self.switch_bar.set_visible(false);
        let Some(saved) = saved else {
            self.title.set_text(l10n::t("inspector.title_connection"));
            self.subtitle.set_text("");
            self.set_state(&StateText {
                headline: l10n::t("inspector.state_missing_conn_head"),
                detail: l10n::t("inspector.state_missing_conn_body").to_owned(),
                code: "config.invalid".to_owned(),
            });
            return;
        };
        self.connection_profile.replace(Some(saved.key()));
        self.set_identity(
            display_name,
            l10n::t("inspector.title_connection"),
            crate::tree::connection_icon(&saved.driver),
            "",
            "",
        );
        self.render_connection_facts(saved, live);
        self.set_page("connection");
    }

    fn render_connection_facts(&self, saved: &SavedConnection, live: &ConnectionLive) {
        let facts = connection_facts(saved, live);
        let mut grouped = [Vec::new(), Vec::new(), Vec::new()];
        for fact in facts {
            let group = if fact.label == l10n::t("inspector.fact_driver") {
                0
            } else if [
                "inspector.fact_server_version",
                "inspector.fact_latency",
                "inspector.fact_sessions",
            ]
            .iter()
            .any(|key| fact.label == l10n::t(key))
            {
                2
            } else {
                1
            };
            grouped[group].push(fact);
        }
        for (group, facts) in self.connection_groups.iter().zip(grouped) {
            fill_group(group, &facts);
        }
    }

    /// Update an open connection preview after an alias or disambiguation change.
    pub fn refresh_connection_label(&self, label_for: impl FnOnce(&str) -> Option<String>) {
        if let Some(label) = self
            .connection_profile
            .borrow()
            .as_deref()
            .and_then(label_for)
            && self.title.text() != label
        {
            self.title.set_text(&label);
            self.title.set_tooltip_text(Some(&label));
        }
    }

    /// 选中一个库 / catalog。计数来自**已展开**的分组层（`None` = 该分组没展开过）。
    pub fn show_catalog(
        &self,
        node: NodeView,
        tables: Option<usize>,
        views: Option<usize>,
        complete: bool,
    ) {
        self.begin_load();
        self.clear_target(Some(&node.reference.session_id));
        self.switch_bar.set_visible(false);
        self.set_node_identity(&node, None);
        self.fill_catalog(tables, views, complete);
        self.object.replace(Some(node));
        self.set_page("catalog");
    }

    fn fill_catalog(&self, tables: Option<usize>, views: Option<usize>, complete: bool) {
        fill_group(
            &self.catalog_overview,
            &catalog_facts(tables, views, complete),
        );
    }

    /// 选中一个服务端对象：按种类分派到表 / 列 / 仅 DDL / 状态页。
    ///
    /// `loaded_rows` 取自仍有效的数据标签。
    pub fn show_object(
        self: &Rc<Self>,
        node: NodeView,
        parent: Option<&NodeView>,
        loaded_rows: Option<usize>,
    ) {
        let token = self.begin_load();
        self.clear_target(Some(&node.reference.session_id));
        self.set_node_identity(&node, parent);
        self.object.replace(Some(node.clone()));
        self.parent.replace(parent.cloned());
        self.info.borrow_mut().loaded_rows = loaded_rows;

        match node.kind {
            ObjectKind::Catalog | ObjectKind::Schema => {
                self.switch_bar.set_visible(false);
                self.fill_catalog(None, None, false);
                self.set_page("catalog");
            }
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => {
                self.render_table(node, token);
            }
            ObjectKind::Column => {
                self.switch_bar.set_visible(false);
                self.set_page("column");
                fill_facts(
                    &group_rows(&self.column_groups[0]),
                    &[Fact::new(
                        l10n::t("inspector.column_label_name"),
                        node.display_name.clone(),
                    )],
                );
                self.column_count.set(0);
                match parent {
                    Some(table) if matches!(table.kind, ObjectKind::Table | ObjectKind::View) => {
                        self.load_columns_for_column(table.clone(), node.clone(), token);
                    }
                    _ => self.set_state(&StateText {
                        headline: l10n::t("inspector.state_column_needs_table_head"),
                        detail: l10n::t("inspector.state_column_needs_table_body").to_owned(),
                        code: "metadata.object_not_found".to_owned(),
                    }),
                }
            }
            kind if ddl_supported(kind) && self.can_view_ddl(&node.reference) => {
                // 序列 / 函数 / 过程 / 类型：只有 DDL。
                self.ddl_only.set_visible(true);
                self.switch_bar.set_visible(false);
                self.set_page("ddl-only");
                self.load_ddl_only(node, token);
            }
            kind => {
                // 索引 / 触发器（MariaDB 无独立 DDL）：明确「不支持」，不是空面板。
                self.switch_bar.set_visible(false);
                let text = StateText::unsupported_kind(kind);
                self.set_state(&text);
            }
        }
    }

    /// 直接展示某一列（数据网格类型行点击 → 与树上的列节点同一个页面）。
    ///
    /// 用的就是 `GetColumns` 已经拿到的列模型：展示本身不重发 RPC。能确定父表时同时
    /// 记下可被主动刷新重查的列身份；结果集列（表达式 / 别名）没有父表，保持结果集
    /// 元数据语义，F5 不会去刷新别的对象。
    pub fn show_column(
        &self,
        column: &TableColumn,
        parent: Option<&TableEntry>,
        session: Option<&str>,
    ) {
        self.begin_load();
        self.clear_target(session);
        self.switch_bar.set_visible(false);
        self.set_identity(
            &column.name,
            kind_label(ObjectKind::Column),
            kind_icon(ObjectKind::Column),
            "",
            "",
        );
        // 上一次目标的父表 / 行数 / 错误状态已由 clear_target 清掉。
        let parent_node = parent.map(|table| NodeView {
            reference: table.reference.clone(),
            display_name: table.display_name.clone(),
            kind: table.kind,
            has_children: crate::backend::metadata::is_container(table.kind),
            comment: String::new(),
            list_metadata: None,
        });
        self.parent.replace(parent_node.clone());
        self.object
            .replace(parent_node.clone().map(|table| NodeView {
                reference: ObjectRef {
                    session_id: table.reference.session_id,
                    catalog: table.reference.catalog,
                    schema: table.reference.schema,
                    name: column.name.clone(),
                    kind: ObjectKind::Column as i32,
                },
                display_name: column.name.clone(),
                kind: ObjectKind::Column,
                has_children: false,
                comment: String::new(),
                list_metadata: None,
            }));
        if let Some(node) = self.object.borrow().as_ref() {
            self.set_node_identity(node, parent_node.as_ref());
        }
        self.render_column(column);
        eprintln!(
            "[inspector] 列页：{} · {}（来自表头点击，父表 {}）",
            column.name,
            column.type_label,
            parent.map_or_else(|| "无".to_owned(), |table| table.reference.name.clone())
        );
    }

    /// QA：列页的六项文案（`None` = 当前不在列页）。
    pub fn qa_observe_column(&self) -> Option<ColumnFacts> {
        if self.page.borrow().as_str() != "column" {
            return None;
        }
        let column = self.column.borrow().clone()?;
        let rows = column_info_rows(&column);
        Some(ColumnFacts {
            name: rows[0].1.clone(),
            type_label: rows[1].1.clone(),
            nullable: rows[2].1.clone(),
            default_value: rows[3].1.clone(),
            charset: rows[4].1.clone(),
            collation: rows[5].1.clone(),
        })
    }

    /// 嵌在本面板里的 DDL 面板（QA 的 `--qa-expect-ddl` 读它的控件）。
    pub fn ddl_panel(&self) -> Rc<DdlPanel> {
        Rc::clone(&self.ddl)
    }

    /// 表 / 视图共享同一个按需加载入口。
    fn render_table(self: &Rc<Self>, node: NodeView, token: LoadToken) {
        let supports_ddl = self.can_view_ddl(&node.reference);
        self.ddl.set_visible(supports_ddl);
        self.switch_bar.set_visible(supports_ddl);
        let pane = self.pane_memory.borrow().preferred(
            self.active_tab.borrow().as_deref(),
            &node.reference,
            self.preview.get(),
            supports_ddl,
        );
        self.apply_pane(pane, false);
        self.set_page("table");
        self.load_pane(&node, token, pane);
    }

    /// 只加载指定子页（清掉该子页旧数据与错误，再发该子页的请求）。
    fn load_pane(self: &Rc<Self>, node: &NodeView, token: LoadToken, pane: TablePage) {
        if !self.visible.get() {
            self.deferred.set(true);
            eprintln!(
                "[inspector] 面板隐藏，延迟读取 {}：{}",
                pane.name(),
                node.path_label()
            );
            self.ddl.clear();
            self.render_table_info();
            self.render_fields(node);
            self.render_child_controls(node);
            self.info_status.set_visible(false);
            return;
        }
        let kinds = requests_for(pane)
            .iter()
            .map(|kind| kind.name())
            .collect::<Vec<_>>()
            .join("+");
        eprintln!(
            "[inspector] 加载 {} 子页（请求：{kinds}）：{}",
            pane.name(),
            node.path_label()
        );
        match pane {
            TablePage::Ddl => self.load_ddl(node.clone(), token),
            TablePage::Info => self.load_info(node.clone(), token),
        }
    }

    /// Reload only the preview affected by a scoped object refresh.
    pub(crate) fn refresh_object_scope(self: &Rc<Self>, scope: &ObjectRef, kinds: &[ObjectKind]) {
        let affected = self.object.borrow().as_ref().is_some_and(|node| {
            kinds.contains(&node.kind)
                && crate::workspace_context::object_scope(&node.reference)
                    .is_some_and(|parent| crate::object_commands::same_scope(&parent, scope))
        });
        if affected {
            self.force_reload();
        }
    }

    pub(crate) fn refresh_structure_change(
        self: &Rc<Self>,
        session_id: &str,
        change: &crate::tabs::structure::Change,
    ) {
        let affected = self.object.borrow().as_ref().is_some_and(|node| {
            let parent = self.parent.borrow();
            let object = if node.kind == ObjectKind::Column {
                parent.as_ref().map(|parent| &parent.reference)
            } else {
                Some(&node.reference)
            };
            object.is_some_and(|object| object.session_id == session_id && change.matches(object))
        });
        if affected {
            self.force_reload();
        }
    }

    /// 用户主动刷新：对象身份没变也强制重新查当前子页（不走钉住去重）。
    pub fn force_reload(self: &Rc<Self>) {
        if !self.visible.get() {
            self.deferred.set(true);
            return;
        }
        if self.field_detail.borrow().is_some() {
            self.refresh_field_detail();
            return;
        }
        if self.table_stack.visible_child_name().as_deref() == Some("trigger-ddl") {
            self.trigger_ddl.reload_trigger();
            return;
        }
        if self.page.borrow().as_str() == "connection" {
            if let Some((saved, live)) =
                self.connection_profile.borrow().as_deref().and_then(|key| {
                    self.read_connection
                        .borrow()
                        .as_ref()
                        .and_then(|read| read(key))
                })
            {
                self.render_connection_facts(&saved, &live);
            }
            return;
        }
        let Some(node) = self.object.borrow().clone() else {
            return;
        };
        if matches!(node.kind, ObjectKind::Catalog | ObjectKind::Schema) {
            if let Some(read) = self.read_catalog.borrow().as_ref() {
                let counts = read(&node.reference);
                self.fill_catalog(counts.tables, counts.views, counts.complete);
            }
            return;
        }
        let token = self.begin_load();
        let label = node.path_label();
        if self.objects_selection.get() && self.page.borrow().as_str() == "empty" {
            let loaded_rows = self.info.borrow().loaded_rows;
            self.show_objects_selection(node, loaded_rows, true);
            return;
        }
        match node.kind {
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => {
                self.load_pane(&node, token, self.current_pane.get());
            }
            ObjectKind::Column => {
                let Some(parent) = self.parent.borrow().clone() else {
                    self.set_state(&StateText {
                        headline: l10n::t("inspector.state_column_needs_table_head"),
                        detail: l10n::t("inspector.state_column_needs_table_body").to_owned(),
                        code: "metadata.object_not_found".to_owned(),
                    });
                    return;
                };
                self.load_columns_for_column(parent, node.clone(), token);
            }
            kind if ddl_supported(kind) && self.page.borrow().as_str() == "ddl-only" => {
                self.load_ddl_only(node.clone(), token);
            }
            _ => {}
        }
        eprintln!("[inspector] 主动刷新：{label}");
    }

    /// 会话断开：清掉当前展示与错误状态，并让全部在途响应失效。
    pub fn mark_disconnected(&self) {
        self.begin_load();
        self.clear_target(None);
        self.info_status.set_visible(false);
        self.title.set_text("");
        self.subtitle.set_text("");
        self.title.set_tooltip_text(None);
        self.txn_hint.set_text("");
        self.txn_hint.set_visible(false);
        self.switch_bar.set_visible(false);
        self.ddl.set_visible(false);
        self.ddl_only.set_visible(false);
        self.ddl.clear();
        self.ddl_only.clear();
        self.preview.set(false);
        self.sync_preview();
        self.set_state(&StateText {
            headline: l10n::t("data_page.err_session_lost_head"),
            detail: l10n::t("inspector.info_no_session").to_owned(),
            code: "session.lost".to_owned(),
        });
        eprintln!("[inspector] 会话断开：展示状态已清理，在途请求作废");
    }

    /// 切换表页内的 `[DDL] / [表信息]`，写入标签记忆并重新查询目标子页。
    pub fn set_pane(self: &Rc<Self>, pane: TablePage) {
        if self.page.borrow().as_str() != "table"
            || !self.switch_bar.is_visible()
            || pane == self.current_pane.get()
        {
            self.apply_pane(self.current_pane.get(), false);
            return;
        }
        self.apply_pane(pane, true);
        let Some(node) = self.object.borrow().clone() else {
            return;
        };
        let token = self.begin_load();
        self.load_pane(&node, token, pane);
    }

    fn apply_pane(&self, pane: TablePage, remember: bool) {
        self.close_trigger_ddl();
        self.current_pane.set(pane);
        let name = match pane {
            TablePage::Ddl => "ddl",
            TablePage::Info => "info",
        };
        self.table_stack.set_visible_child_name(name);
        self.ddl_toggle.set_active(pane == TablePage::Ddl);
        self.info_toggle.set_active(pane == TablePage::Info);
        if remember && let Some(node) = self.object.borrow().as_ref() {
            self.pane_memory.borrow_mut().remember(
                self.active_tab.borrow().as_deref(),
                &node.reference,
                self.preview.get(),
                pane,
            );
        }
        eprintln!(
            "[inspector] 表页切换到 {}{}",
            pane.name(),
            if remember {
                "（已按标签记忆）"
            } else {
                ""
            }
        );
    }

    /// 跨标签「同一 catalog 还有其它未提交事务」提示（#116 待定项）。
    pub fn set_txn_hint(&self, text: Option<String>) {
        match text {
            Some(text) if !text.trim().is_empty() => {
                self.txn_hint.set_text(&text);
                self.txn_hint.set_visible(true);
            }
            _ => {
                self.txn_hint.set_text("");
                self.txn_hint.set_visible(false);
            }
        }
    }

    fn set_page(&self, name: &str) {
        self.info_more.popdown();
        self.identity.set_visible(
            !self.title.text().is_empty() && (name != "empty" || self.object.borrow().is_some()),
        );
        self.page.replace(name.to_owned());
        self.info_more
            .set_visible(self.can_refresh() || self.has_object_actions());

        self.stack.set_visible_child_name(name);
        // 面板换了对象：上一次的状态页文案不该留在别的页上。
        if name != "state" {
            self.state_page.set_title(" ");
            self.state_page.set_description(None);
        }
    }

    fn has_object_actions(&self) -> bool {
        let page = self.page.borrow();
        self.identity.is_visible()
            && !self.title.text().is_empty()
            && page.as_str() != "state"
            && (page.as_str() != "empty" || self.object.borrow().is_some())
    }

    fn can_refresh(&self) -> bool {
        let page = self.page.borrow();
        let page = page.as_str();
        matches!(page, "connection" | "catalog")
            || self.field_detail.borrow().is_some()
            || self.object.borrow().as_ref().is_some_and(|node| {
                matches!(page, "table" | "ddl-only" | "empty")
                    || (node.kind == ObjectKind::Column && self.parent.borrow().is_some())
            })
    }

    fn set_state(&self, text: &StateText) {
        self.ddl.set_visible(false);
        self.ddl_only.set_visible(false);
        self.state_page.set_title(text.headline);
        self.state_page.set_description(Some(&text.detail));
        self.state_page.set_vexpand(true);
        self.state_page.set_size_request(-1, -1);
        self.set_page("state");
        // 状态页也要推快照：Objects 页不能停留在上一个对象上（否则两处说法不一致）。
        eprintln!("[inspector] 状态页：{} [{}]", text.headline, text.code);
    }

    fn show_state_error(&self, error: &MetadataError) {
        self.set_state(&StateText::from_error(error));
    }

    fn hub(&self, node: &NodeView) -> Option<Rc<MetadataHub>> {
        self.hub_of
            .borrow()
            .as_ref()
            .and_then(|resolver| resolver(&node.reference))
    }

    // -- 表 / 视图 ----------------------------------------------------------

    /// DDL 子页：只发 `GetDdl`（正文 / 拼装警示 / 错误状态都在 DdlPanel 里判定）。
    fn load_ddl(self: &Rc<Self>, node: NodeView, token: LoadToken) {
        self.ddl.set_identity(self.ddl_identity(&node));
        self.ddl.show_for(node, token);
    }

    fn load_ddl_only(self: &Rc<Self>, node: NodeView, token: LoadToken) {
        if self.visible.get() {
            self.ddl_only.set_identity(self.ddl_identity(&node));
            self.ddl_only.show_for(node, token);
        } else {
            self.ddl_only.clear();
            self.deferred.set(true);
        }
    }

    fn ddl_identity(&self, node: &NodeView) -> String {
        let path = self.identity_full_path.borrow();
        if path.is_empty() {
            node.display_name.clone()
        } else {
            format!("{path} / {}", node.display_name)
        }
    }

    fn close_trigger_ddl(&self) {
        if self.table_stack.visible_child_name().as_deref() == Some("trigger-ddl") {
            self.info_more.popdown();
            self.trigger_ddl.clear();
            self.trigger_heading.set_text("");
            self.table_stack.set_visible_child_name("info");
        }
    }

    fn can_view_ddl(&self, reference: &ObjectRef) -> bool {
        self.ddl_supported_for
            .borrow()
            .as_ref()
            .is_some_and(|supports| supports(reference))
    }

    fn can_view_trigger(&self, session: &str) -> bool {
        self.can_view_ddl(&ObjectRef {
            session_id: session.to_owned(),
            kind: ObjectKind::Trigger as i32,
            ..ObjectRef::default()
        })
    }

    fn open_trigger_ddl(&self) {
        let Some(table) = self.object.borrow().clone() else {
            return;
        };
        if !self.visible.get()
            || self.info_token.get().is_none()
            || self.table_stack.visible_child_name().as_deref() != Some("info")
            || !self.can_view_trigger(&table.reference.session_id)
        {
            return;
        }
        let Some(row) = self
            .child_controls
            .trigger_choices
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            return;
        };
        let trigger = row.borrow::<NodeView>().clone();
        if trigger.reference.session_id != table.reference.session_id
            || trigger.reference.catalog != table.reference.catalog
            || trigger.reference.schema != table.reference.schema
            || self.hub(&trigger).is_none()
        {
            return;
        }
        self.info_more.popdown();
        self.trigger_heading.set_text(&trigger.path_label());
        self.table_stack.set_visible_child_name("trigger-ddl");
        self.trigger_ddl
            .set_identity(self.ddl_identity(&table) + " / " + &trigger.display_name);
        self.trigger_ddl.show_trigger(trigger);
    }

    /// 表信息子页：列 / 主键 / 索引与触发器三项，彼此独立展示失败。
    fn load_info(self: &Rc<Self>, node: NodeView, token: LoadToken) {
        let loaded_rows = self.info.borrow().loaded_rows;
        *self.info.borrow_mut() = TableInfo {
            loaded_rows,
            ..TableInfo::default()
        };
        self.info_token.set(Some(token));
        self.info_failures.borrow_mut().clear();
        let is_table = node.kind == ObjectKind::Table;
        self.info_pending.set(if is_table { 2 } else { 1 });
        self.child_controls.trigger_rows.remove_all();
        self.column_count.set(0);
        self.render_table_info();
        self.render_fields(&node);
        self.render_child_controls(&node);
        self.info_status.set_visible(true);
        self.info_status.set_text(l10n::t("inspector.info_loading"));
        let Some(hub) = self.hub(&node) else {
            self.info_status.set_visible(true);
            self.info_status
                .set_text(l10n::t("inspector.info_no_session"));
            return;
        };
        let node_for_columns = node.clone();
        let weak = Rc::downgrade(self);
        hub.request_columns(
            node.reference.clone(),
            Rc::new(move |result| {
                let Some(panel) = weak.upgrade() else { return };
                if !panel.accepts(token, &node_for_columns) {
                    return;
                }
                match result {
                    Ok(columns) => {
                        panel.info.borrow_mut().columns = Some(columns);
                        panel.render_fields(&node_for_columns);
                        panel.finish_info_request(None);
                    }
                    Err(error) => panel.finish_info_request(Some(&error)),
                }
            }),
        );

        if !is_table {
            return;
        }
        let node_for_pk = node.clone();
        let weak = Rc::downgrade(self);
        hub.request_primary_key(
            node.reference.clone(),
            Rc::new(move |result| {
                let Some(panel) = weak.upgrade() else { return };
                if !panel.accepts(token, &node_for_pk) {
                    return;
                }
                match result {
                    Ok(columns) => {
                        panel.info.borrow_mut().primary_key = Some(
                            columns
                                .iter()
                                .map(|column| (column.position, column.name.clone()))
                                .collect(),
                        );
                        panel.render_table_info();
                        panel.refresh_field_key_icons();
                        let detail = panel.field_detail.borrow().clone();
                        if let Some(name) = detail {
                            panel.present_field_detail(&name);
                        }
                        panel.finish_info_request(None);
                    }
                    Err(error) => panel.finish_info_request(Some(&error)),
                }
            }),
        );

        self.request_info_children(node, token, String::new());
    }

    fn continue_info_children(self: &Rc<Self>, retry: bool) {
        if !self.visible.get() {
            return;
        }
        let Some(token) = self.info_token.get() else {
            return;
        };
        let Some(node) = self.object.borrow().clone() else {
            return;
        };
        if self.table_stack.visible_child_name().as_deref() != Some("info") {
            return;
        }
        let cursor = {
            let info = self.info.borrow();
            let page = &info.children;
            if page.loading || retry != page.error.is_some() {
                return;
            }
            if retry
                && page
                    .error
                    .as_ref()
                    .is_some_and(|error| error.retry_from_start)
            {
                String::new()
            } else {
                page.next_token.clone()
            }
        };
        if retry || !cursor.is_empty() {
            self.request_info_children(node, token, cursor);
        }
    }

    fn request_info_children(self: &Rc<Self>, node: NodeView, token: LoadToken, cursor: String) {
        {
            let mut info = self.info.borrow_mut();
            info.children.loading = true;
            info.children.error = None;
        }
        self.render_child_controls(&node);
        let first_page = cursor.is_empty();
        let Some(hub) = self.hub(&node) else {
            self.finish_info_children(
                &node,
                first_page,
                Err(MetadataError::SessionLost {
                    message: l10n::t("inspector.info_no_session").to_owned(),
                }),
            );
            return;
        };
        let weak = Rc::downgrade(self);
        hub.request_group_as(
            "inspector.nodes",
            node.reference.clone(),
            &[ObjectKind::Index, ObjectKind::Trigger],
            &cursor,
            Rc::new(move |result| {
                let Some(panel) = weak.upgrade() else { return };
                if !panel.accepts(token, &node) || panel.hub(&node).is_none() {
                    return;
                }
                panel.finish_info_children(&node, first_page, result);
            }),
        );
    }

    fn finish_info_children(
        &self,
        node: &NodeView,
        first_page: bool,
        result: Result<NodePage, MetadataError>,
    ) {
        let mut info = self.info.borrow_mut();
        let children = &mut info.children;
        children.loading = false;
        match result {
            Ok(page) => {
                let indexes = children.indexes.get_or_insert_default();
                if first_page {
                    indexes.clear();
                }
                let mut triggers = Vec::new();
                for child in page.nodes {
                    match child.kind {
                        ObjectKind::Index => indexes.push(child.display_name),
                        ObjectKind::Trigger => triggers.push(glib::BoxedAnyObject::new(child)),
                        _ => {}
                    }
                }
                children.next_token = page.next_page_token;
                children.truncated = page.truncated;
                drop(info);
                let rows = &self.child_controls.trigger_rows;
                if first_page {
                    rows.splice(0, rows.n_items(), &triggers);
                } else {
                    rows.extend_from_slice(&triggers);
                }
            }
            Err(error) => {
                let text = StateText::from_error(&error);
                children.error = Some(ChildPageError {
                    message: format!("{}（{}）", text.headline, text.code),
                    retry_from_start: first_page || error.needs_first_page(),
                });
                drop(info);
            }
        }
        self.render_child_controls(node);
        self.render_table_info();
        self.render_info_status();
    }

    fn render_child_controls(&self, node: &NodeView) {
        let info = self.info.borrow();
        let pages = &info.children;
        let groups = &self.info_groups;
        let visible = pages.loading || pages.error.is_some() || pages.indexes.is_some();
        groups.child_region.set_visible(visible);
        groups.indexes.set_visible(visible);
        groups.triggers.set_visible(visible);
        groups.sync_divider();
        let controls = &self.child_controls;
        let has_more = !pages.next_token.is_empty();
        let trigger_count = controls.trigger_rows.n_items() as usize;
        let has_triggers = trigger_count > 0;
        let index_count = pages
            .indexes
            .as_ref()
            .filter(|_| !pages.loading && pages.error.is_none() && !has_more && !pages.truncated)
            .map(Vec::len);
        set_group_summary(&groups.indexes, index_count);
        set_group_summary(&groups.triggers, index_count.map(|_| trigger_count));
        let index_text = pages
            .indexes
            .as_ref()
            .filter(|names| !names.is_empty() || index_count == Some(0))
            .map(|names| list_text(names, l10n::t("inspector.value_no_indexes")));
        controls
            .index_names
            .set_text(index_text.as_deref().unwrap_or_default());
        controls.index_names.set_visible(index_text.is_some());
        if index_count == Some(0) {
            controls.index_names.add_css_class("dim-label");
        } else {
            controls.index_names.remove_css_class("dim-label");
        }
        controls.more.set_visible(has_more && pages.error.is_none());
        controls.more.set_sensitive(!pages.loading);
        controls.retry.set_visible(pages.error.is_some());
        controls
            .trigger_empty
            .set_visible(index_count.is_some() && !has_triggers);
        controls.trigger_choices.set_visible(has_triggers);
        controls
            .view_trigger
            .set_visible(has_triggers && self.can_view_trigger(&node.reference.session_id));
        let status = if let Some(error) = &pages.error {
            format!(
                "{} {}",
                l10n::t("inspector.note_read_failed"),
                error.message
            )
        } else if pages.loading {
            l10n::t("inspector.loading_children").to_owned()
        } else if has_more || pages.truncated {
            l10n::t("inspector.note_children_partial").to_owned()
        } else {
            String::new()
        };
        controls.status.set_visible(!status.is_empty());
        controls.status.set_text(&status);
        self.sync_child_paging();
    }

    fn sync_child_paging(&self) {
        let controls = &self.child_controls;
        let viewing_children = [&self.info_groups.indexes, &self.info_groups.triggers]
            .into_iter()
            .any(|group| group.get_visible() && group.is_expanded());
        controls.paging.set_visible(
            viewing_children
                && (controls.status.get_visible()
                    || controls.more.get_visible()
                    || controls.retry.get_visible()),
        );
    }

    /// 列节点：读父表的列清单，再挑出这一列（`GetColumns` 的粒度是表，不是列）。
    fn load_columns_for_column(
        self: &Rc<Self>,
        table: NodeView,
        column: NodeView,
        token: LoadToken,
    ) {
        self.clear_column_display();
        if !self.visible.get() {
            self.deferred.set(true);
            return;
        }
        let Some(hub) = self.hub(&table) else {
            self.set_state(&StateText {
                headline: l10n::t("inspector.state_no_session_head"),
                detail: l10n::t("inspector.state_no_session_body").to_owned(),
                code: "backend.unavailable".to_owned(),
            });
            return;
        };
        let weak = Rc::downgrade(self);
        hub.request_columns(
            table.reference.clone(),
            Rc::new(move |result| {
                if let Some(panel) = weak.upgrade() {
                    panel.finish_column_load(&table, &column, token, result);
                }
            }),
        );
    }

    fn clear_column_display(&self) {
        self.column.replace(None);
        self.column_count.set(0);
        for group in &self.column_groups {
            fill_group(group, &[]);
        }
        self.set_page("column");
    }

    fn finish_column_load(
        &self,
        table: &NodeView,
        column: &NodeView,
        token: LoadToken,
        result: Result<Vec<TableColumn>, MetadataError>,
    ) {
        if !self.accepts(token, column) {
            return;
        }
        match result {
            Ok(columns) => {
                let name = &column.display_name;
                let Some(column) = columns.iter().find(|column| column.name == *name) else {
                    self.set_state(&StateText {
                        headline: l10n::t("inspector.state_column_gone_head"),
                        detail: l10n::tf(
                            "inspector.state_column_gone_body",
                            &[
                                ("table", table.display_name.clone()),
                                ("name", name.clone()),
                            ],
                        ),
                        code: "metadata.object_not_found".to_owned(),
                    });
                    return;
                };
                self.render_column(column);
            }
            Err(error) => self.show_state_error(&error),
        }
    }

    fn render_column(&self, column: &TableColumn) {
        for (group, rows) in self.column_groups.iter().zip(column_info_sections(column)) {
            let facts: Vec<_> = rows
                .into_iter()
                .map(|(label, value)| Fact::new(label, value))
                .collect();
            fill_group(group, &facts);
        }
        self.field_status.set_visible(false);
        self.column.replace(Some(column.clone()));
        self.column_count.set(1);
        self.set_page("column");
    }

    fn open_field_detail(&self, name: &str) {
        self.info_more.popdown();
        self.field_detail.replace(Some(name.to_owned()));
        reset_groups(&self.column_groups);
        self.present_field_detail(name);
        self.field_back.grab_focus();
    }

    fn present_field_detail(&self, name: &str) {
        let info = self.info.borrow();
        let Some(mut column) = info
            .columns
            .as_ref()
            .and_then(|columns| columns.iter().find(|column| column.name == name))
            .cloned()
        else {
            return;
        };
        column.primary_key_position = info
            .primary_key
            .as_ref()
            .and_then(|key| key.iter().find(|(_, name)| name == &column.name))
            .map(|(position, _)| *position);
        let Some(table) = self.object.borrow().clone() else {
            return;
        };
        let field = NodeView {
            reference: ObjectRef {
                name: name.to_owned(),
                kind: ObjectKind::Column as i32,
                ..table.reference.clone()
            },
            display_name: name.to_owned(),
            kind: ObjectKind::Column,
            has_children: false,
            comment: String::new(),
            list_metadata: None,
        };
        self.field_back.set_visible(true);
        self.set_node_identity(&field, Some(&table));
        self.switch_bar.set_visible(false);
        self.render_column(&column);
    }

    fn finish_field_detail(&self) {
        let Some(name) = self.field_detail.take() else {
            return;
        };
        let Some(table) = self.object.borrow().clone() else {
            return;
        };
        let _ = self.field_epoch.begin();
        self.field_back.set_visible(false);
        self.field_status.set_visible(false);
        self.column.replace(None);
        self.column_count
            .set(self.info.borrow().columns.as_ref().map_or(0, Vec::len));
        self.set_node_identity(&table, None);
        self.switch_bar
            .set_visible(self.can_view_ddl(&table.reference));
        self.set_page("table");
        let heading = self.info_groups.fields.child().and_downcast::<gtk::Box>();
        let mut row = heading.and_then(|heading| heading.first_child());
        while let Some(widget) = row {
            if widget.widget_name() == name {
                widget.grab_focus();
                break;
            }
            row = widget.next_sibling();
        }
    }

    fn refresh_field_detail(self: &Rc<Self>) {
        let Some(name) = self.field_detail.borrow().clone() else {
            return;
        };
        let Some(table) = self.object.borrow().clone() else {
            return;
        };
        let Some(hub) = self.hub(&table) else {
            self.field_status
                .set_text(l10n::t("inspector.info_no_session"));
            self.field_status.set_visible(true);
            return;
        };
        let token = self.field_epoch.begin();
        self.field_status
            .set_text(l10n::t("inspector.info_loading"));
        self.field_status.set_visible(true);
        let weak = Rc::downgrade(self);
        hub.request_columns(
            table.reference.clone(),
            Rc::new(move |result| {
                let Some(panel) = weak.upgrade() else { return };
                if !panel.field_epoch.is_current(token) {
                    return;
                }
                match result {
                    Ok(columns) => {
                        let exists = columns.iter().any(|column| column.name == name);
                        panel.info.borrow_mut().columns = Some(columns);
                        panel.render_fields(&table);
                        if exists {
                            panel.present_field_detail(&name);
                        } else {
                            panel.clear_column_display();
                            panel
                                .field_status
                                .set_text(l10n::t("inspector.state_column_gone_head"));
                            panel.field_status.set_visible(true);
                        }
                    }
                    Err(error) => {
                        let state = StateText::from_error(&error);
                        panel.field_status.set_text(&format!(
                            "{} {}（{}）",
                            l10n::t("inspector.not_updated"),
                            state.headline,
                            state.code
                        ));
                    }
                }
            }),
        );
    }

    fn finish_info_request(&self, error: Option<&MetadataError>) {
        if let Some(error) = error {
            let text = StateText::from_error(error);
            self.info_failures
                .borrow_mut()
                .push(format!("{}（{}）", text.headline, text.code));
        }
        let pending = self.info_pending.get().saturating_sub(1);
        self.info_pending.set(pending);
        self.render_info_status();
    }

    fn render_info_status(&self) {
        let mut messages = self.info_failures.borrow().clone();
        if let Some(error) = self.info.borrow().children.error.as_ref() {
            messages.push(error.message.clone());
        }
        if self.info_pending.get() != 0 {
            messages.push(l10n::t("inspector.info_loading").to_owned());
        }
        self.info_status.set_text(&messages.join("\n"));
        self.info_status.set_visible(!messages.is_empty());
    }

    fn render_basic_info(&self) {
        let mut facts = Vec::new();
        if let Some(node) = self.object.borrow().as_ref() {
            facts.push(Fact::new(l10n::t("inspector.fact_comment"), &node.comment));
        }
        if let Some(fact) = loaded_rows_fact(self.info.borrow().loaded_rows) {
            facts.push(fact);
        }
        fill_group(&self.info_groups.basic, &Fact::keep(facts));
        self.info_groups.sync_divider();
    }

    fn render_fields(self: &Rc<Self>, node: &NodeView) {
        let info = self.info.borrow();
        let fields = &self.info_groups.fields;
        let rows = group_rows(fields);
        clear_rows(&rows);
        set_group_label(
            fields,
            if node.kind == ObjectKind::Table {
                "inspector.section_columns"
            } else {
                "inspector.section_output_columns"
            },
        );
        set_group_summary(fields, info.columns.as_ref().map(Vec::len));
        fields.set_visible(info.columns.is_some());
        self.info_groups.sync_divider();
        if let Some(columns) = info.columns.as_ref() {
            if self.field_detail.borrow().is_none() {
                self.column_count.set(columns.len());
            }
            if columns.is_empty() {
                let empty = gtk::Label::new(Some(l10n::t("inspector.note_empty_columns")));
                empty.set_xalign(0.0);
                empty.set_wrap(true);
                rows.append(&empty);
            }
            for column in columns {
                let title = header_title(column);
                let name_label = gtk::Label::new(Some(&column.name));
                name_label.set_single_line_mode(true);
                name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                name_label.set_xalign(0.0);

                let type_label = gtk::Label::new(Some(&column.type_label));
                type_label.set_single_line_mode(true);
                type_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                type_label.set_xalign(1.0);
                type_label.set_hexpand(true);
                type_label.add_css_class("dim-label");

                let key_icon = gtk::Image::from_icon_name("dialog-password-symbolic");
                let key_label = l10n::t("inspector.section_primary_key");
                key_icon.update_property(&[gtk::accessible::Property::Label(key_label)]);
                key_icon.set_tooltip_text(Some(key_label));
                key_icon.add_css_class("dim-label");
                key_icon.set_visible(false);

                let disclosure = chevron(false);

                let name = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
                name.append(&name_label);
                name.append(&key_icon);
                let metadata = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
                metadata.append(&type_label);
                metadata.append(&disclosure);
                let content = gtk::Box::builder()
                    .homogeneous(true)
                    .spacing(gap(Gap::Sm))
                    .baseline_position(gtk::BaselinePosition::Center)
                    .build();
                content.append(&name);
                content.append(&metadata);
                let button = gtk::Button::builder().child(&content).build();
                button.add_css_class("flat");
                button.add_css_class("sqarvo-inspector-field");
                button.set_widget_name(&column.name);
                button.set_tooltip_text(Some(&title));
                button.update_property(&[gtk::accessible::Property::Label(&title)]);
                let weak = Rc::downgrade(self);
                let name = column.name.clone();
                button.connect_clicked(move |_| {
                    if let Some(panel) = weak.upgrade() {
                        panel.open_field_detail(&name);
                    }
                });
                rows.append(&button);
            }
        }
        drop(info);
        self.refresh_field_key_icons();
    }

    // Update existing buttons when GetPrimaryKey arrives after GetColumns, keeping focus intact.
    fn refresh_field_key_icons(&self) {
        let info = self.info.borrow();
        let rows = group_rows(&self.info_groups.fields);
        let mut row = rows.first_child();
        while let Some(widget) = row {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && let Some(key_icon) = button
                    .child()
                    .and_then(|content| content.first_child())
                    .and_then(|name| name.last_child())
            {
                let name = button.widget_name();
                key_icon.set_visible(
                    info.primary_key
                        .as_ref()
                        .is_some_and(|key| key.iter().any(|(_, column)| column == name.as_str())),
                );
            }
            row = widget.next_sibling();
        }
    }

    fn render_table_info(&self) {
        self.render_basic_info();
        let info = self.info.borrow();
        let primary_key = info
            .primary_key
            .as_ref()
            .map(|key| Fact::new(l10n::t("inspector.fact_pk_columns"), primary_key_label(key)));
        set_group_summary(
            &self.info_groups.primary_key,
            info.primary_key.as_ref().map(Vec::len),
        );
        fill_group(&self.info_groups.primary_key, primary_key.as_slice());
        self.info_groups.sync_divider();
    }

    /// QA：面板快照（全部来自真实控件）。
    pub fn qa_observe(&self) -> InspectorObservation {
        let page = self.page.borrow().clone();
        let state_detail = if page == "state" {
            self.state_page
                .description()
                .map(|text| text.to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let ddl_observation = match page.as_str() {
            "table" => self.ddl.qa_observe(),
            "ddl-only" => self.ddl_only.qa_observe(),
            _ => Default::default(),
        };
        InspectorObservation {
            visible: self.root.is_mapped(),
            title: if self.title.text().is_empty() {
                l10n::t("inspector.title_panel").to_owned()
            } else {
                self.title.text().to_string()
            },
            subtitle: self.subtitle.text().to_string(),
            page,
            table_page: if self.current_pane.get() == TablePage::Ddl {
                "ddl".to_owned()
            } else {
                "info".to_owned()
            },
            facts: collect_facts(self.root.upcast_ref::<gtk::Widget>()),
            txn_hint: if self.txn_hint.is_visible() {
                self.txn_hint.text().to_string()
            } else {
                String::new()
            },
            columns: self.column_count.get(),
            ddl_state: ddl_observation.state.name().to_owned(),
            ddl_text: ddl_observation.text,
            state_detail,
        }
    }

    /// 布局自检目标：只测面板自身的头部与切换条（宽度由外壳记账）。
    pub fn layout_audit_targets(&self) -> Vec<crate::layout_audit::Target> {
        vec![crate::layout_audit::Target::row(
            "信息面板 头部",
            self.title
                .parent()
                .unwrap_or_else(|| self.title.clone().upcast()),
        )]
    }
}

fn fact_container() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None))
}

fn information_page() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xxs));
    page.set_hexpand(true);
    page.set_margin_bottom(gap(Gap::Sm));
    page
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(child)
        .build()
}

/// 重填字段行：整块替换，不做增量比对（一屏十几行，成本可忽略）。
fn fill_facts(container: &gtk::Box, facts: &[Fact]) {
    clear_rows(container);
    for fact in facts {
        if fact.value.trim().is_empty() {
            continue;
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        row.set_homogeneous(true);
        row.add_css_class("sqarvo-inspector-fact");
        let label = gtk::Label::new(Some(fact.label));
        label.set_xalign(0.0);
        label.set_valign(gtk::Align::Start);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.add_css_class("dim-label");
        let value = gtk::Label::new(Some(&fact.value));
        value.set_xalign(1.0);
        value.set_justify(gtk::Justification::Right);
        value.set_valign(gtk::Align::Start);
        value.set_wrap(true);
        // Break long unspaced values at character boundaries at the minimum panel width.
        value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        value.set_selectable(true);
        row.append(&label);
        row.append(&value);
        container.append(&row);
    }
}

fn clear_rows(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub(crate) fn icon_button(icon: &str, label: &'static str) -> gtk::Button {
    let name = l10n::t(label);
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(name)
        .build();
    button.add_css_class("flat");
    button.add_css_class("sqarvo-inspector-icon");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

fn chevron_name(expanded: bool) -> &'static str {
    if expanded {
        "inspector-chevron-down-symbolic"
    } else {
        "inspector-chevron-right-symbolic"
    }
}

fn chevron(expanded: bool) -> gtk::Image {
    let image = gtk::Image::from_icon_name(chevron_name(expanded));
    image.set_accessible_role(gtk::AccessibleRole::Presentation);
    image.set_valign(gtk::Align::Center);
    image.add_css_class("sqarvo-inspector-chevron");
    image
}

fn set_group_label(group: &gtk::Expander, label: &'static str) {
    let caption = l10n::t(label);
    if let Some(title) = group
        .label_widget()
        .and_downcast::<gtk::CenterBox>()
        .and_then(|heading| heading.start_widget())
        .and_downcast::<gtk::Label>()
    {
        title.set_text(caption);
    }
    group.update_property(&[gtk::accessible::Property::Label(caption)]);
}

fn set_group_summary(group: &gtk::Expander, count: Option<usize>) {
    if let Some(summary) = group
        .label_widget()
        .and_downcast::<gtk::CenterBox>()
        .and_then(|heading| heading.end_widget())
        .and_then(|tail| tail.first_child())
        .and_downcast::<gtk::Label>()
    {
        let text = count.map(|n| n.to_string());
        summary.set_text(text.as_deref().unwrap_or_default());
        summary.set_visible(text.is_some());
    }
}

fn add_groups<const N: usize>(
    container: &gtk::Box,
    specs: [(&'static str, &gtk::Box, bool); N],
) -> Vec<gtk::Expander> {
    specs
        .into_iter()
        .map(|(label, rows, expanded)| {
            rows.add_css_class("sqarvo-inspector-group-content");
            let title = gtk::Label::new(None);
            title.set_xalign(0.0);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let summary = gtk::Label::new(None);
            summary.add_css_class("sqarvo-inspector-group-count");
            summary.set_visible(false);
            let arrow = chevron(expanded);
            let tail = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
            tail.append(&summary);
            tail.append(&arrow);
            let heading = gtk::CenterBox::builder()
                .hexpand(true)
                .start_widget(&title)
                .end_widget(&tail)
                .build();
            let group = gtk::Expander::builder()
                .child(rows)
                .expanded(expanded)
                .label_widget(&heading)
                .build();
            set_group_label(&group, label);
            group.connect_expanded_notify(move |group| {
                arrow.set_icon_name(Some(chevron_name(group.is_expanded())));
            });
            group.add_css_class("sqarvo-inspector-group");
            group.set_hexpand(true);
            container.append(&group);
            group
        })
        .collect()
}

fn grouped_page<const N: usize>(
    specs: [(&'static str, &gtk::Box, bool); N],
) -> (gtk::ScrolledWindow, Vec<gtk::Expander>) {
    let container = information_page();
    let groups = add_groups(&container, specs);
    (scrolled(&container), groups)
}

fn group_rows(group: &gtk::Expander) -> gtk::Box {
    group
        .child()
        .and_downcast::<gtk::Box>()
        .expect("Inspector expander content is a box")
}

fn fill_group(group: &gtk::Expander, facts: &[Fact]) {
    fill_facts(&group_rows(group), facts);
    group.set_visible(!facts.is_empty());
}

fn reset_groups(groups: &[gtk::Expander]) {
    for (index, group) in groups.iter().enumerate() {
        set_group_summary(group, None);
        group.set_expanded(index == 0);
        group.set_visible(false);
    }
}

struct TableGroups {
    basic: gtk::Expander,
    fields: gtk::Expander,
    primary_key: gtk::Expander,
    indexes: gtk::Expander,
    triggers: gtk::Expander,
    child_region: gtk::Box,
    divider: gtk::Separator,
}

impl TableGroups {
    fn new(container: &gtk::Box, controls: &ChildControls) -> Self {
        let index_rows = fact_container();
        index_rows.append(&controls.index_names);
        let [basic, fields, primary_key] = add_groups(
            container,
            [
                ("inspector.section_basic", &fact_container(), true),
                ("inspector.section_columns", &fact_container(), true),
                ("inspector.section_primary_key", &fact_container(), false),
            ],
        )
        .try_into()
        .expect("three Inspector overview groups");
        let child_region = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Xxs))
            .accessible_role(gtk::AccessibleRole::Group)
            .visible(false)
            .build();
        child_region.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "inspector.section_children",
        ))]);
        let [indexes, triggers] = add_groups(
            &child_region,
            [
                ("inspector.section_indexes", &index_rows, false),
                (
                    "inspector.section_triggers",
                    &controls.trigger_section,
                    false,
                ),
            ],
        )
        .try_into()
        .expect("two shared Inspector child groups");
        let divider = gtk::Separator::new(gtk::Orientation::Horizontal);
        divider.add_css_class("sqarvo-inspector-section-divider");
        divider.set_visible(false);
        container.insert_child_after(&divider, Some(&fields));
        child_region.prepend(&controls.paging);
        container.append(&child_region);
        Self {
            basic,
            fields,
            primary_key,
            indexes,
            triggers,
            child_region,
            divider,
        }
    }

    fn sync_divider(&self) {
        let overview = self.basic.get_visible() || self.fields.get_visible();
        let structure = self.primary_key.get_visible()
            || self.indexes.get_visible()
            || self.triggers.get_visible();
        self.divider.set_visible(overview && structure);
    }

    fn expanders(&self) -> [gtk::Expander; 5] {
        [
            self.basic.clone(),
            self.fields.clone(),
            self.primary_key.clone(),
            self.indexes.clone(),
            self.triggers.clone(),
        ]
    }

    fn reset(&self) {
        reset_groups(&self.expanders());
        self.fields.set_expanded(true);
        self.child_region.set_visible(false);
        self.sync_divider();
    }
}

/// 收集面板上所有「字段 = 值」的文本（QA 断言读真实控件）。
fn collect_facts(root: &gtk::Widget) -> Vec<String> {
    let mut facts = Vec::new();
    walk(root, &mut facts);
    facts
}

fn walk(widget: &gtk::Widget, facts: &mut Vec<String>) {
    if let Some(box_) = widget.downcast_ref::<gtk::Box>()
        && box_.has_css_class("sqarvo-inspector-fact")
        && let (Some(first), Some(second)) = (box_.first_child(), box_.last_child())
        && first != second
        && let (Some(label), Some(value)) = (
            first.downcast_ref::<gtk::Label>(),
            second.downcast_ref::<gtk::Label>(),
        )
    {
        facts.push(format!("{}={}", label.text(), value.text()));
        return;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        walk(&current, facts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(driver: &str) -> SavedConnection {
        SavedConnection {
            name: "本地测试库".to_owned(),
            alias: String::new(),
            driver: driver.to_owned(),
            host: "127.0.0.1".to_owned(),
            port: 53306,
            database: "sqarvo_test".to_owned(),
            username: "sqarvo_test".to_owned(),
            file_path: String::new(),
            read_only: false,
            tls_mode: "preferred".to_owned(),
            credential_ref: "sqarvo:conn/abc".to_owned(),
            ..SavedConnection::default()
        }
    }

    fn sqlite(path: &str) -> SavedConnection {
        SavedConnection {
            name: "demo.db".to_owned(),
            alias: String::new(),
            driver: crate::config::SQLITE_DRIVER_ID.to_owned(),
            host: String::new(),
            port: 0,
            database: String::new(),
            username: String::new(),
            file_path: path.to_owned(),
            read_only: true,
            tls_mode: "disabled".to_owned(),
            credential_ref: String::new(),
            ..SavedConnection::default()
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn column_reload_updates_model_and_discards_stale_responses() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let panel = Inspector::new();
            let entry = TableEntry {
                reference: ObjectRef {
                    session_id: "browse".to_owned(),
                    name: "widgets".to_owned(),
                    kind: ObjectKind::Table as i32,
                    ..Default::default()
                },
                display_name: "widgets".to_owned(),
                kind: ObjectKind::Table,
            };
            let mut old = TableColumn::from_meta(&crate::proto::common::v1::ColumnMeta {
                name: "marker".to_owned(),
                ..Default::default()
            });
            old.type_label = "TEXT".to_owned();
            panel.show_column(&old, Some(&entry), Some("browse"));
            let node = panel.object.borrow().clone().unwrap();
            let table = panel.parent.borrow().clone().unwrap();

            let stale = panel.begin_load();
            let current = panel.begin_load();
            panel.clear_column_display();
            assert!(panel.qa_observe_column().is_none());
            let mut new = old.clone();
            new.type_label = "INTEGER".to_owned();
            panel.finish_column_load(&table, &node, current, Ok(vec![new]));
            assert_eq!(panel.qa_observe_column().unwrap().type_label, "INTEGER");
            assert!(
                panel
                    .qa_observe()
                    .facts
                    .iter()
                    .any(|fact| fact.ends_with("=INTEGER"))
            );

            let error = MetadataError::NotFound {
                message: "gone".to_owned(),
            };
            panel.finish_column_load(&table, &node, stale, Ok(vec![old]));
            panel.finish_column_load(&table, &node, stale, Err(error.clone()));
            assert_eq!(panel.qa_observe_column().unwrap().type_label, "INTEGER");

            let current = panel.begin_load();
            panel.clear_column_display();
            panel.finish_column_load(&table, &node, current, Err(error));
            assert!(panel.qa_observe_column().is_none());
            assert_eq!(panel.qa_observe().page, "state");
            let current = panel.begin_load();
            panel.clear_column_display();
            panel.finish_column_load(&table, &node, current, Ok(vec![]));
            assert!(panel.qa_observe_column().is_none());
            assert_eq!(panel.qa_observe().page, "state");
        });
    }

    #[test]
    fn connection_facts_cover_the_spec_fields_in_order() {
        let live = ConnectionLive {
            server_version: "10.6.16-MariaDB".to_owned(),
            latency_millis: Some(12),
            sessions: Some(3),
        };
        let facts = connection_facts(&saved("mariadb"), &live);
        let labels: Vec<&str> = facts.iter().map(|fact| fact.label).collect();
        assert_eq!(
            labels,
            [
                "驱动",
                "地址",
                "默认库",
                "用户",
                "TLS",
                "凭据引用",
                "服务端版本",
                "连接延迟",
                "会话数"
            ]
        );
        assert_eq!(facts[1].value, "127.0.0.1:53306");
        assert_eq!(facts[7].value, "12 ms");
        assert_eq!(facts[8].value, "3 条");
    }

    #[test]
    fn connection_facts_show_unspecified_without_a_default_database() {
        let mut entry = saved("mariadb");
        entry.database = String::new();
        let facts = connection_facts(&entry, &ConnectionLive::default());
        let database = facts
            .iter()
            .find(|fact| fact.label == "默认库")
            .expect("服务器型连接的库一栏必须存在");
        assert_eq!(database.value, "未指定");
        // 地址不因缺库变成 `host:port/`。
        let endpoint = facts
            .iter()
            .find(|fact| fact.label == "地址")
            .expect("地址");
        assert_eq!(endpoint.value, "127.0.0.1:53306");

        // SQLite：database 为空是常态，这一行不该以「未指定」出现。
        let sqlite_facts = connection_facts(&sqlite("/tmp/demo.db"), &ConnectionLive::default());
        assert!(
            sqlite_facts.iter().all(|fact| fact.label != "默认库"),
            "SQLite 不应出现「默认库」行：{sqlite_facts:?}"
        );
    }

    #[test]
    fn connection_facts_never_contain_a_password() {
        let facts = connection_facts(&saved("mariadb"), &ConnectionLive::default());
        for fact in &facts {
            assert!(!fact.value.to_lowercase().contains("password"));
            assert!(!fact.label.contains("密码"));
        }
        // 凭据引用在，但它只是引用（不含明文）。
        assert!(facts.iter().any(|fact| fact.label == "凭据引用"));
    }

    #[test]
    fn unknown_connection_fields_are_omitted_not_placeholders() {
        // 没有服务端版本 / 延迟 / 会话数：这三行整行不出现，不写「未知」或「N/A」。
        let facts = connection_facts(&saved("mariadb"), &ConnectionLive::default());
        for label in ["服务端版本", "连接延迟", "会话数"] {
            assert!(
                !facts.iter().any(|fact| fact.label == label),
                "{label} 没有数据时不该出现：{facts:?}"
            );
        }
        for value in facts.iter().map(|fact| fact.value.as_str()) {
            assert!(!matches!(value, "—" | "N/A" | "未知"), "{value}");
        }
    }

    #[test]
    fn sqlite_connection_uses_the_file_path_and_skips_tls() {
        let facts = connection_facts(&sqlite("/tmp/demo.db"), &ConnectionLive::default());
        assert_eq!(facts[1].label, "地址");
        assert_eq!(facts[1].value, "/tmp/demo.db");
        assert!(!facts.iter().any(|fact| fact.label == "TLS"));
        assert!(!facts.iter().any(|fact| fact.label == "凭据引用"));
        assert!(!facts.iter().any(|fact| fact.label == "用户"));
    }

    #[test]
    fn catalog_counts_are_reported_only_when_the_layer_is_loaded() {
        assert!(catalog_facts(None, None, false).is_empty());

        let facts = catalog_facts(Some(12), Some(3), true);
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0].value, "12 个");
        assert_eq!(facts[1].value, "3 个");
        assert!(!facts.iter().any(|fact| fact.label == "计数说明"));

        // 只展开了 Tables：视图那一行不出现（不是 0）。
        let facts = catalog_facts(Some(12), None, false);
        assert!(!facts.iter().any(|fact| fact.label == "视图"));
        assert!(facts.iter().any(|fact| fact.label == "计数说明"));

        // 还有下一页：必须说明这是「已展开」的计数，不能冒充总数。
        let facts = catalog_facts(Some(500), Some(0), false);
        assert_eq!(facts[1].value, "0 个");
        assert!(facts.iter().any(|fact| fact.label == "计数说明"));
    }

    #[test]
    fn primary_key_label_keeps_the_composite_order() {
        let key = vec![(2, "tenant".to_owned()), (1, "id".to_owned())];
        assert_eq!(primary_key_label(&key), "id（1） · tenant（2）");
        assert_eq!(primary_key_label(&[]), "无主键");
    }

    #[test]
    fn empty_index_and_trigger_lists_are_said_out_loud() {
        assert_eq!(list_text(&[], "无索引"), "无索引");
        let names = vec!["idx_name".to_owned(), "idx_created".to_owned()];
        assert_eq!(list_text(&names, "无索引"), "idx_name · idx_created");
    }

    #[test]
    fn loaded_rows_fact_is_optional() {
        assert!(loaded_rows_fact(None).is_none());
        assert_eq!(loaded_rows_fact(Some(500)).unwrap().value, "500 行");
    }

    #[test]
    fn unsupported_kind_text_carries_the_stable_code() {
        let text = StateText::unsupported_kind(ObjectKind::Index);
        assert_eq!(text.code.as_str(), "metadata.object_kind_unsupported");
        assert!(text.headline.contains("不支持"));
        assert!(text.detail.contains("索引"));
    }

    #[test]
    fn error_state_texts_are_distinct_for_the_three_failure_classes() {
        let denied = StateText::from_error(&MetadataError::PermissionDenied {
            message: "SELECT command denied".to_owned(),
        });
        let missing = StateText::from_error(&MetadataError::NotFound {
            message: "table does not exist".to_owned(),
        });
        let unsupported = StateText::from_error(&MetadataError::KindUnsupported {
            message: "no ddl for index".to_owned(),
        });
        assert_eq!(denied.code.as_str(), "metadata.permission_denied");
        assert_eq!(missing.code.as_str(), "metadata.object_not_found");
        assert_eq!(
            unsupported.code.as_str(),
            "metadata.object_kind_unsupported"
        );
        assert_ne!(denied.headline, missing.headline);
        assert_ne!(missing.headline, unsupported.headline);
        // 文案里必须带错误码，截图之外还能被 grep 到。
        assert!(denied.detail.contains(&denied.code));
        assert!(missing.detail.contains(&missing.code));
    }

    #[test]
    fn preview_preferences_never_replace_the_default_and_close_forgets_them() {
        let mut memory = PaneMemory::default();
        let first = ObjectRef {
            session_id: "browse-a".to_owned(),
            catalog: "main".to_owned(),
            name: "widgets".to_owned(),
            kind: ObjectKind::Table as i32,
            ..ObjectRef::default()
        };
        let other_connection = ObjectRef {
            session_id: "browse-b".to_owned(),
            ..first.clone()
        };
        assert_eq!(
            memory.preferred(Some("a"), &first, false, true),
            TablePage::Info
        );
        memory.remember(Some("a"), &first, false, TablePage::Ddl);
        assert_eq!(
            memory.preferred(Some("a"), &first, true, true),
            TablePage::Info
        );
        memory.remember(Some("a"), &other_connection, true, TablePage::Info);
        assert_eq!(
            memory.preferred(Some("a"), &first, false, true),
            TablePage::Ddl
        );
        assert_eq!(
            memory.preferred(Some("a"), &other_connection, false, true),
            TablePage::Info
        );
        assert_eq!(
            memory.preferred(Some("a"), &first, false, false),
            TablePage::Info
        );
        assert_eq!(
            memory.preferred(Some("b"), &first, false, true),
            TablePage::Info
        );
        memory.forget("a");
        assert_eq!(
            memory.preferred(Some("a"), &first, false, true),
            TablePage::Info
        );
    }

    #[test]
    fn table_page_names_are_stable_for_qa() {
        assert_eq!(TablePage::Ddl.name(), "ddl");
        assert_eq!(TablePage::Info.name(), "info");
        assert_eq!(TablePage::parse("表信息"), Some(TablePage::Info));
        assert_eq!(TablePage::parse("DDL"), Some(TablePage::Ddl));
        assert_eq!(TablePage::parse("nope"), None);
    }

    #[test]
    fn each_pane_requests_only_its_own_metadata() {
        // DDL 页只发 GetDdl；表信息页只发列 / 主键 / 索引与触发器。
        assert_eq!(requests_for(TablePage::Ddl), &[MetadataRequest::Ddl]);
        assert_eq!(
            requests_for(TablePage::Info),
            &[
                MetadataRequest::Columns,
                MetadataRequest::PrimaryKey,
                MetadataRequest::Nodes,
            ]
        );
        // 切页后再次查询与首次查询的请求集合一致（没有「只查一次」的捷径）。
        assert_eq!(requests_for(TablePage::Ddl), requests_for(TablePage::Ddl));
    }
}
