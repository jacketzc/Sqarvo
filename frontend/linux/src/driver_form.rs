//! 驱动 → 连接字段集：一张描述表管所有「哪个驱动需要哪些字段」的差异。
//!
//! # 为什么集中在这里
//!
//! 多驱动对话框最容易烂掉的地方，是把
//! `if driver_id == "sqlite" { … } else { … }` 散落到布局、校验、`params()`、
//! 会话命名、配置持久化里。每加一个驱动就要改五处，漏一处就是「界面允许填主机，
//! 后端报错说 SQLite 不支持端口」这种自相矛盾。
//!
//! [`FormDriver`] 描述各驱动的连接字段和默认端口，
//! 校验与草稿组装（[`build_draft`]）也按同一张表分支。界面层只做三件事：
//! 按表显示/隐藏控件、把控件内容读进 [`FormInput`]、把错误文案写到状态行。
//!
//! # 驱动清单从哪来
//!
//! 驱动 ID 的**清单**来自 `SystemService.ListDrivers`（[`crate::backend::client::DriverSummary`]）。
//! 下拉仅列出已注册且在这里有连接表单的驱动。
//!
//! 本模块不依赖 GTK，可单测。

use std::path::Path;

use crate::backend::connection::{ConnectionDraft, TlsMode};

/// 连接表单支持的驱动。对象与事务能力由其他模块独立处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormDriver {
    MariaDb,
    MySql,
    PostgreSql,
    SqlServer,
    Sqlite,
}

impl FormDriver {
    pub fn for_id(driver_id: &str) -> Option<Self> {
        match driver_id {
            "mariadb" => Some(Self::MariaDb),
            "mysql" => Some(Self::MySql),
            "postgresql" => Some(Self::PostgreSql),
            "sqlserver" => Some(Self::SqlServer),
            "sqlite" => Some(Self::Sqlite),
            _ => None,
        }
    }

    pub fn fields(self) -> FieldSet {
        match self {
            Self::Sqlite => FieldSet::FILE,
            Self::MariaDb | Self::MySql | Self::PostgreSql | Self::SqlServer => FieldSet::SERVER,
        }
    }

    /// 服务器型驱动的默认端口。SQLite 不使用端口。
    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::MariaDb | Self::MySql => Some(3306),
            Self::PostgreSql => Some(5432),
            Self::SqlServer => Some(1433),
            Self::Sqlite => None,
        }
    }

    /// PostgreSQL 和 SQL Server 在库名留空时各自决定初始连接库。
    pub fn uses_default_database(self) -> bool {
        matches!(self, Self::PostgreSql | Self::SqlServer)
    }

    pub fn tls_modes(self) -> &'static [TlsMode] {
        match self {
            Self::PostgreSql => &[TlsMode::VerifyFull, TlsMode::Disabled],
            Self::SqlServer => &[TlsMode::VerifyFull, TlsMode::Required],
            _ => &TlsMode::ALL,
        }
    }
}

/// 一个驱动族需要显示的字段集合。
///
/// 字段名对应界面上的控件行；`true` 表示显示且参与校验，`false` 表示不显示、
/// 也不参与 `ConnectionParams`（不是「显示了但不填」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSet {
    /// 主机。
    pub host: bool,
    /// 端口。
    pub port: bool,
    /// 数据库名。
    pub database: bool,
    /// 用户名。
    pub username: bool,
    /// TLS 模式。
    pub tls: bool,
    /// 密码（需要系统凭据库）。
    pub password: bool,
    /// 数据库文件路径。
    pub file_path: bool,
    /// 只读开关。
    pub read_only: bool,
}

impl FieldSet {
    /// 服务器型驱动的字段集：主机 / 端口 / 库 / 用户 / TLS / 密码。
    pub const SERVER: Self = Self {
        host: true,
        port: true,
        database: true,
        username: true,
        tls: true,
        password: true,
        file_path: false,
        read_only: false,
    };

    /// 文件型驱动的字段集：只有文件路径与只读开关。
    pub const FILE: Self = Self {
        host: false,
        port: false,
        database: false,
        username: false,
        tls: false,
        password: false,
        file_path: true,
        read_only: true,
    };

    /// 没有任何字段（前端不认识该驱动时用）。
    pub const NONE: Self = Self {
        host: false,
        port: false,
        database: false,
        username: false,
        tls: false,
        password: false,
        file_path: false,
        read_only: false,
    };
}

/// SQLite 的「内存数据库」路径：不需要文件存在，也不需要只读。
pub const SQLITE_MEMORY_PATH: &str = ":memory:";

/// 从控件读出的原始输入（纯数据，便于单测）。
///
/// 全部按字符串保存：端口由本模块解析，空串保持「用户没填」的语义，
/// 不在这里做任何默认值填充——默认值属于界面（新建时的初值）。
#[derive(Clone, Default)]
pub struct FormInput {
    /// 下拉里选中的驱动 ID。
    pub driver_id: String,
    /// 主机。
    pub host: String,
    /// 端口（文本，便于校验「不是数字」）。
    pub port: String,
    /// 数据库名。
    pub database: String,
    /// 用户名。
    pub username: String,
    /// 数据库文件路径。
    pub file_path: String,
    /// 是否以只读方式打开。
    pub read_only: bool,
    /// The file-open flow already inspected the path; the driver rechecks it on open.
    pub existing_only: bool,
    /// TLS 模式。
    pub tls_mode: TlsMode,
    /// 已保存的凭据引用（改密码时为新值，不改时复用）。
    pub credential_ref: Option<String>,
    /// The saved credential matches the server and user but belongs to another database.
    pub saved_database_changed: bool,
    /// 本次输入的密码。
    pub password: String,
    /// QA 档案指定的会话显示名。
    pub name_override: Option<String>,
}

/// 按驱动字段集校验输入并组装草稿；失败时返回可直接展示的中文原因。
///
/// 校验只覆盖本驱动使用的字段。服务器型驱动要求主机、端口和用户名。
///
/// 库名可选，空值原样交给驱动处理。
pub fn build_draft(input: &FormInput) -> Result<ConnectionDraft, String> {
    let Some(driver) = FormDriver::for_id(&input.driver_id) else {
        return Err(crate::l10n::tf(
            "dialogs.form_unsupported_driver",
            &[("driver", input.driver_id.clone())],
        ));
    };
    let fields = driver.fields();
    let mut draft = ConnectionDraft {
        existing_profile: None,
        alias: String::new(),
        name: String::new(),
        driver_id: input.driver_id.clone(),
        host: String::new(),
        port: 0,
        database: String::new(),
        username: String::new(),
        // 默认「禁用」而不是 `TlsMode::default()`（优先）：文件型驱动没有 TLS，
        // 保存到 connections.json 的 `tls_mode` 必须是 disabled，不能写一个假的安全策略。
        tls_mode: TlsMode::Disabled,
        file_path: String::new(),
        read_only: false,
        existing_only: input.existing_only,
        file_identity: None,
        credential_ref: None,
        password: String::new(),
    };

    if fields.host {
        let host = input.host.trim();
        if host.is_empty() {
            return Err(crate::l10n::t("dialogs.form_host_required").to_owned());
        }
        draft.host = host.to_owned();
    }
    if fields.port {
        let port_text = input.port.trim();
        if port_text.is_empty() {
            return Err(crate::l10n::t("dialogs.form_port_range").to_owned());
        }
        let port: u16 = port_text.parse().map_err(|_| {
            crate::l10n::tf(
                "dialogs.form_port_range_current",
                &[("port_text", port_text.to_owned())],
            )
        })?;
        if port == 0 {
            return Err(crate::l10n::t("dialogs.form_port_range").to_owned());
        }
        draft.port = port;
    }
    if fields.database {
        // 空库名是合法值：语义是「没有默认库」，不是「缺少必填项」。
        draft.database = input.database.trim().to_owned();
    }
    if fields.username {
        let username = input.username.trim();
        if username.is_empty() {
            return Err(crate::l10n::t("dialogs.form_username_required").to_owned());
        }
        draft.username = username.to_owned();
    }
    if fields.tls {
        if driver == FormDriver::SqlServer && !driver.tls_modes().contains(&input.tls_mode) {
            return Err(crate::l10n::t("dialogs.form_sqlserver_tls").to_owned());
        }
        draft.tls_mode = input.tls_mode;
    }
    if fields.password {
        let password = input.password.clone();
        if password.is_empty() && input.credential_ref.is_none() {
            let message = if input.saved_database_changed {
                "dialogs.form_password_required_database_changed"
            } else {
                "dialogs.form_password_required"
            };
            return Err(crate::l10n::t(message).to_owned());
        }
        draft.password = password;
        draft.credential_ref.clone_from(&input.credential_ref);
    }
    if fields.file_path {
        let path = input.file_path.trim();
        if path.is_empty() {
            return Err(crate::l10n::t("dialogs.form_path_required").to_owned());
        }
        // 文件不存在时前端先拦住：让后端抛「无法打开数据库」只会把真正的原因
        // （路径打错 / 目录不存在 / 权限）藏在驱动错误里。
        if !input.existing_only && path != SQLITE_MEMORY_PATH && !Path::new(path).exists() {
            return Err(crate::l10n::tf(
                "dialogs.form_path_missing",
                &[("path", path.to_owned())],
            ));
        }
        draft.file_path = path.to_owned();
    }
    if fields.read_only {
        draft.read_only = input.read_only;
        if draft.read_only && draft.file_path == SQLITE_MEMORY_PATH {
            // 与后端 `SqliteConfig::from_params` 同一条规则，提前在界面上说清楚。
            return Err(crate::l10n::t("dialogs.form_memory_readonly").to_owned());
        }
    }

    draft.name = input
        .name_override
        .clone()
        .unwrap_or_else(|| default_name(&draft, driver));
    Ok(draft)
}

/// 会话显示名：服务器型 `用户@主机/库`（无默认库时 `用户@主机`），
/// 文件型 `文件名（SQLite）`。
///
/// 名字里带驱动，是为了让会话列表/标题栏能看出连的是哪种数据库——
/// 之前所有连接都按 `user@host/db` 派生，SQLite 的显示名会变成
/// `/home/me/app.db@/home/me/app.db` 这种没有意义的东西。
///
/// 没有默认库时**不拼斜杠**：`user@host/` 这种残缺名字看不出「库为空」，
/// 只会让用户以为库名丢了（ADR 0024 §3）。
fn default_name(draft: &ConnectionDraft, driver: FormDriver) -> String {
    match driver {
        FormDriver::MariaDb
        | FormDriver::MySql
        | FormDriver::PostgreSql
        | FormDriver::SqlServer => {
            let database = draft.database.trim();
            if database.is_empty() {
                format!("{}@{}", draft.username, draft.host)
            } else {
                format!("{}@{}/{}", draft.username, draft.host, database)
            }
        }
        FormDriver::Sqlite => {
            let file = Path::new(&draft.file_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| draft.file_path.clone());
            if draft.read_only {
                format!("{file}（SQLite 只读）")
            } else {
                format!("{file}（SQLite）")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mariadb_input() -> FormInput {
        FormInput {
            driver_id: "mariadb".to_owned(),
            host: "127.0.0.1".to_owned(),
            port: "53306".to_owned(),
            database: "sqarvo_test".to_owned(),
            username: "sqarvo_test".to_owned(),
            tls_mode: TlsMode::Preferred,
            password: "hunter2".to_owned(),
            ..FormInput::default()
        }
    }

    fn sqlite_input(path: &str) -> FormInput {
        FormInput {
            driver_id: "sqlite".to_owned(),
            file_path: path.to_owned(),
            ..FormInput::default()
        }
    }

    #[test]
    fn field_sets_differ_between_families() {
        // MariaDB：网络与凭据字段可见，文件字段不可见。
        let server = FormDriver::MariaDb.fields();
        assert!(server.host && server.port && server.database && server.username);
        assert!(server.tls && server.password);
        assert!(!server.file_path && !server.read_only);

        // SQLite：只有文件路径与只读开关，主机/端口/用户/TLS/密码一律不显示。
        let file = FormDriver::Sqlite.fields();
        assert!(file.file_path && file.read_only);
        assert!(!file.host && !file.port && !file.database);
        assert!(!file.username && !file.tls && !file.password);
    }

    #[test]
    fn unknown_driver_has_no_field_set() {
        // 后端可能注册前端还不认识的驱动：不猜字段，交给对话框如实说明。
        assert_eq!(FormDriver::for_id("oracle"), None);
        let mut input = mariadb_input();
        input.driver_id = "oracle".to_owned();
        let error = build_draft(&input).unwrap_err();
        assert!(error.contains("oracle"), "{error}");
        assert!(error.contains("没有"), "{error}");
    }

    #[test]
    fn sql_server_draft_requires_an_explicit_supported_tls_mode() {
        let mut input = FormInput {
            driver_id: "sqlserver".to_owned(),
            port: "1433".to_owned(),
            database: String::new(),
            ..mariadb_input()
        };
        assert!(build_draft(&input).is_err());
        for tls_mode in [TlsMode::VerifyFull, TlsMode::Required] {
            input.tls_mode = tls_mode;
            let draft = build_draft(&input).unwrap();
            assert_eq!(draft.tls_mode, tls_mode);
            assert_eq!(draft.port, 1433);
            assert!(draft.database.is_empty());
            assert!(draft.needs_credential());
        }
    }

    #[test]
    fn mariadb_draft_keeps_network_fields_and_credential() {
        let draft = build_draft(&mariadb_input()).expect("MariaDB 草稿应有效");
        assert_eq!(draft.driver_id, "mariadb");
        assert_eq!(draft.host, "127.0.0.1");
        assert_eq!(draft.port, 53306);
        assert_eq!(draft.database, "sqarvo_test");
        assert_eq!(draft.username, "sqarvo_test");
        assert_eq!(draft.tls_mode, TlsMode::Preferred);
        assert_eq!(draft.password, "hunter2");
        // 文件字段对 MariaDB 没有意义：即使输入里有也不能带进草稿。
        assert!(draft.file_path.is_empty());
        assert!(!draft.read_only);
        assert_eq!(draft.name, "sqarvo_test@127.0.0.1/sqarvo_test");
        assert!(draft.needs_credential());
    }

    #[test]
    fn mariadb_validation_blocks_empty_host_port_and_username() {
        let mut input = mariadb_input();
        input.host = "   ".to_owned();
        assert_eq!(build_draft(&input).unwrap_err(), "请填写主机");

        let mut input = mariadb_input();
        input.port = "3306a".to_owned();
        assert!(build_draft(&input).unwrap_err().contains("端口"));

        let mut input = mariadb_input();
        input.port = "0".to_owned();
        assert!(build_draft(&input).unwrap_err().contains("端口"));

        let mut input = mariadb_input();
        input.username = String::new();
        assert_eq!(build_draft(&input).unwrap_err(), "请填写用户名");

        let mut input = mariadb_input();
        input.password = String::new();
        assert_eq!(build_draft(&input).unwrap_err(), "请输入密码");

        // 已保存凭据时密码可以为空（复用旧凭据）。
        let mut input = mariadb_input();
        input.password = String::new();
        input.credential_ref = Some("sqarvo:conn/00000000-0000-4000-8000-000000000000".to_owned());
        assert!(build_draft(&input).is_ok());
    }

    #[test]
    fn mariadb_accepts_an_empty_database_as_no_default_catalog() {
        // 「先连服务器、再从树里挑库」是标准姿势：库名留空要能提交，
        // 草稿里保持空串——不能在这里补成 information_schema 或别的默认库。
        let mut input = mariadb_input();
        input.database = String::new();
        let draft = build_draft(&input).expect("空库名应可提交");
        assert!(draft.database.is_empty());
        assert_eq!(draft.host, "127.0.0.1");
        assert_eq!(draft.port, 53306);
        assert_eq!(draft.username, "sqarvo_test");

        // 只留空白的库名与空串等价。
        let mut input = mariadb_input();
        input.database = "   ".to_owned();
        let draft = build_draft(&input).expect("空白库名应可提交");
        assert!(draft.database.is_empty());
    }

    #[test]
    fn name_degrades_to_user_at_host_without_a_default_database() {
        let mut input = mariadb_input();
        input.database = String::new();
        let draft = build_draft(&input).expect("空库名应可提交");
        assert_eq!(draft.name, "sqarvo_test@127.0.0.1");
        assert!(
            !draft.name.ends_with('/'),
            "不得生成残缺名字：{}",
            draft.name
        );
        // 有默认库时保持既有格式（回归）。
        assert_eq!(
            build_draft(&mariadb_input()).unwrap().name,
            "sqarvo_test@127.0.0.1/sqarvo_test"
        );
    }

    #[test]
    fn sqlite_requires_an_existing_file() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("demo.db");
        std::fs::write(&path, b"").expect("建空文件");
        let text = path.to_str().expect("UTF-8 路径");

        let draft = build_draft(&sqlite_input(text)).expect("存在的文件应通过");
        assert_eq!(draft.driver_id, "sqlite");
        assert_eq!(draft.file_path, text);
        assert!(!draft.read_only);
        // 主机/端口/库/用户名绝不能从输入里漏进 SQLite 草稿。
        assert!(draft.host.is_empty() && draft.database.is_empty() && draft.username.is_empty());
        assert_eq!(draft.port, 0);
        assert_eq!(draft.name, "demo.db（SQLite）");
        assert!(!draft.needs_credential());
        // 文件型驱动没有 TLS：保存到配置里的 tls_mode 必须是 disabled，而不是「优先」。
        assert_eq!(draft.tls_mode, TlsMode::Disabled);
    }

    #[test]
    fn sqlite_validation_blocks_empty_and_missing_paths() {
        assert!(
            build_draft(&sqlite_input(""))
                .unwrap_err()
                .contains("文件路径")
        );
        assert!(
            build_draft(&sqlite_input("   "))
                .unwrap_err()
                .contains("文件路径")
        );

        let missing = "/tmp/sqarvo-does-not-exist-67/app.db";
        let error = build_draft(&sqlite_input(missing)).unwrap_err();
        // 必须先说「文件不存在」并带上路径，而不是让后端报晦。
        assert!(error.contains("数据库文件不存在"), "{error}");
        assert!(error.contains(missing), "{error}");
    }

    #[test]
    fn sqlite_memory_database_is_not_a_read_only_candidate() {
        let draft = build_draft(&sqlite_input(SQLITE_MEMORY_PATH)).expect("内存库可用");
        assert_eq!(draft.file_path, SQLITE_MEMORY_PATH);

        let mut input = sqlite_input(SQLITE_MEMORY_PATH);
        input.read_only = true;
        let error = build_draft(&input).unwrap_err();
        assert!(error.contains("不支持只读"), "{error}");
    }

    #[test]
    fn sqlite_read_only_is_carried_and_named() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("demo.db");
        std::fs::write(&path, b"").expect("建空文件");
        let mut input = sqlite_input(path.to_str().expect("UTF-8 路径"));
        input.read_only = true;
        let draft = build_draft(&input).expect("只读草稿应有效");
        assert!(draft.read_only);
        assert_eq!(draft.name, "demo.db（SQLite 只读）");
    }

    #[test]
    fn name_override_wins_for_every_family() {
        let mut input = mariadb_input();
        input.name_override = Some("演示库".to_owned());
        assert_eq!(build_draft(&input).unwrap().name, "演示库");

        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("demo.db");
        std::fs::write(&path, b"").expect("建空文件");
        let mut input = sqlite_input(path.to_str().expect("UTF-8 路径"));
        input.name_override = Some("演示库".to_owned());
        assert_eq!(build_draft(&input).unwrap().name, "演示库");
    }

    #[test]
    fn sqlite_draft_ignores_network_and_credential_inputs() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("demo.db");
        std::fs::write(&path, b"").expect("建空文件");
        let mut input = sqlite_input(path.to_str().expect("UTF-8 路径"));
        // 切驱动后残留的旧值必须被忽略，而不是「顺带提交」。
        input.host = "127.0.0.1".to_owned();
        input.port = "3306".to_owned();
        input.database = "ignored".to_owned();
        input.username = "ignored".to_owned();
        input.password = "hunter2".to_owned();
        input.credential_ref = Some("sqarvo:conn/unused".to_owned());

        let draft = build_draft(&input).expect("SQLite 草稿应有效");
        assert!(draft.password.is_empty(), "SQLite 不应携带密码");
        let params = draft.params("");
        assert!(params.credential_ref.is_empty());
        assert!(params.username.is_empty());
        assert_eq!(params.port, 0);
    }
}
