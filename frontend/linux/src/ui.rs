//! 窗口、六区域外壳与连接对话框的挂载。
//!
//! | 状态 | 界面表现 |
//! |---|---|
//! | Loading | 居中的 spinner + 当前握手阶段文案（握手期间的过渡态） |
//! | Connected | 直接进入工作区外壳：侧栏对象树（未连接）+ `Objects` 空态 +「未连接」状态栏 |
//! | Error | 可操作的错误文案（不含 token）与「重试」按钮 |
//! | Disconnected | 连接结束原因与「重新连接」按钮 |
//!
//! 后端版本 / 协议 / PID / 端点文件等诊断信息不在主区域常驻：它们在
//! 「帮助 → 关于 Squarvo」（[`show_about`]），启动态的主界面只说明「还没有选中连接」。
//!
//! 区域 01（窗口外壳）在这里：`AdwHeaderBar` + `AdwWindowTitle`（标题规则见
//! workspace-model §5.1）与 headerbar 主菜单（ADR 0023：Linux 不设窗口内菜单行）。
//! 其余五个区域由 [`crate::shell`] 组装并给出槽位。
//!
//! 数据库连接成功后，主区域切换为工作区（六区域外壳 + 对象树 + 标签工作区）。
//! 标签与会话的对应关系在 [`crate::tabs`]：一标签一会话（ADR 0021）。
//!
//! 线程约束：所有 GTK 对象只在主线程操作。worker 线程通过 `async_channel`
//! 发事件，主线程用 `glib::spawn_future_local` 消费后再更新界面；关闭窗口时
//! 先让 worker 清理子进程，收到 [`Event::ShutdownComplete`] 才真正销毁窗口。

mod sql_files;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use gtk::glib::variant::ToVariant;
use uuid::Uuid;

use crate::proto::services::v1::ObjectKind;

use crate::backend::connection::{ConnectOutcome, ConnectionDraft, ConnectionFailure, TestReport};
use crate::backend::endpoint;
use crate::backend::metadata::NodeView;
use crate::backend::table::TableEntry;
use crate::backend::worker::{ConnectedSnapshot, Event, WorkerHandle};
use crate::browse::{
    BrowseSession, ConnectionRegistry, ConnectionSnapshot, ConnectionState, SavedClickAction,
    SessionEvent, saved_click_action,
};
use crate::data_page::{DataState, RowOpsState};
use crate::dialog::ConnectionDialog;
use crate::icons;
use crate::inspector::{ConnectionLive, Inspector};
use crate::l10n;
use crate::layout::{self, Gap, gap, metrics};
use crate::proto::services::v1::ObjectRef;
use crate::shell::{Shell, ShellHandlers, StatusBar, Toolbar, ToolbarTarget};
use crate::tabs::{KindShortcut, ObjectsSelection};
use crate::theme;
use crate::tree::{KindGroup, TreeCallbacks, TreeHealth, TreePanel, TreeSelection};
use crate::workspace_context::{ActionTarget, TargetState, object_scope};

mod sqlite_file_open;
pub use sqlite_file_open::open_sqlite_files;

/// 主窗口与连接对话框共享的状态。
struct UiState {
    sqlite_open: sqlite_file_open::FileOpen,
    window: adw::ApplicationWindow,
    slot: gtk::Box,
    title: adw::WindowTitle,
    /// 后端 worker（`Rc`：标签页工厂与外壳动作共享同一个句柄）。
    worker: RefCell<Option<Rc<WorkerHandle>>>,
    /// 最近呈现且仍打开的连接对话框，用于入口复用。
    dialog: RefCell<Option<Rc<ConnectionDialog>>>,
    connection_tests: Rc<ConnectionTestReplies>,
    /// 保存回包与凭据换绑由发起请求持有，独立于当前呈现的对话框。
    connection_saves: RefCell<HashMap<Uuid, PendingConnectionSave>>,
    /// Inspector 当前钉住的身份键，用于合并同一次操作的重复事件。
    inspector_pin: Rc<RefCell<Option<InspectorPin>>>,
    /// `SystemService.ListDrivers` 的结果（连接对话框下拉的数据源）。
    drivers: RefCell<Vec<crate::backend::client::DriverSummary>>,
    /// 后端 gRPC 是否已握手成功：未成功时窗口级「新建连接」动作不可用（此时只会得到
    /// `backend.unavailable`，没有意义）。
    backend_ready: Cell<bool>,
    /// 区域 01：窗口外壳（布局自检要用它核对标题与右组）。
    header: adw::HeaderBar,
    /// headerbar 的主菜单按钮（`--qa-open-menu` 要打开并拍摄它的弹出层；
    /// 产品路径除了构建时不读它）。
    menu: RefCell<Option<gtk::MenuButton>>,
    /// 握手成功后创建的工作区，数据库连接与本地服务恢复都复用它。
    workspace: RefCell<Option<Rc<Workspace>>>,
    /// 当前打开的「关于 Squarvo」对话框（QA 断言读真实控件文本用）。
    about: RefCell<Option<adw::Dialog>>,
    /// 端点描述文件路径：元数据通道（对象树 / 搜索 / DDL）自己建立 Channel 时要用。
    endpoint_path: std::path::PathBuf,
    /// 后端握手信息（「帮助 → 关于 Squarvo」的数据源；未握手时为 `None`）。
    backend: RefCell<Option<BackendInfo>>,
    /// 用户所选连接的显示名（连接对话框的草稿名，标题规则用）。
    connection_name: RefCell<Option<String>>,
    /// 窗口级动作（主菜单与快捷键）；`activate` 里建好后放进这里。
    actions: RefCell<Option<Rc<WindowActions>>>,
    /// 主菜单模型与需要逐项改文字的条目（界面密度档的「放不下」标注）。
    menu_items: MainMenu,
    mcp_access: Rc<crate::mcp_access::McpAccess>,
    /// 主工具条（区域 02，窗口级）：握手前创建，可用性由
    /// [`crate::shell::Toolbar::set_backend_ready`] 统一控制。
    toolbar: RefCell<Option<Rc<crate::shell::Toolbar>>>,
    toolbar_refresh_scheduled: Cell<bool>,
    /// 连接注册表（`connections.json` 的全部连接 + 每连接一条浏览会话，#114）。
    registry: RefCell<Option<Rc<ConnectionRegistry>>>,
    /// 成功的 `Connect` 次数（浏览会话建立事件计数；QA 断言「只连一次」用）。
    connect_count: Cell<usize>,
    restart_language: Cell<Option<l10n::Lang>>,
    close_prompt_open: Cell<bool>,
    sql_file_busy: Cell<bool>,
}

impl UiState {
    /// 窗口级主工具条（`activate` 创建后一定存在）。
    fn toolbar(&self) -> Rc<Toolbar> {
        self.toolbar
            .borrow()
            .as_ref()
            .cloned()
            .expect("窗口构建时已创建主工具条")
    }
}

/// `Connected` 事件携带的后端信息，「关于 Squarvo」的诊断区块用。
struct BackendInfo {
    service_version: String,
    protocol_version: String,
    build_profile: String,
    transport: String,
    backend_pid: u32,
    started_by_frontend: bool,
    endpoint_path: String,
    endpoint_service_version: String,
    version_mismatch: bool,
    drivers: Vec<(String, String)>,
}

/// 应用激活：只保留一个窗口，重复激活时呈现既有窗口。
pub fn activate(app: &adw::Application) {
    if let Some(existing) = app.windows().first() {
        existing.present();
        return;
    }

    // 密度档（§2）：`--tier`（QA）> `window.json` 的 tier > `compact`。这里先定档再建
    // 控件——初建就按目标档的数字，截图不会出现「先紧凑再跳到大字号」。可用性守卫在
    // `present()` 之后（`density::ensure_startup_tier`）：surface 未就绪时读不到工作区。
    let initial_tier = crate::qa::tier()
        .or_else(crate::window_state::saved_tier)
        .unwrap_or_default();
    layout::set_current_tier(initial_tier);
    eprintln!(
        "[tier] 启动档位 {}（{}；来源={}）",
        initial_tier.id(),
        initial_tier.percent(),
        if crate::qa::tier().is_some() {
            "QA"
        } else if crate::window_state::saved_tier().is_some() {
            "记忆"
        } else {
            "默认"
        }
    );

    // 主题偏好（视图 → 深色模式）：`--theme`（QA）> `window.json` 的有效 theme > 深色。
    // 必须先于 `theme::install()`：install 用 `AdwStyleManager::is_dark()` 生成第一份
    // 样式表，先定偏好才不会「先浅色再闪成深色」。
    let saved_theme = crate::window_state::saved_theme()
        .as_deref()
        .and_then(theme::Scheme::from_id);
    let initial_theme = crate::qa::theme().or(saved_theme).unwrap_or_default();
    theme::set_scheme(initial_theme);
    eprintln!(
        "[theme] 启动主题偏好 {}（{}；来源={}）",
        initial_theme.label(),
        initial_theme.id(),
        if crate::qa::theme().is_some() {
            "QA"
        } else if saved_theme.is_some() {
            "记忆"
        } else {
            "默认"
        }
    );

    // 紧凑密度（§11）：全局 CSS 只装一次；class 只加在主窗口上。
    theme::install();
    // 语言偏好（视图 → 语言，ADR 0031 决策 6/7）：`--lang`（QA）> `window.json` 的
    // `language` > 跟随系统；优先级写法照上面主题。QA 启用且未显式 `--lang` 时强制
    // zh——295 条断言绑定中文文案，语言可切之后取证必须钉住 locale。
    // 必须先于建菜单：条目文字在 `build_main_menu` 构造期就经 `l10n::t` 取定。
    let saved_language = crate::window_state::saved_language();
    let qa_language = crate::qa::lang().or_else(|| crate::qa::enabled().then_some(l10n::Lang::Zh));
    let initial_language = qa_language
        .or_else(|| saved_language.as_deref().and_then(l10n::Lang::from_id))
        .unwrap_or_default();
    l10n::set_startup_language(initial_language);
    eprintln!(
        "[l10n] 启动语言偏好 {}（{}；来源={}）",
        initial_language.label(),
        initial_language.id(),
        if qa_language.is_some() {
            "QA"
        } else if saved_language.is_some() {
            "记忆"
        } else {
            "跟随系统"
        }
    );
    // 自有符号图标（v0.2.3.3）：注册成图标主题的资源搜索路径，之后建的图标按钮才取得到。
    icons::install();
    // 首次 present 用产品基准 1200×800（`--window-size` 优先）：规范 §6.3 要求先按默认
    // 尺寸呈现，拿到 surface 之后再按显示器逻辑工作区分档——surface 未就绪时读不到显示器，
    // 猜一个只会让第一次跳动更大。分档与几何恢复在 `window.present()` 之后由
    // `window_size::watch` 完成（#158）。
    let (default_width, default_height) = crate::qa::window_size().unwrap_or((1200, 800));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Sqarvo")
        .default_width(default_width)
        .default_height(default_height)
        .build();
    // 首次 present 的下限先按规范基准 960×640（workspace-model §1）。拿到显示器后
    // `window_size::apply` 会把它换成 `min(960·T, 工作区宽-32) × min(640·T, 工作区高-48)`
    // ——1080p@200%（逻辑 960×540）这类屏上，绝对下限比屏幕还高，底部状态栏会看不见。
    window.set_size_request(
        crate::layout::metrics().min_window_width,
        crate::layout::metrics().min_window_height,
    );
    window.add_css_class(theme::WINDOW_CLASS);

    // ---- 区域 01：窗口外壳（AdwHeaderBar + 标题 + 主菜单） --------------------
    let header = adw::HeaderBar::new();
    header.add_css_class("sqarvo-main-header");
    header.set_centering_policy(adw::CenteringPolicy::Strict);
    let window_title = adw::WindowTitle::new("Sqarvo", "");
    header.set_title_widget(Some(&window_title));
    if crate::qa::enabled() {
        header.connect_query_tooltip(|title, _, _, _, _| {
            if title.tooltip_text().is_some() {
                eprintln!("[qa.header] title tooltip requested");
            }
            false
        });
    }

    header.update_property(&[gtk::accessible::Property::Label(l10n::t(
        "shell.header_name",
    ))]);

    // 连接入口只有一个：主工具条左组「连接」（workspace-model §2；headerbar 只留
    // 标题与主菜单）。连接对话框也能从「文件 → 新建连接」/ Ctrl+N 打开。
    let menu_button = gtk::MenuButton::new();
    menu_button.set_icon_name("open-menu-symbolic");
    menu_button.add_css_class("flat");
    menu_button.set_tooltip_text(Some(l10n::t("shell.menu_button_tooltip")));
    let main_menu = build_main_menu();
    menu_button.set_menu_model(Some(&main_menu.model));

    header.pack_end(&menu_button);

    let slot = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
    slot.set_vexpand(true);

    // The toolbar is mounted before handshake so its command states can follow readiness.
    let root = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
    root.append(&header);
    window.set_content(Some(&root));

    // Ctrl+W 关闭**标签**（workspace-model §10）：关窗交给 Ctrl+Shift+W / 标题栏按钮。
    // 两条路径都走 `window.close()`，清理流程完全相同。
    let close_action = gtk::gio::SimpleAction::new("close-window", None);
    let window_for_close = window.clone();
    close_action.connect_activate(move |_, _| window_for_close.close());
    app.add_action(&close_action);
    app.set_accels_for_action("app.close-window", &["<primary><shift>w"]);

    // 端点路径解析失败时没有 worker，也就没有可清理的子进程。
    let endpoint_path = match endpoint::endpoint_path() {
        Ok(path) => path,
        Err(error) => {
            // 端点路径不再常驻主界面（迁到「帮助 → 关于 Squarvo」）：这里只报错误本身。
            show_error(&slot, &window_title, &error.to_string(), &noop_handler());
            window.present();
            return;
        }
    };

    // 后端握手后异步加载档案，浏览会话在实际点击时建立。
    let (registry, session_events) = match ConnectionRegistry::load(endpoint_path.clone()) {
        Ok((registry, events)) => (Some(registry), Some(events)),
        Err(error) => {
            eprintln!("[browse] 连接注册表启动失败：{error}");
            (None, None)
        }
    };

    let state = Rc::new(UiState {
        sqlite_open: Default::default(),
        window: window.clone(),
        slot: slot.clone(),
        title: window_title.clone(),
        worker: RefCell::new(None),
        dialog: RefCell::new(None),
        connection_tests: Rc::default(),
        connection_saves: RefCell::default(),
        inspector_pin: Rc::new(RefCell::new(None)),
        drivers: RefCell::new(Vec::new()),
        backend_ready: Cell::new(false),
        header: header.clone(),
        menu: RefCell::new(Some(menu_button.clone())),
        workspace: RefCell::new(None),
        about: RefCell::new(None),
        endpoint_path,
        backend: RefCell::new(None),
        connection_name: RefCell::new(None),
        actions: RefCell::new(None),
        menu_items: main_menu,
        mcp_access: crate::mcp_access::McpAccess::new(&window),
        toolbar: RefCell::new(None),
        toolbar_refresh_scheduled: Cell::new(false),
        registry: RefCell::new(registry),
        connect_count: Cell::new(0),
        restart_language: Cell::new(None),
        close_prompt_open: Cell::new(false),
        sql_file_busy: Cell::new(false),
    });

    sqlite_file_open::attach(&state);

    if crate::qa::sql_editor_probe() {
        let action = gio::SimpleAction::new("qa-sql-editor-probe", None);
        let probe_state = Rc::downgrade(&state);
        action.connect_activate(move |_, _| {
            let Some(tab) = probe_state
                .upgrade()
                .and_then(|state| state.workspace.borrow().as_ref()?.tabs.current())
            else {
                return;
            };
            if let Some(sql) = tab.sql.as_ref() {
                eprintln!("[qa.sql-editor] tab={} {}", tab.id, sql.qa_editor_probe());
            }
        });
        app.add_action(&action);
        crate::qa::sql_editor::install_fixtures(app, window.upcast_ref());
    }

    if crate::qa::sql_layout_probe() {
        let action = gio::SimpleAction::new("qa-sql-layout-probe", None);
        let state = Rc::downgrade(&state);
        action.connect_activate(move |_, _| {
            let Some(tab) = state
                .upgrade()
                .and_then(|state| state.workspace.borrow().as_ref()?.tabs.current())
            else {
                return;
            };
            if let Some(sql) = tab.sql.as_ref() {
                eprintln!("[qa.sql-layout] tab={} {}", tab.id, sql.qa_layout_probe());
            }
        });
        app.add_action(&action);
    }

    crate::mcp_management::install(&window, &state.mcp_access);

    // ---- 区域 02：主工具条（窗口级，不随工作区重建） --------------------------
    let toolbar = Toolbar::new(
        {
            let state = Rc::clone(&state);
            Rc::new(move || open_connection_dialog(&state))
        },
        {
            let state = Rc::clone(&state);
            Rc::new(move |shortcut, target| request_kind_entry(&state, shortcut, target))
        },
    );
    root.append(toolbar.widget());
    root.append(&slot);
    state.toolbar.replace(Some(Rc::clone(&toolbar)));
    // 拿到 worker 之前先置 false：从这一刻起按钮全是灰的，握手成功才打开。
    toolbar.set_backend_ready(false);
    show_loading(&slot, &window_title, l10n::t("startup.desc_preparing"));

    let (worker, events) = match WorkerHandle::spawn(state.endpoint_path.clone()) {
        Ok(pair) => pair,
        Err(error) => {
            show_error(&slot, &window_title, &error.to_string(), &noop_handler());
            window.present();
            return;
        }
    };
    state.worker.replace(Some(worker));

    // 窗口级动作先于菜单可用：菜单项在打开时才解析动作名。
    let actions = install_window_actions(&window, &state);
    state.actions.replace(Some(Rc::clone(&actions)));
    // 菜单打开时刷新档位可用性与条目文字（GMenu 没有 per-item tooltip）。
    {
        let state = Rc::clone(&state);
        let window_for_menu = window.clone();
        let actions_for_menu = Rc::clone(&actions);
        menu_button.connect_notify_local(Some("active"), move |button, _| {
            if !button.is_active() {
                return;
            }
            refresh_tier_actions(&window_for_menu, &state, &actions_for_menu);
            state.mcp_access.refresh();
        });
    }

    // 最大化后把表格 / 结果网格横向滚动重置到第一列：窗口变宽后内容可能刚好不再
    // 溢出，滚动条随之消失；若还停在最后一列，用户就看不到第一列。这里只改滚动
    // 位置，不重新浏览（不丢编辑态、不重发查询）。
    {
        let state = Rc::clone(&state);
        window.connect_maximized_notify(move |window| {
            if !window.is_maximized() {
                return;
            }
            let workspace = state.workspace.borrow().as_ref().cloned();
            if let Some(workspace) = workspace {
                workspace.tabs.scroll_to_first_column();
                eprintln!("[layout] 窗口已最大化：表格横向滚动回到第一列");
            }
        });
    }
    app.set_accels_for_action("win.new-connection", &["<primary>n"]);
    // Ctrl+Enter / Escape 由编辑器自己的按键控制器处理（见 sql_page），这里只给
    // 侧栏与信息面板这类没有输入焦点的动作配快捷键。
    app.set_accels_for_action("win.refresh", &["F5"]);
    // The SQL editor handles Ctrl+F locally; the window shortcut serves other regions.
    app.set_accels_for_action("win.focus-search", &["<primary>f"]);
    app.set_accels_for_action("win.focus-objects-filter", &["<primary><shift>f"]);
    // 标签快捷键（§10）：Ctrl+T 新建查询标签、Ctrl+W 关闭当前标签。
    app.set_accels_for_action("win.new-tab", &["<primary>t"]);
    app.set_accels_for_action("win.close-tab", &["<primary>w"]);
    // 标签切换（§8.1）：Ctrl+Tab / Ctrl+Shift+Tab 循环（到头回绕），Alt+1..9 直选第 N 个。
    // 这三个键在 `AdwTabView` 上各有一份内置快捷键，已在 `TabSet::new` 里摘掉：否则
    // 谁先响应取决于焦点，「超出标签数忽略」和回绕语义都不再由我们决定。
    app.set_accels_for_action("win.tab-next", &["<primary>Tab"]);
    app.set_accels_for_action("win.tab-prev", &["<primary><shift>Tab"]);
    for index in 1..=9 {
        app.set_accels_for_action(&format!("win.tab-{index}"), &[&format!("<alt>{index}")]);
    }
    // 取证一行：GApplication 的加速度器表就是键盘分发真正用的那份数据，
    // `accels_for_action` 读回来能复核绑定，不必只看源码常量。
    {
        let accels = |action: &str| {
            app.accels_for_action(action)
                .iter()
                .map(|accel| accel.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        eprintln!(
            "[tabs] 快捷键绑定：win.tab-next=[{}] win.tab-prev=[{}] win.tab-1=[{}] win.tab-9=[{}]",
            accels("win.tab-next"),
            accels("win.tab-prev"),
            accels("win.tab-1"),
            accels("win.tab-9")
        );
    }
    // 导出当前结果（§10）：Ctrl+Shift+E。
    app.set_accels_for_action("win.export-csv", &["<primary><shift>e"]);
    // 界面密度档（§2.4）：Ctrl+Plus / Ctrl+KeyPadAdd 升一档、Ctrl+minus /
    // Ctrl+KeyPadSubtract 降一档、Ctrl+0 回到 compact。`<primary>equal` 是 Ctrl+= 的
    // 别名（很多键盘的 `+` 要按 Shift，用户按 Ctrl+= 时读到的 keyval 是 equal）。
    // 不用 Ctrl+滚轮：滚轮在数据网格与编辑器里已有语义。
    app.set_accels_for_action(
        "win.tier-up",
        &["<primary>plus", "<primary>KP_Add", "<primary>equal"],
    );
    app.set_accels_for_action("win.tier-down", &["<primary>minus", "<primary>KP_Subtract"]);
    app.set_accels_for_action("win.tier-reset", &["<primary>0"]);

    // 重试 / 重新连接：先回到 Loading，再让 worker 重新握手。
    let retry: Rc<dyn Fn()> = {
        let state = Rc::clone(&state);
        Rc::new(move || {
            // 首次进入时工具条已由窗口置为未就绪（并打过一行 0/6）；只有从
            // 已就绪状态回退时才需要再置一次，避免同一状态重复刷日志。
            if state.backend_ready.replace(false) {
                state.toolbar().set_backend_ready(false);
                if let Some(actions) = state.actions.borrow().as_ref() {
                    actions.set_backend_ready(false);
                }
            }
            show_loading(&state.slot, &state.title, l10n::t("startup.desc_preparing"));
            if let Some(worker) = state.worker.borrow().as_ref() {
                worker.connect();
            }
        })
    };

    // 关窗守卫（`ui-behavior-contract` §1.1 / §8.2）：有未提交的脏行时先确认，
    // 「放弃更改并退出」才继续走清理流程；「取消」什么都不做。
    let closing = Rc::new(Cell::new(false));
    // 用户已经确认过「放弃更改并退出」：再关不能二次弹窗（也覆盖 QA 的重复关窗）。
    let close_confirmed = Rc::new(Cell::new(false));

    // 关窗清理：先让 worker 停子进程，收到 ShutdownComplete 才销毁窗口。
    // 没有 worker（端点路径解析失败等）时没有子进程要清理，直接放行。
    let begin_shutdown: Rc<dyn Fn() -> glib::Propagation> = {
        let state = Rc::clone(&state);
        let closing = Rc::clone(&closing);
        Rc::new(move || {
            if closing.get() {
                return glib::Propagation::Proceed;
            }
            let mut guard = state.worker.borrow_mut();
            let Some(worker) = guard.as_mut() else {
                return glib::Propagation::Proceed;
            };
            if let Some(target) = state.restart_language.take()
                && !restart_in_new_process(&state, target)
            {
                return glib::Propagation::Stop;
            }
            closing.set(true);
            state.mcp_access.disconnect();
            show_loading(&state.slot, &state.title, l10n::t("startup.desc_stopping"));
            if let Some(registry) = state.registry.borrow().clone() {
                let worker = Rc::clone(worker);
                glib::spawn_future_local(async move {
                    registry.close_databases_for_shutdown().await;
                    worker.shutdown();
                });
            } else {
                worker.shutdown();
            }
            // 等 worker 发来 ShutdownComplete 再销毁窗口，避免界面卡死。
            glib::Propagation::Stop
        })
    };

    window.connect_close_request({
        let state = Rc::clone(&state);
        let closing = Rc::clone(&closing);
        let close_confirmed = Rc::clone(&close_confirmed);
        let begin_shutdown = Rc::clone(&begin_shutdown);
        move |_window| {
            // The worker owns teardown until ShutdownComplete.
            if closing.get() {
                return glib::Propagation::Stop;
            }
            if !close_confirmed.get()
                && let Some(workspace) = state.workspace.borrow().clone()
            {
                if workspace.tabs.has_schema_apply_in_flight() {
                    show_message(&state, l10n::t("table_design.waiting_receipt"), "");
                    return glib::Propagation::Stop;
                }
                if workspace.tabs.stop_running_view_previews() {
                    show_message(&state, l10n::t("view_design.preview_await_close"), "");
                    return glib::Propagation::Stop;
                }
                if workspace.tabs.has_query_write_in_flight() {
                    show_message(&state, l10n::t("tabs.query_apply_busy"), "");
                    return glib::Propagation::Stop;
                }
                let dirty = workspace.tabs.dirty_tab_summaries();
                let sql = workspace.tabs.unsaved_sql_tabs();
                let designs = workspace.tabs.unsaved_design_tabs();
                let active = workspace.tabs.active_close_titles();
                if !dirty.is_empty() || !sql.is_empty() || !designs.is_empty() || !active.is_empty()
                {
                    confirm_close_with_dirty(
                        &state,
                        &dirty,
                        [&sql, &designs, &active],
                        &close_confirmed,
                        Rc::clone(&begin_shutdown),
                    );
                    return glib::Propagation::Stop;
                }
            }
            begin_shutdown()
        }
    });

    // 事件泵：只在主线程更新界面。
    let app_handle = app.clone();
    let events_state = Rc::clone(&state);
    let events_closing = Rc::clone(&closing);
    let events_retry = Rc::clone(&retry);

    // 浏览会话事件泵（#114 / #144）：只在主线程改界面。
    //
    // 两个副作用在 `registry.dispatch` 之后做，因为它们要用到 `show_workspace` 的
    // 回调（断开 / 重试）：
    // - 未连接状态下按保存的凭据连上 → 落到工作区（#144）；
    // - 凭据库里找不到配置的引用 → 明确提示并打开预填对话框（#144）。
    if let (Some(registry), Some(session_events)) =
        (state.registry.borrow().clone(), session_events)
    {
        let pump_state = Rc::clone(&state);
        glib::spawn_future_local(async move {
            while let Ok(event) = session_events.recv().await {
                if !registry.accepts_event(&event) {
                    registry.dispatch(event);
                    continue;
                }
                // 结果要在消费事件之前取出：dispatch 会把它搬进注册表状态。
                let opened = match &event {
                    SessionEvent::Opened { key, session, .. } => {
                        Some((key.clone(), session.clone()))
                    }
                    _ => None,
                };
                let failure = match &event {
                    SessionEvent::Failed {
                        key,
                        stage,
                        message,
                        code,
                        request: _,
                    } => Some((
                        key.clone(),
                        (*stage).to_owned(),
                        message.clone(),
                        code.clone(),
                    )),
                    _ => None,
                };
                registry.dispatch(event);
                if let Some((key, session)) = opened
                    && registry.session_for_key(&key).as_deref()
                        == Some(session.session_id.as_str())
                {
                    pump_state
                        .connect_count
                        .set(pump_state.connect_count.get() + 1);
                    browse_session_opened(&pump_state, &registry, &key, &session);
                }
                if let Some((key, stage, message, code)) = failure
                    && code == "credential.not_found"
                    && registry.saved(&key).is_some()
                {
                    prompt_for_saved_credentials(
                        &pump_state,
                        &key,
                        &format!("{stage}: {message}（{code}）"),
                        None,
                    );
                }
            }
        });
    }
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            match event {
                Event::Stage(stage) => {
                    if !events_closing.get()
                        && events_state
                            .workspace
                            .borrow()
                            .as_ref()
                            .is_none_or(|workspace| workspace.widget().parent().is_none())
                    {
                        // 阶段文案在显示边界按枚举 → catalog 取（#199；zh 与迁移前逐字相同）。
                        show_loading(&events_state.slot, &events_state.title, stage.message());
                    }
                }
                Event::Connected(snapshot) => {
                    if events_closing.get() {
                        continue;
                    }
                    eprintln!("[bench] t=+{}ms state=Connected", crate::qa::elapsed_ms());
                    if let Some(registry) = events_state.registry.borrow().as_ref() {
                        registry.set_database_backend(snapshot.companion.clone());
                    }
                    sqlite_file_open::profiles_loading(&events_state);
                    events_state.backend_ready.set(true);
                    events_state.toolbar().set_backend_ready(true);
                    if let Some(actions) = events_state.actions.borrow().as_ref() {
                        actions.set_backend_ready(true);
                    }
                    // 驱动清单随握手一起到达：连接对话框的驱动下拉只看这份结果。
                    events_state.drivers.replace(snapshot.drivers.clone());
                    events_state.backend.replace(Some(BackendInfo {
                        service_version: snapshot.service_version.clone(),
                        protocol_version: snapshot.protocol_version.clone(),
                        build_profile: snapshot.build_profile.clone(),
                        transport: snapshot.transport.clone(),
                        backend_pid: snapshot.backend_pid,
                        started_by_frontend: snapshot.started_by_frontend,
                        endpoint_path: snapshot.endpoint_path.clone(),
                        endpoint_service_version: snapshot.endpoint_service_version.clone(),
                        version_mismatch: snapshot.version_mismatch,
                        drivers: snapshot
                            .drivers
                            .iter()
                            .map(|driver| (driver.display_name.clone(), driver.driver_id.clone()))
                            .collect(),
                    }));
                    show_startup_workspace(&events_state, &snapshot);
                    if let Some(worker) = events_state.worker.borrow().as_ref() {
                        events_state.mcp_access.connect(worker);
                    }
                    if crate::qa::open_about() {
                        let state = Rc::clone(&events_state);
                        glib::timeout_add_local_once(Duration::from_millis(600), move || {
                            show_about(&state);
                        });
                    }
                }
                Event::Error(message) => {
                    if !events_closing.get() {
                        events_state.mcp_access.disconnect();
                        events_state.backend_ready.set(false);
                        events_state.toolbar().set_backend_ready(false);
                        if let Some(actions) = events_state.actions.borrow().as_ref() {
                            actions.set_backend_ready(false);
                        }
                        if let Some(workspace) = events_state
                            .workspace
                            .borrow()
                            .as_ref()
                            .filter(|workspace| workspace.widget().parent().is_some())
                        {
                            workspace.tabs.set_backend_ready(false);
                            show_backend_failure_dialog(&events_state);
                        } else {
                            show_error(
                                &events_state.slot,
                                &events_state.title,
                                &message,
                                &events_retry,
                            );
                        }
                    }
                }
                Event::BackendSessionsReleased(pid) => {
                    if let Some(registry) = events_state.registry.borrow().as_ref() {
                        registry.on_backend_sessions_released(pid);
                    }
                    if let Some(workspace) = events_state.workspace.borrow().as_ref() {
                        workspace.tabs.on_backend_sessions_released(pid);
                    }
                }
                Event::Disconnected { reason } => {
                    if !events_closing.get() {
                        events_state.mcp_access.disconnect();
                        events_state.backend_ready.set(false);
                        events_state.toolbar().set_backend_ready(false);
                        if let Some(actions) = events_state.actions.borrow().as_ref() {
                            actions.set_backend_ready(false);
                        }
                        events_state.connection_name.replace(None);
                        // 有工作区时保留它：已加载的行仍可查看，但明确标注失连，
                        // 不能因为断连就把用户看到的数据抹掉。
                        let workspace = events_state.workspace.borrow().as_ref().cloned();
                        if let Some(workspace) = workspace.as_ref() {
                            workspace.session_id.replace(None);
                            workspace.tabs.set_backend_ready(false);
                            workspace.tabs.mark_disconnected(&reason);
                        }
                        if let Some(registry) = events_state.registry.borrow().clone() {
                            registry.reset_sessions(&format!("后端已断开：{reason}"));
                        }
                        match workspace {
                            Some(workspace) => {
                                // 旧会话的展示状态与在途响应一并作废，重连后按新会话重查。
                                workspace.inspector.mark_disconnected();
                                events_state.inspector_pin.replace(None);
                                // Without a business tab there is no in-page recovery button.
                                if workspace.tabs.tabs().len() == 1 {
                                    show_disconnected(
                                        &events_state.slot,
                                        &events_state.title,
                                        &reason,
                                        &events_retry,
                                    );
                                }
                            }
                            None => show_disconnected(
                                &events_state.slot,
                                &events_state.title,
                                &reason,
                                &events_retry,
                            ),
                        }
                    }
                }
                Event::Tested { request, result } => {
                    events_state.connection_tests.dispatch(request, result);
                }
                Event::ProfilesLoaded { startup, result } => {
                    if events_closing.get() {
                        continue;
                    }
                    match result {
                        Ok(profiles) => {
                            if let Some(registry) = events_state.registry.borrow().clone() {
                                registry.replace_profiles(profiles);
                            }
                            sqlite_file_open::profiles_loaded(&events_state, true);
                            if startup {
                                maybe_run_qa_startup_click(&events_state);
                                maybe_run_qa_startup_menu(&events_state);
                                maybe_run_qa_delete_connection(&events_state);
                                maybe_run_qa_profile(&events_state);
                            }
                        }
                        Err(failure) => {
                            sqlite_file_open::profiles_loaded(&events_state, false);
                            let message = l10n::tf(
                                "dialogs.profile_load_failed",
                                &[("error", failure.detail().to_owned())],
                            );
                            if let Some(workspace) = events_state
                                .workspace
                                .borrow()
                                .as_ref()
                                .filter(|workspace| workspace.shell.sidebar().is_mapped())
                            {
                                workspace.tree.show_hint(&message);
                            } else {
                                show_message(
                                    &events_state,
                                    l10n::t("dialogs.profile_load_failed_title"),
                                    failure.detail(),
                                );
                            }
                            eprintln!("[connections] 读取连接档案失败：[{}]", failure.code());
                        }
                    }
                }
                Event::ProfileDeleted { profile_id, result } => {
                    if events_closing.get() {
                        continue;
                    }
                    match result {
                        Ok(()) => {
                            if let Some(registry) = events_state.registry.borrow().clone() {
                                registry.remove_profile(&profile_id);
                            }
                            eprintln!("[connections] 已删除连接档案 {profile_id}");
                        }
                        Err(failure) => show_message(
                            &events_state,
                            l10n::t("dialogs.delete_failed_heading"),
                            &l10n::tf(
                                "dialogs.delete_failed_body",
                                &[("error", failure.detail().to_owned())],
                            ),
                        ),
                    }
                }
                Event::Saved { request, result } => {
                    finish_connection_save(&events_state, request, result);
                }
                Event::ConnectResult {
                    request,
                    name,
                    result,
                } => {
                    finish_save_and_connect(&events_state, request, name, result);
                }
                Event::Table {
                    tab_id,
                    attempt,
                    event,
                } => {
                    let workspace = events_state.workspace.borrow().as_ref().cloned();
                    let Some(workspace) = workspace else {
                        eprintln!("[sqarvo-desktop] 收到表数据事件但没有工作区（忽略）");
                        continue;
                    };
                    // 按 tab_id 路由：不推测「这是哪个标签的结果」。
                    workspace.tabs.route_table(&tab_id, attempt, event);
                }
                Event::Tables(result) => {
                    // v0.2.3.2：侧栏的平铺表列表已删除，`ListTables` 不再由界面发起。
                    // 事件仍在这里消费并记一行日志（旧后端/旧脚本不会让界面崩）。
                    match result {
                        Ok(tables) => eprintln!(
                            "[data] 收到 {} 条表列表（界面已不使用平铺列表，忽略）",
                            tables.len()
                        ),
                        Err(failure) => {
                            eprintln!("[data] 表列表失败：[{}]", failure.code());
                        }
                    }
                }
                Event::TabSession {
                    tab_id,
                    attempt,
                    result,
                    release,
                } => {
                    let workspace = events_state.workspace.borrow().as_ref().cloned();
                    let Some(workspace) = workspace else {
                        continue;
                    };
                    match result {
                        Ok(opened) => workspace.tabs.on_session(&opened, attempt),
                        Err(failure) => {
                            let message = format!("[{}] {}", failure.code(), failure.detail());
                            if let Err(error) = release {
                                workspace
                                    .tabs
                                    .on_session_release_uncertain(&tab_id, attempt, error);
                                continue;
                            }
                            let binding_target =
                                workspace.tabs.pending_binding_target(&tab_id, attempt);
                            workspace.tabs.on_session_failed(
                                &tab_id,
                                attempt,
                                &crate::backend::table::TableFailure::Other {
                                    code: failure.code().to_owned(),
                                    message,
                                },
                            );
                            if failure.code() == "credential.not_found"
                                && let Some(key) = binding_target
                            {
                                prompt_for_binding_credentials(
                                    &events_state,
                                    &tab_id,
                                    &key,
                                    failure.headline(),
                                );
                            }
                        }
                    }
                }
                Event::TabSessionClosed {
                    tab_id,
                    request,
                    result,
                } => {
                    let workspace = events_state.workspace.borrow().as_ref().cloned();
                    if let Some(workspace) = workspace {
                        workspace.tabs.on_session_closed(&tab_id, request, &result);
                    }
                }
                Event::BrowseSessionRetired { session_id, reason } => {
                    if let Some(registry) = events_state.registry.borrow().clone() {
                        registry.retire_snapshot_session(&session_id, &reason);
                    }
                }
                Event::TabLost {
                    tab_id,
                    attempt,
                    reason,
                    transaction_unconfirmed,
                } => {
                    let workspace = events_state.workspace.borrow().as_ref().cloned();
                    if let Some(workspace) = workspace {
                        workspace.tabs.on_session_lost(
                            &tab_id,
                            attempt,
                            &reason,
                            transaction_unconfirmed,
                        );
                        eprintln!("[tabs] 标签 {tab_id} 会话失效");
                    }
                }
                Event::Query {
                    tab_id,
                    ordinal,
                    event,
                } => {
                    let workspace = events_state.workspace.borrow().as_ref().cloned();
                    let Some(workspace) = workspace else {
                        eprintln!("[sqarvo-desktop] 收到查询事件但没有工作区（忽略）");
                        continue;
                    };
                    workspace.tabs.route_query(&tab_id, ordinal, event);
                }
                Event::ShutdownComplete => {
                    if let Some(window) = events_state.window.downgrade().upgrade() {
                        window.destroy();
                    }
                    app_handle.quit();
                    break;
                }
            }
        }
        events_state.connection_tests.fail_remaining();
        for (_, save) in events_state.connection_saves.take() {
            save.finish(Some(&ConnectionFailure::backend_unavailable()));
        }
    });

    // 应用退出（例如会话结束）时同样确保子进程被清理。
    app.connect_shutdown({
        let state = Rc::clone(&state);
        move |_app| {
            if let Some(worker) = state.worker.borrow().as_ref() {
                worker.shutdown();
                worker.join();
            }
        }
    });

    window.present();
    // #158：present 之后窗口才有 surface / 所在显示器。首次 relayout 在这里做
    // （改尺寸允许一帧跳动，规范 §6.3），同时把换屏 / 缩放变化的信号接到同一个入口。
    crate::window_size::watch(&window);
    // #160：档位可用性守卫。`window.json` / `--tier` 指定的档位放不下时回退到下一个
    // 可用档并记 `[tier]` 日志（规范 §2.2：不静默钳到 100%）。
    crate::density::ensure_startup_tier(&window);
    retry();

    // 基准脚本用：定时关窗，退出仍走与用户关闭窗口相同的清理路径。
    if let Some(millis) = crate::qa::exit_after_ms() {
        let exit_window = window.clone();
        glib::timeout_add_local_once(Duration::from_millis(millis), move || {
            eprintln!("[bench] t=+{}ms state=ExitTimer", crate::qa::elapsed_ms());
            // 模态提示（导出完成 / 取消 / 失败）会拦住 `window.close()`：无人值守时
            // 没人去点「关闭」，所以这里先收起登记的模态，再等一拍关窗。
            if crate::qa::close_modal() {
                eprintln!("[qa] 退出前收起模态提示");
            }
            glib::idle_add_local_once(move || exit_window.close());
        });
    }

    // QA 取证：延时后把当前最上层界面（连接对话框 / 关于 / 主窗口）渲染成 PNG 再关闭窗口。
    if let Some(capture) = crate::qa::requested() {
        let capture_state = Rc::clone(&state);
        glib::timeout_add_local_once(capture.delay, move || {
            // 先把 dialog 从 RefCell 里克隆出来：关闭它会同步触发 `closed` 处理器，
            // 那里要 `borrow_mut()` 清空状态，外层还持着借用就会 panic。
            let dialog = capture_state.dialog.borrow().as_ref().cloned();
            let about = capture_state.about.borrow().as_ref().cloned();
            let mcp = capture_state
                .window
                .visible_dialog()
                .filter(|dialog| dialog.title().as_str() == l10n::t("workspace.mcp.title"));
            eprintln!(
                "[qa] 截图目标：{}",
                if dialog.is_some() {
                    "连接对话框"
                } else if about.is_some() {
                    "关于 Squarvo"
                } else if mcp.is_some() {
                    "MCP 管理"
                } else {
                    "主窗口"
                }
            );
            let result = match (dialog.as_ref(), about.as_ref(), mcp.as_ref()) {
                (Some(dialog), _, _) => {
                    crate::qa::save_widget(&capture_state.window, &dialog.widget(), &capture.path)
                }
                (None, Some(about), _) => {
                    crate::qa::save_widget(&capture_state.window, about, &capture.path)
                }
                (None, None, Some(mcp)) => {
                    crate::qa::save_widget(&capture_state.window, mcp, &capture.path)
                }
                (None, None, None) => crate::qa::save_window(&capture_state.window, &capture.path),
            };
            match result {
                Ok(()) => {
                    eprintln!("[qa] 界面截图已写入 {}", capture.path.display());
                    // 主菜单弹出层与「表」子菜单：不在窗口的绘制树里，窗口自渲染看不到，
                    // 这里用同一个 GTK 渲染器单独拍，并把菜单模型逐项打进日志。
                    if crate::qa::open_menu() {
                        match capture_menu_popups(&capture_state, &capture.path) {
                            Ok(note) => eprintln!("[qa] {note}"),
                            Err(reason) => eprintln!("[qa] 菜单弹出层截图失败：{reason}"),
                        }
                    }
                    // 截图之后立刻断言：画面证据已经落盘，断言失败也不会丢证据。
                    // 只有登记了 --qa-expect-* 才校验；退出码 3 与截图失败的 2 区分开。
                    if crate::qa::expect_data_state().is_some()
                        || crate::qa::expect_txn().is_some()
                        || crate::qa::expect_status_dot().is_some()
                        || crate::qa::expect_begin().is_some()
                        || !crate::qa::expect_columns().is_empty()
                        || !crate::qa::expect_tree().is_empty()
                        || !crate::qa::expect_search().is_empty()
                        || !crate::qa::expect_ddl().is_empty()
                        || !crate::qa::expect_inspector().is_empty()
                        || !crate::qa::expect_objects().is_empty()
                        || !crate::qa::expect_submit().is_empty()
                    {
                        match verify_expectations(&capture_state) {
                            Ok(summary) => eprintln!("[qa] 断言通过：{summary}"),
                            Err(reason) => {
                                eprintln!("[qa] 断言失败：{reason}");
                                std::process::exit(3);
                            }
                        }
                    }
                    // #133：类型条带宽度必须等于列宽（截图时刻实测分配宽度）。
                    if !crate::qa::column_widths().is_empty() {
                        match verify_column_widths(&capture_state) {
                            Ok(summary) => eprintln!("[qa] 列宽断言通过：{summary}"),
                            Err(reason) => {
                                eprintln!("[qa] 断言失败：{reason}");
                                std::process::exit(3);
                            }
                        }
                    }
                    // #139：启动落地工作区的断言（主区域 = Objects 空态，不含诊断字段）。
                    if crate::qa::startup_workspace() {
                        match verify_startup_workspace(&capture_state) {
                            Ok(summary) => eprintln!("[qa] 断言通过：{summary}"),
                            Err(reason) => {
                                eprintln!("[qa] 断言失败：{reason}");
                                std::process::exit(3);
                            }
                        }
                    }
                    // #144：按保存凭据连接 / 凭据缺失回落（sessions / 标题 / 树 / 只连一次 /
                    // 对话框）。断言读的都是真实界面与注册表，不是「状态机里应该是」。
                    if !crate::qa::expect_dialog().is_empty()
                        || !crate::qa::expect_startup_connect().is_empty()
                    {
                        match verify_startup_connect(&capture_state) {
                            Ok(summary) => eprintln!("[qa] 断言通过：{summary}"),
                            Err(reason) => {
                                eprintln!("[qa] 断言失败：{reason}");
                                std::process::exit(3);
                            }
                        }
                    }
                    // #139：「关于 Squarvo」必须能打开，并显示后端版本与驱动清单。
                    if crate::qa::open_about() || !crate::qa::expect_about().is_empty() {
                        match verify_about(&capture_state) {
                            Ok(summary) => eprintln!("[qa] 断言通过：{summary}"),
                            Err(reason) => {
                                eprintln!("[qa] 断言失败：{reason}");
                                std::process::exit(3);
                            }
                        }
                    }
                    // 布局自检：在真实窗口尺寸上核对「最小尺寸 ≤ 分配尺寸」。
                    // 放在截图之后、关窗之前；超限退出码 5（2/3/4 已分别表示截图/断言/驱动）。
                    if crate::qa::layout_audit() {
                        let mut targets: Vec<crate::layout_audit::Target> =
                            vec![crate::layout_audit::Target::row(
                                "窗口外壳 headerbar",
                                capture_state.header.clone().upcast(),
                            )];
                        if let Some(workspace) = capture_state.workspace.borrow().as_ref() {
                            targets.extend(workspace.layout_audit_targets());
                        } else {
                            eprintln!("[layout-audit] 尚无工作区：只检查 headerbar");
                        }
                        let window = (capture_state.window.width(), capture_state.window.height());
                        if !crate::layout_audit::report(window, &targets) {
                            std::process::exit(5);
                        }
                        // 图标按钮的标准命中区（v0.2.3.3）：尺寸不按单个图标调，
                        // 这一项就是「整体标准」的可执行版本。
                        let icon_problems = crate::icons::audit(
                            &capture_state.window.clone().upcast::<gtk::Widget>(),
                        );
                        if icon_problems.is_empty() {
                            eprintln!(
                                "[layout-audit] ✓ 图标按钮 命中区统一 {}x{}，图标基准 {}px（{}）",
                                layout::ICON_BUTTON_WIDTH,
                                layout::ICON_BUTTON_HEIGHT,
                                layout::ICON_BOX,
                                crate::icons::optical_summary()
                            );
                        } else {
                            for problem in &icon_problems {
                                eprintln!("[layout-audit] ✗ 图标按钮标准：{problem}");
                            }
                            std::process::exit(5);
                        }
                    }
                    // 对话框是模态的：先强制关掉它，否则主窗口的关闭会被挡住，
                    // 无人值守运行会一直挂到外部超时（后端也就不会被清理）。
                    if let Some(dialog) = dialog.as_ref() {
                        dialog.force_close();
                    }
                    if let Some(about) = about.as_ref() {
                        about.force_close();
                    }
                    if let Some(mcp) = mcp.as_ref() {
                        mcp.force_close();
                    }
                    // 截图时刻可能正处在某个定时器里：关窗放进下一次主循环迭代，
                    // 让当前事件先结束再走 close-request 的同一条清理路径。
                    let window_for_close = capture_state.window.clone();
                    glib::idle_add_local_once(move || {
                        window_for_close.close();
                    });
                }
                Err(error) => {
                    eprintln!("[qa] 界面截图失败：{error}");
                    std::process::exit(2);
                }
            }
        });
    }
}

/// 关窗守卫的确认框（`ui-behavior-contract` §8.2）。
///
/// 与「断开连接」确认同一套写法：`AdwAlertDialog`、默认 / 关闭 response 都是「取消」、
/// 「放弃更改并退出」是破坏性样式。选「取消」什么都不做（窗口保持原样）；
/// 选「放弃更改并退出」才调用 `on_discard`（即原有的 shutdown 流程）。
///
/// `confirmed` 由调用方共享：一旦确认过，后续 `close_request` 不再弹第二次。
fn confirm_close_with_dirty(
    state: &Rc<UiState>,
    dirty: &[crate::data_page::DirtyTabSummary],
    [sql, designs, active]: [&[String]; 3],
    confirmed: &Rc<Cell<bool>>,
    on_discard: Rc<dyn Fn() -> glib::Propagation>,
) {
    let mut sections = Vec::new();
    if !dirty.is_empty() {
        sections.push(crate::tabs::close_guard_body(dirty));
    }
    for (titles, key) in [
        (sql, "dialogs.close_guard_sql"),
        (designs, "table_design.close_window"),
        (active, "dialogs.close_guard_active"),
    ] {
        if !titles.is_empty() {
            sections.push(l10n::tf(key, &[("titles", titles.join(", "))]));
        }
    }
    let body = sections.join("\n\n");
    let dialog = adw::AlertDialog::new(Some(l10n::t("dialogs.close_guard_heading")), Some(&body));
    if state.close_prompt_open.replace(true) {
        return;
    }
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("discard", l10n::t("dialogs.close_guard_btn_discard_quit"));
    dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let rows: usize = dirty
        .iter()
        .map(crate::data_page::DirtyTabSummary::rows)
        .sum();
    eprintln!(
        "[close] 关窗守卫：{} 个表标签有 {} 行未提交（{}）",
        dirty.len(),
        rows,
        dirty
            .iter()
            .map(crate::data_page::DirtyTabSummary::line)
            .collect::<Vec<_>>()
            .join("；")
    );
    let handled = Rc::new(Cell::new(false));
    {
        let handled = Rc::clone(&handled);
        let state = Rc::clone(state);
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if handled.replace(true) {
                return;
            }
            state.close_prompt_open.set(false);
            if response == "discard" {
                eprintln!("[close] 已放弃未提交更改并退出（{rows} 行）");
                // 忽略返回值：这里不需要把 Propagation 交给 GTK，窗口由
                // `ShutdownComplete` 销毁（与原关窗路径一致）。
                let _ = on_discard();
            } else {
                state.restart_language.take();
                if let Some(actions) = state.actions.borrow().as_ref() {
                    refresh_lang_actions(actions);
                }
                eprintln!("[close] 取消关窗：保持在工作区");
            }
        });
    }
    // 无人值守验证（`--qa-close-dirty answer=…`）：答案仍然走对话框自己的 response
    // 信号，与用户点按钮同一个入口，不是绕过确认的另一条关窗路径。
    if let Some(answer) = crate::qa::close_dirty() {
        let dialog_for_qa = dialog.clone();
        let confirmed = Rc::clone(confirmed);
        glib::timeout_add_local_once(Duration::from_millis(1_200), move || {
            // 对话框已经由别的关窗请求收场（例如截图后又关了一次窗）：不再送答案，
            // 否则会在已关闭的对话框上 emit，只留下一条 Adwaita-CRITICAL。
            if handled.get() {
                eprintln!("[qa] 确认框已收场，不再送 answer={}", answer.response());
                return;
            }
            eprintln!(
                "[qa] t=+{}ms 关窗守卫：送 answer={} 到确认框",
                crate::qa::elapsed_ms(),
                answer.response()
            );
            let value = glib::Value::from(answer.response());
            dialog_for_qa.emit_by_name::<()>("response", &[&value]);
            if dialog_for_qa.is_visible() {
                dialog_for_qa.close();
            }
            if answer == crate::qa::CloseDirtyAnswer::Cancel {
                // 无人值守收尾：确认框已经答过一次，`--qa-exit-after-ms`（或截图后的
                // 自动关窗）不该再撞上同一张确认框，否则进程只能等外部 timeout。
                confirmed.set(true);
                eprintln!("[qa] 取消关窗已取证：后续关窗直接放行（--qa-exit-after-ms 收尾）");
            }
        });
    }
    dialog.present(Some(&state.window));
}

fn system_window_title(title: &str) -> String {
    const SUFFIX: &str = " — Sqarvo";
    if title == "Sqarvo" || title.ends_with(SUFFIX) {
        title.to_owned()
    } else {
        format!("{title}{SUFFIX}")
    }
}

/// Refresh the toolbar from the same logical targets used by the command path.
fn schedule_toolbar_refresh(state: &Rc<UiState>) {
    if state.toolbar_refresh_scheduled.replace(true) {
        return;
    }
    let state = Rc::downgrade(state);
    glib::idle_add_local_once(move || {
        let Some(state) = state.upgrade() else { return };
        state.toolbar_refresh_scheduled.set(false);
        if let Some(workspace) = state.workspace.borrow().as_ref() {
            let toolbar = state.toolbar();
            let target = toolbar_target(&state, workspace);
            let (summary, details) = target_copy(&state, workspace, &target.action);
            let tooltip = toolbar.update_target(
                target.clone(),
                Toolbar::KINDS.map(|kind| supports_category(workspace, &target.action, kind)),
                summary.as_deref(),
                details.as_deref(),
            );
            workspace.tabs.set_new_query_tooltip(&tooltip);
            toolbar.set_active(workspace.tabs.workspace_shortcut());
        }
    });
}

fn toolbar_target(state: &UiState, workspace: &Workspace) -> ToolbarTarget {
    let action = workspace.tabs.action_context();
    let browse_session = match &action {
        TargetState::Available(target) => state.registry.borrow().as_ref().and_then(|registry| {
            if registry.has_database_schema(&target.profile_id) {
                let scope = target.scope.as_ref()?;
                if scope.kind != ObjectKind::Schema as i32 {
                    return None;
                }
                registry.browse_session_for_object(&target.profile_id, scope)
            } else {
                registry.session_for_key(&target.profile_id)
            }
        }),
        _ => None,
    };
    // A surviving tab can be the authority when its browsing connection is offline.
    let workspace_session = if matches!(action, TargetState::Available(_))
        && browse_session.is_none()
        && workspace.tree.navigation_target() == TargetState::None
    {
        workspace.tabs.current().and_then(|tab| tab.session())
    } else {
        None
    };
    let profile_revision = match &action {
        TargetState::Available(target) => state
            .registry
            .borrow()
            .as_ref()
            .and_then(|registry| registry.saved(&target.profile_id))
            .map(|profile| profile.revision),
        _ => None,
    };
    ToolbarTarget {
        action,
        browse_session,
        profile_revision,
        workspace_session,
    }
}

fn supports_category(workspace: &Workspace, action: &TargetState, kind: KindShortcut) -> bool {
    if kind == KindShortcut::Queries {
        return matches!(action, TargetState::Available(target)
            if workspace.tabs.can_browse_saved_queries(target));
    }
    let group = match kind {
        KindShortcut::Tables => KindGroup::Tables,
        KindShortcut::Views => KindGroup::Views,
        KindShortcut::Functions => KindGroup::Functions,
        KindShortcut::Procedures => KindGroup::Procedures,
        KindShortcut::Triggers => KindGroup::Triggers,
        _ => return false,
    };
    match action {
        TargetState::Available(target) | TargetState::Unavailable(target) => {
            workspace.tree.supports_group(target, group)
        }
        TargetState::None => matches!(kind, KindShortcut::Tables | KindShortcut::Views),
    }
}

fn target_copy(
    state: &UiState,
    workspace: &Workspace,
    action: &TargetState,
) -> (Option<String>, Option<String>) {
    let (target, unavailable) = match action {
        TargetState::Available(target) => (target, false),
        TargetState::Unavailable(target) => (target, true),
        TargetState::None => return (None, None),
    };
    let row = state
        .registry
        .borrow()
        .as_ref()
        .and_then(|registry| registry.snapshot(&target.profile_id));
    let connection = row
        .as_ref()
        .map(|row| row.label().to_owned())
        .or_else(|| {
            workspace
                .tree
                .navigation_connection_label(&target.profile_id)
        })
        .unwrap_or_else(|| l10n::t("object_tree.connection_unnamed").to_owned());
    let scope = target.scope.as_ref();
    let database = scope.and_then(|scope| {
        if !scope.catalog.is_empty() {
            Some(scope.catalog.as_str())
        } else if scope.kind == ObjectKind::Catalog as i32 && !scope.name.is_empty() {
            Some(scope.name.as_str())
        } else {
            None
        }
    });
    let schema = scope.and_then(|scope| {
        let name = if scope.schema.is_empty() && scope.kind == ObjectKind::Schema as i32 {
            &scope.name
        } else {
            &scope.schema
        };
        (!name.is_empty()).then_some(name.as_str())
    });
    let identity = [Some(connection.as_str()), database, schema]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let summary = l10n::tf(
        if unavailable {
            "shell.target_unavailable"
        } else {
            "shell.target"
        },
        &[("target", identity)],
    );
    let mut details = vec![summary.clone()];
    if scope.is_none() {
        details.push(l10n::t("shell.target_connection_only").to_owned());
    }
    if let Some(resource) = target.resource.as_ref().map(|resource| &resource.object)
        && Some(resource.name.as_str()) != database
        && Some(resource.name.as_str()) != schema
        && !resource.name.is_empty()
    {
        details.push(resource.name.clone());
    }
    if let Some(row) = row
        .as_ref()
        .filter(|row| !row.target.is_empty() && row.target != connection)
    {
        details.push(row.target.clone());
    }
    if unavailable {
        details.push(l10n::t("object_tree.target_unavailable").to_owned());
    }
    let workspace_target = workspace.tabs.workspace_context();
    let same_scope = matches!(workspace_target, TargetState::Available(active)
        if same_toolbar_scope(&active, target));
    let show = unavailable || !same_scope;
    (show.then_some(summary), Some(details.join("\n")))
}

fn same_toolbar_scope(active: &ActionTarget, target: &ActionTarget) -> bool {
    if active.profile_id != target.profile_id {
        return false;
    }
    fn scope_key(scope: &ObjectRef) -> Option<(&str, &str)> {
        // The query binding can contain just the confirmed catalog name,
        // whereas navigation can carry it in both fields of the same scope.
        let name = scope.name.as_str();
        let catalog = scope.catalog.as_str();
        let schema = scope.schema.as_str();
        match ObjectKind::try_from(scope.kind).ok()? {
            ObjectKind::Catalog if schema.is_empty() && (catalog.is_empty() || name == catalog) => {
                (!name.is_empty()).then_some((name, ""))
            }
            ObjectKind::Schema if !name.is_empty() && (schema.is_empty() || name == schema) => {
                Some((catalog, name))
            }
            _ => None,
        }
    }
    let active = active.scope.as_ref().and_then(scope_key);
    active.is_some() && active == target.scope.as_ref().and_then(scope_key)
}

#[derive(Clone, Copy)]
enum ToolbarCommand {
    Query,
    Browse(KindShortcut),
}

fn request_new_query_tab(state: &Rc<UiState>) {
    request_toolbar_command(state, ToolbarCommand::Query, None);
}

fn request_kind_entry(state: &Rc<UiState>, shortcut: KindShortcut, captured: ToolbarTarget) {
    request_toolbar_command(state, ToolbarCommand::Browse(shortcut), Some(captured));
}

fn request_toolbar_command(
    state: &Rc<UiState>,
    command: ToolbarCommand,
    captured: Option<ToolbarTarget>,
) {
    let Some(workspace) = state.workspace.borrow().as_ref().cloned() else {
        return;
    };
    let target = toolbar_target(state, &workspace);
    if !state.backend_ready.get() {
        return;
    }
    let requested = captured.as_ref().unwrap_or(&target);
    if !requested.can_dispatch_with(&target) {
        show_unavailable_toolbar_target(state, &workspace, &requested.action);
        return;
    }
    let (summary, details) = target_copy(state, &workspace, &target.action);
    let needs_confirmation = if let Some(summary) = summary.as_deref() {
        state.toolbar().target_needs_confirmation(summary)
    } else if workspace.tree.navigation_target() != TargetState::None {
        // The title stands in for the suppressed summary. If it cannot fit,
        // keep the full-target confirmation and the same dispatch recheck.
        let (_, natural, _, _) = state.title.measure(gtk::Orientation::Horizontal, -1);
        state.title.width() < natural
    } else {
        false
    };
    if let Some(details) = details
        && needs_confirmation
    {
        let heading = match command {
            ToolbarCommand::Query => l10n::t("shell.toolbar_new_query"),
            ToolbarCommand::Browse(kind) => kind.display_label(),
        };
        let dialog = adw::AlertDialog::new(Some(heading), Some(&details));
        dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
        dialog.add_response("continue", l10n::t("shell.target_continue"));
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let window = state.window.clone();
        let state = Rc::downgrade(state);
        let workspace = Rc::downgrade(&workspace);
        dialog.connect_response(None, move |_, response| {
            if response != "continue" {
                return;
            }
            let (Some(state), Some(workspace)) = (state.upgrade(), workspace.upgrade()) else {
                return;
            };
            let current = state.workspace.borrow().clone();
            if state.backend_ready.get()
                && current
                    .as_ref()
                    .is_some_and(|current| Rc::ptr_eq(current, &workspace))
                && target.can_dispatch_with(&toolbar_target(&state, &workspace))
            {
                execute_toolbar_command(&workspace, command, &target);
            } else {
                show_unavailable_toolbar_target(&state, &workspace, &target.action);
            }
        });
        dialog.present(Some(&window));
    } else {
        execute_toolbar_command(&workspace, command, &target);
    }
}

fn show_unavailable_toolbar_target(
    state: &Rc<UiState>,
    workspace: &Workspace,
    target: &TargetState,
) {
    let reason = l10n::t("object_tree.target_unavailable");
    workspace.tree.show_hint(reason);
    eprintln!("[toolbar] {reason}");
    if !workspace.tree.widget().is_mapped() {
        let (_, details) = target_copy(state, workspace, target);
        show_message(state, reason, details.as_deref().unwrap_or_default());
    }
}

fn execute_toolbar_command(workspace: &Workspace, command: ToolbarCommand, target: &ToolbarTarget) {
    match command {
        ToolbarCommand::Query => {
            if let Err(message) = workspace
                .tabs
                .new_query_tab_for_target(target.action.clone())
            {
                eprintln!("[tabs] 新建查询标签被拒绝：{message}");
            }
        }
        ToolbarCommand::Browse(KindShortcut::Queries) => {
            if let TargetState::Available(action) = &target.action {
                workspace.tabs.browse_saved_queries(action.clone());
            }
        }
        ToolbarCommand::Browse(kind) => {
            if let TargetState::Available(action) = &target.action
                && supports_category(workspace, &target.action, kind)
                && let (Some(mut scope), Some(session), Some(kinds)) =
                    (action.scope.clone(), &target.browse_session, kind.kinds())
            {
                scope.session_id.clone_from(session);
                workspace.tabs.browse_objects(scope, &kinds, true);
            } else {
                workspace
                    .tree
                    .show_hint(l10n::t("object_tree.target_database_required"));
            }
        }
    }
}

/// 打开（或呈现已打开的）连接对话框（新建连接）。
fn open_connection_dialog(state: &Rc<UiState>) {
    open_connection_dialog_for(state, None, None);
}

/// 在回包到达前保留发起者，即使缺凭据提示已经替换当前对话框。
#[derive(Default)]
struct ConnectionTestReplies(RefCell<HashMap<Uuid, Rc<ConnectionDialog>>>);

impl ConnectionTestReplies {
    fn watch_close(self: &Rc<Self>, dialog: &Rc<ConnectionDialog>) {
        let replies = Rc::downgrade(self);
        let target = Rc::downgrade(dialog);
        dialog.connect_closed(move || {
            if let Some(replies) = replies.upgrade() {
                replies
                    .0
                    .borrow_mut()
                    .retain(|_, dialog| !target.ptr_eq(&Rc::downgrade(dialog)));
            }
        });
    }

    fn track(&self, request: Uuid, dialog: &Rc<ConnectionDialog>) {
        self.0.borrow_mut().insert(request, Rc::clone(dialog));
    }

    fn dispatch(&self, request: Uuid, result: Result<TestReport, ConnectionFailure>) {
        let target = self.0.borrow_mut().remove(&request);
        if let Some(target) = target {
            target.finish_test(request, result);
        }
    }

    fn fail_remaining(&self) {
        for (request, target) in self.0.take() {
            target.finish_test(request, Err(ConnectionFailure::backend_unavailable()));
        }
    }
}

#[derive(Clone)]
struct CredentialBinding {
    tab_id: String,
    profile_key: String,
}

struct PendingConnectionSave {
    dialog: Rc<ConnectionDialog>,
    binding: Option<CredentialBinding>,
}

impl PendingConnectionSave {
    fn finish(self, failure: Option<&ConnectionFailure>) -> Option<CredentialBinding> {
        if !self.dialog.is_open() {
            return None;
        }
        self.dialog.set_pending(false);
        if let Some(failure) = failure {
            self.dialog.show_failure(failure);
            return None;
        }
        self.dialog.close();
        self.binding
    }
}

struct CredentialPrompt<'a> {
    reason: &'a str,
    tab_id: Option<&'a str>,
}

/// 打开连接对话框；`saved_key` 有值时用该条已保存连接预填字段。
///
/// 预填只改输入控件，**不会**自动连接：用户仍需显式点「测试连接」或「保存并连接」。
fn open_connection_dialog_for(
    state: &Rc<UiState>,
    saved_key: Option<&str>,
    prompt: Option<CredentialPrompt<'_>>,
) {
    open_connection_dialog_with_file(state, saved_key, prompt, None);
}

fn open_connection_dialog_with_file(
    state: &Rc<UiState>,
    saved_key: Option<&str>,
    prompt: Option<CredentialPrompt<'_>>,
    file: Option<&crate::sqlite_open::SqliteFile>,
) {
    if !state.backend_ready.get() {
        eprintln!("[sqarvo-desktop] 后端尚未连接，忽略「新建连接」");
        return;
    }
    let saved = match saved_key {
        Some(key) => {
            let saved = state.registry.borrow().as_ref().and_then(|r| r.saved(key));
            let Some(saved) = saved else {
                show_unavailable_tree_target(state);
                return;
            };
            Some(saved)
        }
        None => None,
    };
    // 槽位里的对话框只有「还开着」才复用：`present()` 对已经关闭的 `AdwDialog`
    // 是空操作，复用旧实例会让「编辑连接…」看起来没反应（#175）。要点编辑某条
    // 连接时必须按那条连接重建，否则会把别的连接的字段带过来。
    // 先把强引用拿出来：借用不能活到下面的 `borrow_mut()`（RefCell 会二次借用 panic）。
    let existing = state.dialog.borrow().as_ref().cloned();
    if let Some(dialog) = existing
        && saved_key.is_none()
        && dialog.is_open()
    {
        dialog.present(&state.window);
        return;
    }

    let drivers = state.drivers.borrow().clone();
    let dialog = ConnectionDialog::build(&drivers);
    if let Some(file) = file
        && !dialog.apply_sqlite_file(file)
    {
        show_message(
            state,
            l10n::t("dialogs.sqlite_open_title"),
            l10n::t("dialogs.sqlite_open_unavailable"),
        );
        return;
    }
    if let Some(saved) = saved {
        match dialog.apply_saved(&saved) {
            Ok(()) => eprintln!("[connections] 已用已保存连接预填对话框"),
            Err(reason) => {
                eprintln!("[connections] 无法预填已保存连接");
                show_message(
                    state,
                    l10n::t("dialogs.saved_driver_unavailable_title"),
                    &reason,
                );
                return;
            }
        }
    }

    let binding = prompt.and_then(|prompt| {
        dialog.show_prompt_reason(&l10n::tf(
            "dialogs.cred_missing_body",
            &[("reason", prompt.reason.to_owned())],
        ));
        Some(CredentialBinding {
            tab_id: prompt.tab_id?.to_owned(),
            profile_key: saved_key?.to_owned(),
        })
    });

    state.connection_tests.watch_close(&dialog);
    {
        let state = Rc::clone(state);
        let target = Rc::clone(&dialog);
        dialog.set_test_handler(Rc::new(move |draft: ConnectionDraft| {
            if let Some(request) = target.pending_test() {
                state.connection_tests.track(request, &target);
                let queued = state
                    .worker
                    .borrow()
                    .as_ref()
                    .is_some_and(|worker| worker.test_connection(request, draft));
                if !queued {
                    state
                        .connection_tests
                        .dispatch(request, Err(ConnectionFailure::backend_unavailable()));
                }
            }
        }));
    }
    {
        let state = Rc::clone(state);
        let target = Rc::clone(&dialog);
        dialog.set_save_handler(Rc::new(move |draft: ConnectionDraft| {
            submit_save(&state, &target, binding.clone(), draft);
        }));
    }
    {
        let state = Rc::downgrade(state);
        let target = Rc::downgrade(&dialog);
        dialog.connect_closed(move || {
            let Some(state) = state.upgrade() else {
                return;
            };
            let mut current = state.dialog.borrow_mut();
            if current
                .as_ref()
                .is_some_and(|dialog| Rc::downgrade(dialog).ptr_eq(&target))
            {
                current.take();
            }
        });
    }

    state.dialog.replace(Some(Rc::clone(&dialog)));
    dialog.present(&state.window);
}

/// 「按保存的凭据连接」的**唯一**入口（#144）：启动态侧栏点击与对象树点击都调它。
///
/// 只读 `connections.json` 里的引用，让后端从操作系统凭据库取密码：这里拿不到、
/// 也不写任何明文。三种去向：
///
/// - 已连接 → 展开 / 收起树上的连接节点（与点箭头同一条 `set_expanded`）；
/// - 未连接 → `registry.open(key)`（一次 `Connect`，成功后落到工作区 + 展开树）；
/// - 凭据缺失（服务器型驱动没有引用）→ 明确提示并打开预填对话框，不发无用 RPC。
fn connect_saved(state: &Rc<UiState>, key: &str) {
    let Some(registry) = state.registry.borrow().clone() else {
        eprintln!("[startup] 连接注册表不可用：忽略按保存凭据连接 {key}");
        return;
    };
    let Some(saved) = registry.saved(key) else {
        eprintln!("[startup] 连接注册表里没有 {key}：忽略这次点击");
        return;
    };
    let current = registry
        .snapshot(key)
        .map_or(ConnectionState::Disconnected, |row| row.state);
    let action = saved_click_action(current, &saved);
    eprintln!(
        "[startup] 点击已保存连接 {key} → connect_saved（{}）",
        action.name()
    );
    match action {
        SavedClickAction::ToggleExpanded => {
            match state.workspace.borrow().as_ref() {
                Some(workspace) => workspace.toggle_connection(key),
                // 启动态还没有工作区：连接已建立却还没有可展开的树节点（正常路径不会到这里）。
                None => eprintln!("[startup] 连接 {key} 已连接：启动态没有可展开的树节点"),
            }
        }
        SavedClickAction::Connect => registry.open(key),
        SavedClickAction::PromptForCredentials => {
            prompt_for_saved_credentials(state, key, l10n::t("dialogs.cred_missing_ref"), None)
        }
        SavedClickAction::Ignore => eprintln!(
            "[startup] 连接 {key} 正在连接/断开（{}）：忽略这次点击",
            current.name()
        ),
    }
}

/// 凭据缺失回落（#144）：明确提示 + 打开预填对话框，让用户补密码。
///
/// 提示写在对话框自己的状态行里（主标题是「凭据不存在：请重新输入密码」这类可读
/// 文案 + 稳定错误码），日志只带连接键与错误码，不带任何密码。
fn prompt_for_saved_credentials(
    state: &Rc<UiState>,
    key: &str,
    reason: &str,
    tab_id: Option<&str>,
) {
    eprintln!("[startup] 连接 {key} 的凭据缺失，已请求补充凭据");
    if crate::qa::enabled()
        && let Some(name) = state
            .registry
            .borrow()
            .as_ref()
            .and_then(|registry| registry.name_for_key(key))
    {
        eprintln!("[qa] 请求补充连接「{name}」的凭据");
    }
    open_connection_dialog_for(state, Some(key), Some(CredentialPrompt { reason, tab_id }));
}

fn prompt_for_binding_credentials(state: &Rc<UiState>, tab_id: &str, key: &str, reason: &str) {
    if state.dialog.borrow().is_some() {
        return;
    }
    prompt_for_saved_credentials(state, key, reason, Some(tab_id));
}

/// 浏览会话建立后的界面效果（#144）：**还没有工作区**时落到工作区并展开该连接。
///
/// 已经在工作区里（用户点树上的另一条连接、或 QA 展开树）就什么都不做：注册表
/// 状态变化已经让树重新渲染，树的自动展开与用户点击走的是同一条路径。
fn browse_session_opened(
    state: &Rc<UiState>,
    registry: &Rc<ConnectionRegistry>,
    key: &str,
    session: &BrowseSession,
) {
    if state
        .workspace
        .borrow()
        .as_ref()
        .is_none_or(|workspace| workspace.session_id.borrow().is_some())
    {
        return;
    }
    let Some(saved) = registry.saved(key) else {
        eprintln!("[startup] 浏览会话已建立，但连接已不在注册表：{key}");
        return;
    };
    // 标题规则（§5.1）用连接名；数据页 / 新查询标签绑定到这条连接。
    state.connection_name.replace(Some(saved.name.clone()));
    registry.set_active(Some(key), None);
    let outcome = ConnectOutcome {
        credential_ref: saved.credential_ref.clone(),
        connection_id: session.connection_id.clone(),
        session_id: session.session_id.clone(),
        driver_id: session.driver_id.clone(),
        server_version: session.server_version.clone(),
        latency_millis: session.latency_millis,
        // 会话列表由 `dispatch` 里的 `ListSessions` 回报；这里不伪造一份。
        sessions: Vec::new(),
        capabilities: session.capabilities.clone(),
        saved_profile: None,
    };
    eprintln!(
        "[startup] 已按保存的凭据连接 {key}（驱动 {}，会话 {}）：落到工作区并展开连接",
        session.driver_id,
        short_id(&session.session_id)
    );
    workspace_connected(state, &outcome, Some(key));
    if let Some(workspace) = state.workspace.borrow().as_ref() {
        workspace.expand_connection(key);
    }
}

/// 后端失效时给用户的两条路：重启 Sqarvo、查看日志。
///
/// 设计原则（v0.2.3.2）：用户看不到「前端 / 后端」这层实现，只认识「这一个软件」。
/// 所以这里不说「后端进程已退出」，只说「本地服务已失效」「需要重启」，并把
/// 日志查看做成同一张卡片里的第二个出口——反馈问题时能直接拿到文件。
fn show_backend_failure_dialog(state: &Rc<UiState>) {
    let dialog = adw::AlertDialog::new(
        Some(l10n::t("shell.recovery_title")),
        Some(l10n::t("shell.recovery_body")),
    );
    dialog.add_response("cancel", l10n::t("shell.recovery_btn_cancel"));
    dialog.add_response("logs", l10n::t("shell.recovery_btn_logs"));
    dialog.add_response("restart", l10n::t("shell.recovery_btn_restart"));
    dialog.set_response_appearance("restart", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let state_for_dialog = Rc::clone(state);
    dialog.connect_response(None, move |_, response| match response {
        "restart" => restart_software(&state_for_dialog),
        "logs" => crate::logs::present_window(Some(state_for_dialog.window.upcast_ref())),
        _ => {}
    });
    dialog.present(Some(&state.window));
}

/// 恢复本地服务，保留现有工作区和编辑缓冲区。
fn restart_software(state: &Rc<UiState>) {
    eprintln!("[recovery] 用户选择重启本地服务");
    if let Some(workspace) = state.workspace.borrow().as_ref() {
        workspace.tabs.set_backend_ready(false);
    }
    state.backend_ready.set(false);
    state.toolbar().set_backend_ready(false);
    state.connection_name.replace(None);
    if let Some(actions) = state.actions.borrow().as_ref() {
        actions.set_backend_ready(false);
        actions.set_workspace_ready(state.workspace.borrow().is_some());
    }
    if state.workspace.borrow().is_none() {
        show_loading(
            &state.slot,
            &state.title,
            l10n::t("startup.desc_restarting"),
        );
    }
    if let Some(worker) = state.worker.borrow().as_ref() {
        worker.disconnect();
        worker.connect();
    }
}

/// 选中项 → `Objects` 固定页的作用域（catalog 引用 + 表/视图）。
///
/// 规则（v0.2.3.2，按评审确认的口径）：
/// - 选中库（catalog / schema）→ 该库的**表**；
/// - 选中 `Tables` 或其下级 → 该库的表；
/// - 选中 `Views`、例程、触发器分类或其对象 → 对应分类；
/// - 表下的 `Fields` / `Indexes` / `Foreign Keys` / `Triggers` → 该表所在库的表；
/// - 连接、占位行 → `None`（页内回到空态）。
///
/// v0.2.3.3 起不再产出页内文案：标题与列表之间那一行说明已删除（用户要求），
/// 作用域只由列表内容表达。
/// 树选中在 `Objects` 页上落成什么。
enum ObjectsTarget {
    /// 能列出来：库引用 + 要列的种类。
    List(ObjectRef, Vec<ObjectKind>),
    /// 有入口、没有列表能力（`Functions` / `Queries`）：如实说明，不摆假数据。
    Unavailable(crate::tabs::KindShortcut),
    /// 没有作用域（连接、占位行）：空态。
    Empty,
}

fn objects_target(selection: &TreeSelection) -> ObjectsTarget {
    let tables = vec![ObjectKind::Table];
    match selection {
        TreeSelection::Object { node, parent } => match node.kind {
            ObjectKind::Catalog | ObjectKind::Schema => {
                ObjectsTarget::List(node.reference.clone(), tables)
            }
            _ => object_scope(&node.reference).map_or(ObjectsTarget::Empty, |scope| {
                let group = if node.kind == ObjectKind::Trigger && parent.is_some() {
                    KindGroup::Tables
                } else {
                    KindGroup::for_object_kind(node.kind).unwrap_or(KindGroup::Tables)
                };
                ObjectsTarget::List(scope, group.kinds().unwrap_or_default())
            }),
        },
        TreeSelection::Group { group, parent } => group
            .kinds()
            .map_or(ObjectsTarget::Unavailable(KindShortcut::Queries), |kinds| {
                ObjectsTarget::List(parent.clone(), kinds)
            }),
        TreeSelection::Connection(_) | TreeSelection::None => ObjectsTarget::Empty,
    }
}

/// Stable identity used to coalesce tab status updates without retaining metadata.
#[derive(Debug, PartialEq, Eq)]
struct InspectorPin {
    tab: String,
    target: InspectorPinTarget,
}

#[derive(Debug, PartialEq, Eq)]
enum InspectorPinTarget {
    Empty,
    Connection {
        profile: String,
        session: String,
    },
    TreeObject {
        object: ObjectRef,
        parent: Option<ObjectRef>,
    },
    TreeGroup {
        group: KindGroup,
        parent: ObjectRef,
    },
    Table(Option<ObjectRef>),
    Catalog {
        binding: InspectorCatalogBinding,
        browse_session: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct InspectorCatalogBinding {
    profile: String,
    query_session: Option<String>,
    kind: crate::backend::query::CatalogKind,
    name: Option<String>,
}

impl InspectorPin {
    fn same_catalog_binding(&self, next: &Self) -> bool {
        self.tab == next.tab
            && matches!(
                (&self.target, &next.target),
                (
                    InspectorPinTarget::Catalog { binding: previous, .. },
                    InspectorPinTarget::Catalog { binding: current, .. },
                ) if previous == current
            )
    }
}

fn inspector_default_available(
    pin: &crate::tabs::TabPin,
    registry: Option<&ConnectionRegistry>,
) -> bool {
    use crate::tabs::TabPin;
    let Some(registry) = registry else {
        return false;
    };
    match pin {
        TabPin::Table { entry: Some(entry) } => registry
            .hub_for_session(&entry.reference.session_id)
            .is_some(),
        TabPin::QueryCatalog {
            connection_key,
            query_session,
            name: Some(name),
            ..
        } => registry.snapshot(connection_key).is_some_and(|connection| {
            connection.state != ConnectionState::Disconnecting
                && (query_session.is_some()
                    || registry
                        .browse_session_for_database(connection_key, Some(name))
                        .is_some())
        }),
        _ => false,
    }
}

fn inspector_actions(
    registry: &ConnectionRegistry,
    object: Option<&crate::proto::services::v1::ObjectRef>,
    profile: Option<&str>,
) -> (
    Option<String>,
    Option<crate::workspace_context::ActionTarget>,
) {
    use crate::workspace_context::{ActionTarget, ResourceIdentity, object_scope};
    let Some(object) = object else {
        return (
            None,
            profile.map(|profile| ActionTarget::new(profile, None)),
        );
    };
    let Some(profile) = registry.key_for_session(&object.session_id) else {
        return (None, None);
    };
    let kind = ObjectKind::try_from(object.kind).unwrap_or_default();
    let reveal = matches!(
        kind,
        ObjectKind::Catalog
            | ObjectKind::Schema
            | ObjectKind::Table
            | ObjectKind::View
            | ObjectKind::Trigger
            | ObjectKind::Function
            | ObjectKind::Procedure
    )
    .then(|| {
        ActionTarget::new(&profile, object_scope(object).as_ref())
            .with_resource(ResourceIdentity::new(&profile, object))
    });
    let driver = registry.driver_for_session(&object.session_id);
    (inspector_qualified_name(object, driver.as_deref()), reveal)
}

fn inspector_qualified_name(
    object: &crate::proto::services::v1::ObjectRef,
    driver: Option<&str>,
) -> Option<String> {
    use sqarvo_sql_analysis::Profile;
    let profile = Profile::from_driver(driver);
    let kind = ObjectKind::try_from(object.kind).ok()?;
    let supported = match profile {
        Profile::SQLite => matches!(
            kind,
            ObjectKind::Table | ObjectKind::View | ObjectKind::Trigger
        ),
        Profile::MariaUnknown => matches!(
            kind,
            ObjectKind::Table
                | ObjectKind::View
                | ObjectKind::Trigger
                | ObjectKind::Function
                | ObjectKind::Procedure
        ),
        _ => false,
    };
    if !supported
        || object.catalog.is_empty()
        || !object.schema.is_empty()
        || object.name.is_empty()
    {
        return None;
    }
    Some(crate::object_commands::qualified_name(object, profile))
}

fn pin_identity(
    tab_id: &str,
    pin: &crate::tabs::TabPin,
    selection: Option<&TreeSelection>,
    browse_session: Option<&str>,
) -> InspectorPin {
    use crate::tabs::TabPin;
    let target = match pin {
        TabPin::None => InspectorPinTarget::Empty,
        TabPin::Tree => match selection {
            Some(TreeSelection::Connection(snapshot)) => InspectorPinTarget::Connection {
                profile: snapshot.key.clone(),
                session: snapshot.session_id.clone(),
            },
            Some(TreeSelection::Object { node, parent }) => InspectorPinTarget::TreeObject {
                object: node.reference.clone(),
                parent: parent.as_ref().map(|node| node.reference.clone()),
            },
            Some(TreeSelection::Group { group, parent }) => InspectorPinTarget::TreeGroup {
                group: *group,
                parent: parent.clone(),
            },
            Some(TreeSelection::None) | None => InspectorPinTarget::Empty,
        },
        TabPin::Table { entry } => {
            InspectorPinTarget::Table(entry.as_ref().map(|entry| entry.reference.clone()))
        }
        TabPin::QueryCatalog {
            connection_key,
            query_session,
            kind,
            name,
        } => InspectorPinTarget::Catalog {
            binding: InspectorCatalogBinding {
                profile: connection_key.clone(),
                query_session: query_session.clone(),
                kind: *kind,
                name: name.clone(),
            },
            browse_session: browse_session.map(str::to_owned),
        },
    };
    InspectorPin {
        tab: tab_id.to_owned(),
        target,
    }
}

/// 把保存草稿交给 worker；worker 不可用时立刻在对话框里报错。
fn submit_save(
    state: &UiState,
    dialog: &Rc<ConnectionDialog>,
    binding: Option<CredentialBinding>,
    draft: ConnectionDraft,
) {
    let request = Uuid::new_v4();
    let queued = state.worker.borrow().as_ref().is_some_and(|worker| {
        if dialog.is_editing() {
            worker.save_only(request, draft)
        } else {
            worker.save_and_connect(request, draft)
        }
    });
    if queued {
        state.connection_saves.borrow_mut().insert(
            request,
            PendingConnectionSave {
                dialog: Rc::clone(dialog),
                binding,
            },
        );
    } else {
        dialog.set_pending(false);
        dialog.show_failure(&ConnectionFailure::backend_unavailable());
    }
}

fn settle_connection_save(
    state: &UiState,
    request: Uuid,
    failure: Option<&ConnectionFailure>,
) -> Option<CredentialBinding> {
    let pending = state.connection_saves.borrow_mut().remove(&request);
    if let Some(pending) = pending {
        pending.finish(failure)
    } else {
        None
    }
}

fn finish_connection_save(
    state: &UiState,
    request: Uuid,
    result: Result<crate::config::SavedConnection, ConnectionFailure>,
) {
    let binding = settle_connection_save(state, request, result.as_ref().err());
    match result {
        Ok(outcome) => {
            let name = outcome.display_label();
            if let Some(registry) = state.registry.borrow().clone() {
                let key = registry.upsert_profile(outcome);
                if let Some(binding) = binding
                    && binding.profile_key == key
                    && let Some(workspace) = state.workspace.borrow().clone()
                {
                    workspace.tabs.rebind_connection(&binding.tab_id, &key);
                }
            }
            let message = l10n::tf("status_bar.idle_saved", &[("name", name)]);
            if let Some(workspace) = state.workspace.borrow().as_ref() {
                workspace.tree.show_hint(&message);
            }
            eprintln!("[connections] 已保存连接");
        }
        Err(failure) => eprintln!("[sqarvo-desktop] 保存连接失败：[{}]", failure.code()),
    }
}

fn finish_save_and_connect(
    state: &Rc<UiState>,
    request: Uuid,
    name: String,
    result: Result<ConnectOutcome, ConnectionFailure>,
) {
    settle_connection_save(state, request, result.as_ref().err());
    match result {
        Ok(outcome) => {
            state.connection_name.replace(Some(name));
            if let Some(registry) = state.registry.borrow().clone()
                && let Some(saved) = outcome.saved_profile.clone()
            {
                let key = registry.upsert_profile(saved);
                registry.set_active(Some(&key), Some(&outcome.session_id));
                registry.log_sessions("保存并连接后");
                registry.open(&key);
            }
            workspace_connected(
                state,
                &outcome,
                outcome
                    .saved_profile
                    .as_ref()
                    .map(|saved| saved.profile_id.as_str()),
            );
            maybe_run_qa_sql(state);
            maybe_run_qa_data(state);
            maybe_run_qa_browse(state);
            maybe_run_qa_tree(state);
        }
        Err(failure) => eprintln!("[sqarvo-desktop] 连接失败：[{}]", failure.code()),
    }
}

/// QA（`--qa-startup-click <name>`）：在启动态侧栏按名字激活一行。
///
/// 走的是对象树的 `GtkListView::activate` 信号：与用户双击 / 回车同一条行激活
/// 路径，因此「按保存凭据连接」整条链路（connect_saved → registry.open →
/// Connect → 落到工作区）都被真实走到，没有绕过界面直调 gRPC。
fn maybe_run_qa_startup_click(state: &Rc<UiState>) {
    let Some(name) = crate::qa::startup_click() else {
        return;
    };
    let Some(startup) = state.workspace.borrow().clone() else {
        eprintln!("[qa] 启动态工作区尚未建立：--qa-startup-click 未生效");
        std::process::exit(4);
    };
    eprintln!("[qa] 启动态点击：{name}");
    // 让第一帧先渲染出来（与用户看到行之后才点同一个顺序）。
    glib::timeout_add_local_once(Duration::from_millis(400), move || {
        if let Err(reason) = startup.tree.qa_activate_connection(&name) {
            eprintln!("[qa] 启动态点击失败：{reason}");
            std::process::exit(4);
        }
    });
}

/// QA（`--qa-startup-menu <name>` / `--qa-startup-menu-pick <label>`）：打开右键菜单并按文案点条目。
///
/// 菜单本身由 [`TreePanel::qa_open_connection_menu`] 走对象树的
/// 右键菜单路径打开；点条目走按钮自己的 `clicked` 信号。
fn maybe_run_qa_startup_menu(state: &Rc<UiState>) {
    let Some(name) = crate::qa::startup_menu() else {
        return;
    };
    let Some(startup) = state.workspace.borrow().clone() else {
        eprintln!("[qa] 启动态工作区尚未建立：--qa-startup-menu 未生效");
        std::process::exit(4);
    };
    let pick = crate::qa::startup_menu_pick();
    glib::idle_add_local_once(move || {
        if let Err(reason) = startup.tree.qa_open_connection_menu(&name) {
            eprintln!("[qa] 打开右键菜单失败：{reason}");
            std::process::exit(4);
        }
        // 原生弹出菜单会在窗口失去焦点时收起并清空槽位。在同一轮主循环
        // 按真实菜单动作选中条目，避免在打开与激活之间处理无关的焦点事件。
        if let Some(pick) = pick
            && let Err(reason) = startup.tree.qa_pick_context_menu(&pick)
        {
            eprintln!("[qa] 点右键菜单条目失败：{reason}");
            std::process::exit(4);
        }
    });
}

/// QA（`--qa-delete-connection <name>`）：走「删除连接」同一条回调并自动确认。
fn maybe_run_qa_delete_connection(state: &Rc<UiState>) {
    let Some(name) = crate::qa::delete_connection() else {
        return;
    };
    let state = Rc::clone(state);
    glib::timeout_add_local_once(Duration::from_millis(400), move || {
        let key = state.registry.borrow().as_ref().and_then(|registry| {
            registry
                .snapshots()
                .into_iter()
                .find(|row| row.name == name)
                .map(|row| row.key)
        });
        let Some(key) = key else {
            eprintln!("[qa] 删除连接失败：注册表里没有「{name}」");
            std::process::exit(4);
        };
        confirm_delete_saved(&state, &key);
    });
}

/// QA 自动化：把档案填进对话框（与用户输入同一控件），再触发「保存并连接」的回调。
///
/// 档案里的驱动必须是后端 `ListDrivers` 返回的驱动；否则打印原因并以退出码 4 结束，
/// 而不是继续跑一个「档案没生效」的验证。
fn maybe_run_qa_profile(state: &Rc<UiState>) {
    let Some(profile) = crate::qa::profile() else {
        return;
    };
    open_connection_dialog(state);
    let dialog = state.dialog.borrow().as_ref().cloned();
    let Some(dialog) = dialog else {
        eprintln!("[qa] 无法打开连接对话框，档案未生效");
        std::process::exit(4);
    };
    if let Err(reason) = dialog.apply_profile(&profile) {
        eprintln!("[qa] 档案无法应用：{reason}");
        std::process::exit(4);
    }
    eprintln!(
        "[qa] 档案已填入对话框：驱动 {}（{}）",
        dialog.selected_driver_id().unwrap_or("?"),
        profile
            .path
            .as_deref()
            .map(|path| format!("路径 {path}"))
            .unwrap_or_else(|| {
                if profile.database.trim().is_empty() {
                    // 无默认库：目标文案不带尾随斜杠。
                    format!("{}:{}（无默认库）", profile.host, profile.port)
                } else {
                    format!("{}:{}/{}", profile.host, profile.port, profile.database)
                }
            })
    );
    // 让 GTK 先完成一次布局/绘制，再走与按钮完全相同的路径。
    let action = crate::qa::action();
    glib::timeout_add_local_once(
        std::time::Duration::from_millis(250),
        move || match action {
            crate::qa::QaAction::Test => dialog.submit_test(),
            crate::qa::QaAction::Save => dialog.submit_save(),
        },
    );
}

fn noop_handler() -> Rc<dyn Fn()> {
    Rc::new(|| {})
}

/// 替换状态页容器中的内容。
fn set_page(slot: &gtk::Box, page: &impl IsA<gtk::Widget>) {
    while let Some(child) = slot.first_child() {
        slot.remove(&child);
    }
    // 页面必须跟随 slot 收缩，否则按自然高度布局会溢出窗口（大结果集时尤其明显）。
    page.set_vexpand(true);
    page.set_valign(gtk::Align::Fill);
    slot.append(page);
}

fn set_startup_title(title: &adw::WindowTitle, status: &str) {
    title.set_title("Sqarvo");
    title.set_subtitle("");
    title.set_tooltip_text(Some(status));
    title.update_property(&[gtk::accessible::Property::Description(status)]);
}

/// Loading：握手进行中。
fn show_loading(slot: &gtk::Box, title: &adw::WindowTitle, stage: &str) {
    set_startup_title(title, l10n::t("shell.title_connecting"));
    let page = adw::StatusPage::builder()
        .title(l10n::t("startup.loading_title"))
        .description(stage)
        .build();
    let spinner = gtk::Spinner::new();
    spinner.update_property(&[gtk::accessible::Property::Label(l10n::t(
        "startup.loading_title",
    ))]);
    spinner.set_size_request(metrics().spinner_px, metrics().spinner_px);
    spinner.set_margin_top(gap(Gap::Xl));
    spinner.start();
    page.set_child(Some(&spinner));
    set_page(slot, &page);
}

/// Connected：握手成功即落到工作区外壳（#139）。
///
/// 侧栏是对象树（已保存连接全部未连接），主区域是固定 `Objects` 标签的空态，
/// 全局状态行仅显示 MCP 访问策略。
fn show_startup_workspace(state: &Rc<UiState>, snapshot: &ConnectedSnapshot) {
    let existing = state.workspace.borrow().clone();
    let workspace = existing.unwrap_or_else(|| {
        let workspace = Workspace::new(state, crate::window_state::load_panels());
        state
            .mcp_access
            .attach_indicator(workspace.status().mcp_indicator());
        state.workspace.replace(Some(Rc::clone(&workspace)));
        workspace
    });
    if workspace.widget().parent().is_none() {
        set_page(&state.slot, workspace.widget());
    }
    if let Some(actions) = state.actions.borrow().as_ref() {
        actions.set_workspace_ready(true);
    }
    workspace.tabs.set_initial_objects_hint(true);
    workspace.tabs.set_backend_pid(snapshot.backend_pid);
    workspace.tabs.set_backend_ready(true);
    workspace.tabs.refresh_current();
    if workspace.tabs.current_id().as_deref() == Some(crate::tabs::OBJECTS_TAB_ID) {
        workspace
            .status()
            .show_no_table(l10n::t("status_bar.no_table_startup"));
    }
    eprintln!(
        "[bench] t=+{}ms state=StartupWorkspace",
        crate::qa::elapsed_ms()
    );
}

fn confirm_delete_saved(state: &Rc<UiState>, key: &str) {
    let Some(registry) = state.registry.borrow().clone() else {
        return;
    };
    let Some(saved) = registry.saved(key) else {
        eprintln!("[startup] 删除：注册表里没有 {key}");
        return;
    };
    let body = l10n::tf(
        "object_tree.dlg_delete_body",
        &[
            ("name", saved.name.clone()),
            ("target", saved.target_label()),
        ],
    );
    let dialog =
        adw::AlertDialog::new(Some(l10n::t("object_tree.dlg_delete_heading")), Some(&body));
    let saved_name = saved.name.clone();
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("delete", l10n::t("object_tree.dlg_delete_btn"));
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    {
        let state = Rc::clone(state);
        let handled = Rc::new(Cell::new(false));
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if handled.replace(true) || response != "delete" {
                return;
            }
            if let Some(worker) = state.worker.borrow().as_ref() {
                worker.delete_profile(saved.profile_id.clone(), saved.revision);
            } else {
                let failure = ConnectionFailure::backend_unavailable();
                show_message(
                    &state,
                    l10n::t("dialogs.delete_failed_heading"),
                    &l10n::tf(
                        "dialogs.delete_failed_body",
                        &[("error", failure.detail().to_owned())],
                    ),
                );
            }
        });
    }
    dialog.present(Some(&state.window));
    // 无人值守验证（`--qa-delete-connection <name>`）：仍然走对话框自己的 response
    // 信号，与用户点「删除连接」同一个入口，不是绕过确认直接删。
    if crate::qa::delete_connection().as_deref() == Some(saved_name.as_str()) {
        eprintln!("[qa] 自动确认删除连接「{saved_name}」");
        let dialog_for_qa = dialog.clone();
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            let value = glib::Value::from("delete");
            dialog_for_qa.emit_by_name::<()>("response", &[&value]);
            if dialog_for_qa.is_visible() {
                dialog_for_qa.close();
            }
        });
    }
}

/// 一条不可操作的提示对话框。
fn show_message(state: &Rc<UiState>, heading: &str, body: &str) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_response("close", l10n::t("dialogs.msg_btn_ok"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(&state.window));
}

/// 连接数据库后的主界面：左侧对象树 + 右侧标签工作区（一标签一会话）。
///
/// 标签、会话与页面都在 [`crate::tabs::TabSet`] 里；本函数只负责把它接上外壳、
/// 对象树与 DDL 面板，并把「当前标签」的状态转成状态栏与 `win.*` 动作的可用性。
fn workspace_connected(state: &Rc<UiState>, outcome: &ConnectOutcome, profile_id: Option<&str>) {
    let Some(workspace) = state.workspace.borrow().clone() else {
        return;
    };
    let first = workspace
        .session_id
        .replace(Some(outcome.session_id.clone()))
        .is_none();
    if first {
        workspace.tabs.set_initial_objects_hint(false);
    }
    if first
        && matches!(
            workspace.tree.navigation_target(),
            crate::workspace_context::TargetState::None
        )
        && let Some(profile_id) = profile_id
    {
        workspace.tree.select_initial_connection(profile_id);
    }
    workspace.expand_connected_layers();
    workspace.tabs.refresh_current();
    eprintln!(
        "[bench] t=+{}ms state=Workspace focus={}",
        crate::qa::elapsed_ms(),
        workspace.shell.layout_state().focus,
    );
    if !first {
        return;
    }
    if let Some(script) = crate::qa::tabs_script() {
        match crate::tabs::parse_script(&script) {
            Ok(steps) => workspace.tabs.run_qa_script(steps),
            Err(error) => {
                eprintln!("[qa] 标签脚本无法解析：{error}");
                std::process::exit(4);
            }
        }
    }
}

/// 跨标签未提交事务提示（#119 承接 #116 待定项）。
///
/// 事务是会话级的：切到另一个标签后，原标签的事务仍在。面板顶部常驻一行，
/// 说明「同一 catalog 里还有谁的没提交」；没有就整行隐藏。
fn refresh_txn_hint(inspector: &Inspector, tabs: &crate::tabs::TabSet) {
    let titles = inspector
        .transaction_scope()
        .map_or_else(Vec::new, |scope| tabs.uncommitted_elsewhere(&scope));
    inspector.set_txn_hint(
        (!titles.is_empty())
            .then(|| l10n::tf("inspector.txn_hint", &[("names", titles.join("、"))])),
    );
}

fn render_objects_selection(
    inspector: &Rc<Inspector>,
    tabs: &crate::tabs::TabSet,
    selection: ObjectsSelection,
) {
    match selection {
        ObjectsSelection::None => inspector.clear_objects_selection(),
        ObjectsSelection::Multiple(count) => inspector.show_objects_selection_count(count),
        ObjectsSelection::Single {
            entry,
            user_initiated,
        } => {
            let loaded = tabs.loaded_rows_for(&entry.reference);
            let node = NodeView {
                reference: entry.reference,
                display_name: entry.display_name,
                kind: entry.kind,
                has_children: crate::backend::metadata::is_container(entry.kind),
                comment: String::new(),
                list_metadata: None,
            };
            inspector.show_objects_selection(node, loaded, user_initiated);
        }
    }
}

/// 当前标签的状态 → 状态栏 / 工具条 / `win.*` 动作。
fn apply_tab_status(
    shell: &Rc<Shell>,
    actions: Option<&Rc<WindowActions>>,
    status: crate::tabs::TabStatus,
) {
    match &status {
        crate::tabs::TabStatus::SummaryOnly(summary) => {
            shell.status().set_summary(summary.clone());
        }
        crate::tabs::TabStatus::Table(snapshot) => {
            shell.status().apply_snapshot(snapshot);
            if let Some(actions) = actions {
                actions.apply_row_ops(&snapshot.row_ops);
                actions.apply_query_actions(false, false, true);
            }
        }
        crate::tabs::TabStatus::Query {
            dispatched_sql,
            can_execute,
            bound,
            row_ops,
            selection,
            detail,
            detail_row,
        } => {
            shell.status().show_query_ops(
                row_ops,
                *selection,
                *detail,
                *detail_row,
                dispatched_sql.clone(),
            );
            if let Some(actions) = actions {
                actions.apply_row_ops(row_ops);
                actions.apply_query_actions(*can_execute, row_ops.cancel, *bound);
            }
        }
        crate::tabs::TabStatus::Objects | crate::tabs::TabStatus::Design => {
            if matches!(status, crate::tabs::TabStatus::Design) {
                shell.status().show_table_design();
            } else {
                shell
                    .status()
                    .show_no_table(l10n::t("status_bar.no_table_objects"));
            }
            if let Some(actions) = actions {
                actions.apply_row_ops(&crate::tabs::TabSet::empty_row_ops());
                actions.apply_query_actions(false, false, false);
            }
        }
    }
}

/// `win.refresh` 这次要刷什么：由当前标签决定。
///
/// `F5`（菜单里已不再列「视图 → 刷新」）与 QA 的 `--qa-refresh` 都读这一份判定，不各自猜。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RefreshTarget {
    /// 当前标签是表数据页：刷新这张表（与状态栏 `⟳` 同一个 `RowOp::Refresh`）。
    Table(String),
    /// 其余情况（查询标签 / `Objects` 页 / 启动态）：重建对象树。
    Tree,
}

/// 工作区：六区域外壳（[`crate::shell`]）+ 对象树侧栏 + 标签工作区 + DDL 面板。
///
/// 标签与会话的对应关系在 [`crate::tabs`]：一个标签一条数据库会话（ADR 0021），
/// 对象树与 DDL 走每连接的浏览会话，互不影响。
struct Workspace {
    /// 外壳根控件（区域 02–06）。
    root: gtk::Box,
    /// 六区域外壳（工具条 / 侧栏 / 工作区 / 状态栏 / 信息面板槽位）。
    shell: Rc<Shell>,
    /// 对象树（懒加载 + 搜索 + 跳转）。
    tree: Rc<TreePanel>,
    /// 标签工作区（固定 Objects 页 + 表标签 + 查询标签）。
    tabs: Rc<crate::tabs::TabSet>,
    /// 信息面板（#119：连接 / 库 / 表三态；DDL 与表信息在面板内切换）。
    inspector: Rc<Inspector>,
    /// 刷新对象树 + 表列表（「视图 → 刷新」与 F5）。
    refresh: Rc<dyn Fn()>,
    /// 「保存并连接」时的会话 ID（「关于 Squarvo」里给出短形式；标签会话各自另有 ID）。
    session_id: RefCell<Option<String>>,
}

impl Workspace {
    /// 展开 / 收起树上的连接节点（`connect_saved` 判为「已连接」时用）。
    fn toggle_connection(&self, key: &str) {
        self.tree.toggle_connection(key);
    }

    /// 展开树上的连接节点（按保存凭据连上、落到工作区时用）。
    fn expand_connection(&self, key: &str) {
        self.tree.expand_connection(key);
    }

    /// 补展开所有已连接的连接层（#144：树挂载后调一次，防止 notify 丢失/行未创建）。
    fn expand_connected_layers(&self) {
        self.tree.expand_connected();
    }

    fn new(state: &Rc<UiState>, panel_layout: layout::PanelLayout) -> Rc<Self> {
        let worker = state
            .worker
            .borrow()
            .as_ref()
            .cloned()
            .expect("工作区建立时 worker 一定存在");

        // ---- 标签工作区（区域 04） -------------------------------------------
        let tabs_slot: Rc<RefCell<Option<Rc<crate::tabs::TabSet>>>> = Rc::new(RefCell::new(None));
        let object_commands = Rc::new(RefCell::new(std::rc::Weak::<
            crate::object_commands::Commands,
        >::new()));

        // ---- 信息面板（区域 06，#119）---------------------------------------
        // v0.2.3.2：面板常驻（没有折叠按钮、没有 Ctrl+I），因此不需要回指外壳的槽位。
        let inspector = Inspector::new();
        // 外壳在标签工作区之后才建：状态栏 / 标签状态的接线要回指它（与面板显隐无关）。
        let shell_slot: Rc<RefCell<Option<Rc<Shell>>>> = Rc::new(RefCell::new(None));

        // ---- 区域 03 的内容：对象树 -------------------------------------------
        // 平铺列表与「DDL」在 v0.2.3.2 删除：树是唯一入口，DDL 在信息面板里看。
        let tree_slot: Rc<RefCell<Option<Rc<TreePanel>>>> = Rc::new(RefCell::new(None));
        let refresh: Rc<dyn Fn()> = {
            let tree_slot_for_cb = Rc::clone(&tree_slot);
            Rc::new(move || {
                eprintln!("[tree] t=+{}ms 刷新对象树", crate::qa::elapsed_ms());
                if let Some(tree) = tree_slot_for_cb.borrow().as_ref() {
                    tree.reload();
                }
            })
        };

        // 活动标签目标与用户临时预览分别处理。钉住身份用于合并重复状态事件。
        let pinned = Rc::clone(&state.inspector_pin);
        pinned.replace(None);
        let render_selection: Rc<dyn Fn(TreeSelection)> = {
            let inspector = Rc::clone(&inspector);
            let tree_slot = Rc::clone(&tree_slot);
            let tabs_slot = Rc::clone(&tabs_slot);
            let pinned = Rc::clone(&pinned);
            let state = Rc::clone(state);
            Rc::new(move |selection: TreeSelection| {
                let tab_id = tabs_slot
                    .borrow()
                    .as_ref()
                    .and_then(|tabs| tabs.current_id())
                    .unwrap_or_else(|| "tree".to_owned());
                if tab_id == crate::tabs::OBJECTS_TAB_ID {
                    inspector.set_default(&tab_id);
                    pinned.replace(Some(pin_identity(
                        crate::tabs::OBJECTS_TAB_ID,
                        &crate::tabs::TabPin::Tree,
                        Some(&selection),
                        None,
                    )));
                } else if let Some(tabs) = tabs_slot.borrow().as_ref() {
                    if matches!(selection, TreeSelection::Group { .. } | TreeSelection::None)
                        || matches!(&selection, TreeSelection::Object { node, .. } if inspector.shows_reference(&node.reference))
                    {
                        return;
                    }
                    inspector.begin_preview(inspector_default_available(
                        &tabs.pin_target(),
                        state.registry.borrow().as_deref(),
                    ));
                }
                match selection {
                    TreeSelection::Connection(snapshot) => {
                        let registry = state.registry.borrow().clone();
                        let saved = registry
                            .as_ref()
                            .and_then(|registry| registry.saved(&snapshot.key));
                        let sessions = tabs_slot.borrow().as_ref().map(|tabs| {
                            usize::from(snapshot.state.is_connected())
                                + tabs.live_session_count_for(&snapshot.key)
                        });
                        let live = ConnectionLive {
                            server_version: snapshot.server_version.clone(),
                            latency_millis: snapshot.latency_millis,
                            sessions,
                        };
                        inspector.show_connection(
                            saved.as_ref(),
                            snapshot.label(),
                            &live,
                            Some(&snapshot.session_id),
                        );
                        inspector.set_txn_hint(None);
                    }
                    TreeSelection::Object { node, parent } => {
                        let counts = tree_slot
                            .borrow()
                            .as_ref()
                            .map(|tree| tree.group_counts(&node.reference));
                        if matches!(node.kind, ObjectKind::Catalog | ObjectKind::Schema) {
                            let counts = counts.unwrap_or_default();
                            inspector.show_catalog(
                                *node,
                                counts.tables,
                                counts.views,
                                counts.complete,
                            );
                        } else {
                            let loaded = tabs_slot
                                .borrow()
                                .as_ref()
                                .and_then(|tabs| tabs.loaded_rows_for(&node.reference));
                            inspector.show_object(*node, parent.as_deref(), loaded);
                        }
                        if let Some(tabs) = tabs_slot.borrow().as_ref() {
                            refresh_txn_hint(&inspector, tabs);
                        }
                    }
                    TreeSelection::Group { .. } => {
                        // 分组行没有对象信息：面板回到空态，内容由 Objects 页联动承接。
                        inspector.show_empty();
                        inspector.set_txn_hint(None);
                    }
                    TreeSelection::None => {
                        inspector.show_empty();
                        inspector.set_txn_hint(None);
                    }
                }
            })
        };
        let apply_pin: Rc<dyn Fn()> = {
            let inspector = Rc::clone(&inspector);
            let tabs_slot = Rc::clone(&tabs_slot);
            let tree_slot = Rc::clone(&tree_slot);
            let pinned = Rc::clone(&pinned);
            let render_selection = Rc::clone(&render_selection);
            let state = Rc::clone(state);
            Rc::new(move || {
                let Some(tabs) = tabs_slot.borrow().as_ref().cloned() else {
                    return;
                };
                let Some(tab_id) = tabs.current_id() else {
                    return;
                };
                let pin = tabs.pin_target();
                // `Objects` 页的钉住目标就是树选中：身份串进键，同一选中的重复事件不重渲染。
                let selection = matches!(pin, crate::tabs::TabPin::Tree).then(|| {
                    tree_slot
                        .borrow()
                        .as_ref()
                        .map_or_else(|| TreeSelection::None, |tree| tree.current_selection())
                });
                let browse_session = match &pin {
                    crate::tabs::TabPin::QueryCatalog {
                        connection_key,
                        name: Some(name),
                        ..
                    } => state.registry.borrow().as_ref().and_then(|registry| {
                        registry.browse_session_for_database(connection_key, Some(name))
                    }),
                    _ => None,
                };
                let key =
                    pin_identity(&tab_id, &pin, selection.as_ref(), browse_session.as_deref());
                if pinned.borrow().as_ref() == Some(&key) {
                    return;
                }
                let same_catalog_binding = pinned
                    .borrow()
                    .as_ref()
                    .is_some_and(|previous| previous.same_catalog_binding(&key));
                if same_catalog_binding {
                    // A browse disconnect must remain visible for this binding until it reconnects.
                    if browse_session.is_none() {
                        return;
                    }
                    // A browse reconnect can update the return target without ending a preview.
                    if inspector.is_preview() {
                        pinned.replace(Some(key));
                        inspector.set_restore_available(true);
                        return;
                    }
                }
                let has_target = matches!(
                    pin,
                    crate::tabs::TabPin::Table { entry: Some(_) }
                        | crate::tabs::TabPin::QueryCatalog { name: Some(_), .. }
                );
                if has_target
                    && !inspector_default_available(&pin, state.registry.borrow().as_deref())
                {
                    if inspector.is_preview()
                        && pinned
                            .borrow()
                            .as_ref()
                            .is_some_and(|old| old.tab == tab_id)
                    {
                        inspector.set_restore_available(false);
                        return;
                    }
                    pinned.replace(Some(key));
                    inspector.set_default(&tab_id);
                    inspector.mark_disconnected();
                    return;
                }
                pinned.replace(Some(key));
                inspector.set_default(&tab_id);
                match &pin {
                    crate::tabs::TabPin::Tree => match tabs.objects_selection() {
                        ObjectsSelection::None => {
                            if let Some(selection) = selection {
                                (render_selection)(selection);
                            }
                        }
                        selected => render_objects_selection(&inspector, &tabs, selected),
                    },
                    crate::tabs::TabPin::Table { entry: Some(entry) } => {
                        let node = NodeView {
                            reference: entry.reference.clone(),
                            display_name: entry.display_name.clone(),
                            kind: entry.kind,
                            has_children: crate::backend::metadata::is_container(entry.kind),
                            comment: String::new(),
                            list_metadata: None,
                        };
                        let loaded = tabs.loaded_rows_for(&entry.reference);
                        inspector.show_object(node, None, loaded);
                    }
                    crate::tabs::TabPin::Table { entry: None } => {
                        // 表还没建立（数据页在等会话）：先清掉上一个标签的对象，别把
                        // 无关内容当作这张表；快照到达后按新身份键再钉一次。
                        inspector.show_empty();
                        eprintln!("[inspector] 标签 {tab_id} 钉住的表尚未就绪：清空旧内容");
                    }
                    crate::tabs::TabPin::QueryCatalog {
                        connection_key,
                        query_session,
                        kind,
                        name: Some(name),
                    } => {
                        let counts = browse_session
                            .as_deref()
                            .and_then(|session| {
                                let object_kind = match kind {
                                    crate::backend::query::CatalogKind::Database => {
                                        ObjectKind::Catalog
                                    }
                                    crate::backend::query::CatalogKind::Schema => {
                                        ObjectKind::Schema
                                    }
                                    crate::backend::query::CatalogKind::Unknown => return None,
                                };
                                tree_slot.borrow().as_ref().map(|tree| {
                                    tree.group_counts_by_catalog(session, object_kind, name)
                                })
                            })
                            .unwrap_or_default();
                        let object_kind = match kind {
                            crate::backend::query::CatalogKind::Schema => ObjectKind::Schema,
                            _ => ObjectKind::Catalog,
                        };
                        let node = NodeView {
                            reference: crate::proto::services::v1::ObjectRef {
                                session_id: browse_session
                                    .clone()
                                    .or_else(|| query_session.clone())
                                    .unwrap_or_default(),
                                kind: object_kind as i32,
                                name: name.clone(),
                                catalog: if object_kind == ObjectKind::Catalog {
                                    name.clone()
                                } else {
                                    String::new()
                                },
                                schema: if object_kind == ObjectKind::Schema {
                                    name.clone()
                                } else {
                                    String::new()
                                },
                            },
                            display_name: name.clone(),
                            kind: object_kind,
                            has_children: true,
                            comment: String::new(),
                            list_metadata: None,
                        };
                        inspector.show_catalog(node, counts.tables, counts.views, counts.complete);
                        if let Some(label) = state
                            .registry
                            .borrow()
                            .as_ref()
                            .and_then(|r| r.label_for_key(connection_key))
                        {
                            inspector.set_connection_path(&label);
                        }
                    }
                    crate::tabs::TabPin::QueryCatalog { name: None, .. }
                    | crate::tabs::TabPin::None => inspector.show_empty(),
                }
                refresh_txn_hint(&inspector, &tabs);
            })
        };

        inspector.connect_restore({
            let apply_pin = Rc::downgrade(&apply_pin);
            let pinned = Rc::clone(&pinned);
            let tabs_slot = Rc::downgrade(&tabs_slot);
            let registry = state.registry.borrow().as_ref().map(Rc::downgrade);
            let inspector = Rc::downgrade(&inspector);
            move || {
                let (Some(apply_pin), Some(slot), Some(inspector)) = (
                    apply_pin.upgrade(),
                    tabs_slot.upgrade(),
                    inspector.upgrade(),
                ) else {
                    return;
                };
                let tabs = slot.borrow().as_ref().cloned();
                let registry = registry.as_ref().and_then(|registry| registry.upgrade());
                if tabs.is_some_and(|tabs| {
                    inspector_default_available(&tabs.pin_target(), registry.as_deref())
                }) {
                    pinned.replace(None);
                    apply_pin();
                } else {
                    inspector.set_restore_available(false);
                }
            }
        });

        let tree = TreePanel::new(TreeCallbacks {
            run_sql_file: {
                let state = Rc::downgrade(state);
                Rc::new(move |row| {
                    if let Some(state) = state.upgrade() {
                        sql_files::choose(&state, true, Some(row));
                    }
                })
            },
            open: {
                let commands = Rc::clone(&object_commands);
                Rc::new(move |node: NodeView| {
                    use crate::object_commands::{Command, Target};
                    if let Some(commands) = commands.borrow().upgrade()
                        && let Some(target) = Target::one(node.reference)
                    {
                        commands.run(Command::Open, target, Rc::new(|| true));
                    }
                })
            },
            select: Rc::clone(&render_selection),
            navigation_changed: {
                let state = Rc::downgrade(state);
                Rc::new(move || {
                    if let Some(state) = state.upgrade() {
                        schedule_toolbar_refresh(&state);
                    }
                })
            },
            browse: {
                let tabs_slot = Rc::clone(&tabs_slot);
                let state = Rc::downgrade(state);
                Rc::new(move |selection| {
                    let tabs = tabs_slot.borrow().as_ref().cloned();
                    let Some(tabs) = tabs else {
                        return;
                    };
                    match objects_target(&selection) {
                        ObjectsTarget::List(parent, kinds) => {
                            let database = parent.kind == ObjectKind::Catalog as i32
                                && state.upgrade().is_some_and(|state| {
                                    state.registry.borrow().as_ref().is_some_and(|registry| {
                                        registry.key_for_session(&parent.session_id).is_some_and(
                                            |profile| registry.has_database_schema(&profile),
                                        )
                                    })
                                });
                            if database {
                                tabs.show_objects(None, &[]);
                                tabs.show_objects_page();
                                return;
                            }
                            let category = matches!(selection, TreeSelection::Group { .. });
                            tabs.browse_objects(parent, &kinds, category);
                        }
                        ObjectsTarget::Unavailable(shortcut) => {
                            tabs.show_objects_unavailable_for(shortcut);
                            tabs.show_objects_page();
                        }
                        ObjectsTarget::Empty => {}
                    }
                })
            },
            reveal_navigation: {
                let shell_slot = Rc::clone(&shell_slot);
                Rc::new(move || {
                    shell_slot
                        .borrow()
                        .as_ref()
                        .is_some_and(|shell| shell.reveal_navigation())
                })
            },
            health: {
                Rc::new(move |health: TreeHealth| {
                    eprintln!("[tree] 健康状态：{}", health.name());
                })
            },
            disconnect: {
                let state = Rc::clone(state);
                Rc::new(move |snapshot: ConnectionSnapshot| {
                    let auto_confirm =
                        crate::qa::tree_disconnect().as_deref() == Some(snapshot.name.as_str());
                    confirm_disconnect(&state, snapshot, auto_confirm);
                })
            },
            connect_saved: {
                let state = Rc::clone(state);
                Rc::new(move |key: String| connect_saved(&state, &key))
            },
            edit_saved: {
                let state = Rc::clone(state);
                Rc::new(move |key: String| confirm_edit_saved(&state, &key))
            },
            delete_saved: {
                let state = Rc::clone(state);
                Rc::new(move |key: String| confirm_delete_saved(&state, &key))
            },
        });

        sqlite_file_open::install_drop(state, &tree);
        tree_slot.replace(Some(Rc::clone(&tree)));

        // 侧栏就是对象树本体：页脚刷新按钮与它上下的分割线已删除，刷新走
        // 连接 / 库节点的右键菜单（`tree.rs`「刷新连接 / 刷新库」）。
        let sidebar_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        sidebar_box.add_css_class("sqarvo-navigation");
        sidebar_box.set_size_request(layout::metrics().sidebar_min, -1);
        sidebar_box.append(tree.widget());

        // ---- 外壳（区域 02–06） ----------------------------------------------
        let tabs = crate::tabs::TabSet::new(crate::tabs::TabContext {
            worker: Rc::clone(&worker),
            on_column: {
                let inspector = Rc::clone(&inspector);
                let state = Rc::clone(state);
                let tabs_slot = Rc::downgrade(&tabs_slot);
                Rc::new(
                    move |column: crate::backend::table::TableColumn,
                          parent: Option<TableEntry>,
                          connection_key: String| {
                        // 数据标签的表引用带标签自己的会话；元数据必须走该连接的浏览会话。
                        let registry = state.registry.borrow().clone();
                        let session = registry.as_ref().and_then(|registry| {
                            if registry.is_postgresql(&connection_key) {
                                registry.browse_session_for_object(
                                    &connection_key,
                                    &parent.as_ref()?.reference,
                                )
                            } else {
                                registry.session_for_key(&connection_key)
                            }
                        });
                        let parent = parent.and_then(|mut entry| {
                            if let Some(session) = &session {
                                entry.reference.session_id.clone_from(session);
                            } else if registry
                                .as_ref()
                                .is_some_and(|r| r.is_postgresql(&connection_key))
                            {
                                return None;
                            }
                            Some(entry)
                        });
                        let has_default = tabs_slot.upgrade().is_some_and(|slot| {
                            slot.borrow().as_ref().is_some_and(|tabs| {
                                inspector_default_available(
                                    &tabs.pin_target(),
                                    state.registry.borrow().as_deref(),
                                )
                            })
                        });
                        inspector.begin_preview(has_default);
                        inspector.show_column(&column, parent.as_ref(), session.as_deref());
                        if let Some(slot) = tabs_slot.upgrade()
                            && let Some(tabs) = slot.borrow().as_ref()
                        {
                            refresh_txn_hint(&inspector, tabs);
                        }
                    },
                )
            },
            on_inspector_tab_closed: {
                let inspector = Rc::downgrade(&inspector);
                Rc::new(move |tab| {
                    if let Some(inspector) = inspector.upgrade() {
                        inspector.forget_tab(tab);
                    }
                })
            },
            on_rows: {
                let inspector = Rc::clone(&inspector);
                Rc::new(move |reference, rows| inspector.set_loaded_rows(&reference, rows))
            },
            driver_name: {
                let state = Rc::clone(state);
                Rc::new(move |driver_id| {
                    state
                        .drivers
                        .borrow()
                        .iter()
                        .find(|driver| driver.driver_id == driver_id)
                        .map(|driver| driver.display_name.clone())
                })
            },
            registry: state.registry.borrow().clone(),
            backend_failure: {
                let state = Rc::clone(state);
                Rc::new(move || show_backend_failure_dialog(&state))
            },
            resolve_table: {
                // 平铺列表删除后，QA / 脚本按名字找表走对象树（同一份已加载节点）。
                let tree = Rc::clone(&tree);
                Rc::new(move |name: &str| {
                    tree.lookup(name).map(|node| TableEntry {
                        reference: node.reference,
                        display_name: node.display_name,
                        kind: node.kind,
                    })
                })
            },
            navigation_target: {
                let tree = Rc::clone(&tree);
                Rc::new(move || tree.navigation_target())
            },
            reveal_target: {
                let tree = Rc::clone(&tree);
                Rc::new(move |target| tree.reveal_target(target))
            },
            command_feedback: {
                let tree = Rc::clone(&tree);
                Rc::new(move |message| tree.show_hint(message))
            },
            binding_credentials: {
                let state = Rc::downgrade(state);
                Rc::new(move |tab_id, key, reason| {
                    if let Some(state) = state.upgrade() {
                        prompt_for_binding_credentials(&state, tab_id, key, reason);
                    }
                })
            },
            on_status: {
                let shell_slot = Rc::clone(&shell_slot);
                let inspector = Rc::clone(&inspector);
                let tabs_slot = Rc::clone(&tabs_slot);
                let apply_pin = Rc::clone(&apply_pin);
                let actions = state.actions.borrow().clone();
                Rc::new(move |status: crate::tabs::TabStatus| {
                    if let Some(shell) = shell_slot.borrow().as_ref() {
                        apply_tab_status(shell, actions.as_ref(), status);
                        // 批量关闭等待回执时，中央操作保持冻结，Inspector 仍跟随当前标签。
                        apply_pin();
                        if let Some(tabs) = tabs_slot.borrow().as_ref() {
                            refresh_txn_hint(&inspector, tabs);
                        }
                    }
                })
            },
            qa: {
                // #121 验收桥：只转发到既有的用户路径，不复制任何树/面板状态。
                let tree_for_expand = Rc::clone(&tree_slot);
                let tree_for_select = Rc::clone(&tree_slot);
                let tree_for_open_in = Rc::clone(&tree_slot);
                let tree_for_connection = Rc::clone(&tree_slot);
                let state_for_disconnect = Rc::clone(state);
                let inspector_for_pane = Rc::clone(&inspector);
                let inspector_for_observe = Rc::clone(&inspector);
                Some(Rc::new(crate::tabs::QaBridge {
                    expand: Rc::new(move |name: &str| {
                        tree_for_expand
                            .borrow()
                            .as_ref()
                            .ok_or_else(|| "对象树尚未创建".to_owned())?
                            .qa_expand(name)
                    }),
                    select: Rc::new(move |name: &str| {
                        tree_for_select
                            .borrow()
                            .as_ref()
                            .ok_or_else(|| "对象树尚未创建".to_owned())?
                            .qa_select(name)
                            .map(|node| format!("选中 {}（信息面板已切换）", node.path_label()))
                    }),
                    open_in: Rc::new(move |catalog: &str, name: &str| {
                        tree_for_open_in
                            .borrow()
                            .as_ref()
                            .ok_or_else(|| "对象树尚未创建".to_owned())?
                            .qa_open_in(catalog, name)
                            .map(|node| {
                                format!("打开 {}（{}）", node.display_name, node.path_label())
                            })
                    }),
                    select_connection: Rc::new(move |name: &str| {
                        tree_for_connection
                            .borrow()
                            .as_ref()
                            .ok_or_else(|| "对象树尚未创建".to_owned())?
                            .qa_select_connection(name)
                            .map(|()| format!("选中连接「{name}」（信息面板：连接）"))
                    }),
                    disconnect: Rc::new(move |name| {
                        let snapshot = state_for_disconnect
                            .registry
                            .borrow()
                            .as_ref()
                            .and_then(|registry| {
                                registry
                                    .snapshots()
                                    .into_iter()
                                    .find(|entry| entry.name == name && entry.state.is_connected())
                            })
                            .ok_or_else(|| format!("连接「{name}」尚未就绪"))?;
                        confirm_disconnect(&state_for_disconnect, snapshot, true);
                        Ok(format!("确认断开连接「{name}」"))
                    }),
                    inspect: Rc::new(move |mode: &str| {
                        // 面板常驻（v0.2.3.2）：`hide` / 折叠不再是可达状态。
                        if mode == "hide" || mode == "hidden" || mode == "toggle" {
                            return Err(
                                "信息面板在 v0.2.3.2 起常驻，不能折叠（--qa-inspector 只接受 ddl/info）"
                                    .to_owned(),
                            );
                        }
                        if let Some(pane) = crate::inspector::TablePage::parse(mode) {
                            inspector_for_pane.set_pane(pane);
                            return Ok(format!("信息面板：{}", pane.name()));
                        }
                        Ok("信息面板：常驻".to_owned())
                    }),
                    observe: Rc::new(move || inspector_for_observe.qa_observe()),
                }))
            },
            status_cancel: {
                // 查询页的取消按钮已删（改动确认单 #7）：QA 的 `cancel <n>` 与
                // `--qa-cancel-after-ms` 点的就是状态栏行 1 那枚按钮。
                let shell_slot = Rc::clone(&shell_slot);
                Rc::new(move || {
                    shell_slot
                        .borrow()
                        .as_ref()
                        .is_some_and(|shell| shell.status().activate_cancel())
                })
            },
            on_title: {
                let state = Rc::clone(state);
                Rc::new(move |title: &str, subtitle: &str, tooltip: &str| {
                    state.title.set_title(title);
                    state.title.set_subtitle(subtitle);
                    if state.title.tooltip_text().is_some() {
                        state.title.set_tooltip_text(None);
                    }
                    state
                        .header
                        .set_tooltip_text((!tooltip.is_empty()).then_some(tooltip));
                    state
                        .title
                        .update_property(&[gtk::accessible::Property::Description(tooltip)]);
                    state
                        .header
                        .update_property(&[gtk::accessible::Property::Description(tooltip)]);
                    schedule_toolbar_refresh(&state);
                    state.window.set_title(Some(&system_window_title(title)));
                })
            },
        });
        tabs_slot.replace(Some(Rc::clone(&tabs)));

        if let Some(registry) = state.registry.borrow().as_ref() {
            let registry_ref = Rc::downgrade(registry);
            let inspector = Rc::downgrade(&inspector);
            let tabs = Rc::downgrade(&tabs);
            let apply_pin = Rc::downgrade(&apply_pin);
            let pinned = Rc::clone(&pinned);
            registry.on_change(Rc::new(move || {
                let (Some(registry), Some(inspector), Some(tabs)) =
                    (registry_ref.upgrade(), inspector.upgrade(), tabs.upgrade())
                else {
                    return;
                };
                tabs.reconcile_table_connections();
                tabs.clear_stale_objects();
                let owner = inspector.session_id();
                let mut inspector_disconnected = owner.as_deref().is_some_and(|session| {
                    registry.database_session_is_retiring(session)
                });
                for connection in registry
                    .snapshots()
                    .into_iter()
                    .filter(|connection| connection.state == ConnectionState::Disconnecting)
                {
                    let owns_query_session = matches!(tabs.pin_target(),
                        crate::tabs::TabPin::QueryCatalog {
                            connection_key,
                            query_session: Some(session),
                            ..
                        } if connection_key == connection.key && owner.as_deref() == Some(&session));
                    inspector_disconnected |= owner.as_deref() == Some(connection.session_id.as_str())
                        || owns_query_session;
                    tabs.clear_objects_for_session(&connection.session_id);
                }
                if inspector_disconnected {
                    let was_preview = inspector.is_preview();
                    inspector.mark_disconnected();
                    if was_preview && inspector_default_available(&tabs.pin_target(), Some(&registry)) && let Some(apply_pin) = apply_pin.upgrade() {
                        pinned.replace(None);
                        apply_pin();
                    }
                }
                let pin = tabs.pin_target();
                inspector.set_restore_available(inspector_default_available(&pin, Some(&registry)));
                tabs.refresh_connection_labels();
                inspector.refresh_connection_label(|key| registry.label_for_key(key));
                if let crate::tabs::TabPin::QueryCatalog { connection_key, name: Some(_), .. } = &pin
                    && registry.session_for_key(connection_key).is_some()
                    && let Some(apply_pin) = apply_pin.upgrade()
                {
                    // Only the active query is eligible. Its browse-session key
                    // coalesces unrelated registry events and preserves a preview.
                    apply_pin();
                }
            }));
        }

        // List selection updates the Inspector without changing the navigation scope.
        {
            let inspector = Rc::downgrade(&inspector);
            let tab_ref = Rc::downgrade(&tabs);
            tabs.set_objects_select(Rc::new(move |selection| {
                let (Some(inspector), Some(tabs)) = (inspector.upgrade(), tab_ref.upgrade()) else {
                    return;
                };
                if tabs.current_id().as_deref() == Some(crate::tabs::OBJECTS_TAB_ID) {
                    render_objects_selection(&inspector, &tabs, selection);
                    refresh_txn_hint(&inspector, &tabs);
                }
            }));
        }

        let work_box = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::None));
        work_box.set_vexpand(true);
        work_box.set_hexpand(true);
        work_box.append(tabs.widget());

        let shell = Shell::new(ShellHandlers {
            sidebar: sidebar_box,
            work_area: work_box.upcast(),
            inspector: inspector.widget().clone().upcast(),
            layout: panel_layout,
            row_op: {
                let tabs = Rc::clone(&tabs);
                Rc::new(move |op| {
                    if let Some(data) = tabs.data_page() {
                        data.perform_row_op(op);
                    } else if let Some(sql) = tabs.sql_page() {
                        // v0.2.5：查询标签的单表结果也用同一组 `+ - ✓ ↶`。
                        sql.perform_row_op(op);
                    } else {
                        eprintln!("[tabs] 当前标签没有可编辑的表格，忽略行操作");
                    }
                })
            },
            page_op: {
                let tabs = Rc::clone(&tabs);
                Rc::new(move |action| {
                    if let Some(data) = tabs.data_page() {
                        data.navigate(action);
                    } else {
                        eprintln!("[tabs] 当前标签不是表数据标签，忽略分页动作");
                    }
                })
            },
            toolbar: state.toolbar(),
        });
        shell_slot.replace(Some(Rc::clone(&shell)));
        shell.on_inspector_visibility({
            let inspector = Rc::downgrade(&inspector);
            move |visible| {
                if let Some(inspector) = inspector.upgrade() {
                    inspector.set_panel_visible(visible);
                }
            }
        });
        shell.mount_search(&tree.search_widget(), &tree.search_status_widget());
        // 接线：树与信息面板都按「对象自己的会话」找通道（一个窗口里可以有多条连接）。
        match state.registry.borrow().clone() {
            Some(registry) => {
                let commands = crate::object_commands::Commands::new(
                    &registry,
                    &tree,
                    &tabs,
                    &inspector,
                    &state.window,
                );
                object_commands.replace(Rc::downgrade(&commands));
                tree.set_object_commands(Rc::clone(&commands));
                tabs.set_object_commands(commands);
                inspector.attach_resolver(
                    {
                        let registry = Rc::clone(&registry);
                        Rc::new(move |object| registry.hub_for_session(&object.session_id))
                    },
                    {
                        let registry = Rc::clone(&registry);
                        Rc::new(move |session| {
                            registry
                                .capabilities_for_session(&session.session_id)
                                .is_some_and(|capabilities| {
                                    ObjectKind::try_from(session.kind).is_ok_and(|kind| {
                                        crate::backend::metadata::ddl_supported_for(
                                            kind,
                                            &capabilities,
                                        )
                                    })
                                })
                        })
                    },
                    {
                        let registry = Rc::clone(&registry);
                        Rc::new(move |session| {
                            registry
                                .key_for_session(session)
                                .and_then(|key| registry.label_for_key(&key))
                        })
                    },
                );
                inspector.attach_static_refresh(
                    {
                        let registry = Rc::clone(&registry);
                        let tabs = Rc::downgrade(&tabs);
                        Rc::new(move |key| {
                            let saved = registry.saved(key)?;
                            let snapshot = registry.snapshot(key)?;
                            let live = ConnectionLive {
                                server_version: snapshot.server_version,
                                latency_millis: snapshot.latency_millis,
                                sessions: tabs.upgrade().map(|tabs| {
                                    usize::from(snapshot.state.is_connected())
                                        + tabs.live_session_count_for(key)
                                }),
                            };
                            Some((saved, live))
                        })
                    },
                    {
                        let tree = Rc::downgrade(&tree);
                        Rc::new(move |reference| {
                            tree.upgrade().map_or_else(Default::default, |tree| {
                                tree.group_counts_by_catalog(
                                    &reference.session_id,
                                    ObjectKind::try_from(reference.kind).unwrap_or_default(),
                                    &reference.name,
                                )
                            })
                        })
                    },
                );
                inspector.attach_actions(
                    {
                        let registry = Rc::clone(&registry);
                        Rc::new(move |object, profile| {
                            inspector_actions(&registry, object, profile)
                        })
                    },
                    {
                        let tree = Rc::downgrade(&tree);
                        Rc::new(move |target| {
                            if let Some(tree) = tree.upgrade() {
                                tree.reveal_target(target);
                            }
                        })
                    },
                );
                tree.attach(registry);
            }
            None => tree.mark_unavailable("连接注册表不可用：无法读取对象树"),
        }

        // 首屏状态：Objects 页（还没有表标签）。
        tabs.refresh_current();

        let root = shell.widget().clone();
        Rc::new(Self {
            root,
            shell,
            tree,
            tabs,
            inspector,
            refresh,
            session_id: RefCell::new(None),
        })
    }

    fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// 布局自检目标：主工具条两组、侧栏（含一行已绑定的树行）、状态栏两行三组、
    /// 标签条与当前表标签的表格工具条 / 数据网格。headerbar 由 `ui.rs` 补在最前面。
    fn layout_audit_targets(&self) -> Vec<crate::layout_audit::Target> {
        use crate::layout_audit::Target;
        let mut targets: Vec<Target> = Vec::new();
        targets.push(Target::row(
            "主工具条 左组(连接·新建查询)",
            self.shell.toolbar().left_group().clone().upcast(),
        ));
        targets.push(Target::row(
            "主工具条 种类入口(Tables·Views·Functions·Procedures·Triggers)",
            self.shell.toolbar().kinds_group().clone().upcast(),
        ));
        targets.push(Target::row("侧栏", self.shell.sidebar().clone().upcast()));
        for (name, widget) in self.shell.status().audit_groups() {
            targets.push(Target::row(name, widget));
        }
        // 信息面板展开时也要自检：280 宽的栏里字段名 + 值不能互相压盖。
        if self.shell.inspector_visible() {
            targets.extend(self.inspector.layout_audit_targets());
        }
        for target in self.tabs.layout_audit_targets() {
            targets.push(target);
        }
        // 树行由 ListItem 工厂构建：按 CSS class 找一行已绑定的行，
        // 专门盯「名称 + 种类标签」在 237 宽侧栏里是否被切掉半个字。
        if let Some(row) = crate::layout_audit::find_by_css_class(&self.root, "sqarvo-tree-row") {
            targets.push(Target::row("侧栏 对象树行(名称+种类标签)", row));
        }
        targets
    }

    /// 区域 05：状态栏（查询事件与断连都要更新它）。
    fn status(&self) -> &Rc<StatusBar> {
        self.shell.status()
    }

    /// 刷新对象树（整棵树，全部连接）。
    fn refresh_all(&self) {
        self.tabs.invalidate_editor_metadata();
        (self.refresh)();
    }

    /// `win.refresh` 的目标：当前标签是表数据页时是这张表，否则是对象树。
    fn refresh_target(&self) -> RefreshTarget {
        self.tabs.data_page().map_or(RefreshTarget::Tree, |data| {
            RefreshTarget::Table(
                data.table_reference()
                    .map_or_else(|| "（未命名表）".to_owned(), |object| object.name),
            )
        })
    }

    /// 「视图 → 刷新」/ `F5`：有表标签时刷新当前表，否则重建对象树。
    ///
    /// 表标签下走 [`crate::data_page::DataPage::perform_row_op`] 的 `RowOp::Refresh`：
    /// 与「表 → 刷新当前表」、状态栏 `⟳` 同一条入口，保持排序 / 筛选与当前页，
    /// 有未提交更改时照旧被脏行守卫拒绝。其它标签（查询 / `Objects` / 启动态）走整棵树。
    fn refresh(&self) {
        if let Some(data) = self.tabs.data_page()
            && !data.refresh_available()
        {
            // Keep the guarded table command and its reason. Neither table data
            // nor the Inspector should send a refresh for a rejected F5.
            data.perform_row_op(crate::data_page::RowOp::Refresh);
            return;
        }
        // 主动刷新不能被钉住身份去重拦截：对象没变也重新查当前子页。
        self.inspector.force_reload();
        if self.tabs.current_id().as_deref() == Some(crate::tabs::OBJECTS_TAB_ID) {
            // Objects 页的 F5 明确重列当前作用域；树刷新仍在下面照常进行。
            self.tabs.reload_objects();
        }
        match self.refresh_target() {
            RefreshTarget::Table(_) => {
                eprintln!(
                    "[refresh] t=+{}ms 刷新当前表（与「表 → 刷新当前表」同一入口）",
                    crate::qa::elapsed_ms()
                );
                if let Some(data) = self.tabs.data_page() {
                    data.perform_row_op(crate::data_page::RowOp::Refresh);
                }
            }
            RefreshTarget::Tree => self.refresh_all(),
        }
    }

    /// 按表名打开（数据页 QA 与「打开指定表」共用树的同一条路径）。
    ///
    /// v0.2.3.2 删掉侧栏平铺列表后，这里走 `qa_open`：选中 + 与双击行相同的打开回调，
    /// 找不到时它自己会先把能展开的分组展开，调用方的重试下一拍就能命中。
    fn open_by_name(&self, name: &str) -> bool {
        match self.tree.qa_open(name) {
            Ok(node) => {
                eprintln!(
                    "[qa] t=+{}ms 从对象树打开表 {}",
                    crate::qa::elapsed_ms(),
                    node.display_name
                );
                true
            }
            Err(reason) => {
                eprintln!("[qa] 打开 {name} 失败：{reason}");
                false
            }
        }
    }
}

/// QA：把 `--qa-sql-file` 填进编辑器（与用户输入同一控件），再触发与按钮相同的方法。
fn maybe_run_qa_sql(state: &Rc<UiState>) {
    let Some(workspace) = state.workspace.borrow().as_ref().cloned() else {
        return;
    };
    let sql = crate::qa::sql();
    let execute = crate::qa::execute_requested();
    if sql.is_none() && !execute {
        // Result-edit probes can also be used with a manually submitted query.
        let workspace = Rc::downgrade(&workspace);
        schedule_qa_query_steps(Rc::new(move || workspace.upgrade()?.tabs.sql_page()));
        return;
    }

    let tabs = &workspace.tabs;
    // Save & Connect creates the workspace before the independent browse session settles.
    // Wait for that exact target so this QA action follows the same command as the toolbar.
    if let TargetState::Unavailable(target) = tabs.action_context()
        && let Some(registry) = state.registry.borrow().clone()
        && registry
            .snapshot(&target.profile_id)
            .is_some_and(|row| row.state == ConnectionState::Connecting)
    {
        let workspace = Rc::downgrade(&workspace);
        let state = Rc::downgrade(state);
        schedule_retry(
            40,
            Rc::new(move || {
                let (Some(state), Some(workspace)) = (state.upgrade(), workspace.upgrade()) else {
                    return Ok(());
                };
                if !state
                    .workspace
                    .borrow()
                    .as_ref()
                    .is_some_and(|current| Rc::ptr_eq(current, &workspace))
                {
                    return Ok(());
                }
                match workspace.tabs.action_context() {
                    TargetState::Available(current) if current == target => {
                        maybe_run_qa_sql(&state);
                        Ok(())
                    }
                    TargetState::Unavailable(current)
                        if current == target
                            && registry
                                .snapshot(&target.profile_id)
                                .is_some_and(|row| row.state == ConnectionState::Connecting) =>
                    {
                        Err(l10n::t("object_tree.target_unavailable").to_owned())
                    }
                    _ => {
                        eprintln!("[qa] 捕获的查询目标已失效，停止自动执行");
                        Ok(())
                    }
                }
            }),
        );
        return;
    }
    let current = tabs.current_id().and_then(|id| tabs.by_id(&id));
    let tab = match current.filter(|tab| tab.sql.is_some()) {
        Some(tab) => tab,
        None => match tabs.new_query_tab() {
            Ok(id) => {
                let Some(tab) = tabs.by_id(&id) else {
                    eprintln!("[qa] 自动执行失败：新建的查询标签已关闭");
                    return;
                };
                tab
            }
            Err(reason) => {
                eprintln!("[qa] 无法新建查询标签：{reason}");
                return;
            }
        },
    };
    if let Some(sql) = sql.as_deref()
        && let Some(page) = tab.sql.as_ref()
    {
        page.set_sql(sql);
        eprintln!("[qa] t=+{}ms SQL 已填入编辑器", crate::qa::elapsed_ms());
    }
    if !execute {
        let workspace = Rc::downgrade(&workspace);
        schedule_qa_query_steps(Rc::new(move || workspace.upgrade()?.tabs.sql_page()));
        return;
    }

    let target = crate::tabs::QaQueryTarget::new(tabs, &tab);
    let workspace = Rc::downgrade(&workspace);
    let tab_id = tab.id.clone();
    glib::spawn_future_local(async move {
        let (page, session) = match target.wait().await {
            Ok(ready) => ready,
            Err(reason) => {
                eprintln!("[qa] 查询标签 {tab_id} 自动执行失败：{reason}");
                return;
            }
        };
        if !page.execute() {
            eprintln!("[qa] 查询标签 {tab_id} 自动执行失败：忙碌或 SQL 为空");
            return;
        }
        let resolve: QaQueryPage = Rc::new(move || {
            target
                .session()
                .ok()
                .flatten()
                .filter(|(_, current)| current == &session)
                .map(|(page, _)| page)
        });
        let cancel = Rc::new({
            let resolve = Rc::clone(&resolve);
            move || {
                let workspace = workspace.upgrade()?;
                if workspace.tabs.current_id().as_deref() == Some(tab_id.as_str()) {
                    resolve()?;
                    Some(workspace.status().activate_cancel())
                } else {
                    None
                }
            }
        });
        schedule_qa_sql_followups(&resolve, cancel);
        schedule_qa_query_steps(resolve);
    });
}

type QaQueryPage = Rc<dyn Fn() -> Option<Rc<crate::sql_page::SqlPage>>>;

// Schedule relative to the first successful submission, not workspace creation.
fn schedule_qa_sql_followups(page: &QaQueryPage, cancel: Rc<dyn Fn() -> Option<bool>>) {
    for (index, row) in crate::qa::scroll_targets().into_iter().enumerate() {
        let page = Rc::clone(page);
        let delay = 1_000 * (u64::try_from(index).unwrap_or(0) + 1);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            if let Some(page) = page() {
                page.scroll_to_row(row);
            }
        });
    }

    if let Some(millis) = crate::qa::cancel_after_ms() {
        // 查询页的「取消」按钮已删（改动确认单 #7）：点的是状态栏行 1 那枚两用按钮
        // （与用户手点完全同一条路径；置灰时点击不生效，与点一枚禁用按钮一样）。
        glib::timeout_add_local_once(Duration::from_millis(millis), move || {
            eprintln!(
                "[qa] t=+{}ms 点状态栏的「取消」（第 1 次）",
                crate::qa::elapsed_ms()
            );
            if cancel() == Some(false) {
                eprintln!("[qa] 状态栏「取消」已置灰（没有在途查询）：第 1 次点击被忽略");
            }
            // 第二次点击：验证幂等（不发 RPC、不弹错误）。
            glib::timeout_add_local_once(Duration::from_millis(150), move || {
                eprintln!(
                    "[qa] t=+{}ms 点状态栏的「取消」（第 2 次，验证幂等）",
                    crate::qa::elapsed_ms()
                );
                if cancel() == Some(false) {
                    eprintln!("[qa] 状态栏「取消」已置灰：第 2 次点击被忽略（幂等）");
                }
            });
        });
    }

    // 首次执行之后再来一条：验证触顶/取消/错误之后应用仍可用。
    if let Some(millis) = crate::qa::execute_again_after_ms() {
        let page = Rc::clone(page);
        glib::timeout_add_local_once(Duration::from_millis(millis), move || {
            let Some(page) = page() else {
                eprintln!("[qa] 第二次执行失败：目标查询标签已关闭或会话已更换");
                return;
            };
            if let Some(sql) = crate::qa::second_sql() {
                page.set_sql(&sql);
            }
            eprintln!("[qa] t=+{}ms 第二次执行", crate::qa::elapsed_ms());
            if !page.execute() {
                eprintln!("[qa] 第二次执行失败：查询标签忙碌或 SQL 为空");
            }
        });
    }
}

/// QA：对象树 / 搜索 / DDL 面板的无人值守序列（#86）。
///
/// 每一步都走用户会走的那条路径：展开走 `GtkTreeListModel` 的展开、打开走行的
/// 激活处理、DDL 走树的「DDL」回调、搜索走搜索框的文本变化 + 结果行点击。
/// 没有「直接调 gRPC」的捷径，因此截图里的状态就是用户点出来的状态。
///
/// 每个动作都带重试：树的每一层是异步加载的，固定延时既不够稳也不该被当成
/// 「等待时间」的证据。重试到条件成立为止（上限 6 秒），日志里记下每一步的耗时。
fn maybe_run_qa_tree(state: &Rc<UiState>) {
    if !crate::qa::tree_requested() {
        return;
    }
    let Some(workspace) = state.workspace.borrow().as_ref().cloned() else {
        return;
    };
    let mut delay = 900u64;

    for name in crate::qa::tree_expand() {
        let tree = Rc::clone(&workspace.tree);
        let name_for_step = name.clone();
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_expand(&name_for_step)
                    .map(|note| format!("展开 {note}"))
            }),
        );
        delay += 900;
    }

    if let Some(name) = crate::qa::tree_open() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_open(&name)
                    .map(|node| format!("打开表 {}（{}）", node.display_name, node.path_label()))
            }),
        );
        delay += 900;
    }

    // v0.2.3.2：双击 / 回车那条路径（`GtkListView::activate`），用于回归「双击表打开表」。
    if let Some(name) = crate::qa::tree_activate() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(delay, Rc::new(move || tree.qa_activate(&name)));
        delay += 900;
    }

    // `--qa-refresh`：触发与 F5 完全相同的 `win.refresh` 动作，
    // 判定（刷当前表 / 刷对象树）只存在于动作处理器里，这里不复制一份。
    if crate::qa::refresh_requested() {
        let state = Rc::clone(state);
        let workspace = Rc::clone(&workspace);
        schedule_step(
            delay,
            Rc::new(move || {
                // 表标签刚打开时第一页还在途：`Command::ReloadTable` 要求标签已就绪，
                // 此刻按 F5 会被 worker 静默丢弃，看起来像「刷新没生效」。等它落地。
                if let Some(data) = workspace.tabs.data_page()
                    && data.qa_observe().state == DataState::Loading
                {
                    return Err("数据页仍在读取第一页".to_owned());
                }
                let note = match workspace.refresh_target() {
                    RefreshTarget::Table(name) => format!("触发刷新：当前表 {name}"),
                    RefreshTarget::Tree => "触发刷新：对象树".to_owned(),
                };
                // 走窗口控件的 `win.*` 动作组（与 F5 完全同一条动作）。
                if let Err(error) =
                    gtk::prelude::WidgetExt::activate_action(&state.window, "win.refresh", None)
                {
                    return Err(format!("win.refresh 动作不可用：{error}"));
                }
                Ok(note)
            }),
        );
        delay += 900;
    }

    if let Some(name) = crate::qa::tree_select_connection() {
        let tree = Rc::clone(&workspace.tree);
        let shell = Rc::clone(&workspace.shell);
        schedule_step(
            delay,
            Rc::new(move || {
                shell.set_inspector_visible(true);
                tree.qa_select_connection(&name)
                    .map(|()| format!("选中连接节点「{name}」（信息面板：连接）"))
            }),
        );
        delay += 700;
    }

    if let Some(value) = crate::qa::tree_select_group() {
        let tree = Rc::clone(&workspace.tree);
        let shell = Rc::clone(&workspace.shell);
        let group = match value.to_ascii_lowercase().as_str() {
            "views" | "view" => crate::tree::KindGroup::Views,
            "functions" | "function" => crate::tree::KindGroup::Functions,
            "queries" | "query" => crate::tree::KindGroup::Queries,
            _ => crate::tree::KindGroup::Tables,
        };
        schedule_step(
            delay,
            Rc::new(move || {
                shell.set_inspector_visible(true);
                tree.qa_select_group(group)
            }),
        );
        delay += 700;
    }
    if let Some(value) = crate::qa::tree_menu_group() {
        let tree = Rc::clone(&workspace.tree);
        let group = match value.to_ascii_lowercase().as_str() {
            "views" | "view" => crate::tree::KindGroup::Views,
            "functions" | "function" => crate::tree::KindGroup::Functions,
            "queries" | "query" => crate::tree::KindGroup::Queries,
            _ => crate::tree::KindGroup::Tables,
        };
        schedule_step(delay, Rc::new(move || tree.qa_open_group_menu(group)));
        delay += 700;
    }

    if let Some(label) = crate::qa::tree_menu_pick() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_pick_context_menu(&label)
                    .map(|()| format!("点右键菜单条目「{label}」"))
            }),
        );
        delay += 700;
    }

    if let Some(name) = crate::qa::tree_select() {
        let tree = Rc::clone(&workspace.tree);
        let shell = Rc::clone(&workspace.shell);
        schedule_step(
            delay,
            Rc::new(move || {
                shell.set_inspector_visible(true);
                tree.qa_select(&name)
                    .map(|node| format!("选中节点 {}（信息面板已切换）", node.path_label()))
            }),
        );
        delay += 700;
    }

    if let Some(name) = crate::qa::objects_select() {
        let tabs = Rc::clone(&workspace.tabs);
        schedule_step(delay, Rc::new(move || tabs.qa_objects_select(&name)));
        delay += 900;
    }

    if let Some(name) = crate::qa::objects_activate() {
        let tabs = Rc::clone(&workspace.tabs);
        schedule_step(delay, Rc::new(move || tabs.qa_objects_activate(&name)));
        delay += 900;
    }

    if let Some(shortcut) = crate::qa::kind_click() {
        let shell = Rc::clone(&workspace.shell);
        schedule_step(
            delay,
            Rc::new(move || {
                shell.toolbar().qa_click(shortcut);
                Ok(format!(
                    "主工具条种类入口「{}」（emit_clicked，与用户点击同一条信号）",
                    shortcut.label()
                ))
            }),
        );
        delay += 900;
    }

    if let Some(width) = crate::qa::inspector_width() {
        let shell = Rc::clone(&workspace.shell);
        schedule_step(
            delay,
            Rc::new(move || {
                shell.set_inspector_visible(true);
                shell.set_inspector_width(width);
                Ok(format!(
                    "信息面板宽度拖到 {width}（记忆宽 {}）",
                    shell.inspector_width()
                ))
            }),
        );
        delay += 500;
    }

    if let Some(mode) = crate::qa::inspector() {
        let shell = Rc::clone(&workspace.shell);
        let inspector = Rc::clone(&workspace.inspector);
        schedule_step(
            delay,
            Rc::new(move || {
                // 信息面板常驻（v0.2.3.2）：只剩「切到哪一页」这一个可执行动作。
                match mode.as_str() {
                    "hidden" | "hide" | "toggle" => {
                        return Err(
                            "信息面板在 v0.2.3.2 起常驻，不能折叠（--qa-inspector 只接受 ddl/info）"
                                .to_owned(),
                        );
                    }
                    "ddl" | "info" => {
                        let Some(pane) = crate::inspector::TablePage::parse(&mode) else {
                            return Err(format!("未知的 --qa-inspector 取值：{mode}"));
                        };
                        inspector.set_pane(pane);
                        return Ok(format!("信息面板：常驻 · {}", pane.name()));
                    }
                    "shown" => {}
                    other => return Err(format!("未知的 --qa-inspector 取值：{other}")),
                }
                Ok(format!(
                    "信息面板：{}（宽 {}）",
                    if shell.inspector_visible() {
                        "展开"
                    } else {
                        "折叠"
                    },
                    shell.inspector_width()
                ))
            }),
        );
        delay += 500;
    }

    // #114：断开一条连接的浏览会话（走右键菜单同一条路径：回调里弹确认框）。
    // 排在搜索之前：一次运行里就能验证「断开这条之后，另一条仍能搜索/展开」。
    if let Some(name) = crate::qa::tree_disconnect() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_disconnect(&name)
                    .map(|snapshot| format!("断开连接「{}」（浏览会话）", snapshot.name))
            }),
        );
        delay += 1_500;
    }

    if let Some(query) = crate::qa::tree_search() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_search(&query);
                Ok(format!("在搜索框输入「{query}」"))
            }),
        );
        delay += 900;
    }

    if let Some(query) = crate::qa::search_query() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_type_search(&query);
                Ok(format!("在搜索框输入「{query}」（本地筛选）"))
            }),
        );
        delay += 900;
    }

    if crate::qa::search_clear() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_clear_search();
                Ok("清空搜索框（回到树页）".to_owned())
            }),
        );
        delay += 900;
    }

    // 回车重搜（#搜索框）：文本**故意不变**，只发 `activate` 信号——验证「上一次搜过
    // 同样的词之后再次回车也要重新派发」。这一步自己断言派发次数增加了。
    if crate::qa::search_enter() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(delay, Rc::new(move || tree.qa_press_search_enter()));
        delay += 900;
    }

    // v0.2.4：点结果里的表 / 视图 = 打开数据标签，左侧结果页原样保留（不再切回树）。
    // 排在清空之前：脚本里两者不同时用，但顺序固定才能让日志可复读。
    // 重试预算比默认长：大库（几百个 catalog）的搜索要 9–10 s 才出结果。
    if crate::qa::search_click_object() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step_retrying(
            delay,
            SEARCH_STEP_ATTEMPTS,
            Rc::new(move || tree.qa_click_first_object_result()),
        );
        delay += 1_200;
    }

    if crate::qa::tree_click_result() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_click_first_result()
                    .map(|label| format!("点击搜索结果 {label}"))
            }),
        );
        delay += 1_200;
    }

    if crate::qa::tree_load_more() {
        let tree = Rc::clone(&workspace.tree);
        schedule_step(
            delay,
            Rc::new(move || {
                tree.qa_click_load_more()
                    .map(|note| format!("点「{note}」翻页"))
            }),
        );
    }
}

/// 执行一个 QA 步骤：`delay` 之后开始尝试，失败每 150ms 重试，最多 40 次。
fn schedule_step(delay: u64, action: Rc<dyn Fn() -> Result<String, String>>) {
    schedule_step_retrying(delay, MAX_STEP_ATTEMPTS, action);
}

/// 等一次搜索跑完才能开始的步骤（`--qa-search-click-object`）最多重试这么多次。
///
/// 一次搜索要对**每个已连接库**各发一次 `ListNodes`：本机 MariaDB 演示库里几百个 catalog
/// 时要 9–10 s，而默认的 40 次 × 150 ms 只有 6 s——搜索还没回来就判「没有可打开的对象」，
/// 看起来像行为坏了，实际是 QA 等得不够久。
const SEARCH_STEP_ATTEMPTS: u32 = 200;

/// 默认的重试次数（40 × 150 ms ≈ 6 s）。
const MAX_STEP_ATTEMPTS: u32 = 40;

/// QA（`--qa-open-menu`）：把主菜单弹出层与「表」子菜单各渲染成 PNG，并列出菜单模型。
///
/// 弹出层（`GtkPopoverMenu`）是独立 surface：`save_window` 只渲染窗口本身，拍不到它。
/// 这里用同一个 `GtkWidgetPaintable` 渲染器拍弹出层控件（画面仍来自 GTK 真实绘制），
/// 同时把 `gio::Menu` 的逐项清单（标签 + 动作名）打进日志——「菜单里有什么」在日志里
/// 是可直接比对的文本，不靠看图像猜。
///
/// 子菜单不靠「点一下」再找新 surface：无人值守窗口的合成时序让子 Popover 的映射
/// 不稳定；这里按**同一个 menu model** 的子菜单项建 `GtkPopoverMenu` 渲染，内容与
/// 用户点开时一致，日志里也把它与主菜单的层级一起列出。
fn capture_menu_popups(state: &UiState, base: &std::path::Path) -> Result<String, String> {
    let button = state
        .menu
        .borrow()
        .as_ref()
        .cloned()
        .ok_or_else(|| "主菜单按钮尚未建立".to_owned())?;
    let model = button
        .menu_model()
        .ok_or_else(|| "主菜单没有 menu model".to_owned())?;
    let listing = describe_menu(&model, 0).join(" / ");
    // 弹出层要**当场打开并当场拍**：Wayland 下非活动窗口的 popup 不会映射（GTK 只把
    // 控件标成 visible，surface 没有 present），先把窗口抬到最前再 popup。
    state.window.present();
    spin_main_context(150);
    button.popup();
    spin_main_context(300);
    let popover = button
        .popover()
        .ok_or_else(|| "主菜单弹出层尚未建立（popup 没生效？）".to_owned())?;
    if !popover.is_mapped() {
        popover.present();
        spin_main_context(300);
    }
    if !popover.is_mapped() {
        return Err(format!(
            "主菜单弹出层未映射：visible={}，{}x{}（需要活动窗口；无人值守时用 Broadway/合成器跑）",
            popover.is_visible(),
            popover.width(),
            popover.height()
        ));
    }
    let main_path = with_stem_suffix(base, "-menu");
    crate::qa::save_widget(&state.window, &popover, &main_path)?;
    let mut note = format!("主菜单弹出层：{}；菜单项：{listing}", main_path.display());
    // 「视图」下是三个三级小节（深色模式 / 界面密度 / 语言）：切到该子菜单再拍一张，
    // 勾选与「放不下」文字才看得见。
    if let Ok(popover_menu) = popover.clone().downcast::<gtk::PopoverMenu>() {
        popover_menu.set_visible_submenu(Some(l10n::t("shell.menu.view")));
        spin_main_context(300);
        let view_path = with_stem_suffix(base, "-menu-view");
        match crate::qa::save_widget(&state.window, &popover, &view_path) {
            Ok(()) => note.push_str(&format!("；视图子菜单：{}", view_path.display())),
            Err(error) => note.push_str(&format!("；视图子菜单截图失败：{error}")),
        }
        popover_menu.set_visible_submenu(None);
        spin_main_context(100);
    }
    popover.popdown();
    spin_main_context(100);
    // 两个三级小节各自建一个 PopoverMenu 渲染（子 Popover 的映射在无人值守窗口里不稳定，
    // 所以按同一个 menu model 单独建，内容与用户点开时一致）。
    if let Some(view_model) = submenu_model(&model, l10n::t("shell.menu.view")) {
        for (label, suffix) in [
            (l10n::t("shell.menu.theme_section"), "-menu-view-theme"),
            (l10n::t("shell.menu.density_section"), "-menu-view-density"),
        ] {
            let Some(section) = submenu_model(&view_model, label) else {
                note.push_str(&format!("；视图里没有「{label}」这一项"));
                continue;
            };
            let popup = gtk::PopoverMenu::from_model(Some(&section));
            popup.set_parent(&button);
            popup.set_has_arrow(false);
            popup.popup();
            spin_main_context(300);
            let path = with_stem_suffix(base, suffix);
            match crate::qa::save_widget(&state.window, &popup, &path) {
                Ok(()) => note.push_str(&format!("；{label}子菜单：{}", path.display())),
                Err(error) => note.push_str(&format!("；{label}子菜单截图失败：{error}")),
            }
            popup.popdown();
            popup.unparent();
        }
    } else {
        note.push_str("；菜单模型里没有「视图」这一项");
    }
    if let Some(table_model) = submenu_model(&model, "表") {
        let submenu = gtk::PopoverMenu::from_model(Some(&table_model));
        submenu.set_parent(&button);
        submenu.set_has_arrow(false);
        submenu.popup();
        spin_main_context(300);
        let sub_path = with_stem_suffix(base, "-menu-table");
        match crate::qa::save_widget(&state.window, &submenu, &sub_path) {
            Ok(()) => note.push_str(&format!("；表子菜单：{}", sub_path.display())),
            Err(error) => note.push_str(&format!("；表子菜单截图失败：{error}")),
        }
        submenu.popdown();
        submenu.unparent();
    } else {
        note.push_str("；菜单模型里没有「表」这一项");
    }
    Ok(note)
}

/// `x.png` + `-menu` → `x-menu.png`（同目录，不改调用方给的路径）。
fn with_stem_suffix(path: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    let stem = path.file_stem().map_or_else(
        || "menu".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    path.with_file_name(format!("{stem}{suffix}.png"))
}

/// 把菜单模型逐项展开成 `标签 → 动作`（子菜单缩进一层）。
fn describe_menu(model: &gio::MenuModel, depth: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for index in 0..model.n_items() {
        let label = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned))
            .unwrap_or_else(|| "（无标签）".to_owned());
        let action = model
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.str().map(str::to_owned));
        let indent = "  ".repeat(depth);
        match action {
            Some(action) => lines.push(format!("{indent}{label} → {action}")),
            None => lines.push(format!("{indent}{label}")),
        }
        if let Some(submenu) = model.item_link(index, gio::MENU_LINK_SUBMENU.as_str()) {
            lines.extend(describe_menu(&submenu, depth + 1));
        }
    }
    lines
}

/// 按标签取子菜单模型（主菜单里的「表」）。
fn submenu_model(model: &gio::MenuModel, label: &str) -> Option<gio::MenuModel> {
    for index in 0..model.n_items() {
        let item_label = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned));
        if item_label.as_deref() == Some(label) {
            return model.item_link(index, gio::MENU_LINK_SUBMENU.as_str());
        }
    }
    None
}

/// 让主循环跑 `millis` 毫秒（弹层要等一帧才映射、才能取到画面）。
fn spin_main_context(millis: u64) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_millis(millis);
    while std::time::Instant::now() < deadline {
        context.iteration(false);
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// 执行一个 QA 步骤：`delay` 之后开始尝试，失败每 150ms 重试，最多 `attempts` 次。
fn schedule_step_retrying(
    delay: u64,
    attempts_limit: u32,
    action: Rc<dyn Fn() -> Result<String, String>>,
) {
    glib::timeout_add_local_once(Duration::from_millis(delay), move || {
        let attempts = Rc::new(Cell::new(0u32));
        glib::timeout_add_local(Duration::from_millis(150), move || {
            match action() {
                Ok(note) => {
                    eprintln!("[qa] t=+{}ms {note}", crate::qa::elapsed_ms());
                    glib::ControlFlow::Break
                }
                Err(reason) => {
                    let attempt = attempts.get() + 1;
                    attempts.set(attempt);
                    // 第一次失败就记一行：否则要等到重试耗尽才知道原因。
                    if attempt == 1 || attempt.is_multiple_of(10) {
                        eprintln!(
                            "[qa] t=+{}ms 步骤未就绪（第 {attempt} 次）：{reason}",
                            crate::qa::elapsed_ms()
                        );
                    }
                    if attempt >= attempts_limit {
                        // 不静默：断言/截图会把失败的界面拍下来，这里留下原因。
                        eprintln!(
                            "[qa] t=+{}ms 步骤失败（已重试 {attempt} 次）：{reason}",
                            crate::qa::elapsed_ms()
                        );
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
            }
        });
    });
}

/// QA：数据页无人值守验证（打开表 → 编辑 → 提交/回滚 → 重新查询）。
///
/// QA：表格浏览脚本（`--qa-browse`，#118）。
///
/// 每一步都走用户会走的同一条路径：`open=` 按名打开表（与点侧栏条目同一条路径）、
/// `filter=` 填筛选面板并应用、`next/prev/first/last` 点分页器、
/// `select=` 多选、`hide=/show=` 列显隐、`log` 打印当前浏览状态。
/// 排序没有步骤：表头不可点，排序只走筛选与排序面板（表标签脚本的 `sort-panel`）。
/// 步骤之间留出一次 RPC 的时间，日志里的 `[qa]` 行就是验收证据。
fn maybe_run_qa_browse(state: &Rc<UiState>) {
    let steps = crate::qa::browse_steps();
    if steps.is_empty() {
        return;
    }
    let Some(workspace) = state.workspace.borrow().as_ref().cloned() else {
        return;
    };
    for (index, step) in steps.into_iter().enumerate() {
        let workspace = Rc::clone(&workspace);
        let delay = 1_600 + 900 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let result = match step {
                crate::qa::BrowseStep::Open(table) => {
                    if workspace.open_by_name(&table) {
                        Ok(format!("打开表 {table}"))
                    } else {
                        Err(format!("表列表里还没有 {table}"))
                    }
                }
                crate::qa::BrowseStep::Filter(column, operator, value) => {
                    let Some(data) = workspace.tabs.data_page() else {
                        eprintln!("[qa] 筛选失败：当前不是表标签");
                        return;
                    };
                    browse_operator(&operator).and_then(|operator| {
                        data.qa_apply_filter(&column, operator, &value)
                            .map(|()| format!("应用筛选：{column} {} {value}", operator.sql()))
                    })
                }
                crate::qa::BrowseStep::Page(action) => {
                    let Some(data) = workspace.tabs.data_page() else {
                        eprintln!("[qa] 翻页失败：当前不是表标签");
                        return;
                    };
                    let action = match action.as_str() {
                        "next" => crate::data_page::PagerAction::Next,
                        "prev" => crate::data_page::PagerAction::Previous,
                        "first" => crate::data_page::PagerAction::First,
                        _ => crate::data_page::PagerAction::Last,
                    };
                    data.navigate(action);
                    Ok(format!("分页器：{}", action.label()))
                }
                crate::qa::BrowseStep::Select(count) => {
                    let Some(data) = workspace.tabs.data_page() else {
                        eprintln!("[qa] 多选失败：当前不是表标签");
                        return;
                    };
                    data.qa_select_rows(count)
                        .map(|selected| format!("多选：{selected} 行"))
                }
                crate::qa::BrowseStep::Visible(column, visible) => {
                    let Some(data) = workspace.tabs.data_page() else {
                        eprintln!("[qa] 列显隐失败：当前不是表标签");
                        return;
                    };
                    data.qa_set_column_visible(&column, visible).map(|()| {
                        format!(
                            "列显隐：{column} → {}",
                            if visible { "显示" } else { "隐藏" }
                        )
                    })
                }
                crate::qa::BrowseStep::Log => Ok("记录浏览状态".to_owned()),
            };
            match result {
                Ok(note) => eprintln!("[qa] t=+{}ms {note}", crate::qa::elapsed_ms()),
                Err(error) => eprintln!(
                    "[qa] t=+{}ms 浏览步骤失败：{error}",
                    crate::qa::elapsed_ms()
                ),
            }
            if let Some(data) = workspace.tabs.data_page() {
                let observation = data.qa_observe();
                eprintln!(
                    "[qa] 浏览状态：页码 {}，页数 {:?}，总数 {:?}，位置「{}」，排序 {:?}，筛选 {} 条，可见列 {:?}，选中 {}，摘要「{}」",
                    observation.page_index,
                    observation.page_count,
                    observation.total_text,
                    observation.position_text,
                    observation.sort_keys,
                    observation.filter_conditions,
                    observation.visible_columns,
                    observation.selected_count,
                    observation.summary
                );
            }
        });
    }
}

/// `--qa-browse filter=` 的算子名 → 面板算子。
fn browse_operator(name: &str) -> Result<crate::browse_view::Operator, String> {
    use crate::browse_view::Operator;
    let operator = match name.to_ascii_lowercase().as_str() {
        "eq" => Operator::Eq,
        "ne" => Operator::Ne,
        "lt" => Operator::Lt,
        "le" => Operator::Le,
        "gt" => Operator::Gt,
        "ge" => Operator::Ge,
        "like" => Operator::Like,
        "null" => Operator::IsNull,
        "notnull" => Operator::IsNotNull,
        other => return Err(format!("未知筛选算子：{other}")),
    };
    Ok(operator)
}

/// 全部动作走用户会走的同一条路径：按名选择侧栏条目（会打开一个表标签）、编辑态的
/// 值转换、「提交更改」按钮（含风险确认对话框）、事务按钮。标签是异步建立的，所以
/// 每一步都在执行时刻从**当前标签**取数据页，而不是提前抓一个引用。
/// QA：查询标签结果区的编辑 / 标删 / 提交（v0.2.5，`--qa-query-*`）。
///
/// 与数据页的 `--qa-data-edit` 是同一思路：走**按钮同一条入口**
/// （`qa_edit_named` / `qa_delete_row` / `perform_row_op(Apply)`），不另开捷径。
fn schedule_qa_query_steps(page: QaQueryPage) {
    for (index, (row, column, value)) in crate::qa::query_edits().into_iter().enumerate() {
        let page = Rc::clone(&page);
        let delay = 2_600 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(page) = page() else {
                eprintln!("[qa] 查询结果编辑：目标查询标签或会话不可用");
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 查询结果编辑第 {} 行 {} = {}",
                crate::qa::elapsed_ms(),
                row,
                column,
                value
            );
            match page.qa_edit_named(usize::try_from(row).unwrap_or(0), &column, &value) {
                Ok(()) => {}
                Err(error) => eprintln!("[qa] 查询结果编辑失败：{error}"),
            }
        });
    }
    for (index, row) in crate::qa::query_deletes().into_iter().enumerate() {
        let page = Rc::clone(&page);
        let delay = 3_000 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(page) = page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 查询结果标删第 {} 行",
                crate::qa::elapsed_ms(),
                row
            );
            match page.qa_delete_row(usize::try_from(row).unwrap_or(0)) {
                Ok(()) => {}
                Err(error) => eprintln!("[qa] 查询结果标删失败：{error}"),
            }
        });
    }
    if crate::qa::query_add() {
        let page = Rc::clone(&page);
        glib::timeout_add_local_once(Duration::from_millis(2_400), move || {
            let Some(page) = page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 查询结果新增行", crate::qa::elapsed_ms());
            page.perform_row_op(crate::data_page::RowOp::Add);
        });
    }
    for (index, (column, value)) in crate::qa::query_inserts().into_iter().enumerate() {
        let page = Rc::clone(&page);
        let delay = 2_800 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(page) = page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 查询结果新行 {} = {}",
                crate::qa::elapsed_ms(),
                column,
                value
            );
            match page.qa_insert_value(&column, &value) {
                Ok(()) => {}
                Err(error) => eprintln!("[qa] 新行填值失败：{error}"),
            }
        });
    }
    if let Some(px) = crate::qa::query_hscroll() {
        let page = Rc::clone(&page);
        glib::timeout_add_local_once(Duration::from_millis(2_600), move || {
            let Some(page) = page() else {
                return;
            };
            page.qa_hscroll(px);
        });
    }
    if crate::qa::query_refresh() {
        let page = Rc::clone(&page);
        glib::timeout_add_local_once(Duration::from_millis(3_600), move || {
            let Some(page) = page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 查询结果刷新", crate::qa::elapsed_ms());
            page.perform_row_op(crate::data_page::RowOp::Refresh);
        });
    }
    if crate::qa::query_apply() {
        let page = Rc::clone(&page);
        glib::timeout_add_local_once(Duration::from_millis(3_800), move || {
            let Some(page) = page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 查询结果提交", crate::qa::elapsed_ms());
            page.perform_row_op(crate::data_page::RowOp::Apply);
        });
    }
}

fn maybe_run_qa_data(state: &Rc<UiState>) {
    let Some(workspace) = state.workspace.borrow().as_ref().cloned() else {
        return;
    };
    let Some(table) = crate::qa::data_table() else {
        return;
    };

    // 1. 从侧栏按名打开表（与点击侧栏条目同一条路径）→ 新开一个表标签。
    {
        let workspace = Rc::clone(&workspace);
        let table = table.clone();
        glib::timeout_add_local_once(Duration::from_millis(500), move || {
            schedule_retry(
                40,
                Rc::new({
                    let workspace = Rc::clone(&workspace);
                    let table = table.clone();
                    move || {
                        if workspace.open_by_name(&table) {
                            Ok(())
                        } else {
                            Err(format!("表列表里还没有 {table}"))
                        }
                    }
                }),
            );
        });
    }

    // 1b. 列信息浮层（--qa-column-info）：等首页列元数据绑定后，点**该列的表头**。
    if let Some(column) = crate::qa::column_info() {
        {
            let workspace = Rc::clone(&workspace);
            let column = column.clone();
            glib::timeout_add_local_once(Duration::from_millis(1_800), move || {
                let Some(data) = workspace.tabs.data_page() else {
                    return;
                };
                if let Err(error) = data.qa_reveal_column_header(&column) {
                    eprintln!("[qa] 表头滚入可视区失败：{error}");
                }
            });
        }
        let workspace = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(2_100), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            // 列信息已迁到右侧面板：先展开面板，再走与用户点击同一条表头入口。
            workspace.shell.set_inspector_visible(true);
            if let Err(error) = data.qa_open_column_info(&column) {
                eprintln!("[qa] 点击表头定位列信息失败：{error}");
            }
        });
    }

    // 1c. 列宽（--qa-column-width，#133）：走 GtkColumnViewColumn::set_fixed_width，
    // 与用户拖拽列边界触发的是同一条属性与 notify 路径（类型条带随之更新）。
    for (index, (column, width)) in crate::qa::column_widths().into_iter().enumerate() {
        let workspace = Rc::clone(&workspace);
        let delay = 2_400 + 150 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            match data.qa_set_column_width(&column, width) {
                Ok(()) => eprintln!(
                    "[qa] t=+{}ms 设置列宽：{column} = {width}",
                    crate::qa::elapsed_ms()
                ),
                Err(error) => eprintln!("[qa] 设置列宽失败：{error}"),
            }
        });
    }

    // 2. 开始事务（可选只读，用于只读态验证）。
    if crate::qa::data_begin_transaction() {
        let workspace = Rc::clone(&workspace);
        let read_only = crate::qa::data_read_only();
        glib::timeout_add_local_once(Duration::from_millis(1_300), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 点击「开始事务」（只读={read_only}）",
                crate::qa::elapsed_ms()
            );
            data.qa_begin(read_only);
        });
    }

    // 2b. 重放「服务端报 transaction.failed」的失败路径（--qa-data-fail-txn）。
    if crate::qa::data_fail_transaction() {
        let workspace = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(2_100), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 注入事务失败态（transaction.failed）",
                crate::qa::elapsed_ms()
            );
            data.qa_inject_transaction_failure("事务已失败，只能回滚（QA 注入）");
        });
    }

    // 3. 单元格编辑（按列名）。
    for (index, (row, column, value)) in crate::qa::data_edits().into_iter().enumerate() {
        let workspace = Rc::clone(&workspace);
        let delay = 1_900 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 编辑第 {} 行 {} = {}",
                crate::qa::elapsed_ms(),
                row,
                column,
                value
            );
            match data.qa_edit_named(usize::try_from(row).unwrap_or(0), &column, &value) {
                Ok(()) => {}
                Err(error) => eprintln!("[qa] 编辑失败：{error}"),
            }
        });
    }

    // 3b. 批量编辑连续行（--qa-data-edit-range）。
    for (index, (start_row, count, column, value)) in
        crate::qa::data_edit_ranges().into_iter().enumerate()
    {
        let workspace = Rc::clone(&workspace);
        let delay = 1_900 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 批量编辑第 {start_row}..{} 行 {} = {}",
                crate::qa::elapsed_ms(),
                start_row.saturating_add(count),
                column,
                value
            );
            let mut applied = 0u32;
            for row in start_row..start_row.saturating_add(count) {
                match data.qa_edit_named(usize::try_from(row).unwrap_or(0), &column, &value) {
                    Ok(()) => applied += 1,
                    Err(error) => {
                        eprintln!("[qa] 批量编辑在第 {row} 行停止：{error}");
                        break;
                    }
                }
            }
            eprintln!(
                "[qa] t=+{}ms 批量编辑完成：{applied} 行（脏行 {}）",
                crate::qa::elapsed_ms(),
                data.row_count()
            );
        });
    }

    // 4. 标记删除（可重复）。
    for (index, row) in crate::qa::data_delete_rows().into_iter().enumerate() {
        let workspace = Rc::clone(&workspace);
        let delay = 2_600 + 180 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 标记删除第 {row} 行", crate::qa::elapsed_ms());
            if let Err(error) = data.qa_delete_row(usize::try_from(row).unwrap_or(0)) {
                eprintln!("[qa] 标记删除失败：{error}");
            }
        });
    }

    // 5. 滚动到指定行（触发 cursor 翻页）。
    for (index, row) in crate::qa::data_scroll_rows().into_iter().enumerate() {
        let state = Rc::clone(state);
        let workspace = Rc::clone(&workspace);
        let delay = 2_600 + 1_200 * u64::try_from(index).unwrap_or(0);
        glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            let mut attempts = 0;
            glib::timeout_add_local(Duration::from_millis(300), move || {
                let Some(data) = workspace.tabs.data_page() else {
                    return glib::ControlFlow::Break;
                };
                if data.qa_scroll_to_row(row) {
                    eprintln!(
                        "[qa] t=+{}ms 已滚动到第 {row} 行（已加载 {} 行）",
                        crate::qa::elapsed_ms(),
                        data.row_count()
                    );
                    return glib::ControlFlow::Break;
                }
                if attempts >= 30 {
                    eprintln!(
                        "[qa] 第 {row} 行超过已加载行数（{}），停止",
                        data.row_count()
                    );
                    return glib::ControlFlow::Break;
                }
                attempts += 1;
                if let Some(worker) = state.worker.borrow().as_ref()
                    && let Some(tab_id) = workspace.tabs.current_id()
                {
                    worker.fetch_table_page(&tab_id);
                }
                glib::ControlFlow::Continue
            });
        });
    }

    // 6. 提交更改 / 回滚事务（脚本控制，截图时通常都不设置）。
    if crate::qa::data_replay_cancelled() {
        let workspace = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(3_600), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!(
                "[qa] t=+{}ms 重放「批次已取消」结果（未发出 CancelRowChanges）",
                crate::qa::elapsed_ms()
            );
            data.qa_replay_cancelled();
        });
    }
    if crate::qa::data_commit() {
        let workspace = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(3_600), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 点击「提交更改」", crate::qa::elapsed_ms());
            data.qa_commit();
        });
    }
    if crate::qa::data_rollback() {
        let workspace = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(3_600), move || {
            let Some(data) = workspace.tabs.data_page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 点击「回滚事务」", crate::qa::elapsed_ms());
            data.qa_rollback();
        });
    }

    // 7. 重新浏览，核对数据库里的真实值。
    if crate::qa::data_reload() {
        let workspace_for_reload = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(4_800), move || {
            let Some(data) = workspace_for_reload.tabs.data_page() else {
                return;
            };
            eprintln!("[qa] t=+{}ms 重新浏览当前表", crate::qa::elapsed_ms());
            data.qa_reload();
        });
        let workspace_for_log = Rc::clone(&workspace);
        glib::timeout_add_local_once(Duration::from_millis(5_600), move || {
            let Some(data) = workspace_for_log.tabs.data_page() else {
                return;
            };
            eprintln!("[qa] 重新浏览后的行值：");
            data.qa_log_rows();
        });
    }

    // 8. 关窗守卫（`--qa-close-dirty answer=discard|cancel`）：脏行建好后触发产品的
    //    `app.close-window`（与 `Ctrl+Shift+W` / 标题栏关闭同一个 `close_request`）。
    //    `--qa-quit` 把这一步换成 `app.quit`（`Ctrl+Q` 同一个动作）：两条入口都必须
    //    落到同一张确认框上，这正是要验证的。
    //    确认框的答案由 `confirm_close_with_dirty` 的 QA 钩子稍后送进它自己的
    //    `response` 信号，这里不直接关窗、也不绕过确认。
    if crate::qa::close_dirty().is_some() {
        let window = state.window.clone();
        let action = if crate::qa::quit_action() {
            "app.quit"
        } else {
            "app.close-window"
        };
        glib::timeout_add_local_once(Duration::from_millis(4_200), move || {
            eprintln!(
                "[qa] t=+{}ms 触发 {action}（关窗守卫）",
                crate::qa::elapsed_ms()
            );
            let _ = gtk::prelude::WidgetExt::activate_action(&window, action, None);
        });
    }
}

/// 按 150 ms 间隔重试一个动作，成功即停（最多 `attempts` 次；失败时记一行原因）。
fn schedule_retry(attempts: u32, action: Rc<dyn Fn() -> Result<(), String>>) {
    let taken = Rc::new(Cell::new(0u32));
    let counter = Rc::clone(&taken);
    glib::timeout_add_local(Duration::from_millis(150), move || match action() {
        Ok(()) => glib::ControlFlow::Break,
        Err(reason) => {
            let attempt = counter.get() + 1;
            counter.set(attempt);
            if attempt >= attempts {
                eprintln!("[qa] 重试 {attempt} 次后仍失败：{reason}");
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        }
    });
}

/// Edits to a live profile start after its workspace and browse sessions have closed.
fn confirm_edit_saved(state: &Rc<UiState>, key: &str) {
    let Some((registry, snapshot)) = state.registry.borrow().as_ref().and_then(|registry| {
        registry
            .snapshot(key)
            .map(|snapshot| (Rc::clone(registry), snapshot))
    }) else {
        show_unavailable_tree_target(state);
        return;
    };
    let workspace = state.workspace.borrow().clone();
    if let Some(reason) = workspace
        .as_ref()
        .and_then(|workspace| workspace.tabs.connection_release_block_reason(key))
    {
        show_message(state, reason, "");
        return;
    }
    match snapshot.state {
        ConnectionState::Connecting | ConnectionState::Disconnecting => {
            show_message(state, l10n::t("object_tree.dlg_edit_wait_close"), "");
            return;
        }
        ConnectionState::Disconnected | ConnectionState::Failed => {
            open_connection_dialog_for(state, Some(key), None);
            return;
        }
        ConnectionState::Connected | ConnectionState::DisconnectUnconfirmed => {}
    }

    let Some(workspace) = workspace else {
        show_unavailable_tree_target(state);
        return;
    };
    let plan = match workspace.tabs.plan_connection_close(key) {
        Ok(plan) => plan,
        Err(reason) => {
            show_message(state, reason, "");
            return;
        }
    };
    let mut body = vec![l10n::t("object_tree.dlg_edit_body").to_owned()];
    if snapshot.state == ConnectionState::DisconnectUnconfirmed {
        body.push(l10n::t("object_tree.dlg_retry_disconnect").to_owned());
    }
    body.extend(plan.consequences());
    let dialog = adw::AlertDialog::new(
        Some(l10n::t("object_tree.dlg_edit_heading")),
        Some(&body.join("\n\n")),
    );
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("edit", l10n::t("object_tree.dlg_edit_btn"));
    dialog.set_response_appearance("edit", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    {
        let state = Rc::downgrade(state);
        let key = key.to_owned();
        let session = snapshot.session_id;
        let plan = RefCell::new(Some(plan));
        dialog.connect_response(None, move |_dialog, response| {
            let Some(plan) = plan.take() else { return };
            let Some(state) = state.upgrade().filter(|_| response == "edit") else {
                return;
            };
            if !registry.owns_session_for_close(&key, &session) {
                show_unavailable_tree_target(&state);
                return;
            }
            let registry = Rc::clone(&registry);
            let closing_key = key.clone();
            let session = session.clone();
            let state_after_close = Rc::downgrade(&state);
            if let Err(reason) = workspace
                .tabs
                .close_tabs_for_connection(&key, plan, move || {
                    if let Some(state) = state_after_close.upgrade() {
                        edit_after_tabs_closed(&state, &registry, closing_key, &session);
                    }
                })
            {
                show_message(&state, reason, "");
            }
        });
    }
    dialog.present(Some(&state.window));
}

fn edit_after_tabs_closed(
    state: &Rc<UiState>,
    registry: &ConnectionRegistry,
    key: String,
    session: &str,
) {
    if !registry.owns_session_for_close(&key, session) {
        show_unavailable_tree_target(state);
        return;
    }
    let Some(receipt) = registry.disconnect_and_wait(&key) else {
        show_unavailable_tree_target(state);
        return;
    };
    let state = Rc::downgrade(state);
    glib::spawn_future_local(async move {
        let confirmed = receipt.await == Ok(true);
        let Some(state) = state.upgrade() else { return };
        if !confirmed {
            show_message(
                &state,
                l10n::t("object_tree.dlg_edit_disconnect_unconfirmed"),
                "",
            );
            return;
        }
        let disconnected = state
            .registry
            .borrow()
            .as_ref()
            .and_then(|registry| registry.snapshot(&key))
            .is_some_and(|snapshot| snapshot.state == ConnectionState::Disconnected);
        let workspace = state.workspace.borrow().clone();
        if let Some(reason) = workspace
            .as_ref()
            .and_then(|workspace| workspace.tabs.connection_release_block_reason(&key))
        {
            show_message(&state, reason, "");
            return;
        }
        let new_tabs = workspace
            .as_ref()
            .is_some_and(|workspace| !workspace.tabs.tabs_for_connection(&key).is_empty());
        if disconnected && !new_tabs {
            open_connection_dialog_for(&state, Some(&key), None);
        } else {
            show_unavailable_tree_target(&state);
        }
    });
}

/// 先确认浏览会话身份。用户确认后，表页释放各自的会话并保留已加载数据。
fn confirm_disconnect(state: &Rc<UiState>, snapshot: ConnectionSnapshot, auto_confirm: bool) {
    let Some(registry) = state.registry.borrow().clone() else {
        return;
    };
    let mut body = l10n::tf(
        "object_tree.dlg_disconnect_body",
        &[("name", snapshot.name.clone())],
    );
    if snapshot.state == ConnectionState::DisconnectUnconfirmed {
        body.push_str("\n\n");
        body.push_str(l10n::t("object_tree.dlg_retry_disconnect"));
    }
    let dialog = adw::AlertDialog::new(
        Some(l10n::t("object_tree.dlg_disconnect_heading")),
        Some(&body),
    );
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("disconnect", l10n::t("object_tree.dlg_disconnect_btn"));
    dialog.set_response_appearance("disconnect", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    {
        let state = Rc::clone(state);
        let key = snapshot.key.clone();
        let name = snapshot.name.clone();
        let handled = Rc::new(Cell::new(false));
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if handled.replace(true) || response != "disconnect" {
                return;
            }
            if !registry.owns_session_for_close(&key, &snapshot.session_id) {
                show_unavailable_tree_target(&state);
                return;
            }
            eprintln!("[browse] 用户确认断开「{name}」（连接键 {key}）");
            registry.log_sessions("断开前");
            registry.disconnect(&key);
            // 断开是异步的：稍后再数一次，前后两次会话数就是验收证据。
            let registry = Rc::clone(&registry);
            glib::timeout_add_local_once(Duration::from_millis(1_500), move || {
                registry.log_sessions("断开后");
            });
        });
    }
    // 无人值守验证（`--qa-tree-disconnect`）：仍然走对话框自己的 response 信号，
    // 与用户点「断开连接」同一个入口，不是绕过确认直接断开。
    if auto_confirm {
        let dialog_for_qa = dialog.clone();
        glib::timeout_add_local_once(Duration::from_millis(200), move || {
            let value = glib::Value::from("disconnect");
            dialog_for_qa.emit_by_name::<()>("response", &[&value]);
            if dialog_for_qa.is_visible() {
                dialog_for_qa.close();
            }
        });
    }
    dialog.present(Some(&state.window));
}

fn show_unavailable_tree_target(state: &UiState) {
    let message = l10n::t("object_tree.target_unavailable");
    if let Some(workspace) = state.workspace.borrow().as_ref() {
        workspace.tree.show_hint(message);
    }
}

/// 会话 ID / 查询 ID 的短形式（界面展示用，完整值在 tooltip 与日志里）。
fn short_id(id: &str) -> String {
    let head: String = id.chars().take(8).collect();
    if id.chars().count() > 8 {
        format!("{head}…")
    } else {
        head
    }
}

/// Error：可操作的错误文案 + 重试。
fn show_error(slot: &gtk::Box, title: &adw::WindowTitle, message: &str, on_retry: &Rc<dyn Fn()>) {
    set_startup_title(title, l10n::t("shell.title_connect_failed"));
    let page = adw::StatusPage::builder()
        .title(l10n::t("shell.error_backend_title"))
        .description(message)
        .build();
    let button = gtk::Button::with_label(l10n::t("shell.error_backend_retry"));
    button.set_halign(gtk::Align::Center);
    button.set_margin_top(gap(Gap::Page));
    button.add_css_class("suggested-action");
    button.add_css_class("pill");
    let handler = Rc::clone(on_retry);
    button.connect_clicked(move |_| handler());
    page.set_child(Some(&button));
    set_page(slot, &page);
}

/// Disconnected：说明断开原因，并允许重新握手。
fn show_disconnected(
    slot: &gtk::Box,
    title: &adw::WindowTitle,
    reason: &str,
    on_retry: &Rc<dyn Fn()>,
) {
    set_startup_title(title, l10n::t("shell.title_disconnected"));
    let page = adw::StatusPage::builder()
        .title(l10n::t("shell.error_disconnected_title"))
        .description(reason)
        .build();
    let button = gtk::Button::with_label(l10n::t("shell.error_disconnected_reconnect"));
    button.set_halign(gtk::Align::Center);
    button.set_margin_top(gap(Gap::Page));
    button.add_css_class("suggested-action");
    button.add_css_class("pill");
    let handler = Rc::clone(on_retry);
    button.connect_clicked(move |_| handler());
    page.set_child(Some(&button));
    set_page(slot, &page);
}

/// 数据页状态的可读名称（断言失败时用同一份枚举，不猜）。
fn data_state_name(state: DataState) -> &'static str {
    match state {
        DataState::Idle => "Idle",
        DataState::Loading => "Loading",
        DataState::Ready => "Ready",
        DataState::Empty => "Empty",
        DataState::Error => "Error",
        DataState::Disconnected => "Disconnected",
    }
}

/// 收集控件树里可见的文本（QA 断言读真实控件，不读状态机自述）。
fn collect_widget_text(widget: &gtk::Widget) -> String {
    let mut out = String::new();
    collect_widget_text_into(widget, &mut out);
    out
}

fn collect_widget_text_into(widget: &gtk::Widget, out: &mut String) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        out.push_str(&label.text());
        out.push('\n');
    }
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && let Some(label) = button.label()
    {
        out.push_str(&label);
        out.push('\n');
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        collect_widget_text_into(&current, out);
    }
}

/// #139：启动态断言——主区域是 `Objects` 空态，主界面不含后端诊断字段。
fn verify_startup_workspace(state: &Rc<UiState>) -> Result<String, String> {
    let startup = state
        .workspace
        .borrow()
        .clone()
        .filter(|workspace| workspace.session_id.borrow().is_none())
        .ok_or_else(|| "当前不是未连接的工作区".to_owned())?;
    let text = collect_widget_text(startup.widget().upcast_ref());
    for required in ["Objects", "从左侧选择一个连接开始", "未连接", "浏览会话"] {
        if !text.contains(required) {
            return Err(format!(
                "启动态缺少「{required}」；实际文本：{}",
                truncate_for_log(&text, 600)
            ));
        }
    }
    for forbidden in ["后端版本", "端点文件", "协议版本", "后端进程 PID"] {
        if text.contains(forbidden) {
            return Err(format!(
                "启动态主界面不应出现「{forbidden}」；实际文本：{}",
                truncate_for_log(&text, 600)
            ));
        }
    }
    // v0.2.3.2：信息面板在启动态即常驻（280，240–520 为可拖区间），不是 0 宽的折叠态。
    let (inspector_width, inspector_visible) = (
        startup.shell.inspector_width(),
        startup.shell.inspector_visible(),
    );
    if !inspector_visible {
        return Err(format!(
            "启动态信息面板应当可见，实际 visible={inspector_visible}（宽度 {inspector_width}）"
        ));
    }
    if !(240..=520).contains(&inspector_width) {
        return Err(format!(
            "启动态信息面板宽度应当在 240..=520（规范默认 280），实际 {inspector_width}"
        ));
    }
    // 形状同一：启动态 `Objects` 也是钉住的固定页（窄、无关闭按钮），不是普通标签。
    let objects_pinned = startup
        .tabs
        .tabs()
        .first()
        .is_some_and(|tab| tab.page.is_pinned());
    if !objects_pinned {
        return Err(format!(
            "启动态 Objects 标签应当 pinned=true，实际 pinned={objects_pinned}"
        ));
    }
    // 信息面板空态与选中态共用同一套外壳（标题「信息面板」+ 分隔线），内容区留白；
    // 不再有居中大标题 / 说明文字需要断言。
    Ok(format!(
        "启动态=Objects 空态（已保存连接 {} 条，主界面无后端诊断字段，信息面板 {}px 可见，Objects pinned）",
        state
            .registry
            .borrow()
            .as_ref()
            .map_or(0, |registry| registry.snapshots().len()),
        inspector_width
    ))
}

/// #144：截图时刻断言「按保存凭据连接」的结果。
///
/// 字段：
/// - `sessions=<n>`：最近一次 `ListSessions` 返回的会话总数（浏览会话建立后会立刻数一次）；
/// - `title_contains=<子串>`：窗口标题（§5.1 的 `<连接名> - <连接类型>`）；
/// - `connected=<名字>`：该连接在注册表里处于已连接态；
/// - `tree_expanded=<名字>`：该连接的树节点已展开（读 `set_expanded` 的真实状态）；
/// - `connects=<n>` / `log=browse_opened`：成功的 `Connect` 次数（「浏览会话已建立」只出现一次）。
///
/// 另外 `--qa-expect-dialog` 断言连接对话框已打开（凭据缺失回落路径）。
fn verify_startup_connect(state: &Rc<UiState>) -> Result<String, String> {
    let registry = state
        .registry
        .borrow()
        .clone()
        .ok_or_else(|| "连接注册表不可用：没有可断言的对象".to_owned())?;
    let workspace = state.workspace.borrow().as_ref().cloned();
    let mut passed: Vec<String> = Vec::new();

    for (field, expected) in crate::qa::expect_startup_connect() {
        match field.as_str() {
            "sessions" => {
                let expected: usize = expected.parse().map_err(|_| {
                    format!("--qa-expect-startup-connect sessions 不是整数：{expected}")
                })?;
                let actual = registry.session_count().ok_or_else(|| {
                    "还没有读到 ListSessions：无法断言会话数（连接可能没成功）".to_owned()
                })?;
                if actual != expected {
                    return Err(format!(
                        "会话数期望 {expected}，实际 {actual}（已连接 {} 条浏览会话）",
                        registry.connected_count()
                    ));
                }
                passed.push(format!("sessions={actual}"));
            }
            "connects" | "log" => {
                let expected: usize = if field == "connects" {
                    expected
                        .parse()
                        .map_err(|_| format!("connects 不是整数：{expected}"))?
                } else {
                    if expected != "browse_opened" {
                        return Err(format!(
                            "--qa-expect-startup-connect log 只接受 browse_opened，实际：{expected}"
                        ));
                    }
                    // 「浏览会话已建立」出现一次 ⇔ 成功的 Connect 只有一次。
                    1
                };
                let actual = state.connect_count.get();
                if actual != expected {
                    return Err(format!(
                        "Connect 次数期望 {expected}，实际 {actual}（每次成功建立浏览会话算一次）"
                    ));
                }
                passed.push(format!("{field}={actual}"));
            }
            "title_contains" => {
                let title = state.title.title().to_string();
                if !title.contains(&expected) {
                    return Err(format!("窗口标题期望包含「{expected}」，实际「{title}」"));
                }
                passed.push(format!("title_contains={expected}"));
            }
            "connected" | "tree_expanded" => {
                let row = registry
                    .snapshots()
                    .into_iter()
                    .find(|row| row.name == expected)
                    .ok_or_else(|| format!("注册表里没有连接「{expected}」"))?;
                if field == "connected" {
                    if !row.state.is_connected() {
                        return Err(format!(
                            "连接「{expected}」期望已连接，实际 {}（{}）",
                            row.state.name(),
                            row.detail
                        ));
                    }
                    passed.push(format!("connected={expected}"));
                } else {
                    let expanded = workspace
                        .as_ref()
                        .and_then(|workspace| workspace.tree.connection_expanded(&row.key))
                        .ok_or_else(|| {
                            format!("对象树里没有连接「{expected}」的节点（工作区可能还没建立）")
                        })?;
                    if !expanded {
                        return Err(format!("连接「{expected}」的树节点期望已展开，实际收起"));
                    }
                    passed.push(format!("tree_expanded={expected}"));
                }
            }
            other => {
                return Err(format!(
                    "未知的 --qa-expect-startup-connect 字段：{other}（可用：sessions / connects / log / title_contains / connected / tree_expanded）"
                ));
            }
        }
    }

    if !crate::qa::expect_dialog().is_empty() {
        let Some(dialog) = state.dialog.borrow().as_ref().cloned() else {
            return Err("期望连接对话框已打开，实际没有打开的对话框".to_owned());
        };
        // 读状态行控件自己的文字（用户看到的就是这一行），不是「状态机里应该是」。
        let status = dialog.observed_status();
        for needle in crate::qa::expect_dialog() {
            if !status.contains(&needle) {
                return Err(format!(
                    "对话框状态行应含「{needle}」，实际「{}」",
                    truncate_for_log(&status, 400)
                ));
            }
            passed.push(format!("dialog≈{needle}"));
        }
    }

    if passed.is_empty() {
        return Err("没有登记任何 --qa-expect-startup-connect 断言".to_owned());
    }
    Ok(passed.join(" · "))
}

/// #139：「关于 Squarvo」可打开，并显示后端版本与驱动清单。
///
/// 除了固定的两项，还校验 `--qa-expect-about` 登记的每个子串（例如具体驱动名）。
fn verify_about(state: &Rc<UiState>) -> Result<String, String> {
    let dialog = state
        .about
        .borrow()
        .as_ref()
        .cloned()
        .ok_or_else(|| "「关于 Squarvo」没有打开".to_owned())?;
    let child = dialog
        .child()
        .ok_or_else(|| "「关于 Squarvo」没有内容".to_owned())?;
    let text = collect_widget_text(&child);
    let mut required = vec!["后端版本".to_owned(), "已注册驱动".to_owned()];
    required.extend(crate::qa::expect_about());
    for needle in &required {
        if !text.contains(needle) {
            return Err(format!(
                "「关于 Squarvo」缺少「{needle}」；实际文本：{}",
                truncate_for_log(&text, 600)
            ));
        }
    }
    Ok(format!(
        "关于 Squarvo：包含后端版本与驱动清单（{} 项断言）",
        required.len()
    ))
}

/// #133：截图时刻核对「表头宽度 == 列宽」。
///
/// 比较的是**分配宽度**（GTK 布局结果），不是刚调用 `set_fixed_width` 写进去的值：
/// 列宽如果仍被最小宽度或滚动位置影响，这里就会变红。
fn verify_column_widths(state: &Rc<UiState>) -> Result<String, String> {
    let workspace = state
        .workspace
        .borrow()
        .as_ref()
        .cloned()
        .ok_or_else(|| "工作区尚未建立：没有可断言的列宽".to_owned())?;
    let data_page = workspace
        .tabs
        .data_page()
        .ok_or_else(|| "当前标签不是表数据标签：没有可断言的列宽".to_owned())?;
    let observed = data_page.qa_observe_column_widths();
    let mut passed = Vec::new();
    for (column, expected) in crate::qa::column_widths() {
        let Some(fact) = observed.iter().find(|fact| fact.name == column) else {
            let names: Vec<&str> = observed.iter().map(|fact| fact.name.as_str()).collect();
            return Err(format!(
                "列 {column} 不在当前表的列清单里（{}）",
                names.join("、")
            ));
        };
        if fact.fixed_width != expected {
            return Err(format!(
                "列 {column} 的 fixed-width 期望 {expected}，实际 {}",
                fact.fixed_width
            ));
        }
        // 表头标题控件的分配宽度是 GTK 实际列宽的公开可见代理（`GtkColumnViewColumn`
        // 在 4.22 没有宽度查询 API）。
        if (fact.header_natural_width - expected).abs() > 1 {
            return Err(format!(
                "列 {column} 的表头自然宽度={}，与列宽 {expected} 不一致",
                fact.header_natural_width
            ));
        }
        eprintln!(
            "[qa] 断言 OK：列 {column} 列宽={expected}，表头宽={}",
            fact.header_natural_width
        );
        passed.push(format!(
            "{column}: 列宽={expected} 表头={} 内容最长={}",
            fact.header_natural_width, fact.content_width
        ));
    }
    Ok(passed.join("，"))
}

/// QA：校验 `--qa-expect-data-state` / `--qa-expect-txn` / `--qa-expect-column`。
///
/// 读的全部是控件上真实渲染出来的东西（徽标文本 / 失败态 CSS / 按钮 `sensitive` /
/// 列信息浮层的字段文本），不是「状态机里应该是」：状态机单测已经覆盖字段，
/// 这里要证明的是界面跟着变了。
/// 返回一句话描述（供日志），错误即断言失败；调用方以退出码 3 结束。
fn verify_expectations(state: &Rc<UiState>) -> Result<String, String> {
    let workspace = state
        .workspace
        .borrow()
        .as_ref()
        .cloned()
        .ok_or_else(|| "工作区尚未建立：没有可断言的界面".to_owned())?;
    let mut passed: Vec<String> = Vec::new();

    let inspector_expectations = crate::qa::expect_inspector();
    if !inspector_expectations.is_empty() {
        let observed = workspace.inspector.qa_observe();
        for expectation in &inspector_expectations {
            let actual = match expectation.field.as_str() {
                "page" => observed.page.clone(),
                "table_page" => observed.table_page.clone(),
                "title" => observed.title.clone(),
                "subtitle" => observed.subtitle.clone(),
                "txn_hint" => observed.txn_hint.clone(),
                "ddl_state" => observed.ddl_state.clone(),
                "facts_contains" => observed.facts.join(" · "),
                "state_contains" => observed.state_detail.clone(),
                "columns" => observed.columns.to_string(),
                "visible" => if observed.visible { "on" } else { "off" }.to_owned(),
                other => return Err(format!("未知的 --qa-expect-inspector 字段：{other}")),
            };
            let matched = if matches!(
                expectation.field.as_str(),
                "facts_contains" | "state_contains" | "title" | "subtitle" | "txn_hint"
            ) {
                actual.contains(&expectation.expected)
            } else {
                actual == expectation.expected
            };
            if !matched {
                return Err(format!(
                    "信息面板 {} 期望「{}」，实际「{actual}」（页={}，字段：{}）",
                    expectation.field,
                    expectation.expected,
                    observed.page,
                    observed.facts.join(" · ")
                ));
            }
            passed.push(format!("信息面板 {}={actual}", expectation.field));
        }
    }

    let objects_expectations = crate::qa::expect_objects();
    if !objects_expectations.is_empty() {
        let observed = workspace
            .tabs
            .qa_observe_objects()
            .ok_or_else(|| "Objects 固定页尚未建立：没有可断言的列表".to_owned())?;
        for expectation in &objects_expectations {
            let actual = match expectation.field.as_str() {
                "count" => observed.count.to_string(),
                "first" => observed.first.clone(),
                "selected" => observed.selected.clone(),
                "status" => observed.status.clone(),
                "empty" => if observed.empty() { "on" } else { "off" }.to_owned(),
                other => return Err(format!("未知的 --qa-expect-objects 字段：{other}")),
            };
            let matched = if matches!(expectation.field.as_str(), "status") {
                actual.contains(&expectation.expected)
            } else {
                actual == expectation.expected
            };
            if !matched {
                return Err(format!(
                    "Objects 页 {} 期望「{}」，实际「{actual}」（状态={}，行数={}）",
                    expectation.field, expectation.expected, observed.status, observed.count
                ));
            }
            passed.push(format!("Objects {}={actual}", expectation.field));
        }
    }

    let search_expectations = crate::qa::expect_search();
    if !search_expectations.is_empty() {
        let snapshot = workspace.tree.search_snapshot();
        let row_paths: Vec<String> = snapshot.rows.iter().map(|row| row.path.clone()).collect();
        let highlighted: Vec<String> = snapshot
            .rows
            .iter()
            .filter(|row| row.hit)
            .map(|row| row.path.clone())
            .collect();
        for expectation in &search_expectations {
            use crate::qa::{search_path_matches, search_paths};
            let (matched, actual) = match expectation.field {
                crate::qa::SearchField::Hits => (
                    snapshot.hits.to_string() == expectation.expected,
                    snapshot.hits.to_string(),
                ),
                crate::qa::SearchField::Row => {
                    let wanted = search_paths(&expectation.expected);
                    (
                        wanted.iter().all(|pattern| {
                            row_paths
                                .iter()
                                .any(|path| search_path_matches(pattern, path))
                        }),
                        row_paths.join(","),
                    )
                }
                crate::qa::SearchField::Rows => (
                    row_paths == search_paths(&expectation.expected),
                    row_paths.join(","),
                ),
                crate::qa::SearchField::Highlight => (
                    highlighted == search_paths(&expectation.expected),
                    highlighted.join(","),
                ),
                crate::qa::SearchField::Status => (
                    snapshot.status_text.contains(&expectation.expected),
                    snapshot.status_text.clone(),
                ),
                crate::qa::SearchField::State => (
                    snapshot
                        .state
                        .is_some_and(|state| state.name() == expectation.expected),
                    snapshot
                        .state
                        .map_or_else(String::new, |state| state.name().to_owned()),
                ),
                crate::qa::SearchField::Runs => (
                    snapshot.runs.to_string() == expectation.expected,
                    snapshot.runs.to_string(),
                ),
            };
            if !matched {
                return Err(format!(
                    "搜索结果 {} 期望「{}」，实际「{actual}」（状态行：{}；行：{}）",
                    expectation.field.name(),
                    expectation.expected,
                    snapshot.status_text,
                    row_paths.join(" / ")
                ));
            }
            passed.push(format!(
                "搜索 {}={}",
                expectation.field.name(),
                if expectation.field == crate::qa::SearchField::Status {
                    expectation.expected.clone()
                } else {
                    actual
                }
            ));
        }
    }

    // 信息面板的断言不依赖数据页（#119：选中连接 / 库也能断言）；数据页的断言仍然要求
    // 当前标签是表数据标签——没有数据页却登记了数据断言，是脚本错误，不能静默跳过。
    let needs_data_page = crate::qa::expect_data_state().is_some()
        || crate::qa::expect_txn().is_some()
        || crate::qa::expect_status_dot().is_some()
        || crate::qa::expect_begin().is_some()
        || !crate::qa::expect_columns().is_empty()
        || !crate::qa::expect_submit().is_empty();
    let Some(data_page) = workspace.tabs.data_page() else {
        if needs_data_page {
            return Err("当前标签不是表数据标签：没有可断言的数据页".to_owned());
        }
        if passed.is_empty() {
            return Err("没有登记任何期望值".to_owned());
        }
        return Ok(passed.join("，"));
    };
    let observed = data_page.qa_observe();

    if let Some(expected) = crate::qa::expect_data_state() {
        let actual = data_state_name(observed.state);
        if actual != expected.name() {
            return Err(format!(
                "数据页状态期望 {}，实际 {actual}；操作状态={:?}，徽标={:?}",
                expected.name(),
                observed.status_text,
                observed.badge_text
            ));
        }
        passed.push(format!("数据页状态={actual}"));
    }

    if let Some(expected) = crate::qa::expect_txn() {
        // 事务状态现在是状态行右侧的**常驻**徽标（四态文案），断言读控件文本。
        // 徽标在没有表时隐藏：那时「自动提交」没有会话可谈，空文本也算通过。
        let visible = &observed.status_row_txn;
        let matched = if visible.is_empty() {
            matches!(expected, crate::qa::TxnExpectation::AutoCommit)
        } else {
            visible == expected.label()
        };
        if !matched {
            return Err(format!(
                "事务状态期望「{}」，实际状态行徽标「{}」（状态机「{}」）",
                expected.label(),
                visible,
                observed.badge_text
            ));
        }
        // 徽标 CSS 类必须恰好是当前状态那一个：既证明样式跟着换了，
        // 也证明旧的（例如事务中的绿色）已经被摘掉。
        if observed.badge_classes != vec![expected.css_class()] {
            return Err(format!(
                "事务状态 CSS 期望 [{}]，实际 {:?}（状态行徽标与状态机读同一份清单）",
                expected.css_class(),
                observed.badge_classes
            ));
        }
        match expected {
            // 失败态：只能回滚——提交禁用、回滚可点、不许编辑。
            crate::qa::TxnExpectation::Failed => {
                if observed.commit_enabled {
                    return Err("失败态下「提交事务」必须禁用，实际可点".to_owned());
                }
                if !observed.rollback_enabled {
                    return Err("失败态下「回滚事务」必须可点，实际禁用".to_owned());
                }
                if observed.edits_allowed {
                    return Err("失败态下不得继续编辑，实际允许".to_owned());
                }
                passed.push("失败态：提交禁用 / 回滚可点 / 编辑冻结".to_owned());
            }
            crate::qa::TxnExpectation::Active => {
                if !observed.commit_enabled {
                    return Err("事务中「提交事务」应可点，实际禁用".to_owned());
                }
                passed.push("事务中：提交可点".to_owned());
            }
            crate::qa::TxnExpectation::AutoCommit
            | crate::qa::TxnExpectation::ReadOnly
            | crate::qa::TxnExpectation::Disconnected => {}
        }
        passed.push(format!("事务徽标={}", observed.badge_text));
    }

    // 状态圆点（v0.2.4）：原来两段常驻文字的唯一可见出口是 tooltip。这里读
    // `tooltip_text()`，所以「tooltip 里到底是哪一句」能被断言，而不是只凭截图猜。
    if let Some(expected) = crate::qa::expect_status_dot() {
        let tooltip = &observed.status_dot_tooltip;
        if !tooltip.contains(&expected) {
            return Err(format!(
                "状态圆点 tooltip 期望包含「{expected}」，实际「{tooltip}」（脏行态={}）",
                observed.status_dot_dirty
            ));
        }
        passed.push(format!(
            "状态圆点 tooltip=「{}」（有未提交更改={}，事务打开={}）",
            tooltip.replace('\n', "⏎"),
            observed.status_dot_dirty,
            observed.status_dot_txn
        ));
    }

    // 「开始事务」的可点状态：有未提交的更改时必须禁用，原因写在 tooltip 里（§5.1）。
    if let Some(expected) = crate::qa::expect_begin() {
        if observed.begin_enabled != expected {
            return Err(format!(
                "「开始事务」期望{}，实际{}（tooltip「{}」，脏行态={}）",
                if expected { "可点" } else { "禁用" },
                if observed.begin_enabled {
                    "可点"
                } else {
                    "禁用"
                },
                observed.begin_tooltip,
                observed.status_dot_dirty
            ));
        }
        passed.push(format!(
            "开始事务={}（tooltip=「{}」）",
            if expected { "可点" } else { "禁用" },
            observed.begin_tooltip
        ));
    }

    // 在途提交批次（#89）：按钮文案、状态行、批次阶段与结束方式。
    let submit_expectations = crate::qa::expect_submit();
    if !submit_expectations.is_empty() {
        for expectation in &submit_expectations {
            let actual = match expectation.field {
                crate::qa::SubmitField::Phase => observed.submit_phase.name().to_owned(),
                crate::qa::SubmitField::Outcome => observed
                    .submit_outcome
                    .map_or("none".to_owned(), |outcome| outcome.name().to_owned()),
                crate::qa::SubmitField::Button => observed.commit_button_label.clone(),
                crate::qa::SubmitField::Status => observed.status_text.clone(),
            };
            let matched = match expectation.field {
                // 阶段与结束方式是枚举：逐字相等，不做子串匹配。
                crate::qa::SubmitField::Phase | crate::qa::SubmitField::Outcome => {
                    actual == expectation.expected
                }
                // 按钮与状态行是给用户看的整句：按包含比对，允许前后有提示语。
                crate::qa::SubmitField::Button | crate::qa::SubmitField::Status => {
                    actual.contains(&expectation.expected)
                }
            };
            if !matched {
                return Err(format!(
                    "提交批次 {} 期望「{}」，实际「{actual}」；按钮=「{}」，状态行=「{}」",
                    expectation.field.name(),
                    expectation.expected,
                    observed.commit_button_label,
                    observed.status_text
                ));
            }
            passed.push(format!(
                "提交批次 {}={}",
                expectation.field.name(),
                expectation.expected
            ));
        }
    }

    let column_expectations = crate::qa::expect_columns();
    if !column_expectations.is_empty() {
        // 列信息已迁到右侧面板（#119）：断言读面板列页的控件文本。
        let observed = workspace.inspector.qa_observe_column();
        let Some(observed) = observed else {
            return Err("列信息页没有打开：截图上不会有列信息（检查 --qa-column-info）".to_owned());
        };
        let row = crate::data_page::ColumnInfoRowObservation {
            name: observed.name,
            type_label: observed.type_label,
            nullable: observed.nullable,
            default_value: observed.default_value,
            charset: observed.charset,
            collation: observed.collation,
        };
        for expectation in &column_expectations {
            if row.name != expectation.column {
                return Err(format!(
                    "列信息页显示的是 {}，不是 {}",
                    row.name, expectation.column
                ));
            }
            let actual = expectation.field.value(&row);
            if actual != expectation.expected {
                return Err(format!(
                    "列 {} 的 {} 期望「{}」，实际「{}」",
                    expectation.column,
                    expectation.field.name(),
                    expectation.expected,
                    actual
                ));
            }
            passed.push(format!(
                "列 {} {}={actual}",
                expectation.column,
                expectation.field.name()
            ));
        }
    }

    let tree_expectations = crate::qa::expect_tree();
    if !tree_expectations.is_empty() {
        for expectation in &tree_expectations {
            let actual = match expectation.field {
                crate::qa::TreeField::Health => workspace.tree.health().name().to_owned(),
                crate::qa::TreeField::Selected => workspace
                    .tree
                    .selected_node()
                    .map(|node| node.display_name)
                    .unwrap_or_else(|| "（未选中）".to_owned()),
                crate::qa::TreeField::Search => workspace.tree.search_state().name().to_owned(),
                crate::qa::TreeField::Results => workspace.tree.search_snapshot().count.to_string(),
                crate::qa::TreeField::First => workspace
                    .tree
                    .search_snapshot()
                    .first
                    .unwrap_or_else(|| "（无结果）".to_owned()),
                crate::qa::TreeField::Page => workspace.tree.visible_page().unwrap_or_default(),
                crate::qa::TreeField::Loaded => workspace.tree.loaded_nodes().to_string(),
                crate::qa::TreeField::StatusContains => workspace.tree.status_text(),
            };
            let matched = if expectation.field == crate::qa::TreeField::StatusContains {
                actual.contains(&expectation.expected)
            } else {
                actual == expectation.expected
            };
            if !matched {
                return Err(format!(
                    "对象树 {} 期望「{}」，实际「{actual}」（状态行：{}；已加载 {} 个对象）",
                    expectation.field.name(),
                    expectation.expected,
                    workspace.tree.status_text(),
                    workspace.tree.loaded_nodes()
                ));
            }
            passed.push(format!(
                "树 {}={}",
                expectation.field.name(),
                if expectation.field == crate::qa::TreeField::StatusContains {
                    expectation.expected.clone()
                } else {
                    actual
                }
            ));
        }
    }

    let ddl_expectations = crate::qa::expect_ddl();
    if !ddl_expectations.is_empty() {
        // DDL 已迁入信息面板：断言读面板里那块 DDL 的控件。
        let observed = workspace.inspector.ddl_panel().qa_observe();
        if !observed.visible {
            return Err(
                "DDL 面板没有打开：截图上不会有 DDL（先 select-node 选中表，再 --qa-inspector ddl）"
                    .to_owned(),
            );
        }
        for expectation in &ddl_expectations {
            let actual = match expectation.field {
                crate::qa::DdlField::Contains => observed.text.clone(),
                crate::qa::DdlField::State => observed.state.name().to_owned(),
                crate::qa::DdlField::Visible => {
                    if observed.visible { "on" } else { "off" }.to_owned()
                }
            };
            let matched = match expectation.field {
                crate::qa::DdlField::Contains => actual.contains(&expectation.expected),
                _ => actual == expectation.expected,
            };
            if !matched {
                return Err(format!(
                    "DDL 面板 {} 期望「{}」，实际「{}」（状态 {:?}，正文长度 {} 字符）",
                    expectation.field.name(),
                    expectation.expected,
                    truncate_for_log(&actual, 120),
                    observed.state,
                    observed.text.chars().count()
                ));
            }
            passed.push(format!(
                "DDL {}={}",
                expectation.field.name(),
                truncate_for_log(&actual, 60)
            ));
        }
    }

    if passed.is_empty() {
        return Err("没有登记任何期望值".to_owned());
    }
    Ok(passed.join("，"))
}

/// 日志 / 断言失败信息里截断长文本（DDL 可能很长，整段塞进日志没有意义）。
fn truncate_for_log(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}…")
}

// ---- 区域 01 的主菜单与窗口级动作 -------------------------------------------
//
// Linux 不设窗口内菜单行（ADR 0023）：菜单挂在 headerbar 的主菜单按钮上，
// 动作是窗口级 `win.*`（需要当前工作区），应用级只有退出/关窗。
// 菜单集合为 文件 / 视图 / MCP / 帮助：**查询**的全部子项不在菜单里（动作照旧），
// 视图只剩三个三级小节（深色模式 / 界面密度 / 语言）。条目文字全部经 `l10n::t`
// 取（`l10n/shell.toml`，#199）。
// **动作与快捷键不受影响**——`win.*` 仍由
// [`install_window_actions`] 注册，`Ctrl+T` / `Ctrl+W` / `F5` / `Ctrl+Enter` / `Ctrl+Shift+E`
// 等照旧能触发，只是菜单里不再列出。
//
// 不留空的子菜单：`gio::Menu` 的空 submenu 会弹出一个空气泡（点了像坏掉），
// 比「顶部少一项」更难解释，所以整项不挂。
//
// 「表」子菜单暂时隐藏（改动确认单 #1，#198；注册表 shell.menu.export_csv
// 已标 removed）：它是「表」下唯一条目，整项不挂；`win.export-csv` 与
// `Ctrl+Shift+E` 照旧，导出入口保留在表工具条「导出 ▾」与结果区菜单。
//
// 没有实现支撑的项**禁用并写明原因**（导出 CSV 归 #118），不摆点了没反应的动作。

/// 主菜单模型（`win.*` 动作由 [`install_window_actions`] 注册）。
///
/// 除模型本身，还留着需要**逐项改文字**的条目：GMenu 没有逐项 tooltip，「界面密度」
/// 的目标档在当前工作区放不下时，只能把原因压进条目文字（勾选态由 stateful action
/// 的 state 决定，不需要额外处理）。
struct MainMenu {
    model: gio::Menu,
    /// 「视图 → 界面密度」的子模型：条目文字要随工作区重填（见
    /// [`fill_density_section`]），所以留着这节模型本身。
    density_section: gio::Menu,
}

fn build_main_menu() -> MainMenu {
    let menu = gio::Menu::new();

    let file = gio::Menu::new();
    file.append(
        Some(l10n::t("shell.menu.new_connection")),
        Some("win.new-connection"),
    );
    file.append(Some(l10n::t("shell.menu.new_tab")), Some("win.new-tab"));
    file.append(
        Some(l10n::t("shell.menu.open_sql_file")),
        Some("win.open-sql-file"),
    );
    file.append(
        Some(l10n::t("shell.menu.run_sql_file")),
        Some("win.run-sql-file"),
    );
    file.append(Some(l10n::t("shell.menu.quit")), Some("app.quit"));
    menu.append_submenu(Some(l10n::t("shell.menu.file")), &file);

    // 「表」整项不挂（改动确认单 #1）：唯一条目「导出 CSV」暂时隐藏，
    // 不留空子菜单；导出走工具条「导出 ▾」/ `Ctrl+Shift+E`，动作与快捷键不变。

    // 视图 → 深色模式 / 界面密度 / 语言：三个三级小节，每节三个 stateful 单选项，
    // 当前值打勾。GMenu 没有逐项 tooltip，所以密度档放不下时靠**条目文字**
    // （`refresh_tier_actions` 补「放不下」），原因同时进日志。
    let view = gio::Menu::new();
    view.append(
        Some(l10n::t("shell.menu.clear_selection")),
        Some("win.clear-selection"),
    );

    let theme_section = gio::Menu::new();
    for scheme in theme::Scheme::ALL {
        theme_section.append(
            Some(l10n::t(scheme.menu_key())),
            Some(&format!("win.theme-{}", scheme.id())),
        );
    }
    view.append_submenu(Some(l10n::t("shell.menu.theme_section")), &theme_section);

    let density_section = gio::Menu::new();
    fill_density_section(&density_section, None);
    view.append_submenu(
        Some(l10n::t("shell.menu.density_section")),
        &density_section,
    );

    // 「语言」小节（S1/#199，ADR 0031 决策 6）：与深色模式同为三级小节，三个
    // stateful 单选项。切换弹重启确认、「稍后」回滚勾选（`apply_lang_choice`）。
    let lang_section = gio::Menu::new();
    for lang in l10n::Lang::ALL {
        lang_section.append(
            Some(l10n::t(lang.menu_key())),
            Some(&format!("win.lang-{}", lang.id())),
        );
    }
    view.append_submenu(Some(l10n::t("shell.menu.view_language")), &lang_section);

    view.append(
        Some(l10n::t("shell.reset_layout")),
        Some("win.reset-layout"),
    );
    menu.append_submenu(Some(l10n::t("shell.menu.view")), &view);

    menu.append(
        Some(l10n::t("workspace.mcp.menu")),
        Some("win.mcp-management"),
    );

    let help = gio::Menu::new();
    // #139：后端版本 / 协议 / PID / 端点文件 / 驱动清单都在「关于 Squarvo」里，
    // 不再单独占一个「诊断信息」入口。
    help.append(
        Some(l10n::t("shell.menu.open_log_directory")),
        Some("win.open-log-directory"),
    );
    help.append(Some(l10n::t("shell.menu.about")), Some("win.about"));
    menu.append_submenu(Some(l10n::t("shell.menu.help")), &help);

    MainMenu {
        model: menu,
        density_section,
    }
}

/// 重填「界面密度」的三档条目：目标档在当前工作区放不下时，把原因写进条目文字
/// （GMenu 没有逐项 tooltip）。
///
/// `append` 时 GMenu 就把条目属性复制进模型，之后再改 `gio::MenuItem` 不生效，所以换
/// 文字只能重建这一节。`gio::Menu` 是活模型（父菜单 link 的是同一个对象），重建后已
/// 打开的菜单也看得到；不可用项仍由各档 action 的 `enabled` 置灰。
fn fill_density_section(section: &gio::Menu, work: Option<crate::window_size::Rect>) {
    section.remove_all();
    for tier in layout::Tier::ALL {
        let available = work.is_none_or(|work| crate::window_size::available(tier, work));
        let label = if available {
            l10n::t(tier.menu_key()).to_owned()
        } else {
            l10n::tf(
                "shell.menu.tier_unavailable",
                &[("tier", l10n::t(tier.menu_key()).to_owned())],
            )
        };
        section.append(Some(&label), Some(&format!("win.tier-{}", tier.id())));
    }
}

/// 窗口级动作句柄：菜单项与快捷键共用同一份状态。
struct WindowActions {
    open_sql_file: gio::SimpleAction,
    run_sql_file: gio::SimpleAction,
    new_connection: gio::SimpleAction,
    /// 新建查询标签（#116）。
    new_tab: gio::SimpleAction,
    close_tab: gio::SimpleAction,
    refresh: gio::SimpleAction,
    execute: gio::SimpleAction,
    cancel: gio::SimpleAction,
    begin_txn: gio::SimpleAction,
    commit_txn: gio::SimpleAction,
    rollback_txn: gio::SimpleAction,
    refresh_table: gio::SimpleAction,
    add_row: gio::SimpleAction,
    delete_row: gio::SimpleAction,
    /// 导出当前结果 / 当前页为 CSV（#120）。
    export_csv: gio::SimpleAction,
    /// 界面密度档（#160）：三个 stateful 单选项，当前档 `state=true`（菜单里打勾）。
    tier_compact: gio::SimpleAction,
    tier_comfortable: gio::SimpleAction,
    tier_large: gio::SimpleAction,
    /// 升 / 降一档与重置（`Ctrl+Plus` / `Ctrl+minus` / `Ctrl+0`）。
    tier_up: gio::SimpleAction,
    tier_down: gio::SimpleAction,
    tier_reset: gio::SimpleAction,
    /// 深色模式（视图 → 深色模式）：三个 stateful 单选项，当前偏好打勾。
    theme_system: gio::SimpleAction,
    theme_light: gio::SimpleAction,
    theme_dark: gio::SimpleAction,
    /// 语言（视图 → 语言，#199）：三个 stateful 单选项，当前偏好打勾。
    /// 切换**重启生效**（[`apply_lang_choice`]），不像主题那样即时。
    lang_system: gio::SimpleAction,
    lang_zh: gio::SimpleAction,
    lang_en: gio::SimpleAction,
    /// 后端是否已握手：与工具条 `Toolbar::set_backend_ready` 同一个状态。
    /// 未就绪时所有会话类动作（含「新建连接」）一律禁用。
    backend_ready: Cell<bool>,
}

impl WindowActions {
    /// 后端就绪开关：与工具条**同一口径**（菜单禁用 / 按钮可点的偏差就此收口）。
    ///
    /// 未就绪时禁用全部可操作项（新建连接、新建查询、查询执行 / 取消、表动作、
    /// 刷新、侧栏显隐）；就绪后由 `set_workspace_ready` / `apply_row_ops` 按当前
    /// 工作区恢复——它们都读 `backend_ready`，不会在后端未就绪时把动作打开。
    fn set_backend_ready(&self, ready: bool) {
        self.backend_ready.set(ready);
        self.new_connection.set_enabled(ready);
        if !ready {
            for action in [
                &self.new_tab,
                &self.open_sql_file,
                &self.run_sql_file,
                &self.refresh,
                &self.execute,
                &self.cancel,
                &self.begin_txn,
                &self.commit_txn,
                &self.rollback_txn,
                &self.refresh_table,
                &self.add_row,
                &self.delete_row,
                &self.export_csv,
            ] {
                action.set_enabled(false);
            }
        }
    }

    /// 表动作的可用性完全跟随数据页（与状态栏行操作同一份快照）；
    /// 后端未就绪时一律禁用（例如断开后保留的工作区）。
    fn apply_row_ops(&self, ops: &RowOpsState) {
        if !self.backend_ready.get() {
            for action in [
                &self.begin_txn,
                &self.commit_txn,
                &self.rollback_txn,
                &self.refresh_table,
                &self.add_row,
                &self.delete_row,
            ] {
                action.set_enabled(false);
            }
            return;
        }
        self.begin_txn.set_enabled(ops.begin_txn);
        self.commit_txn.set_enabled(ops.commit_txn);
        self.rollback_txn.set_enabled(ops.rollback_txn);
        self.refresh_table.set_enabled(ops.refresh);
        self.add_row.set_enabled(ops.add);
        self.delete_row.set_enabled(ops.delete);
    }

    fn apply_query_actions(&self, execute: bool, cancel: bool, export: bool) {
        let ready = self.backend_ready.get();
        self.execute.set_enabled(ready && execute);
        self.cancel.set_enabled(ready && cancel);
        self.export_csv.set_enabled(ready && export);
    }

    /// 没有工作区时，需要会话的动作一律禁用（不是点了没反应）。
    fn set_workspace_ready(&self, ready: bool) {
        self.close_tab.set_enabled(ready);
        let ready = ready && self.backend_ready.get();
        self.refresh.set_enabled(ready);
        self.new_tab.set_enabled(ready);
        self.open_sql_file.set_enabled(ready);
        self.run_sql_file.set_enabled(ready);
        if !ready {
            self.apply_query_actions(false, false, false);
            for action in [
                &self.begin_txn,
                &self.commit_txn,
                &self.rollback_txn,
                &self.refresh_table,
                &self.add_row,
                &self.delete_row,
            ] {
                action.set_enabled(false);
            }
        }
    }
}

/// 注册窗口级动作并接到当前窗口。返回句柄供工作区更新可用性。
fn install_window_actions(
    window: &adw::ApplicationWindow,
    state: &Rc<UiState>,
) -> Rc<WindowActions> {
    let new_connection = gio::SimpleAction::new("new-connection", None);
    {
        let state = Rc::clone(state);
        new_connection.connect_activate(move |_, _| open_connection_dialog(&state));
    }

    let new_tab = gio::SimpleAction::new("new-tab", None);
    {
        let state = Rc::clone(state);
        new_tab.connect_activate(move |_, _| request_new_query_tab(&state));
    }
    let clear_selection = gio::SimpleAction::new("clear-selection", None);
    {
        let state = Rc::clone(state);
        clear_selection.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref() {
                workspace.tree.clear_selection();
            }
        });
    }
    let close_tab = gio::SimpleAction::new("close-tab", None);
    {
        let state = Rc::clone(state);
        close_tab.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned() {
                workspace.tabs.close_current();
            }
        });
    }

    // 标签切换（§8.1）：Ctrl+Tab / Ctrl+Shift+Tab 循环切换、Alt+1..9 直选第 N 个标签。
    // 三个入口都落到 `TabSet` 的同一对方法上——QA 脚本的 `tab-next` / `tab-prev` /
    // `select-n` 也走这里，日志与用户按键完全一致。
    let tab_next = gio::SimpleAction::new("tab-next", None);
    {
        let state = Rc::clone(state);
        tab_next.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned() {
                workspace.tabs.step_selection(1, "Ctrl+Tab");
            }
        });
    }
    let tab_prev = gio::SimpleAction::new("tab-prev", None);
    {
        let state = Rc::clone(state);
        tab_prev.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned() {
                workspace.tabs.step_selection(-1, "Ctrl+Shift+Tab");
            }
        });
    }
    // `Alt+1`…`Alt+9`：逐个注册，动作名即快捷键的语义（`win.tab-3` = 第 3 个标签）。
    // 没有工作区时什么都不做；超出标签数时由 `TabSet` 记一行「只有 N 个标签，忽略」。
    for index in 1..=9u32 {
        let action = gio::SimpleAction::new(&format!("tab-{index}"), None);
        let state = Rc::clone(state);
        action.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned() {
                workspace
                    .tabs
                    .select_position(index, &format!("Alt+{index}"));
            }
        });
        window.add_action(&action);
    }

    let with_shell = |name, command: fn(&Shell)| {
        let action = gio::SimpleAction::new(name, None);
        let state = Rc::clone(state);
        action.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref() {
                command(&workspace.shell);
            }
        });
        action
    };
    let toggle_sidebar = with_shell("toggle-sidebar", |shell| {
        shell.toggle_panel(layout::Panel::Navigation)
    });
    window.add_action(&with_shell("reset-layout", Shell::reset_layout));

    let refresh = gio::SimpleAction::new("refresh", None);
    {
        let state = Rc::clone(state);
        refresh.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned() {
                // 有表标签刷当前表，否则重建对象树（见 Workspace::refresh）。
                workspace.refresh();
            }
        });
    }

    let focus_search = gio::SimpleAction::new("focus-search", None);
    {
        let state = Rc::clone(state);
        focus_search.connect_activate(move |_, _| {
            if gtk::prelude::GtkWindowExt::focus(&state.window).is_some_and(|focus| {
                focus
                    .activate_action(crate::sql_editor::FIND_ACTION, None)
                    .is_ok()
            }) {
                return;
            }
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && workspace.shell.reveal_navigation()
            {
                workspace.tree.focus_search();
            }
        });
    }

    let focus_objects_filter = gio::SimpleAction::new("focus-objects-filter", None);
    {
        let state = Rc::clone(state);
        focus_objects_filter.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref() {
                workspace.tabs.focus_objects_filter();
            }
        });
    }

    let execute = gio::SimpleAction::new("execute", None);
    {
        let state = Rc::clone(state);
        execute.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(page) = workspace.tabs.sql_page()
            {
                page.execute();
            }
        });
    }

    let cancel = gio::SimpleAction::new("cancel", None);
    {
        let state = Rc::clone(state);
        cancel.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(page) = workspace.tabs.sql_page()
            {
                page.request_cancel();
            }
        });
    }

    let begin_txn = gio::SimpleAction::new("begin-txn", None);
    {
        let state = Rc::clone(state);
        begin_txn.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                data.begin_transaction();
            }
        });
    }

    let commit_txn = gio::SimpleAction::new("commit-txn", None);
    {
        let state = Rc::clone(state);
        commit_txn.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                data.commit_transaction();
            }
        });
    }

    let rollback_txn = gio::SimpleAction::new("rollback-txn", None);
    {
        let state = Rc::clone(state);
        rollback_txn.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                data.rollback_transaction();
            }
        });
    }

    let refresh_table = gio::SimpleAction::new("refresh-table", None);
    {
        let state = Rc::clone(state);
        refresh_table.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                // 与状态栏的刷新走同一条入口（含「有未提交更改时拒绝」的守卫）。
                data.perform_row_op(crate::data_page::RowOp::Refresh);
            }
        });
    }

    let add_row = gio::SimpleAction::new("add-row", None);
    {
        let state = Rc::clone(state);
        add_row.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                // 与状态栏行操作组 / 快捷键同一个入口（工具条上的按钮已在 v0.2.4 删除）。
                data.perform_row_op(crate::data_page::RowOp::Add);
            }
        });
    }

    let delete_row = gio::SimpleAction::new("delete-row", None);
    {
        let state = Rc::clone(state);
        delete_row.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && let Some(data) = workspace.tabs.data_page()
            {
                data.delete_selected_row();
            }
        });
    }

    let export_csv = gio::SimpleAction::new("export-csv", None);
    {
        let state = Rc::clone(state);
        export_csv.connect_activate(move |_, _| {
            if let Some(workspace) = state.workspace.borrow().as_ref().cloned()
                && !workspace.tabs.export_current()
            {
                eprintln!("[export] 当前标签没有可导出的结果页");
            }
        });
    }

    let open_log_directory = gio::SimpleAction::new("open-log-directory", None);
    {
        let state = Rc::downgrade(state);
        open_log_directory.connect_activate(move |_, _| {
            let state = state.clone();
            glib::MainContext::default().spawn_local(async move {
                let Some(active) = state.upgrade() else {
                    return;
                };
                let window = active.window.clone();
                drop(active);
                if let Err(message) = crate::logs::open_directory(&window).await
                    && let Some(state) = state.upgrade()
                {
                    show_message(&state, l10n::t("shell.logs.open_failed"), l10n::t(message));
                }
            });
        });
    }

    let about = gio::SimpleAction::new("about", None);
    {
        let state = Rc::clone(state);
        about.connect_activate(move |_, _| show_about(&state));
    }

    // ---- 界面密度档（#160，规范 §2.4） ------------------------------------
    // 三个 stateful 单选项：菜单里当前项打勾；不可用项禁用（打开菜单时按工作区刷新）。
    let tier_compact = gio::SimpleAction::new_stateful("tier-compact", None, &false.to_variant());
    let tier_comfortable =
        gio::SimpleAction::new_stateful("tier-comfortable", None, &false.to_variant());
    let tier_large = gio::SimpleAction::new_stateful("tier-large", None, &false.to_variant());
    for (action, tier) in [
        (&tier_compact, layout::Tier::Compact),
        (&tier_comfortable, layout::Tier::Comfortable),
        (&tier_large, layout::Tier::Large),
    ] {
        let state = Rc::clone(state);
        let window = window.clone();
        action.connect_activate(move |_, _| apply_tier_choice(&window, &state, tier));
    }
    let tier_up = gio::SimpleAction::new("tier-up", None);
    {
        let state = Rc::clone(state);
        let window = window.clone();
        tier_up.connect_activate(move |_, _| match layout::current_tier().up() {
            Some(target) => apply_tier_choice(&window, &state, target),
            None => eprintln!("[tier] 已经是最高档（large），Ctrl+Plus 忽略"),
        });
    }
    let tier_down = gio::SimpleAction::new("tier-down", None);
    {
        let state = Rc::clone(state);
        let window = window.clone();
        tier_down.connect_activate(move |_, _| match layout::current_tier().down() {
            Some(target) => apply_tier_choice(&window, &state, target),
            None => eprintln!("[tier] 已经是最低档（compact），Ctrl+minus 忽略"),
        });
    }
    let tier_reset = gio::SimpleAction::new("tier-reset", None);
    {
        let state = Rc::clone(state);
        let window = window.clone();
        tier_reset.connect_activate(move |_, _| {
            apply_tier_choice(&window, &state, layout::Tier::Compact);
        });
    }

    // ---- 深色模式（视图 → 深色模式） --------------------------------------
    // 三个 stateful 单选项：当前偏好打勾。生效只靠 `AdwStyleManager::set_color_scheme`
    // —— `theme::install` 已接 `dark` 通知，样式表会自己按新明暗重载，这里不再手动 reload。
    let theme_system = gio::SimpleAction::new_stateful("theme-system", None, &true.to_variant());
    let theme_light = gio::SimpleAction::new_stateful("theme-light", None, &false.to_variant());
    let theme_dark = gio::SimpleAction::new_stateful("theme-dark", None, &false.to_variant());
    for (action, scheme) in [
        (&theme_system, theme::Scheme::System),
        (&theme_light, theme::Scheme::Light),
        (&theme_dark, theme::Scheme::Dark),
    ] {
        let state = Rc::clone(state);
        action.connect_activate(move |_, _| apply_theme_choice(&state, scheme));
    }

    // ---- 语言（视图 → 语言，#199） ------------------------------------------
    // 三个 stateful 单选项：当前偏好打勾。与主题不同，生效要**重启**（ADR 0031
    // 决策 6，不做热切换），所以动作只弹确认框，不直接改运行时文案。
    let lang_system = gio::SimpleAction::new_stateful("lang-system", None, &true.to_variant());
    let lang_zh = gio::SimpleAction::new_stateful("lang-zh", None, &false.to_variant());
    let lang_en = gio::SimpleAction::new_stateful("lang-en", None, &false.to_variant());
    for (action, lang) in [
        (&lang_system, l10n::Lang::System),
        (&lang_zh, l10n::Lang::Zh),
        (&lang_en, l10n::Lang::En),
    ] {
        let state = Rc::clone(state);
        action.connect_activate(move |_, _| apply_lang_choice(&state, lang));
    }

    for action in [
        &new_connection,
        &new_tab,
        &clear_selection,
        &close_tab,
        &tab_next,
        &tab_prev,
        &toggle_sidebar,
        &focus_search,
        &focus_objects_filter,
        &refresh,
        &execute,
        &cancel,
        &begin_txn,
        &commit_txn,
        &rollback_txn,
        &refresh_table,
        &add_row,
        &delete_row,
        &export_csv,
        &about,
        &open_log_directory,
        &tier_compact,
        &tier_comfortable,
        &tier_large,
        &tier_up,
        &tier_down,
        &tier_reset,
        &theme_system,
        &theme_light,
        &theme_dark,
        &lang_system,
        &lang_zh,
        &lang_en,
    ] {
        window.add_action(action);
    }

    let (open_sql_file, run_sql_file) = sql_files::install(state);
    let actions = Rc::new(WindowActions {
        open_sql_file,
        run_sql_file,
        new_connection,
        new_tab,
        close_tab,
        refresh,
        execute,
        cancel,
        begin_txn,
        commit_txn,
        rollback_txn,
        refresh_table,
        add_row,
        delete_row,
        export_csv,
        tier_compact,
        tier_comfortable,
        tier_large,
        tier_up,
        tier_down,
        tier_reset,
        theme_system,
        theme_light,
        theme_dark,
        lang_system,
        lang_zh,
        lang_en,
        backend_ready: Cell::new(false),
    });
    actions.set_backend_ready(false);
    actions.set_workspace_ready(false);
    refresh_tier_actions(window, state, &actions);
    refresh_theme_actions(&actions);
    refresh_lang_actions(&actions);
    actions
}

/// 按「当前工作区 + 当前档位」刷新三个单选项的勾选、可用性与条目文字（§2.2）。
///
/// 不可用项 `set_enabled(false)`（菜单里灰掉）。GMenu 没有逐项 tooltip，缺多少只能写进
/// 条目文字（「大（150%），放不下」），完整原因进日志。
fn refresh_tier_actions(
    window: &adw::ApplicationWindow,
    state: &Rc<UiState>,
    actions: &WindowActions,
) {
    let current = layout::current_tier();
    let work = crate::window_size::current_work(window);
    let available =
        |tier: layout::Tier| work.is_none_or(|work| crate::window_size::available(tier, work));
    for (action, tier) in [
        (&actions.tier_compact, layout::Tier::Compact),
        (&actions.tier_comfortable, layout::Tier::Comfortable),
        (&actions.tier_large, layout::Tier::Large),
    ] {
        action.set_enabled(available(tier));
        action.set_state(&(tier == current).to_variant());
    }
    actions
        .tier_up
        .set_enabled(current.up().is_some_and(available));
    actions
        .tier_down
        .set_enabled(current.down().is_some_and(available));
    actions
        .tier_reset
        .set_enabled(current != layout::Tier::Compact);
    // 条目文字：目标档放不下时在文字里说明（勾选态由 state 决定，不在这里改）。
    fill_density_section(&state.menu_items.density_section, work);
}

/// 深色模式三档的勾选：只读当前偏好，不碰窗口（与主题无关的后端状态也不参与）。
fn refresh_theme_actions(actions: &WindowActions) {
    let current = theme::scheme();
    for (action, preference) in [
        (&actions.theme_system, theme::Scheme::System),
        (&actions.theme_light, theme::Scheme::Light),
        (&actions.theme_dark, theme::Scheme::Dark),
    ] {
        action.set_state(&(preference == current).to_variant());
    }
}

/// 深色模式动作的唯一落点：设偏好 → 落盘 → 刷新勾选。
///
/// 样式重载由 `AdwStyleManager` 的 `dark` 通知完成（`theme::install` 已接），这里不再
/// 手动重载四套样式表。
fn apply_theme_choice(state: &Rc<UiState>, target: theme::Scheme) {
    theme::set_scheme(target);
    if let Err(error) = crate::window_state::remember_theme(target.id()) {
        eprintln!("[theme] 偏好未能记入 window.json：{error}");
    }
    if let Some(actions) = state.actions.borrow().as_ref() {
        refresh_theme_actions(actions);
    }
}

/// 语言三档的勾选：只读当前偏好（三档原样，不折叠「跟随系统」）。
fn refresh_lang_actions(actions: &WindowActions) {
    let current = l10n::preference();
    for (action, lang) in [
        (&actions.lang_system, l10n::Lang::System),
        (&actions.lang_zh, l10n::Lang::Zh),
        (&actions.lang_en, l10n::Lang::En),
    ] {
        action.set_state(&(lang == current).to_variant());
    }
}

/// 语言动作的唯一落点（ADR 0031 决策 6：**重启生效**，不做热切换）。
///
/// 生效语言不变时（例如「跟随系统」在中文系统上改点「简体中文」）直接更新勾选并
/// 持久化，不打扰用户；会变时弹「切换语言需要重启」——「稍后」只回滚勾选、不落盘，
/// 「重启」见 [`restart_in_new_process`]。
fn apply_lang_choice(state: &Rc<UiState>, target: l10n::Lang) {
    if target.effective() == l10n::current() {
        l10n::set_current(target);
        if let Err(error) = crate::window_state::remember_language(target.id()) {
            eprintln!("[l10n] 偏好未能记入 window.json：{error}");
        }
        if let Some(actions) = state.actions.borrow().as_ref() {
            refresh_lang_actions(actions);
        }
        return;
    }
    show_lang_restart_dialog(state, target);
}

/// 换语言确认框。写法与破坏性样式照 `show_backend_failure_dialog`（ui.rs 内既有
/// 恢复对话框）：默认 / 关闭 response 是「稍后」，「重启」是破坏性档。
fn show_lang_restart_dialog(state: &Rc<UiState>, target: l10n::Lang) {
    let dialog = adw::AlertDialog::new(
        Some(l10n::t("shell.dialog_lang_restart_title")),
        Some(l10n::t("shell.dialog_lang_restart_body")),
    );
    dialog.add_response("later", l10n::t("shell.dialog_lang_restart_btn_later"));
    dialog.add_response("restart", l10n::t("shell.dialog_lang_restart_btn_restart"));
    dialog.set_response_appearance("restart", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("later"));
    dialog.set_close_response("later");
    let state_for_dialog = Rc::clone(state);
    dialog.connect_response(None, move |_, response| {
        if response == "restart" {
            state_for_dialog.restart_language.set(Some(target));
            let window = state_for_dialog.window.clone();
            glib::idle_add_local_once(move || window.close());
        } else if let Some(actions) = state_for_dialog.actions.borrow().as_ref() {
            // 「稍后」：不持久化，把勾选回滚到当前生效偏好。
            refresh_lang_actions(actions);
        }
    });
    dialog.present(Some(&state.window));
}

/// 「重启」一键生效：先落盘新偏好 → `/proc/self/exe` 起新进程（携带当前命令行，
/// 剔除取证开关与 `--lang`）→ 本窗口走既有 `close_request` 清理后应用退出。
///
/// 不复用 [`restart_software`]：那条「后端失效」路径只做会话复位 + 原地重握手，
/// 不重建菜单等外壳 UI，换语言看不到效果。也不能直接串行「起新 → 退旧」：
/// 单实例转发（main.rs 的 application-id 注释）会让新进程在旧实例释放 D-Bus 名字
/// 之前注册失败、以 0 退出，所以带 `SQARVO_RESTART_WAIT_PID` 让新进程等旧进程
/// 消失再启动（等待逻辑在 main.rs）。
fn restart_in_new_process(state: &Rc<UiState>, target: l10n::Lang) -> bool {
    eprintln!(
        "[l10n] 用户确认换语言重启：{}（{}）",
        target.label(),
        target.id()
    );
    let exe = match std::fs::read_link("/proc/self/exe") {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[l10n] 无法定位自身可执行文件，放弃自动重启：{error}");
            return false;
        }
    };
    let mut argv: Vec<std::ffi::OsString> = vec![exe.into_os_string()];
    argv.extend(
        restart_carry_args(std::env::args().skip(1))
            .into_iter()
            .map(std::ffi::OsString::from),
    );
    // `NONE` + 立即放手：spawn 返回的 `Subprocess` 句柄不保存——glib 只在应用退出
    // 时清杀「仍被引用」的子进程，放弃句柄即弃养，新进程才能活过本进程的退出。
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.setenv(
        "SQARVO_RESTART_WAIT_PID",
        std::process::id().to_string(),
        true,
    );
    let argv_refs: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsString::as_os_str).collect();
    match launcher.spawn(&argv_refs) {
        Ok(_) => {
            l10n::set_current(target);
            if let Err(error) = crate::window_state::remember_language(target.id()) {
                eprintln!("[l10n] 偏好未能记入 window.json：{error}");
            }
            if let Some(actions) = state.actions.borrow().as_ref() {
                refresh_lang_actions(actions);
            }
            true
        }
        Err(error) => {
            eprintln!("[l10n] 重启失败：{error}；新窗口不会打开，请手动重启 Sqarvo");
            if let Some(actions) = state.actions.borrow().as_ref() {
                refresh_lang_actions(actions);
            }
            false
        }
    }
}

/// 重启要携带的命令行参数：剔除全部 `--qa*` / `--screenshot*` 取证开关与 `--lang`
/// （重启出来的是普通产品实例，取证口径不跨重启延续；ADR 0031 决策 7 的钉选只在
/// 当次进程有意义）。其余参数（如 `--theme` / `--tier`）按「携带当前命令行参数」
/// 原样保留。
///
/// 分离式取值（`--qa-export /tmp/a.csv`）连值一起丢：约定「下一个参数不以 `-`
/// 开头就是上一个的取值」——现有取证开关的取值没有以 `-` 开头的合法形态。
fn restart_carry_args(args: impl Iterator<Item = String>) -> Vec<String> {
    const DROP_PREFIXES: [&str; 3] = ["--qa", "--screenshot", "--lang"];
    let args: Vec<String> = args.collect();
    let mut out = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if DROP_PREFIXES.iter().any(|prefix| arg.starts_with(prefix)) {
            index += 1;
            if index < args.len() && !args[index].starts_with('-') {
                index += 1;
            }
            continue;
        }
        out.push(arg.clone());
        index += 1;
    }
    out
}

/// 密度档动作的唯一落点：走 [`crate::density::switch`]，然后刷新勾选 / 可用性。
fn apply_tier_choice(window: &adw::ApplicationWindow, state: &Rc<UiState>, target: layout::Tier) {
    let (shell, tabs) = {
        let workspace = state.workspace.borrow();
        if let Some(workspace) = workspace.as_ref() {
            (
                Some(Rc::clone(&workspace.shell)),
                Some(Rc::clone(&workspace.tabs)),
            )
        } else {
            (None, None)
        }
    };
    match crate::density::switch(window, shell.as_ref(), tabs.as_ref(), target) {
        Ok(()) => {
            if let Some(actions) = state.actions.borrow().as_ref() {
                refresh_tier_actions(window, state, actions);
            }
        }
        Err(reason) => eprintln!("[tier] 未切换：{reason}"),
    }
}

/// 后端诊断行（不含密码、凭据引用与 token）。
///
/// 纯函数：对话框与 QA 断言共用同一份文案，避免「界面改了、断言还在读旧字段」。
fn backend_diagnostic_lines(info: &BackendInfo) -> Vec<String> {
    let mut lines = vec![
        l10n::tf(
            "dialogs.about_backend_version",
            &[
                ("service_version", info.service_version.clone()),
                ("protocol_version", info.protocol_version.clone()),
                ("build_profile", info.build_profile.clone()),
            ],
        ),
        l10n::tf(
            "dialogs.about_transport",
            &[("transport", info.transport.clone())],
        ),
        l10n::tf(
            "dialogs.about_backend_process",
            &[
                ("backend_pid", info.backend_pid.to_string()),
                (
                    "flag",
                    l10n::t(if info.started_by_frontend {
                        "dialogs.about_yes"
                    } else {
                        "dialogs.about_no"
                    })
                    .to_owned(),
                ),
            ],
        ),
        l10n::tf(
            "dialogs.about_endpoint_file",
            &[("path", info.endpoint_path.clone())],
        ),
    ];
    if info.version_mismatch {
        // 不一致必须展示，不能静默：可能连到了旧版本后端或读到了过期端点。
        lines.push(l10n::tf(
            "dialogs.about_version_mismatch",
            &[
                ("endpoint_version", info.endpoint_service_version.clone()),
                ("service_version", info.service_version.clone()),
            ],
        ));
    }
    if info.drivers.is_empty() {
        lines.push(l10n::t("dialogs.about_drivers_none").to_owned());
    } else {
        lines.push(l10n::tf(
            "dialogs.about_drivers",
            &[(
                "drivers",
                info.drivers
                    .iter()
                    .map(|(name, id)| format!("{name}（{id}）"))
                    .collect::<Vec<_>>()
                    .join("、"),
            )],
        ));
    }
    lines
}

/// 「帮助 → 关于 Squarvo」：应用信息 + 后端诊断（#139）。
///
/// 端点路径原本常驻主界面底部（workspace-model §5 要求迁走）。这里给出同一份信息，
/// 但按需打开、只在本机显示，且**不含**密码、凭据引用与 token。
/// 使用自绘 `AdwDialog`（而不是 `AdwAboutDialog`）是为了把诊断字段放进同一页、
/// 让 QA 能在无人值守时读到真实控件文本。
fn show_about(state: &Rc<UiState>) {
    if let Some(dialog) = state.about.borrow().as_ref() {
        dialog.present(Some(&state.window));
        return;
    }

    let content = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Md));
    content.set_margin_top(gap(Gap::Page));
    content.set_margin_bottom(gap(Gap::Page));
    content.set_margin_start(gap(Gap::Page));
    content.set_margin_end(gap(Gap::Page));

    let name = gtk::Label::new(Some("Sqarvo"));
    name.set_xalign(0.0);
    name.add_css_class("title-1");
    let version = gtk::Label::new(Some(&l10n::tf(
        "dialogs.about_version",
        &[("version", crate::BUILD_VERSION.to_owned())],
    )));
    version.set_xalign(0.0);
    version.add_css_class("dim-label");
    let comments = gtk::Label::new(Some(l10n::t("dialogs.about_comments")));
    comments.set_xalign(0.0);
    comments.set_wrap(true);
    content.append(&name);
    content.append(&version);
    content.append(&comments);

    let heading = gtk::Label::new(Some(l10n::t("dialogs.about_diag_heading")));
    heading.set_xalign(0.0);
    heading.set_margin_top(gap(Gap::Lg));
    heading.add_css_class("sqarvo-heading");
    heading.add_css_class("caption");
    content.append(&heading);

    let mut lines = Vec::new();
    match state.backend.borrow().as_ref() {
        Some(info) => lines.extend(backend_diagnostic_lines(info)),
        None => {
            lines.push(l10n::tf(
                "dialogs.about_endpoint_file",
                &[("path", state.endpoint_path.display().to_string())],
            ));
            lines.push(l10n::t("dialogs.about_handshake_pending").to_owned());
        }
    }
    if let Some(connected) = state.connection_name.borrow().as_ref() {
        lines.push(l10n::tf(
            "dialogs.about_connection",
            &[("connected", connected.clone())],
        ));
    }
    if let Some(workspace) = state.workspace.borrow().as_ref() {
        if let Some(session_id) = workspace.session_id.borrow().as_deref() {
            lines.push(l10n::tf(
                "dialogs.about_initial_session",
                &[("session_id", short_id(session_id))],
            ));
        }
        let tabs = workspace.tabs.session_lines();
        lines.push(l10n::tf_n(
            "dialogs.about_tab_sessions",
            i64::try_from(tabs.len()).unwrap_or(0),
            &[("n", tabs.len().to_string())],
        ));
        for line in tabs {
            lines.push(format!("  {line}"));
        }
    }
    for line in &lines {
        let label = gtk::Label::new(Some(line));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_selectable(true);
        // 长路径逐字折行：不让对话框被一个没有空格的字符串顶宽。
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.add_css_class("caption");
        label.set_hexpand(true);
        content.append(&label);
    }

    let note = gtk::Label::new(Some(l10n::t("dialogs.about_note")));
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.set_margin_top(gap(Gap::Lg));
    note.add_css_class("dim-label");
    note.add_css_class("caption");
    content.append(&note);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&content)
        .build();

    let dialog = adw::Dialog::builder()
        .title(l10n::t("dialogs.about_title"))
        .content_width(620)
        .content_height(520)
        .build();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&adw::HeaderBar::new());
    toolbar_view.set_content(Some(&scroll));
    dialog.set_child(Some(&toolbar_view));
    {
        let weak = Rc::downgrade(state);
        dialog.connect_closed(move |_| {
            if let Some(state) = weak.upgrade() {
                state.about.borrow_mut().take();
            }
        });
    }
    state.about.replace(Some(dialog.clone()));
    dialog.present(Some(&state.window));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::worker::Command;

    fn save_reply_test_state(
        endpoint_path: std::path::PathBuf,
    ) -> (Rc<UiState>, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id(format!("com.sqarvo.Test.x{}", Uuid::new_v4().simple()))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = adw::ApplicationWindow::new(&app);
        let (registry, _) = ConnectionRegistry::load(endpoint_path.clone()).unwrap();
        let (worker, commands) = WorkerHandle::test_commands();
        let state = Rc::new(UiState {
            sqlite_open: Default::default(),
            window: window.clone(),
            slot: gtk::Box::new(gtk::Orientation::Vertical, 0),
            title: adw::WindowTitle::new("", ""),
            worker: RefCell::new(Some(worker)),
            dialog: RefCell::new(None),
            connection_tests: Rc::default(),
            connection_saves: RefCell::default(),
            inspector_pin: Rc::default(),
            drivers: RefCell::new(vec![crate::backend::client::DriverSummary {
                driver_id: "sqlite".into(),
                display_name: "SQLite".into(),
                version: String::new(),
                capabilities: Vec::new(),
            }]),
            backend_ready: Cell::new(true),
            header: adw::HeaderBar::new(),
            menu: RefCell::new(None),
            workspace: RefCell::new(None),
            about: RefCell::new(None),
            endpoint_path,
            backend: RefCell::new(None),
            connection_name: RefCell::new(None),
            actions: RefCell::new(None),
            menu_items: build_main_menu(),
            mcp_access: crate::mcp_access::McpAccess::new(&window),
            toolbar: RefCell::new(Some(Toolbar::new(Rc::new(|| {}), Rc::new(|_, _| {})))),
            toolbar_refresh_scheduled: Cell::new(false),
            registry: RefCell::new(Some(registry)),
            connect_count: Cell::new(0),
            restart_language: Cell::new(None),
            close_prompt_open: Cell::new(false),
            sql_file_busy: Cell::new(false),
        });
        state.window.present();
        (state, commands)
    }

    fn save_reply_profile(name: &str) -> crate::config::SavedConnection {
        crate::config::SavedConnection {
            profile_id: Uuid::new_v4().to_string(),
            revision: 1,
            name: name.into(),
            driver: "sqlite".into(),
            file_path: ":memory:".into(),
            ..Default::default()
        }
    }

    fn current_connection_dialog(state: &UiState) -> Rc<ConnectionDialog> {
        state.dialog.borrow().as_ref().unwrap().clone()
    }

    fn click_save(dialog: &ConnectionDialog) {
        dialog
            .widget()
            .default_widget()
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
    }

    fn fill_new_sqlite_dialog(dialog: &ConnectionDialog) {
        dialog
            .apply_profile(
                &serde_json::from_value(serde_json::json!({
                    "driver": "sqlite",
                    "path": ":memory:"
                }))
                .unwrap(),
            )
            .unwrap();
    }

    fn assert_tab_rebind(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
        expected_tab: &str,
        expected_profile: &str,
    ) {
        let Command::OpenTabSession {
            tab_id, profile_id, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected credential save to rebind its tab");
        };
        assert_eq!(tab_id, expected_tab);
        assert_eq!(profile_id, expected_profile);
    }

    /// 注册表组件 dialogs.connection.actions.save、dialogs.connection.actions.cancel。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn save_reply_closes_only_the_edit_that_submitted_it() {
        gtk::test_synced(|| {
            let fixture = tempfile::tempdir().unwrap();
            let (state, mut commands) = save_reply_test_state(fixture.path().join("endpoint.json"));
            let registry = state.registry.borrow().as_ref().unwrap().clone();
            let mut first_profile = save_reply_profile("first");
            let mut second_profile = save_reply_profile("second");
            registry.replace_profiles(vec![first_profile.clone(), second_profile.clone()]);

            let workspace = Workspace::new(&state, layout::PanelLayout::default());
            state.window.set_content(Some(workspace.widget()));
            state.workspace.replace(Some(Rc::clone(&workspace)));
            workspace.tabs.set_backend_ready(true);
            let first_tab = workspace
                .tabs
                .new_query_tab_for_target(TargetState::None)
                .unwrap();
            let second_tab = workspace
                .tabs
                .new_query_tab_for_target(TargetState::None)
                .unwrap();

            prompt_for_binding_credentials(
                &state,
                &first_tab,
                &first_profile.profile_id,
                "fixture",
            );
            let first = current_connection_dialog(&state);
            click_save(&first);
            let Command::SaveOnly { request, draft } = commands.try_recv().unwrap() else {
                panic!("expected SaveOnly");
            };
            assert_eq!(
                draft.existing_profile.as_ref().unwrap().profile_id,
                first_profile.profile_id
            );
            assert!(!first.widget().can_close());

            prompt_for_saved_credentials(&state, &second_profile.profile_id, "fixture", None);
            let second = current_connection_dialog(&state);
            assert!(!Rc::ptr_eq(&first, &second));
            second.close();

            prompt_for_binding_credentials(
                &state,
                &second_tab,
                &second_profile.profile_id,
                "fixture",
            );
            let second = current_connection_dialog(&state);
            click_save(&second);
            let Command::SaveOnly {
                request: second_request,
                draft,
            } = commands.try_recv().unwrap()
            else {
                panic!("expected second SaveOnly");
            };
            assert_eq!(
                draft.existing_profile.as_ref().unwrap().profile_id,
                second_profile.profile_id
            );
            let second_status = second.observed_status();

            first_profile.revision += 1;
            finish_connection_save(&state, request, Ok(first_profile.clone()));
            assert_eq!(
                registry.saved(&first_profile.profile_id).unwrap().revision,
                2
            );
            assert!(!first.is_open(), "the edit that saved must close");
            assert!(second.is_open(), "the credential prompt must remain open");
            assert_eq!(second.observed_status(), second_status);
            assert!(!second.widget().can_close());
            assert_tab_rebind(&mut commands, &first_tab, &first_profile.profile_id);

            second_profile.revision += 1;
            finish_connection_save(&state, second_request, Ok(second_profile.clone()));
            assert!(!second.is_open());
            assert_tab_rebind(&mut commands, &second_tab, &second_profile.profile_id);
            assert!(state.connection_saves.borrow().is_empty());
            state.workspace.take();
            state.window.close();
        });
    }

    /// 注册表组件 dialogs.connection.actions.save、dialogs.connection.actions.cancel。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn save_reply_unlocks_only_the_new_dialog_that_submitted_it() {
        gtk::test_synced(|| {
            let fixture = tempfile::tempdir().unwrap();
            let (state, mut commands) = save_reply_test_state(fixture.path().join("endpoint.json"));
            let registry = state.registry.borrow().as_ref().unwrap().clone();
            let second_profile = save_reply_profile("second");
            registry.replace_profiles(vec![second_profile.clone()]);

            open_connection_dialog(&state);
            let first = current_connection_dialog(&state);
            fill_new_sqlite_dialog(&first);
            click_save(&first);
            let Command::SaveAndConnect { request, draft } = commands.try_recv().unwrap() else {
                panic!("expected SaveAndConnect");
            };
            assert!(!first.widget().can_close());

            prompt_for_saved_credentials(&state, &second_profile.profile_id, "fixture", None);
            let second = current_connection_dialog(&state);
            let second_status = second.observed_status();

            finish_save_and_connect(
                &state,
                request,
                draft.name,
                Err(ConnectionFailure::backend_unavailable()),
            );
            assert!(
                first.widget().can_close(),
                "the new dialog must unlock on failure"
            );
            assert!(first.observed_status().contains("backend.unavailable"));
            assert_eq!(second.observed_status(), second_status);
            second.close();
            first.close();
            state.window.close();
        });
    }

    /// 注册表组件 dialogs.connection.actions.save、dialogs.connection.actions.cancel。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn save_reply_late_success_and_closed_worker_leave_the_current_dialog_usable() {
        gtk::test_synced(|| {
            let fixture = tempfile::tempdir().unwrap();
            let (state, mut commands) = save_reply_test_state(fixture.path().join("endpoint.json"));
            let registry = state.registry.borrow().as_ref().unwrap().clone();
            let saved = save_reply_profile("saved elsewhere");
            let existing = save_reply_profile("editing now");
            registry.replace_profiles(vec![existing.clone()]);

            open_connection_dialog(&state);
            let original = current_connection_dialog(&state);
            fill_new_sqlite_dialog(&original);
            click_save(&original);
            let Command::SaveAndConnect { request, draft } = commands.try_recv().unwrap() else {
                panic!("expected SaveAndConnect");
            };
            original.force_close();

            open_connection_dialog_for(&state, Some(&existing.profile_id), None);
            let current = current_connection_dialog(&state);
            click_save(&current);
            let Command::SaveOnly {
                request: current_request,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("expected SaveOnly");
            };
            let status = current.observed_status();
            finish_save_and_connect(
                &state,
                request,
                draft.name.clone(),
                Ok(ConnectOutcome {
                    credential_ref: String::new(),
                    connection_id: "synthetic-connection".into(),
                    session_id: "synthetic-session".into(),
                    driver_id: "sqlite".into(),
                    server_version: String::new(),
                    latency_millis: 0,
                    sessions: Vec::new(),
                    capabilities: Vec::new(),
                    saved_profile: Some(saved.clone()),
                }),
            );
            assert!(!original.is_open());
            assert!(current.is_open());
            assert!(!current.widget().can_close());
            assert_eq!(current.observed_status(), status);
            assert!(registry.saved(&saved.profile_id).is_some());
            assert_eq!(
                registry.data_session().as_deref(),
                Some("synthetic-session")
            );
            assert_eq!(
                state.connection_name.borrow().as_deref(),
                Some(draft.name.as_str())
            );

            finish_connection_save(
                &state,
                current_request,
                Err(ConnectionFailure::backend_unavailable()),
            );
            assert!(current.widget().can_close());
            drop(commands);
            click_save(&current);
            assert!(current.widget().can_close());
            assert!(current.widget().default_widget().unwrap().is_sensitive());
            assert!(current.observed_status().contains("backend.unavailable"));
            current.close();

            open_connection_dialog(&state);
            let fresh = current_connection_dialog(&state);
            fill_new_sqlite_dialog(&fresh);
            click_save(&fresh);
            assert!(fresh.widget().can_close());
            assert!(fresh.widget().default_widget().unwrap().is_sensitive());
            assert!(fresh.observed_status().contains("backend.unavailable"));
            assert!(state.connection_saves.borrow().is_empty());
            fresh.close();
            state.window.close();
        });
    }

    /// 注册表组件 dialogs.connection.actions.test、dialogs.connection.status。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn test_reply_reaches_its_open_dialog_after_the_slot_is_replaced() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let build_dialog = || {
                let dialog = ConnectionDialog::build(&[crate::backend::client::DriverSummary {
                    driver_id: "sqlite".to_owned(),
                    display_name: "SQLite".to_owned(),
                    version: String::new(),
                    capabilities: Vec::new(),
                }]);
                dialog
                    .apply_saved(&crate::config::SavedConnection {
                        driver: "sqlite".to_owned(),
                        file_path: ":memory:".to_owned(),
                        ..Default::default()
                    })
                    .unwrap();
                dialog
            };
            let replies = Rc::new(ConnectionTestReplies::default());
            let first_window = adw::Window::new();
            first_window.present();
            let first = build_dialog();
            replies.watch_close(&first);
            first.set_test_handler(Rc::new(|_| {}));
            first.present(&first_window);
            first.submit_test();
            let request = first.pending_test().unwrap();
            replies.track(request, &first);
            let first_weak = Rc::downgrade(&first);
            let slot = RefCell::new(Some(first));

            let second_window = adw::Window::new();
            second_window.present();
            let second = build_dialog();
            second.set_save_handler(Rc::new(|_| {}));
            second.present(&second_window);
            slot.replace(Some(Rc::clone(&second)));
            second.submit_save();
            let second_save = second.widget().default_widget().unwrap();
            let saving = l10n::t("startup.desc_saving");
            assert!(!second_save.is_sensitive());
            assert_eq!(second.observed_status(), saving);

            // 此前当前槽位已放弃原实例，只有在途表能让它继续存活。
            let first = first_weak.upgrade().unwrap();
            assert!(first.is_open());
            let first_save = first.widget().default_widget().unwrap();
            assert!(!first_save.is_sensitive());
            replies.dispatch(request, Err(ConnectionFailure::backend_unavailable()));
            assert!(first_save.is_sensitive());
            assert!(first.observed_status().contains("backend.unavailable"));
            assert!(replies.0.borrow().is_empty());
            assert!(!second_save.is_sensitive());
            assert_eq!(second.observed_status(), saving);

            first.submit_test();
            let closed_request = first.pending_test().unwrap();
            replies.track(closed_request, &first);
            first.close();
            assert!(replies.0.borrow().is_empty());
            drop(first);
            assert!(first_weak.upgrade().is_none());
            replies.dispatch(
                closed_request,
                Err(ConnectionFailure::backend_unavailable()),
            );
            assert!(!second_save.is_sensitive());
            assert_eq!(second.observed_status(), saving);
            second.close();
            first_window.close();
            second_window.close();
        });
    }

    #[test]
    fn toolbar_scope_uses_exact_profile_catalog_and_schema() {
        let live = ObjectRef {
            name: "main".into(),
            kind: ObjectKind::Catalog as i32,
            ..Default::default()
        };
        let nav = ObjectRef {
            catalog: "main".into(),
            session_id: "browse-session".into(),
            ..live.clone()
        };
        let active = ActionTarget::new("profile-a", Some(&live));
        assert!(same_toolbar_scope(
            &active,
            &ActionTarget::new("profile-a", Some(&nav)),
        ));
        for target in [
            ActionTarget::new("profile-b", Some(&nav)),
            ActionTarget::new("profile-a", None),
            ActionTarget::new(
                "profile-a",
                Some(&ObjectRef {
                    catalog: "other".into(),
                    name: "other".into(),
                    ..nav
                }),
            ),
        ] {
            assert!(!same_toolbar_scope(&active, &target));
        }
        let schema = ObjectRef {
            schema: "public".into(),
            name: "public".into(),
            catalog: "main".into(),
            kind: ObjectKind::Schema as i32,
            ..Default::default()
        };
        let active_schema = ActionTarget::new("profile-a", Some(&schema));
        let schema_name_only = ObjectRef {
            schema: String::new(),
            ..schema.clone()
        };
        assert!(same_toolbar_scope(
            &active_schema,
            &ActionTarget::new("profile-a", Some(&schema_name_only)),
        ));
        let missing_scope_name = ObjectRef {
            name: String::new(),
            ..schema.clone()
        };
        let other_catalog = ObjectRef {
            catalog: "other".into(),
            ..schema.clone()
        };
        let other_schema = ObjectRef {
            schema: "private".into(),
            name: "private".into(),
            ..schema
        };
        assert!(!same_toolbar_scope(&active, &active_schema));
        for scope in [&missing_scope_name, &other_catalog, &other_schema] {
            assert!(!same_toolbar_scope(
                &active_schema,
                &ActionTarget::new("profile-a", Some(scope)),
            ));
        }
    }

    #[test]
    fn system_title_appends_the_brand_once() {
        assert_eq!(system_window_title("Sqarvo"), "Sqarvo");
        assert_eq!(system_window_title("查询 1"), "查询 1 — Sqarvo");
        assert_eq!(
            system_window_title("orders @ test — Sqarvo"),
            "orders @ test — Sqarvo"
        );
    }

    fn backend_info() -> BackendInfo {
        BackendInfo {
            service_version: "0.2.3".to_owned(),
            protocol_version: "1.0".to_owned(),
            build_profile: "debug".to_owned(),
            transport: "unix:/run/user/1000/sqarvo/backend.sock".to_owned(),
            backend_pid: 4242,
            started_by_frontend: true,
            endpoint_path: "/run/user/1000/sqarvo/backend-endpoint.json".to_owned(),
            endpoint_service_version: "0.2.3".to_owned(),
            version_mismatch: false,
            drivers: vec![
                ("MariaDB".to_owned(), "mariadb".to_owned()),
                ("SQLite".to_owned(), "sqlite".to_owned()),
            ],
        }
    }

    #[test]
    fn backend_diagnostics_keep_every_field() {
        let lines = backend_diagnostic_lines(&backend_info()).join("\n");
        for needle in [
            "后端版本：0.2.3（协议 1.0，debug 构建）",
            "传输方式：unix:/run/user/1000/sqarvo/backend.sock",
            "后端进程：PID 4242（由前端启动：是）",
            "端点文件：/run/user/1000/sqarvo/backend-endpoint.json",
            "已注册驱动：MariaDB（mariadb）、SQLite（sqlite）",
        ] {
            assert!(lines.contains(needle), "诊断缺少「{needle}」：{lines}");
        }
    }

    #[test]
    fn backend_diagnostics_report_mismatch_and_empty_drivers() {
        let mut info = backend_info();
        info.version_mismatch = true;
        info.endpoint_service_version = "0.2.2".to_owned();
        info.drivers.clear();
        let lines = backend_diagnostic_lines(&info).join("\n");
        assert!(lines.contains("端点记录的后端版本 0.2.2 与 GetVersion 返回的 0.2.3 不一致"));
        assert!(lines.contains("已注册驱动：（后端未返回任何驱动）"));
    }

    fn node(name: &str, kind: ObjectKind, catalog: &str) -> NodeView {
        NodeView {
            reference: ObjectRef {
                session_id: "sess-1".to_owned(),
                catalog: catalog.to_owned(),
                schema: String::new(),
                name: name.to_owned(),
                kind: kind as i32,
            },
            display_name: name.to_owned(),
            kind,
            has_children: true,
            comment: String::new(),
            list_metadata: None,
        }
    }

    #[test]
    fn pin_identity_keys_the_tab_target_and_survives_row_growth() {
        use crate::tabs::TabPin;
        let entry = TableEntry {
            reference: node("orders", ObjectKind::Table, "shop").reference,
            display_name: "orders".to_owned(),
            kind: ObjectKind::Table,
        };
        let table = pin_identity(
            "tab-t1",
            &TabPin::Table {
                entry: Some(entry.clone()),
            },
            None,
            None,
        );
        assert_eq!(table.tab, "tab-t1");
        assert_eq!(
            table.target,
            InspectorPinTarget::Table(Some(entry.reference.clone()))
        );
        // 换标签 → 键必须不同（面板内容跟着页面走）。
        assert_ne!(
            table,
            pin_identity(
                "tab-t2",
                &TabPin::Table {
                    entry: Some(entry.clone())
                },
                None,
                None,
            )
        );
        // 身份未定 / 已定 → 键不同：会话快照到达后要重新钉一次并渲染。
        assert_ne!(
            table,
            pin_identity("tab-t1", &TabPin::Table { entry: None }, None, None)
        );
        let query_pin =
            |connection: &str, session: &str, name: Option<&str>, browse: Option<&str>| {
                pin_identity(
                    "tab-q1",
                    &TabPin::QueryCatalog {
                        connection_key: connection.to_owned(),
                        query_session: Some(session.to_owned()),
                        kind: crate::backend::query::CatalogKind::Database,
                        name: name.map(str::to_owned),
                    },
                    None,
                    browse,
                )
            };
        let main = query_pin("a", "session", Some("main"), Some("browse-a"));
        assert_ne!(
            main,
            query_pin("b", "session", Some("main"), Some("browse-a"))
        );
        assert_ne!(
            main,
            query_pin("a", "new-session", Some("main"), Some("browse-a"))
        );
        assert_ne!(
            main,
            query_pin("a", "session", Some("temp"), Some("browse-a"))
        );
        assert_ne!(main, query_pin("a", "session", None, None));

        let disconnected = query_pin("a", "session", Some("main"), None);
        let reconnected = query_pin("a", "session", Some("main"), Some("browse-b"));
        assert_ne!(main, disconnected);
        assert_ne!(main, reconnected);
        assert!(main.same_catalog_binding(&disconnected));
        assert!(main.same_catalog_binding(&reconnected));
        assert!(!main.same_catalog_binding(&query_pin(
            "b",
            "session",
            Some("main"),
            Some("browse-b")
        )));
        assert!(!main.same_catalog_binding(&query_pin(
            "a",
            "new-session",
            Some("main"),
            Some("browse-b")
        )));
    }

    #[test]
    fn inspector_qualified_names_use_supported_driver_rules() {
        let mut reference = node("a.b`c", ObjectKind::Table, "shop").reference;
        assert_eq!(
            inspector_qualified_name(&reference, Some("sqlite")).as_deref(),
            Some(r#"shop."a.b`c""#)
        );
        assert_eq!(
            inspector_qualified_name(&reference, Some("mariadb")).as_deref(),
            Some("shop.`a.b``c`")
        );
        assert_eq!(inspector_qualified_name(&reference, None), None);
        reference.schema = "public".to_owned();
        assert_eq!(inspector_qualified_name(&reference, Some("sqlite")), None);
    }

    #[test]
    fn pin_identity_of_the_objects_page_is_the_tree_selection() {
        use crate::tabs::TabPin;
        let sel_a = TreeSelection::Object {
            node: Box::new(node("orders", ObjectKind::Table, "shop")),
            parent: None,
        };
        let sel_b = TreeSelection::Object {
            node: Box::new(node("notes", ObjectKind::Table, "shop")),
            parent: None,
        };
        let pin = TabPin::Tree;
        // 同一选中 → 同一键：重复的标签状态事件不重渲染、不重发请求。
        assert_eq!(
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, Some(&sel_a), None),
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, Some(&sel_a), None)
        );
        // 选中换行 → 键变化；选中从有到无同样变化。
        assert_ne!(
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, Some(&sel_a), None),
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, Some(&sel_b), None)
        );
        assert_ne!(
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, Some(&sel_a), None),
            pin_identity(crate::tabs::OBJECTS_TAB_ID, &pin, None, None)
        );
    }

    #[test]
    fn objects_target_follows_the_selected_node_kind() {
        // 选中库 → 该库的表（页内不再有文案行，作用域只由列表内容表达）。
        let selection = TreeSelection::Object {
            node: Box::new(node("sqarvo_demo", ObjectKind::Catalog, "sqarvo_demo")),
            parent: None,
        };
        let ObjectsTarget::List(parent, kinds) = objects_target(&selection) else {
            panic!("库应给出列表作用域");
        };
        assert_eq!(parent.catalog, "sqarvo_demo");
        assert_eq!(kinds, vec![ObjectKind::Table]);

        // 选中视图 → 该库的视图（含物化视图）。
        let selection = TreeSelection::Object {
            node: Box::new(node("v_orders", ObjectKind::View, "sqarvo_demo")),
            parent: None,
        };
        let ObjectsTarget::List(_, kinds) = objects_target(&selection) else {
            panic!("视图应给出列表作用域");
        };
        assert_eq!(kinds, vec![ObjectKind::View, ObjectKind::MaterializedView]);

        // 选中表 / 列 / 索引 / 触发器 → 该表所在的库，列的是表。
        for kind in [ObjectKind::Table, ObjectKind::Column, ObjectKind::Index] {
            let selection = TreeSelection::Object {
                node: Box::new(node("orders", kind, "sqarvo_demo")),
                parent: None,
            };
            let ObjectsTarget::List(parent, kinds) = objects_target(&selection) else {
                panic!("对象应给出列表作用域");
            };
            // 合成的 catalog 引用：kind = Catalog、name = catalog（驱动按它解析库）。
            assert_eq!(parent.kind, ObjectKind::Catalog as i32);
            assert_eq!(parent.name, "sqarvo_demo");
            assert_eq!(kinds, vec![ObjectKind::Table]);
        }
    }

    #[test]
    fn objects_target_handles_group_rows_and_empty_selection() {
        let catalog = node("sqarvo_demo", ObjectKind::Catalog, "sqarvo_demo");
        let tables = TreeSelection::Group {
            group: KindGroup::Tables,
            parent: catalog.reference.clone(),
        };
        let ObjectsTarget::List(_, kinds) = objects_target(&tables) else {
            panic!("Tables 组应给出列表作用域");
        };
        assert_eq!(kinds, vec![ObjectKind::Table]);

        let views = TreeSelection::Group {
            group: KindGroup::Views,
            parent: catalog.reference.clone(),
        };
        let ObjectsTarget::List(_, kinds) = objects_target(&views) else {
            panic!("Views 组应给出列表作用域");
        };
        assert_eq!(kinds, vec![ObjectKind::View, ObjectKind::MaterializedView]);

        for (group, kind) in [
            (KindGroup::Functions, ObjectKind::Function),
            (KindGroup::Procedures, ObjectKind::Procedure),
            (KindGroup::Triggers, ObjectKind::Trigger),
        ] {
            let selection = TreeSelection::Group {
                group,
                parent: catalog.reference.clone(),
            };
            let ObjectsTarget::List(parent, kinds) = objects_target(&selection) else {
                panic!("{group:?} must resolve to its own list");
            };
            assert_eq!(parent, catalog.reference);
            assert_eq!(kinds, [kind]);
        }
        assert!(matches!(
            objects_target(&TreeSelection::Group {
                group: KindGroup::Queries,
                parent: catalog.reference.clone(),
            }),
            ObjectsTarget::Unavailable(KindShortcut::Queries)
        ));

        // 连接与占位行没有作用域：Objects 页回到空态。
        assert!(matches!(
            objects_target(&TreeSelection::None),
            ObjectsTarget::Empty
        ));
    }

    /// 菜单模型某一层的标签序列（子菜单不展开）。
    fn menu_labels(model: &gio::MenuModel) -> Vec<String> {
        use gtk::gio::prelude::*;
        (0..model.n_items())
            .filter_map(|index| model.item_attribute_value(index, "label", None))
            .filter_map(|value| value.str().map(str::to_owned))
            .collect()
    }

    /// 菜单模型某一层的动作名序列。
    fn menu_actions(model: &gio::MenuModel) -> Vec<String> {
        use gtk::gio::prelude::*;
        (0..model.n_items())
            .filter_map(|index| model.item_attribute_value(index, "action", None))
            .filter_map(|value| value.str().map(str::to_owned))
            .collect()
    }

    /// MCP 入口与文件、视图和帮助同级。
    #[test]
    fn mcp_management_has_a_top_level_menu_item() {
        let menu = build_main_menu();
        let model = menu.model.clone().upcast::<gio::MenuModel>();
        assert_eq!(
            menu_labels(&model),
            ["文件", "视图", "MCP", "帮助"].map(str::to_owned)
        );
        // 「表」整项不挂：唯一条目「导出 CSV」暂时隐藏（改动确认单 #1 / #198，
        // 注册表 shell.menu.export_csv 标 removed）；不留空子菜单。

        let view = submenu_model(&model, "视图").expect("视图子菜单");
        assert_eq!(
            menu_labels(&view),
            ["清除选择", "深色模式", "界面密度", "语言", "重置布局"].map(str::to_owned)
        );
        assert!(menu_actions(&view).contains(&"win.clear-selection".to_owned()));
        assert_eq!(
            menu_actions(&model),
            ["win.mcp-management"].map(str::to_owned)
        );

        let theme_section = submenu_model(&view, "深色模式").expect("深色模式子菜单");
        assert_eq!(
            menu_labels(&theme_section),
            ["跟随系统", "浅色", "深色"].map(str::to_owned)
        );
        assert_eq!(
            menu_actions(&theme_section),
            ["win.theme-system", "win.theme-light", "win.theme-dark"].map(str::to_owned)
        );

        let help = submenu_model(&model, "帮助").expect("帮助子菜单");
        assert_eq!(
            menu_labels(&help),
            ["打开日志目录", "关于 Squarvo"].map(str::to_owned)
        );
        assert_eq!(
            menu_actions(&help),
            ["win.open-log-directory", "win.about"].map(str::to_owned)
        );

        let density = submenu_model(&view, "界面密度").expect("界面密度子菜单");
        assert_eq!(
            menu_actions(&density),
            ["win.tier-compact", "win.tier-comfortable", "win.tier-large"].map(str::to_owned)
        );

        // 「语言」小节走 catalog（#199）：单测未 set_current，生效值按 zh 默认
        // （l10n.rs：zh 是 source of truth），条目文字必须与迁移前逐字节一致。
        let language = submenu_model(&view, "语言").expect("语言子菜单");
        assert_eq!(
            menu_labels(&language),
            ["跟随系统", "简体中文", "English"].map(str::to_owned)
        );
        assert_eq!(
            menu_actions(&language),
            ["win.lang-system", "win.lang-zh", "win.lang-en"].map(str::to_owned)
        );
    }

    /// 重启携带的命令行：剔除 `--qa*` / `--screenshot*` / `--lang`（含分离式取值），
    /// 其余参数原样保留（ADR 0031 决策 6「一键重启」口径）。
    #[test]
    fn restart_args_drop_forensic_switches_and_carry_the_rest() {
        let kept = restart_carry_args(
            [
                "--window-size",
                "1200x800",
                "--theme",
                "dark",
                "--screenshot",
                "/tmp/shot.png",
                "--screenshot-delay-ms",
                "500",
                "--lang",
                "en",
                "--qa-export",
                "/tmp/a.csv",
                "--qa-execute",
                "--lang=zh",
                "--tier",
                "compact",
            ]
            .map(str::to_owned)
            .into_iter(),
        );
        assert_eq!(
            kept,
            [
                "--window-size".to_owned(),
                "1200x800".to_owned(),
                "--theme".to_owned(),
                "dark".to_owned(),
                "--tier".to_owned(),
                "compact".to_owned(),
            ]
        );
        // 空命令行与 `--lang` 结尾的命令行都不能 panic / 留下尾巴。
        assert!(restart_carry_args(std::iter::empty()).is_empty());
        assert_eq!(
            restart_carry_args(["--lang".to_owned()].into_iter()),
            [] as [String; 0]
        );
    }

    /// 放不下的档位在条目文字里说明（GMenu 没有逐项 tooltip）；重填不累积条目。
    #[test]
    fn density_items_say_when_a_tier_does_not_fit() {
        let section = gio::Menu::new();
        let model = section.clone().upcast::<gio::MenuModel>();
        fill_density_section(
            &section,
            Some(crate::window_size::Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 700,
            }),
        );
        assert_eq!(
            menu_labels(&model),
            ["紧凑（100%）", "舒适（125%），放不下", "大（150%），放不下"].map(str::to_owned)
        );

        fill_density_section(&section, None);
        assert_eq!(
            menu_labels(&model),
            ["紧凑（100%）", "舒适（125%）", "大（150%）"].map(str::to_owned)
        );
    }
}
