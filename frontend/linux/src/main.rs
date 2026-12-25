//! Sqarvo Linux 桌面客户端（GTK4 + libadwaita）。
//!
//! 启动后按 `frontend/README.md` 的顺序接入本地后端：读端点描述 → 校验协议
//! 主版本与 pid → 必要时启动 `sqarvo-backend` → 带 token 建立 gRPC Channel →
//! `GetVersion` 核对版本，界面据此在 Loading / Connected / Error / Disconnected
//! 之间切换。UI 不直接接触 socket、进程或端点文件：这些都在 [`backend`] 模块，
//! GTK 主线程只通过 channel 与后台 worker 交互。

mod backend;
mod browse;
mod browse_view;
mod column_info;
mod config;
mod context_menu;
mod data_page;
mod datetime_picker;
mod ddl;
mod density;
mod dialog;
mod driver_form;
mod export;
mod export_ui;
mod grid_style;
mod icons;
mod inspector;
mod l10n;
mod layout;
mod layout_audit;
mod logs;
mod mcp_access;
mod mcp_management;
mod object_commands;
mod proto;
mod qa;
mod result_edit;
mod results;
mod saved_queries;
mod schema_dialog;
mod schema_settlement;
mod shell;
mod signals;
mod sql_editor;
#[cfg(test)]
mod sql_editor_tests;
mod sql_page;
mod sql_toolbar;
mod sqlite_open;
mod statements;
mod submit_batch;
mod table_data;
mod table_design;
mod tabs;
mod theme;
mod tree;
mod ui;
mod window_size;
mod window_state;
mod workspace_context;

use adw::prelude::*;

const BUILD_VERSION: &str = env!("SQARVO_BUILD_VERSION");

// 同一桌面总线上的文件打开请求只转发给同一发行形式。QA 可显式指定独立实例。
fn desktop_application_id(
    snap_name: Option<&str>,
    qa: bool,
    override_id: Option<String>,
) -> String {
    if let Some(id) = override_id.filter(|id| qa && !id.trim().is_empty()) {
        return id;
    }
    match snap_name {
        Some("sqarvo") => "io.sqarvo.Sqarvo.Snap",
        _ => "io.sqarvo.Sqarvo",
    }
    .to_owned()
}

fn main() -> adw::glib::ExitCode {
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.get(1).is_some_and(|arg| arg == "--build-info") && args.len() == 2 {
        println!("{}", env!("SQARVO_BUILD_INFO"));
        return adw::glib::ExitCode::SUCCESS;
    }
    if args.get(1).is_some_and(|arg| arg == "--version") && args.len() == 2 {
        println!("sqarvo-desktop {BUILD_VERSION}");
        return adw::glib::ExitCode::SUCCESS;
    }
    if qa::init(&args).is_err() {
        eprintln!("[sqarvo-desktop] 参数错误");
        return adw::glib::ExitCode::FAILURE;
    }
    #[cfg(debug_assertions)]
    if qa::verify_fetch_session_loss() {
        eprintln!("[qa.capability] verify_fetch_session_loss");
    }
    // 日志同时落盘（`$XDG_STATE_HOME/sqarvo/desktop.log`）：产品里没有「断开后端」
    // 这类入口，后端失效时用户需要能「查看日志」。失败只记一行、不阻断启动。
    if logs::install().is_some() {
        eprintln!("[logs] 日志已启用");
    }

    // 「切换语言需要重启」的接力（ADR 0031 决策 6）：单实例转发（见下面 app_id 的
    // 注释）会让新进程在旧实例退出前注册不上 D-Bus 名字——被转发给垂死的旧窗口后
    // 以 0 退出。重启发起方注入 `SQARVO_RESTART_WAIT_PID`，这里等那个 PID 消失
    // 再建 app / 注册，产品正常启动路径不经过这一步。
    wait_for_restart_handoff();

    let app_id = desktop_application_id(
        std::env::var("SNAP_NAME").ok().as_deref(),
        qa::enabled(),
        std::env::var("SQARVO_QA_APP_ID").ok(),
    );
    let app = adw::Application::builder()
        .application_id(app_id)
        .resource_base_path("/io/sqarvo/Sqarvo")
        .flags(gtk::gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    install_app_actions(&app);
    register_qa_options(&app);
    // #146：SIGTERM / SIGINT / SIGHUP 走进与「关窗口」相同的清理路径，
    // 否则默认处置会直接终止前端，留下孤儿后端。
    signals::install(&app);
    app.set_accels_for_action("app.quit", &["<primary>q"]);
    app.connect_activate(ui::activate);
    app.connect_open(|app, files, _| ui::open_sqlite_files(app, files));
    app.run()
}

/// 语言切换重启的接力等待：`SQARVO_RESTART_WAIT_PID` 指向旧实例的 PID，
/// 等它从 `/proc` 消失（= D-Bus 名字已释放）再继续启动；上限 15 秒防止旧实例
/// 卡死把新实例也拖住（超时照常启动——宁可旧名字未放、转发一次，也不永远不起窗）。
fn wait_for_restart_handoff() {
    let Ok(raw) = std::env::var("SQARVO_RESTART_WAIT_PID") else {
        return;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return;
    };
    let path = std::path::PathBuf::from(format!("/proc/{pid}"));
    if !path.exists() {
        return;
    }
    eprintln!("[l10n] 重启接力：等待旧实例（PID {pid}）退出…");
    let start = std::time::Instant::now();
    while path.exists() && start.elapsed() < std::time::Duration::from_secs(15) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    eprintln!(
        "[l10n] 重启接力：旧实例等待结束（用时 {}ms）",
        start.elapsed().as_millis()
    );
}

/// 把 QA 参数注册给 GApplication 的选项解析器。
///
/// 只做「让 GLib 认识这些选项」这一步：取值仍由 [`qa::init`] 自己从 `argv` 解析，
/// 这样既不依赖 GLib 的回调时机，也不会改变正常启动路径。
fn register_qa_options(app: &adw::Application) {
    use gtk::gio::prelude::*;
    use gtk::glib;

    // 窗口尺寸是取证口径（1200×800 与 960×640 两档），不是产品功能：
    // 产品默认值仍是 1200×800（workspace-model §1）。
    app.add_main_option(
        "window-size",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "开发/取证：初始窗口尺寸，格式 WIDTHxHEIGHT（产品默认 1200x800）",
        Some("1200x800"),
    );
    // #160：取证用的起始密度档（产品路径是菜单 / 快捷键）。
    app.add_main_option(
        "tier",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "开发/取证：起始界面密度档 compact|comfortable|large（默认按 window.json / compact）",
        Some("compact"),
    );
    // 取证用的起始主题偏好（产品路径是「视图 → 深色模式」）。
    app.add_main_option(
        "theme",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "开发/取证：起始主题偏好 system|light|dark（默认按 window.json / 跟随系统）",
        Some("system"),
    );
    // 取证用的起始界面语言（产品路径是「视图 → 语言」；ADR 0031 决策 7）。
    app.add_main_option(
        "lang",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "开发/取证：起始界面语言 zh|en|system（QA 未指定时强制 zh）",
        Some("zh"),
    );
    for (name, arg_description) in [
        ("screenshot", "/path/to/output.png"),
        ("screenshot-delay-ms", "milliseconds"),
        ("qa-profile", "/path/to/profile.json"),
        ("qa-mcp-access", "on|off|cancel"),
        ("qa-mcp-readonly", "on|off|cancel"),
        ("qa-mcp-indicator", "disabled|readonly|writable|unavailable"),
        ("qa-password-env", "ENV_VAR_NAME"),
        ("qa-action", "test|save"),
        ("qa-sql-file", "/path/to/query.sql"),
        ("qa-scroll-to-row", "row"),
        ("qa-cancel-after-ms", "milliseconds"),
        ("qa-exit-after-ms", "milliseconds"),
        ("qa-second-sql-file", "/path/to/second.sql"),
        ("qa-execute-again-after-ms", "milliseconds"),
        ("qa-data-table", "table"),
        ("qa-data-edit", "row:column:value"),
        ("qa-close-dirty", "answer=discard|cancel"),
        ("qa-data-delete-row", "row"),
        ("qa-data-scroll-to-row", "row"),
        ("qa-tree-expand", "node-name"),
        ("qa-tree-open", "table-name"),
        ("qa-tree-activate", "table-name"),
        ("qa-tree-ddl", "object-name"),
        ("qa-tree-search", "query"),
        ("qa-search", "query"),
        (
            "qa-expect-search",
            "hits=N|row=连接/库/表|rows=…|highlight=…|status=…|state=…",
        ),
        ("qa-tree-disconnect", "connection-name"),
        ("qa-tree-select", "object-name"),
        ("qa-tree-select-connection", "connection-name"),
        ("qa-tree-select-group", "tables|views|functions|queries"),
        ("qa-tree-menu-group", "tables|views"),
        ("qa-tree-menu-pick", "menu-label"),
        ("qa-objects-select", "object-name"),
        ("qa-objects-activate", "object-name"),
        ("qa-kind", "tables|views|functions|queries"),
        ("qa-inspector", "ddl|info"),
        ("qa-inspector-width", "pixels"),
        ("qa-expect-tree", "field=value"),
        ("qa-expect-ddl", "field=value"),
        ("qa-expect-inspector", "field=value"),
        ("qa-expect-objects", "field=value"),
        ("qa-tabs-file", "/path/to/tabs.txt"),
        (
            "qa-browse",
            "open=table|filter=col:op:value|next|prev|first|last|select=N|hide=col|show=col|log",
        ),
        ("qa-export", "/path/to/output.csv"),
        ("qa-export-cancel-after-rows", "rows"),
        ("qa-export-scope", "page|table"),
        ("qa-export-format", "csv|insert|dump"),
        ("qa-detail-view", "row-number"),
        ("qa-row-menu", "row-number"),
        ("qa-row-menu-pick", "item-label"),
        ("qa-open-editor", "row:column"),
        ("qa-query-edit", "row:column:value"),
        ("qa-query-delete", "row"),
        ("qa-query-insert", "column:value"),
        ("qa-query-hscroll", "pixels"),
        ("qa-expect-about", "substring"),
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::String,
            "QA：把窗口渲染成 PNG（开发/验证用）",
            Some(arg_description),
        );
    }
    app.add_main_option(
        "qa-query-refresh",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "QA：查询标签按一次状态栏「刷新」（重跑当前 SQL）",
        None,
    );
    app.add_main_option(
        "qa-query-add",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "QA：查询标签结果区开始一笔新行草稿（开发/验证用）",
        None,
    );
    app.add_main_option(
        "qa-query-apply",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "QA：查询标签结果区按一次「提交」（开发/验证用）",
        None,
    );
    app.add_main_option(
        "qa-execute",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "QA：连接成功后自动执行 --qa-sql-file 的内容",
        None,
    );
    for name in [
        "qa-search-clear",
        "qa-search-enter",
        "qa-search-click-object",
        "qa-tree-click-result",
        "qa-tree-load-more",
        "qa-refresh",
        "qa-data-begin-txn",
        "qa-data-read-only",
        "qa-data-commit",
        "qa-data-rollback",
        "qa-data-reload",
        "qa-auto-confirm-risk",
        "qa-data-fail-txn",
        "qa-data-replay-cancelled",
        "qa-layout-audit",
        "qa-sql-editor-probe",
        "qa-sql-layout-probe",
        "qa-sql-layout-container",
        "qa-design-layout-container",
        "qa-export-hold",
        "qa-export-raw-values",
        "qa-startup-workspace",
        "qa-open-about",
        "qa-open-menu",
        // #158：只读打印 `[monitor] …` 一行，不改任何尺寸。
        "qa-report-monitor",
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::None,
            "QA：Linux 数据页无人值守验证（开发/验证用）",
            None,
        );
    }
    for (name, arg_description) in [
        ("qa-data-edit-range", "start:count:column:value"),
        ("qa-data-cancel-after-ms", "milliseconds"),
        ("qa-expect-submit", "phase|outcome|button|status=value"),
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::String,
            "QA：在途提交批次的批量编辑、取消点击与断言（开发/验证用）",
            Some(arg_description),
        );
    }
    for (name, arg_description) in [
        (
            "qa-expect-data-state",
            "loading|ready|empty|error|disconnected",
        ),
        ("qa-expect-txn", "auto|active|readonly|failed|disconnected"),
        ("qa-expect-status-dot", "tooltip 子串"),
        ("qa-expect-begin", "enabled|disabled"),
        ("qa-column-info", "column"),
        ("qa-column-width", "column:width"),
        (
            "qa-expect-column",
            "column:name|type|nullable|default|charset|collation=text",
        ),
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::String,
            "QA：截图时刻断言数据页/事务徽标状态（断言失败退出码 3）",
            Some(arg_description),
        );
    }

    // ---- #88：插入行与隔离级别（只追加，不改既有开关） ----
    for (name, arg_description) in [
        ("qa-data-insert-set", "column:value"),
        ("qa-data-insert-null", "column"),
        ("qa-expect-row", "column=value"),
        (
            "qa-isolation-level",
            "default|read-uncommitted|read-committed|repeatable-read|serializable",
        ),
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::String,
            "QA：插入新行 / 隔离级别选择（开发/验证用）",
            Some(arg_description),
        );
    }
    for name in [
        "qa-data-insert",
        "qa-isolation-dialog",
        "qa-isolation-confirm",
        "qa-quit",
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::None,
            "QA：插入新行 / 隔离级别选择 / Ctrl+Q 退出（开发/验证用）",
            None,
        );
    }

    // ---- #144：启动态点击已保存连接（只追加，不改既有开关） ----
    for (name, arg_description) in [
        ("qa-startup-click", "connection-name"),
        (
            "qa-expect-startup-connect",
            "sessions|connects|log|title_contains|connected|tree_expanded=value",
        ),
        ("qa-expect-dialog", "substring（对话框已打开且含该文案）"),
        ("qa-startup-menu", "connection-name"),
        ("qa-startup-menu-pick", "menu-item-label"),
        ("qa-delete-connection", "connection-name"),
    ] {
        app.add_main_option(
            name,
            glib::Char::from(b'\0'),
            glib::OptionFlags::NONE,
            glib::OptionArg::String,
            "QA：启动态侧栏点击 / 右键菜单 / 删除连接（开发/验证用）",
            Some(arg_description),
        );
    }
}

/// 应用级「退出」动作：`Ctrl+Q`、菜单「退出」与 D-Bus 都触发它。
///
/// 有主窗口时先把窗口关掉（`window.close()` → 该窗口的 `close-request`）：未提交更改的
/// 确认框（`ui.rs` 的 `confirm_close_with_dirty`）因此照常出现，`Ctrl+Q` 与标题栏关闭 /
/// `Ctrl+Shift+W` 是同一条清理路径；最后一个窗口关掉后 GApplication 自然退出。
/// 没有窗口时才直接 `app.quit()`——那是唯一没有守卫可走的场景（启动态）。
fn install_app_actions(app: &adw::Application) {
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let app_handle = app.clone();
    quit.connect_activate(move |_, _| quit_app(&app_handle));
    app.add_action(&quit);
}

/// `app.quit` 的实际动作（`Ctrl+Q` / 菜单「退出」/ D-Bus 同一个入口）。
fn quit_app(app: &adw::Application) {
    let window = app
        .active_window()
        .or_else(|| app.windows().into_iter().next());
    match window {
        Some(window) => {
            eprintln!("[app] 退出请求：先关主窗口（脏行守卫照常生效）");
            window.close();
        }
        None => {
            eprintln!("[app] 退出请求：没有窗口，直接退出");
            app.quit();
        }
    }
}

#[cfg(test)]
mod application_id_tests {
    use super::desktop_application_id;

    #[test]
    fn only_the_sqarvo_snap_has_a_separate_single_instance() {
        for name in [None, Some("other")] {
            assert_eq!(
                desktop_application_id(name, false, Some("io.test.Override".into())),
                "io.sqarvo.Sqarvo"
            );
        }
        assert_eq!(
            desktop_application_id(Some("sqarvo"), false, None),
            "io.sqarvo.Sqarvo.Snap"
        );
        assert_eq!(
            desktop_application_id(Some("sqarvo"), true, Some(" ".into())),
            "io.sqarvo.Sqarvo.Snap"
        );
        for name in [None, Some("sqarvo")] {
            assert_eq!(
                desktop_application_id(name, true, Some("io.test.Override".into())),
                "io.test.Override"
            );
        }
    }
}
