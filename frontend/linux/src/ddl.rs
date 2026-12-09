//! DDL 面板（#86）：显示 `GetDdl` 的结果。
//!
//! Inspector 使用同一个只读 SQL 控件展示原文、复制及在独立窗口查看快照。
//! `exact = false` 的警示保留在两个显示位置。
//!
//! 正文只读、可选中及复制，保留原文与横纵滚动。加载、空响应、错误及不支持分别显示。
//! 每次 `show_for` 发起新的读取，旧响应在更新控件前校验代次。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

use crate::backend::metadata::{DdlView, MetadataError, MetadataHub, NodeView, kind_label};
use crate::inspector::icon_button;
use crate::l10n;
use crate::layout::{Gap, gap};
use crate::proto::services::v1::ObjectRef;
use crate::sql_editor::SqlEditor;

fn inspector_editor() -> SqlEditor {
    let editor = SqlEditor::new_ddl_panel();
    let view = editor.view();
    view.set_monospace(true);
    view.remove_css_class("sqarvo-panel-text");
    view.add_css_class("sqarvo-inspector-ddl-text");
    view.set_left_margin(gap(Gap::Md));
    view.set_right_margin(gap(Gap::Md));
    editor
}

/// 按对象的会话找元数据通道（多连接下 DDL 走对象**自己**那条浏览会话）。
pub type HubResolver = Rc<dyn Fn(&ObjectRef) -> Option<Rc<MetadataHub>>>;

/// 一次加载周期的令牌。
///
/// 与对象身份**正交**：A → B → A 的第三次加载会拿到新令牌，第一次 A 的迟到响应
/// 依然过期。任何新加载、换对象、换子页、主动刷新、断连都会开启新周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadToken(u64);

/// 加载周期计数器：新周期使此前的全部令牌失效。
///
/// 信息面板与它内嵌的两个 DDL 面板共用同一份计数器，因此表信息页的加载也会让
/// 上一条 DDL 请求失效，反之亦然。
#[derive(Debug, Default)]
pub struct LoadEpoch(std::cell::Cell<u64>);

impl LoadEpoch {
    /// 开启一个新周期，返回该周期的令牌。
    #[must_use]
    pub fn begin(&self) -> LoadToken {
        let next = self.0.get() + 1;
        self.0.set(next);
        LoadToken(next)
    }

    /// 令牌是否仍属于当前周期。
    #[must_use]
    pub fn is_current(&self, token: LoadToken) -> bool {
        self.0.get() == token.0
    }

    /// 响应是否可应用到当前展示：令牌必须是当前周期，且仍是该面板最近一次加载发出的。
    #[must_use]
    pub fn accepts(&self, token: LoadToken, expected: Option<LoadToken>) -> bool {
        expected == Some(token) && self.is_current(token)
    }
}

/// DDL 面板的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DdlState {
    /// 还没请求。
    #[default]
    Idle,
    /// 正在读取。
    Loading,
    /// 有内容。
    Ready,
    /// 成功但 DDL 为空。
    Empty,
    /// 失败。
    Error,
    /// 该对象 / 该层级不支持 DDL。
    Unsupported,
}

impl DdlState {
    /// 日志与断言用的名字。
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Empty => "empty",
            Self::Error => "error",
            Self::Unsupported => "unsupported",
        }
    }
}

/// QA 从面板控件上读回的快照（断言读真实控件，不读状态机）。
///
/// 只保留控件上真实存在的东西：来源徽标、「复制」按钮与来源说明行在 v0.2.3.3 已从
/// 界面移除，对应字段一并删除——留着它们只会让断言读一份没有控件承载的状态，永远
/// 是绿的。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DdlObservation {
    /// 面板是否可见。
    pub visible: bool,
    /// DDL 正文（只读文本视图的缓冲区）。
    pub text: String,
    /// 状态。
    pub state: DdlState,
}

// 面板 CSS：拼装警示必须一眼可分辨（琥珀）。
//
// 与 `results.rs` / `data_page.rs` 一样：每个模块自己装一次，用 `OnceLock`
// 保证不会重复添加（重复添加会让样式叠加，颜色越来越深）。
thread_local! {
    /// DDL 面板附加样式的 provider（切档时用同一个句柄重载）。
    static STYLE_PROVIDER: std::cell::RefCell<Option<gtk::CssProvider>> =
        const { std::cell::RefCell::new(None) };
}

const STYLESHEET: &str = r#"label.sqarvo-ddl-synth { color: @warning_color; }"#;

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
    provider.load_from_string(STYLESHEET);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    STYLE_PROVIDER.with(|slot| *slot.borrow_mut() = Some(provider));
}

/// 切档时重载 DDL 面板样式（这份样式没有尺寸，但仍与其他附加样式同一条重载路径，
/// 将来加尺寸时不会漏掉）。
pub(crate) fn reload_css() {
    STYLE_PROVIDER.with(|slot| {
        if let Some(provider) = slot.borrow().as_ref() {
            provider.load_from_string(STYLESHEET);
        }
    });
}

/// DDL 面板（嵌在信息面板里：没有自己的标题、关闭按钮与固定高度）。
pub struct DdlPanel {
    root: gtk::Box,
    stack: gtk::Stack,
    state_page: adw::StatusPage,
    spinner: gtk::Spinner,
    /// 只在 `exact = false`（客户端拼装）时出现的警示行。
    warning: gtk::Label,
    editor: SqlEditor,
    /// 按对象自己的会话找元数据通道：两条连接各看各的 DDL（#114）。
    hub_of: RefCell<Option<HubResolver>>,
    current: RefCell<Option<NodeView>>,
    state: Cell<DdlState>,
    /// 面板是否被用户打开着（由 ui.rs 的 revealer 状态驱动，这里只记一份）。
    visible: Cell<bool>,
    /// 与信息面板共用的加载周期：过期响应不得碰控件。
    epoch: Rc<LoadEpoch>,
    /// 本面板最近一次加载的令牌。
    token: Cell<Option<LoadToken>>,
    actions: Option<DdlActions>,
    identity: RefCell<String>,
    original: RefCell<Option<Rc<str>>>,
}

/// A retired metadata route settles a dialog that was still waiting for its reply.
struct GuardedLoad {
    panel: std::rc::Weak<DdlPanel>,
    token: LoadToken,
}

impl Drop for GuardedLoad {
    fn drop(&mut self) {
        if let Some(panel) = self.panel.upgrade()
            && panel.epoch.accepts(self.token, panel.token.get())
            && panel.state.get() == DdlState::Loading
        {
            panel.set_state(
                DdlState::Error,
                l10n::t("data_page.ddl_no_session_title"),
                l10n::t("data_page.ddl_no_session_desc"),
            );
        }
    }
}

enum Mode {
    Plain,
    Inspector,
    Trigger,
}

struct DdlActions {
    heading: gtk::Label,
    copy: gtk::Button,
    copy_tooltip: &'static str,
    retry: Option<gtk::Button>,
    enlarge: gtk::Button,
}

impl DdlPanel {
    /// 构建面板（与信息面板共用一份加载周期计数器）。
    pub fn new(epoch: Rc<LoadEpoch>) -> Rc<Self> {
        Self::build(epoch, Mode::Plain)
    }

    pub(crate) fn for_inspector(epoch: Rc<LoadEpoch>) -> Rc<Self> {
        Self::build(epoch, Mode::Inspector)
    }

    /// Table Info's trigger viewer has its own request lifetime and can copy raw DDL.
    pub fn for_trigger() -> Rc<Self> {
        Self::build(Rc::new(LoadEpoch::default()), Mode::Trigger)
    }

    fn build(epoch: Rc<LoadEpoch>, mode: Mode) -> Rc<Self> {
        let plain = matches!(mode, Mode::Plain);
        let warning = gtk::Label::new(None);
        warning.set_xalign(0.0);
        warning.set_wrap(true);
        warning.set_visible(false);
        if plain {
            warning.set_margin_top(gap(Gap::Sm));
            warning.set_margin_bottom(gap(Gap::Xxs));
            warning.set_margin_end(gap(Gap::Lg));
            warning.add_css_class("caption");
        }
        warning.add_css_class("sqarvo-ddl-synth");

        let editor = if plain {
            SqlEditor::new_ddl_panel()
        } else {
            inspector_editor()
        };

        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);
        spinner.set_margin_top(gap(Gap::Page));
        spinner.set_margin_bottom(gap(Gap::Page));

        let state_page = adw::StatusPage::new();
        state_page.set_vexpand(true);
        state_page.set_child(Some(&spinner));

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        if plain {
            stack.add_named(editor.widget(), Some("text"));
        } else {
            let frame = gtk::Frame::builder().child(editor.widget()).build();
            frame.add_css_class("sqarvo-inspector-ddl-frame");
            stack.add_named(&frame, Some("text"));
        }
        stack.add_named(&state_page, Some("state"));
        stack.set_visible_child_name("state");

        let root = gtk::Box::new(
            gtk::Orientation::Vertical,
            gap(if plain { Gap::None } else { Gap::Sm }),
        );
        let actions = (!plain).then(|| {
            let trigger = matches!(mode, Mode::Trigger);
            let copy_key = if trigger {
                "inspector.copy_trigger_ddl"
            } else {
                "inspector.copy_ddl"
            };
            let copy = icon_button("edit-copy-symbolic", copy_key);
            let enlarge = icon_button("view-fullscreen-symbolic", "inspector.enlarge_ddl");
            let heading = gtk::Label::new(Some(l10n::t("inspector.toggle_ddl")));
            heading.set_xalign(0.0);
            heading.set_hexpand(true);
            heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
            heading.add_css_class("sqarvo-inspector-section-title");
            let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Xs));
            toolbar.add_css_class("sqarvo-inspector-toolbar");
            toolbar.append(&heading);
            toolbar.append(&copy);
            toolbar.append(&enlarge);
            root.append(&toolbar);
            let retry = trigger.then(|| {
                let retry = gtk::Button::with_label(l10n::t("inspector.retry_trigger_ddl"));
                retry.add_css_class("sqarvo-inspector-command");
                retry.set_halign(gtk::Align::Start);
                retry.set_visible(false);
                root.append(&retry);
                retry
            });
            DdlActions {
                heading,
                copy,
                copy_tooltip: l10n::t(copy_key),
                retry,
                enlarge,
            }
        });
        root.append(&warning);
        root.append(&stack);

        let panel = Rc::new(Self {
            root,
            stack,
            state_page,
            spinner,
            warning,
            editor,
            hub_of: RefCell::new(None),
            current: RefCell::new(None),
            state: Cell::new(DdlState::Idle),
            visible: Cell::new(false),
            epoch,
            token: Cell::new(None),
            actions,
            identity: RefCell::new(String::new()),
            original: RefCell::new(None),
        });

        panel.update_actions(DdlState::Idle);
        if let Some(actions) = &panel.actions {
            let weak = Rc::downgrade(&panel);
            actions.copy.connect_clicked(move |button| {
                if let Some(panel) = weak.upgrade()
                    && let Some((_, sql, _)) = panel.snapshot()
                {
                    button.clipboard().set_text(&sql);
                }
            });
            let weak = Rc::downgrade(&panel);
            actions.enlarge.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.open_snapshot();
                }
            });
            if let Some(retry) = &actions.retry {
                let weak = Rc::downgrade(&panel);
                retry.connect_clicked(move |_| {
                    if let Some(panel) = weak.upgrade() {
                        panel.reload_trigger();
                    }
                });
            }
        }
        install_css();
        panel
    }

    /// 根控件。
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 接线到「按会话找元数据通道」的解析器。
    ///
    /// 不直接持有一个 hub：一个窗口里可以有多条连接，每条连接一条浏览会话
    /// （ADR 0021）；DDL 必须走**对象自己那条**会话。
    pub fn attach_resolver(&self, resolver: HubResolver) {
        self.hub_of.replace(Some(resolver));
    }

    /// 标记面板可见性（ui.rs 的 revealer 变化时调用）。
    pub fn set_visible(&self, visible: bool) {
        self.visible.set(visible);
    }

    pub fn show_trigger(self: &Rc<Self>, node: NodeView) {
        self.show_for(node, self.epoch.begin());
    }

    pub(crate) fn set_identity(&self, identity: String) {
        self.identity.replace(identity);
    }

    pub(crate) fn current_reference(&self) -> Option<ObjectRef> {
        self.current
            .borrow()
            .as_ref()
            .map(|node| node.reference.clone())
    }

    pub(crate) fn reload_trigger(self: &Rc<Self>) {
        let node = self.current.borrow().clone();
        if let Some(node) = node {
            self.show_trigger(node);
        }
    }

    fn hub(&self, node: &NodeView) -> Option<Rc<MetadataHub>> {
        self.hub_of
            .borrow()
            .as_ref()
            .and_then(|resolver| resolver(&node.reference))
    }

    /// 查看某个对象的 DDL（清空上一次内容并进入 Loading，必发一次 `GetDdl`）。
    ///
    /// `token` 由调用方从共用的 [`LoadEpoch`] 开启：换对象 / 换子页 / 刷新 / 断连后，
    /// 这条请求的成功与错误响应都会被 [`Self::finish`] 丢弃。
    pub fn show_for(self: &Rc<Self>, node: NodeView, token: LoadToken) {
        self.show_guarded(node, token, None);
    }

    pub(crate) fn show_guarded(
        self: &Rc<Self>,
        node: NodeView,
        token: LoadToken,
        guard: Option<crate::object_commands::Guard>,
    ) {
        self.warning.set_visible(false);
        self.warning.set_text("");
        self.original.take();
        self.editor.set_sql("");
        self.current.replace(Some(node.clone()));
        self.token.replace(Some(token));
        self.set_state(
            DdlState::Loading,
            l10n::t("data_page.ddl_loading_title"),
            l10n::t("data_page.ddl_loading_desc"),
        );
        eprintln!(
            "[ddl] t=+{}ms 请求 DDL：{}{}",
            crate::qa::elapsed_ms(),
            kind_label(node.kind),
            node.path_label()
        );
        let Some(hub) = self.hub(&node) else {
            self.set_state(
                DdlState::Error,
                l10n::t("data_page.ddl_no_session_title"),
                l10n::t("data_page.ddl_no_session_desc"),
            );
            return;
        };
        let weak = Rc::downgrade(self);
        let request = guard.as_ref().map(|_| GuardedLoad {
            panel: weak.clone(),
            token,
        });
        hub.request_ddl(
            node.reference.clone(),
            Rc::new(move |result| {
                let _request = &request;
                if let Some(panel) = weak.upgrade() {
                    panel.finish(&node, token, result, guard.as_ref());
                }
            }),
        );
    }

    /// 清掉本次展示的数据与错误状态（断连时用；不发起请求）。
    pub fn clear(&self) {
        self.token.set(None);
        self.current.replace(None);
        self.original.take();
        self.editor.set_sql("");
        self.warning.set_text("");
        self.warning.set_visible(false);
        self.state.set(DdlState::Idle);
        self.stack.set_visible_child_name("state");
        self.state_page.set_title(" ");
        self.state_page.set_description(None);
        self.spinner.set_visible(false);
        self.spinner.stop();
        self.update_actions(DdlState::Idle);
    }

    fn finish(
        self: &Rc<Self>,
        node: &NodeView,
        token: LoadToken,
        result: Result<DdlView, MetadataError>,
        guard: Option<&crate::object_commands::Guard>,
    ) {
        // 有效性校验必须先于任何控件写入：迟到响应（含错误响应）不能污染当前面板。
        if !self.epoch.accepts(token, self.token.get())
            || self.current.borrow().as_ref() != Some(node)
            || (self.actions.is_some() && self.hub(node).is_none())
        {
            eprintln!(
                "[ddl] 丢弃过期响应（Token={:?}）：{}{}",
                token.0,
                kind_label(node.kind),
                node.path_label()
            );
            return;
        }
        if guard.is_some_and(|current| !current()) {
            self.set_state(
                DdlState::Error,
                l10n::t("object_tree.target_unavailable"),
                "",
            );
            return;
        }
        let object = node.path_label();
        match result {
            Ok(view) => {
                if view.ddl.trim().is_empty() {
                    self.set_state(
                        DdlState::Empty,
                        l10n::t("data_page.ddl_empty_title"),
                        l10n::t("data_page.ddl_empty_desc"),
                    );
                    return;
                }
                self.editor.set_sql(&view.ddl);
                let warning = if view.exact {
                    // 原文：不再写「数据库原文（DDL_SOURCE_DATABASE）」这类说明行。
                    None
                } else {
                    // 拼装结果：必须带警示，且要能看出缺了什么、由哪版拼装器生成。
                    Some(l10n::tf(
                        "data_page.ddl_synth_warning",
                        &[("detail", view.detail_text())],
                    ))
                };
                match warning.as_deref() {
                    Some(warning) => {
                        self.warning.set_text(warning);
                        self.warning.set_visible(true);
                    }
                    None => {
                        self.warning.set_text("");
                        self.warning.set_visible(false);
                    }
                }
                if let Some(actions) = &self.actions {
                    actions.heading.set_text(l10n::t(if view.exact {
                        "table_design.native_definition"
                    } else {
                        "inspector.toggle_ddl"
                    }));
                    self.original.replace(Some(Rc::from(view.ddl.as_str())));
                }
                self.stack.set_visible_child_name("text");
                self.state.set(DdlState::Ready);
                self.update_actions(DdlState::Ready);
                eprintln!(
                    "[ddl] t=+{}ms DDL {object}：{} 行，exact={}，source_detail={}",
                    crate::qa::elapsed_ms(),
                    view.ddl.lines().count(),
                    view.exact,
                    view.source_detail
                );
            }
            Err(error) => {
                // `SessionLost` 走与 `headline()` 同一句 catalog 条目（「数据库会话已失效」），
                // 不再在面板里重复中文字面量；Unsupported 只改状态页归类。
                let (state, title) = if error.is_unsupported()
                    || matches!(error, MetadataError::KindUnsupported { .. })
                {
                    (DdlState::Unsupported, error.headline())
                } else if error.is_session_lost() {
                    (DdlState::Error, l10n::t("data_page.err_session_lost_head"))
                } else {
                    (DdlState::Error, error.headline())
                };
                self.set_state(
                    state,
                    title,
                    &format!("{}（{}）。{}", error.message(), error.code(), error.hint()),
                );
                eprintln!(
                    "[ddl] {object} 读取失败：[{}] {}",
                    error.code(),
                    error.message()
                );
            }
        }
    }

    fn set_state(&self, state: DdlState, title: &str, description: &str) {
        self.state.set(state);
        self.update_actions(state);
        self.state_page.set_title(title);
        self.state_page.set_description(Some(description));
        self.spinner.set_visible(state == DdlState::Loading);
        if state == DdlState::Loading {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
        self.stack.set_visible_child_name("state");
    }

    fn update_actions(&self, state: DdlState) {
        if let Some(actions) = &self.actions {
            let ready = state == DdlState::Ready;
            actions.copy.set_sensitive(ready);
            actions.enlarge.set_sensitive(ready);
            if ready {
                actions.copy.set_tooltip_text(Some(actions.copy_tooltip));
                actions
                    .enlarge
                    .set_tooltip_text(Some(l10n::t("inspector.enlarge_ddl")));
            } else {
                let unavailable = l10n::t("inspector.ddl_unavailable");
                actions.heading.set_text(l10n::t("inspector.toggle_ddl"));
                actions.copy.set_tooltip_text(Some(unavailable));
                actions.enlarge.set_tooltip_text(Some(unavailable));
            }
            if let Some(retry) = &actions.retry {
                retry.set_visible(state == DdlState::Error);
            }
        }
    }

    fn snapshot(&self) -> Option<(String, Rc<str>, String)> {
        if self.state.get() != DdlState::Ready
            || !self
                .token
                .get()
                .is_some_and(|token| self.epoch.is_current(token))
        {
            return None;
        }
        let node = self.current.borrow();
        let node = node.as_ref()?;
        self.hub(node)?;
        let identity = self.identity.borrow();
        let identity = if identity.is_empty() {
            node.path_label()
        } else {
            identity.clone()
        };
        let sql = self.original.borrow().clone()?;
        Some((identity, sql, self.warning.text().to_string()))
    }

    fn open_snapshot(&self) {
        let Some((identity, sql, warning)) = self.snapshot() else {
            return;
        };
        let Some(parent) = self.root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let metrics = crate::layout::metrics();
        let title = l10n::t("inspector.ddl_snapshot");
        let window = adw::Window::builder()
            .title(title)
            .transient_for(&parent)
            .destroy_with_parent(true)
            .default_width(metrics.workspace_target_width.min(parent.width()))
            .default_height(metrics.workspace_target_height.min(parent.height()))
            .build();
        let header = adw::HeaderBar::new();
        let heading = adw::WindowTitle::new(title, &identity);
        heading.set_tooltip_text(Some(&identity));
        header.set_title_widget(Some(&heading));
        let copy = gtk::Button::with_label(l10n::t("inspector.copy_ddl"));
        header.pack_start(&copy);

        let editor = inspector_editor();
        editor.set_sql(&sql);
        copy.connect_clicked(move |button| button.clipboard().set_text(&sql));

        let body = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Xs));
        if !warning.is_empty() {
            let label = gtk::Label::new(Some(&warning));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.set_margin_start(gap(Gap::Md));
            label.set_margin_end(gap(Gap::Md));
            label.add_css_class("sqarvo-ddl-synth");
            body.append(&label);
        }
        body.append(editor.widget());
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        content.set_content(Some(&body));
        window.set_content(Some(&content));
        window.present();
    }

    fn buffer(&self) -> gtk::TextBuffer {
        self.editor.view().buffer()
    }

    /// QA：面板快照（全部来自真实控件文本）。
    pub fn qa_observe(&self) -> DdlObservation {
        DdlObservation {
            visible: self.visible.get(),
            text: self
                .buffer()
                .text(
                    &self.buffer().start_iter(),
                    &self.buffer().end_iter(),
                    false,
                )
                .to_string(),
            state: self.state.get(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_names_are_stable_for_qa() {
        assert_eq!(DdlState::Ready.name(), "ready");
        assert_eq!(DdlState::Unsupported.name(), "unsupported");
        assert_eq!(DdlState::Empty.name(), "empty");
        assert_eq!(DdlState::Error.name(), "error");
        assert_eq!(DdlState::Loading.name(), "loading");
        assert_eq!(DdlState::Idle.name(), "idle");
    }

    #[test]
    fn a_new_load_invalidates_every_earlier_token_even_for_the_same_object() {
        let epoch = LoadEpoch::default();
        let first = epoch.begin();
        assert!(epoch.accepts(first, Some(first)));
        // 同一次用户操作里的重复事件没有新令牌，不会被误当成新批次。
        assert!(epoch.accepts(first, Some(first)));
        let second = epoch.begin();
        assert!(!epoch.is_current(first));
        assert!(epoch.accepts(second, Some(second)));
        // A → B → A：第三批的令牌与第一批不同，旧响应一律丢弃。
        let third = epoch.begin();
        assert!(!epoch.accepts(first, Some(first)));
        assert!(!epoch.accepts(second, Some(second)));
        assert!(epoch.accepts(third, Some(third)));
    }

    #[test]
    fn a_token_from_another_panel_or_a_cleared_panel_is_rejected() {
        let epoch = LoadEpoch::default();
        let token = epoch.begin();
        assert!(!epoch.accepts(token, None), "clear 之后没有在途加载");
        let other = epoch.begin();
        assert!(!epoch.accepts(token, Some(token)));
        assert!(epoch.accepts(other, Some(other)));
    }
}
