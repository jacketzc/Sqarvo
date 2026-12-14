//! 连接对话框（GNOME HIG：`AdwDialog` + `AdwPreferencesPage`）。
//!
//! | 元素 | 说明 |
//! |---|---|
//! | 驱动 | `AdwComboRow`，选项来自 `SystemService.ListDrivers`（前端不硬编码清单） |
//! | 主机 / 端口 / 用户名 | `AdwEntryRow`，服务器型驱动可见，即时校验非空与端口范围 |
//! | 数据库 | `AdwEntryRow`，服务器型驱动可见；留空交给当前驱动处理 |
//! | TLS 模式 | `AdwComboRow`，对应 `TlsMode` 五个取值（服务器型驱动可见）；`verify-ca` 的文案随驱动能力重建：驱动不支持「只校链」时标注「等同 verify-full」 |
//! | 密码 | `AdwPasswordEntryRow`，绝不回显已保存的密码（没有「读出旧密码」的路径） |
//! | 文件路径 | `AdwEntryRow` + 「浏览」按钮（`GtkFileDialog`），文件型驱动可见 |
//! | 只读 | `AdwSwitchRow`，文件型驱动可见（SQLite 的 `read_only` 参数） |
//! | 按钮 | 「测试连接」「保存并连接」；取消不写任何凭据 |
//!
//! 哪个驱动显示哪些字段，由 [`crate::driver_form`] 的**一张描述表**决定；本模块只负责
//! 「按表显示/隐藏控件、把控件内容读成 [`FormInput`]、把错误写进状态行」。这样加一个
//! 驱动不需要在界面代码里再散落 `if driver == "sqlite"`。
//!
//! 对话框只负责收集输入与展示结果：RPC 在 worker 线程执行（`backend::worker`），
//! 密码随 [`ConnectionDraft`] 交给 worker 后即被丢弃，本模块不保存它。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use uuid::Uuid;

use crate::backend::client::DriverSummary;
use crate::backend::connection::{
    ConnectionDraft, ConnectionFailure, TestReport, TlsMode, supports_chain_only_verify_ca,
};
use crate::config::SavedConnection;
use crate::driver_form::{self, FieldSet, FormDriver, FormInput};
use crate::layout::{Gap, gap};
use crate::qa::QaProfile;

/// 对话框提交回调：UI 层把草稿交给 worker。
type SubmitHandler = Rc<dyn Fn(ConnectionDraft)>;

/// 新建连接时默认预选的驱动（存在时才生效；不存在就用后端返回的第一个）。
///
/// 这不是「驱动清单」：清单永远来自 `ListDrivers`，这里只决定默认值，
/// 保持既有用户的肌肉记忆（以前只有 MariaDB）。
const PREFERRED_DEFAULT_DRIVER: &str = "mariadb";

/// 状态提示的语义（决定 CSS 类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Info,
    Success,
    Error,
}

/// 驱动下拉的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DriverChoice {
    /// 稳定驱动 ID。
    id: String,
    /// 展示名（来自后端）。
    display_name: String,
    /// 下拉标签。
    label: String,
    form: FormDriver,
    /// 驱动自述的能力串（来自 `ListDrivers`）：TLS 标签按它判断 `verify-ca` 能否只校链。
    capabilities: Vec<String>,
}

impl DriverChoice {
    fn from_summary(summary: &DriverSummary) -> Option<Self> {
        let form = FormDriver::for_id(&summary.driver_id)?;
        Some(Self {
            id: summary.driver_id.clone(),
            display_name: summary.display_name.clone(),
            label: summary.label(),
            form,
            capabilities: summary.capabilities.clone(),
        })
    }
}

#[derive(Default)]
struct ServerInputs {
    host: String,
    port: String,
    database: String,
    username: String,
    tls_mode: TlsMode,
}

impl ServerInputs {
    fn matches_saved_server_and_user(&self, saved: &SavedConnection) -> bool {
        self.host.trim() == saved.host.trim()
            && self.port.trim().parse::<u16>().ok() == Some(saved.port)
            && self.username.trim() == saved.username.trim()
    }
}

/// 连接对话框窗口与其控件。
///
/// 用 `Rc<Self>` 共享：GTK 信号处理函数需要 `'static` 闭包，内部用弱引用回指本结构。
pub struct ConnectionDialog {
    dialog: adw::Dialog,
    title: adw::WindowTitle,
    driver_row: adw::ComboRow,
    /// 「别名（可选）」：只影响对象树连接行的显示，不参与身份键与连接参数。
    alias_row: adw::EntryRow,
    choices: Vec<DriverChoice>,
    host_row: adw::EntryRow,
    port_row: adw::EntryRow,
    database_row: adw::EntryRow,
    username_row: adw::EntryRow,
    tls_row: adw::ComboRow,
    tls_modes: Cell<&'static [TlsMode]>,
    password_row: adw::PasswordEntryRow,
    path_row: adw::EntryRow,
    existing_file: RefCell<Option<crate::sqlite_open::FileIdentity>>,
    read_only_row: adw::SwitchRow,
    /// 「密码只写入系统凭据库」提示（仅服务器型驱动显示）。
    credential_note: adw::ActionRow,
    status: gtk::Label,
    test_button: gtk::Button,
    save_button: gtk::Button,
    /// 上次使用的服务器表单索引。文件表单使用独立的字段。
    last_server: Cell<Option<usize>>,
    /// 隐藏服务器表单的非敏感输入，以驱动下拉索引区分。
    server_inputs: RefCell<HashMap<usize, ServerInputs>>,
    /// 当前驱动展示名（`set_pending` 结束后恢复副标题用）。
    subtitle: RefCell<String>,
    /// 档案修订以打开对话框时的读取结果为准。
    existing_profile: RefCell<Option<crate::config::SavedConnection>>,
    /// QA 档案指定的会话显示名（正常路径由驱动族派生）。
    name_override: RefCell<Option<String>>,
    /// 对话框当前是否开着（`AdwDialog` 没有可读的 visible 属性，靠 `present` / `closed` 记）。
    open: Cell<bool>,
    /// 只有发起测试的实例才可消费该请求的回包。
    pending_test: Cell<Option<Uuid>>,
    /// 编辑态（从「编辑连接…」进来）：标题「编辑连接」、底部按钮「保存」、不重连。
    editing: Cell<bool>,
    test_handler: RefCell<Option<SubmitHandler>>,
    save_handler: RefCell<Option<SubmitHandler>>,
}

impl ConnectionDialog {
    /// 构建对话框（不自动呈现）。
    ///
    /// `drivers` 来自 `SystemService.ListDrivers`。没有可用表单时禁用提交。
    pub fn build(drivers: &[DriverSummary]) -> Rc<Self> {
        let dialog = adw::Dialog::builder()
            .title(crate::l10n::t("dialogs.title_new"))
            .content_width(560)
            .build();
        let title = adw::WindowTitle::new(
            crate::l10n::t("dialogs.title_new"),
            crate::l10n::t("dialogs.subtitle_no_driver"),
        );
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));
        let cancel = gtk::Button::with_label(crate::l10n::t("dialogs.btn_cancel"));
        header.pack_start(&cancel);
        dialog
            .bind_property("can-close", &cancel, "sensitive")
            .sync_create()
            .build();

        let choices: Vec<DriverChoice> = drivers
            .iter()
            .filter_map(DriverChoice::from_summary)
            .collect();
        let labels: Vec<String> = if choices.is_empty() {
            vec![crate::l10n::t("dialogs.option_no_drivers").to_owned()]
        } else {
            choices.iter().map(|choice| choice.label.clone()).collect()
        };
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let driver_model = gtk::StringList::new(&label_refs);
        let driver_row = adw::ComboRow::builder()
            .title(crate::l10n::t("dialogs.row_driver"))
            .model(&driver_model)
            .build();
        driver_row.set_sensitive(!choices.is_empty());
        driver_row.set_subtitle(&if choices.is_empty() {
            crate::l10n::t("dialogs.driver_list_empty_subtitle").to_owned()
        } else {
            crate::l10n::t("dialogs.driver_switch_subtitle").to_owned()
        });

        // 别名只用于对象树上的显示：不改身份键、不进连接参数、不改会话显示名。
        let alias_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_alias"))
            .build();
        alias_row.set_tooltip_text(Some(crate::l10n::t("dialogs.alias_tooltip")));

        let host_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_host"))
            .text("127.0.0.1")
            .build();
        let port_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_port"))
            .build();
        port_row.set_input_purpose(gtk::InputPurpose::Number);
        // `AdwEntryRow` 没有独立的 placeholder 属性：行的标题本身就充当占位文案
        // （有内容时标题仍在左侧）。因此把「留空」的语义写进标题，而不是加一句
        // 只出现在 tooltip 里的说明。
        let database_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_database"))
            .build();
        database_row.set_tooltip_text(Some(crate::l10n::t("dialogs.database_tooltip")));
        let username_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_username"))
            .build();

        // TLS 标签随驱动能力变化（`verify-ca` 是否等同 `verify-full`），
        // 因此不在这里写死：model 与初始选中档位都由 `apply_selection` →
        // `rebuild_tls_model` 按当前驱动确定（没有有效序号时回落默认档 `Preferred`）。
        let tls_row = adw::ComboRow::builder()
            .title(crate::l10n::t("dialogs.row_tls"))
            .build();

        // AdwPasswordEntryRow 默认带「眼睛」图标（libadwaita 1.6+），不再单独设置。
        let password_row = adw::PasswordEntryRow::builder()
            .title(crate::l10n::t("dialogs.row_password"))
            .build();

        // 文件型驱动：路径可手输，也可以点「浏览」用系统文件选择器（GtkFileDialog）。
        let path_row = adw::EntryRow::builder()
            .title(crate::l10n::t("dialogs.row_file_path"))
            .build();
        path_row.set_tooltip_text(Some(crate::l10n::t("dialogs.file_path_tooltip")));
        let browse = gtk::Button::from_icon_name("document-open-symbolic");
        browse.add_css_class("flat");
        browse.set_tooltip_text(Some(crate::l10n::t("dialogs.file_chooser_title")));
        browse.set_valign(gtk::Align::Center);
        path_row.add_suffix(&browse);

        let read_only_row = adw::SwitchRow::builder()
            .title(crate::l10n::t("dialogs.row_read_only"))
            .subtitle(crate::l10n::t("dialogs.read_only_subtitle"))
            .build();

        let group = adw::PreferencesGroup::builder()
            .title(crate::l10n::t("dialogs.group_params"))
            .build();
        group.add(&driver_row);
        group.add(&alias_row);
        group.add(&path_row);
        group.add(&read_only_row);
        group.add(&host_row);
        group.add(&port_row);
        group.add(&database_row);
        group.add(&username_row);
        group.add(&tls_row);
        group.add(&password_row);

        let note = adw::PreferencesGroup::new();
        let credential_note = adw::ActionRow::builder()
            .title(crate::l10n::t("dialogs.credential_note_title"))
            .subtitle(crate::l10n::t("dialogs.credential_note_subtitle"))
            .build();
        credential_note.set_activatable(false);
        note.add(&credential_note);

        let page = adw::PreferencesPage::new();
        page.add(&group);
        page.add(&note);

        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_hexpand(true);
        status.set_visible(false);
        status.add_css_class("caption");

        let test_button = gtk::Button::with_label(crate::l10n::t("dialogs.btn_test"));
        let save_button = gtk::Button::with_label(crate::l10n::t("dialogs.btn_save_connect"));
        save_button.add_css_class("suggested-action");

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
        actions.set_margin_top(gap(Gap::Md));
        actions.set_margin_bottom(gap(Gap::Md));
        actions.set_margin_start(gap(Gap::Xl));
        actions.set_margin_end(gap(Gap::Xl));
        let leading_actions = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
        leading_actions.set_hexpand(true);
        leading_actions.append(&test_button);
        leading_actions.append(&status);
        actions.append(&leading_actions);
        actions.append(&save_button);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page));
        toolbar.add_bottom_bar(&actions);
        dialog.set_child(Some(&toolbar));

        let this = Rc::new(Self {
            dialog,
            title,
            driver_row,
            alias_row,
            choices,
            host_row,
            port_row,
            database_row,
            username_row,
            tls_row,
            tls_modes: Cell::new(&TlsMode::ALL),
            password_row,
            path_row,
            existing_file: RefCell::default(),
            read_only_row,
            credential_note,
            status,
            test_button,
            save_button,
            last_server: Cell::new(None),
            server_inputs: RefCell::default(),
            subtitle: RefCell::new(String::new()),
            existing_profile: RefCell::new(None),
            name_override: RefCell::new(None),
            open: Cell::new(false),
            pending_test: Cell::new(None),
            editing: Cell::new(false),
            test_handler: RefCell::new(None),
            save_handler: RefCell::new(None),
        });

        // 初始驱动：优先 MariaDB（存在时），否则后端返回的第一个。
        let initial = this
            .choices
            .iter()
            .position(|choice| choice.id == PREFERRED_DEFAULT_DRIVER)
            .unwrap_or(0);
        let initial = u32::try_from(initial).unwrap_or(0);
        if !this.choices.is_empty() {
            this.driver_row.set_selected(initial);
        }
        this.apply_selection(initial);
        this.dialog.set_default_widget(Some(&this.save_button));
        {
            let weak = Rc::downgrade(&this);
            this.dialog.connect_closed(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.open.set(false);
                    dialog.test_handler.take();
                    dialog.save_handler.take();
                }
            });
        }

        {
            let dialog = this.dialog.clone();
            cancel.connect_clicked(move |_| {
                // 与原生关闭共用同一个 can-close 守卫。
                dialog.close();
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.driver_row.connect_selected_notify(move |row| {
                if let Some(this) = weak.upgrade() {
                    this.apply_selection(row.selected());
                }
            });
        }
        {
            // 档位变化只影响副标题（标签本身与所选档位无关）：
            // 用户从 verify-ca 切到别的档位时，「仍会校验主机名」的说明要立刻消失。
            let weak = Rc::downgrade(&this);
            this.tls_row.connect_selected_notify(move |row| {
                if let Some(this) = weak.upgrade() {
                    this.apply_tls_subtitle(row.selected());
                }
            });
        }
        {
            // 文件选择器：只把选中的路径写进输入行，其余流程与手输完全相同。
            let weak = Rc::downgrade(&this);
            browse.connect_clicked(move |_| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                open_file_chooser(&this.path_row);
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.test_button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.request(false);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.save_button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.request(true);
                }
            });
        }

        this
    }

    /// 对话框自身的控件（QA 截图用：对话框有自己的 surface，主窗口截图不包含它）。
    pub fn widget(&self) -> adw::Dialog {
        self.dialog.clone()
    }

    /// 呈现对话框（模态附着在主窗口上）。
    pub fn present(&self, parent: &impl IsA<gtk::Widget>) {
        self.open.set(true);
        self.dialog.present(Some(parent));
    }

    /// 切到编辑态（从「编辑连接…」进来时调用）：标题改「编辑连接」、底部按钮改「保存」。
    ///
    /// 编辑态的「保存」只写配置与凭据，**不**建立会话、不重连（用户下次自己连）。
    /// 新建态保持「保存并连接」的一键语义。
    pub fn set_editing(&self, editing: bool) {
        if self.editing.get() == editing {
            return;
        }
        self.editing.set(editing);
        let (title_key, action_key, tooltip_key) = if editing {
            (
                "dialogs.title_edit",
                "dialogs.btn_save",
                "dialogs.save_only_tooltip",
            )
        } else {
            (
                "dialogs.title_new",
                "dialogs.btn_save_connect",
                "dialogs.save_connect_tooltip",
            )
        };
        let title = crate::l10n::t(title_key);
        self.title.set_title(title);
        self.dialog.set_title(title);
        self.save_button.set_label(crate::l10n::t(action_key));
        self.save_button
            .set_tooltip_text(Some(crate::l10n::t(tooltip_key)));
    }

    /// 是否是编辑态。
    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.editing.get()
    }

    /// 对话框是否还开着。
    ///
    /// 调用方要靠它决定「复用」还是「重建」：对已关闭的 `AdwDialog` 调 `present()`
    /// 是空操作，而复用一个关闭的实例正是「编辑连接…点了没反应」的一条路径（#175）。
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    /// 关闭对话框。
    pub fn close(&self) {
        self.dialog.close();
    }

    /// 强制关闭对话框（截图完成后用：模态对话框会阻止主窗口关闭）。
    pub fn force_close(&self) {
        self.dialog.force_close();
    }

    /// 注册「测试连接」回调。
    pub fn set_test_handler(&self, handler: SubmitHandler) {
        self.test_handler.replace(Some(handler));
    }

    /// 注册「保存并连接」回调。
    pub fn set_save_handler(&self, handler: SubmitHandler) {
        self.save_handler.replace(Some(handler));
    }

    /// 请求关闭信号（用于清理持有关系）。
    pub fn connect_closed<F: Fn() + 'static>(&self, handler: F) {
        self.dialog.connect_closed(move |_| handler());
    }

    /// 当前选中的驱动 ID。
    pub fn selected_driver_id(&self) -> Option<&str> {
        self.selected_choice().map(|choice| choice.id.as_str())
    }

    fn selected_choice(&self) -> Option<&DriverChoice> {
        let index = usize::try_from(self.driver_row.selected()).ok()?;
        self.choices.get(index)
    }

    /// 按驱动字段集切换控件可见性，并同步标题副标题与按钮可用性。
    ///
    /// 服务器型与文件型驱动各使用自己的字段集。
    fn apply_selection(&self, index: u32) {
        let index = usize::try_from(index).unwrap_or(usize::MAX);
        let choice = self.choices.get(index);
        let fields = choice.map_or(FieldSet::NONE, |choice| choice.form.fields());

        self.host_row.set_visible(fields.host);
        self.port_row.set_visible(fields.port);
        self.database_row.set_visible(fields.database);
        self.username_row.set_visible(fields.username);
        self.tls_row.set_visible(fields.tls);
        self.password_row.set_visible(fields.password);
        self.path_row.set_visible(fields.file_path);
        self.read_only_row.set_visible(fields.read_only);
        self.credential_note.set_visible(fields.password);

        if let Some(choice) = choice
            && let Some(default_port) = choice.form.default_port()
        {
            self.apply_server_selection(index, default_port);
            let (title_key, tooltip_key) = if choice.form.uses_default_database() {
                (
                    "dialogs.row_default_database",
                    "dialogs.default_database_tooltip",
                )
            } else {
                ("dialogs.row_database", "dialogs.database_tooltip")
            };
            self.database_row.set_title(crate::l10n::t(title_key));
            self.database_row
                .set_tooltip_text(Some(crate::l10n::t(tooltip_key)));
        }

        self.test_button.set_sensitive(choice.is_some());
        self.save_button.set_sensitive(choice.is_some());

        let subtitle = match choice {
            Some(choice) => choice.display_name.clone(),
            None => crate::l10n::t("dialogs.subtitle_no_driver").to_owned(),
        };
        self.title.set_subtitle(&subtitle);
        self.subtitle.replace(subtitle);

        if choice.is_some() {
            self.clear_status();
        } else {
            self.show_status(
                crate::l10n::t("dialogs.no_drivers_status"),
                StatusKind::Error,
            );
        }
    }

    fn apply_server_selection(&self, index: usize, default_port: u16) {
        let mut inputs = self.read_server_inputs();
        let previous = self.last_server.replace(Some(index));
        if previous != Some(index) {
            let capabilities = &self.choices[index].capabilities;
            let mut inherited_tls = inputs.tls_mode;
            let mut server_inputs = self.server_inputs.borrow_mut();
            if let Some(previous) = previous {
                inherited_tls =
                    effective_tls_mode(inputs.tls_mode, &self.choices[previous].capabilities);
                server_inputs.insert(previous, inputs);
            }
            let default_tls = if matches!(
                self.choices[index].form,
                FormDriver::PostgreSql | FormDriver::SqlServer
            ) {
                TlsMode::VerifyFull
            } else {
                inherited_tls
            };
            inputs = server_inputs.remove(&index).unwrap_or(ServerInputs {
                tls_mode: default_tls,
                ..Default::default()
            });
            // The original profile keeps its own TLS policy. Elsewhere, a driver switch
            // can carry stronger verification forward, but weakening requires an explicit choice.
            let original_driver = self
                .existing_profile
                .borrow()
                .as_ref()
                .is_some_and(|saved| saved.driver == self.choices[index].id);
            if !original_driver
                && effective_tls_mode(inputs.tls_mode, capabilities).index() < inherited_tls.index()
            {
                inputs.tls_mode = inherited_tls;
            }
            self.password_row.set_text("");
        }
        if inputs.host.trim().is_empty() {
            inputs.host = "127.0.0.1".to_owned();
        }
        if inputs.port.trim().is_empty() {
            inputs.port = default_port.to_string();
        }
        self.write_server_inputs(&inputs);
    }

    fn read_server_inputs(&self) -> ServerInputs {
        ServerInputs {
            host: self.host_row.text().to_string(),
            port: self.port_row.text().to_string(),
            database: self.database_row.text().to_string(),
            username: self.username_row.text().to_string(),
            tls_mode: self.selected_tls_mode(self.tls_row.selected()),
        }
    }

    fn write_server_inputs(&self, inputs: &ServerInputs) {
        self.host_row.set_text(&inputs.host);
        self.port_row.set_text(&inputs.port);
        self.database_row.set_text(&inputs.database);
        self.username_row.set_text(&inputs.username);
        self.rebuild_tls_model(inputs.tls_mode);
    }

    /// 当前驱动的能力串；没有驱动（或后端未返回驱动）时为空，按「不支持」处理。
    fn selected_capabilities(&self) -> &[String] {
        self.selected_choice()
            .map_or(&[], |choice| choice.capabilities.as_slice())
    }

    /// 按当前驱动能力重建 TLS 下拉框标签，并把选中档位映射回新列表的序号。
    ///
    /// 驱动切换时 `verify-ca` 的文案会变（是否等同 `verify-full`），所以标签不能
    /// 在 `build` 时一次性生成。换 model 会让 `selected` 失效，因此重建后显式选回
    /// 同一个 [`TlsMode`]；序号按列表长度 clamp，避免将来档位增减时越界。
    fn rebuild_tls_model(&self, current: TlsMode) {
        let capabilities = self.selected_capabilities();
        let modes = self
            .selected_choice()
            .map_or(&TlsMode::ALL[..], |choice| choice.form.tls_modes());
        let (mut labels, selected) = tls_model_for(current, capabilities, modes);
        if self
            .selected_choice()
            .is_some_and(|choice| choice.form == FormDriver::SqlServer)
            && let Some(required) = modes.iter().position(|mode| *mode == TlsMode::Required)
        {
            labels[required] = crate::l10n::t("dialogs.tls_sqlserver_required").to_owned();
        }
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.tls_modes.set(modes);
        self.tls_row
            .set_model(Some(&gtk::StringList::new(&label_refs)));
        self.tls_row.set_selected(selected);
        self.apply_tls_subtitle(selected);
    }

    fn selected_tls_mode(&self, index: u32) -> TlsMode {
        let modes = self.tls_modes.get();
        if modes == TlsMode::ALL {
            return TlsMode::from_index(index);
        }
        modes
            .get(index as usize)
            .copied()
            .unwrap_or(TlsMode::VerifyFull)
    }

    /// 同步 TLS 行的副标题：驱动做不到「只校链」却选了 `verify-ca` 时必须说明。
    fn apply_tls_subtitle(&self, selected: u32) {
        self.tls_row.set_subtitle(tls_subtitle_for(
            self.selected_tls_mode(selected),
            self.selected_capabilities(),
        ));
    }

    /// 切换「进行中」状态：期间禁止重复提交与编辑。
    pub fn set_pending(&self, pending: bool) {
        let sensitive = !pending;
        let supported = self.selected_choice().is_some();
        self.test_button.set_sensitive(sensitive && supported);
        self.save_button.set_sensitive(sensitive && supported);
        self.driver_row.set_sensitive(
            sensitive && !self.choices.is_empty() && self.existing_file.borrow().is_none(),
        );
        self.alias_row.set_sensitive(sensitive);
        self.host_row.set_sensitive(sensitive);
        self.port_row.set_sensitive(sensitive);
        self.database_row.set_sensitive(sensitive);
        self.username_row.set_sensitive(sensitive);
        self.tls_row.set_sensitive(sensitive);
        self.password_row.set_sensitive(sensitive);
        self.path_row
            .set_sensitive(sensitive && self.existing_file.borrow().is_none());
        self.read_only_row.set_sensitive(sensitive);
        if pending {
            self.title
                .set_subtitle(crate::l10n::t("startup.desc_handshake"));
        } else {
            self.dialog.set_can_close(true);
            let subtitle = self.subtitle.borrow().clone();
            self.title.set_subtitle(&subtitle);
        }
    }

    /// 当前等待的测试请求。
    pub fn pending_test(&self) -> Option<Uuid> {
        self.pending_test.get()
    }

    /// 仅由仍打开的发起实例消费回包，并一起更新可用性与状态行。
    pub fn finish_test(&self, request: Uuid, result: Result<TestReport, ConnectionFailure>) {
        if !self.is_open() || self.pending_test.get() != Some(request) {
            return;
        }
        self.pending_test.set(None);
        self.set_pending(false);
        match result {
            Ok(report) => self.show_test_report(&report),
            Err(failure) => self.show_failure(&failure),
        }
    }

    /// 展示「测试连接」成功结果。
    fn show_test_report(&self, report: &TestReport) {
        let version = if report.server_version.trim().is_empty() {
            crate::l10n::t("dialogs.test_unknown_version").to_owned()
        } else {
            report.server_version.clone()
        };
        self.show_status(
            &crate::l10n::tf(
                "dialogs.test_success",
                &[
                    ("latency", report.latency_millis.to_string()),
                    ("version", version),
                ],
            ),
            StatusKind::Success,
        );
    }

    /// 展示分类错误：主标题说明原因，副行是后端文案与稳定错误码。
    pub fn show_failure(&self, failure: &ConnectionFailure) {
        self.show_status(
            &format!(
                "{}\n{} [{}]",
                failure.headline(),
                failure.detail(),
                failure.code()
            ),
            StatusKind::Error,
        );
    }

    /// 打开对话框时预置一行提示（#144：按保存凭据连接发现缺密码时说明原因）。
    ///
    /// 与 [`Self::show_failure`] 同一块状态行，但**不伪造错误码**：这里只是解释
    /// 「为什么把你带到这个对话框」，真正的失败分类仍由后续 RPC 结果给出。
    pub fn show_prompt_reason(&self, reason: &str) {
        self.show_status(reason, StatusKind::Error);
    }

    /// 当前状态行文案（#144：`--qa-expect-dialog` 读的就是用户看到的那一行）。
    #[must_use]
    pub fn observed_status(&self) -> String {
        self.status.text().to_string()
    }

    fn show_status(&self, message: &str, kind: StatusKind) {
        self.status.set_text(message);
        self.status.set_visible(true);
        for class in ["dim-label", "success", "error"] {
            self.status.remove_css_class(class);
        }
        match kind {
            StatusKind::Info => self.status.add_css_class("dim-label"),
            StatusKind::Success => self.status.add_css_class("success"),
            StatusKind::Error => self.status.add_css_class("error"),
        }
    }

    /// 收起状态行（切换驱动时旧驱动的错误不该留在屏幕上）。
    fn clear_status(&self) {
        self.status.set_text("");
        self.status.set_visible(false);
        for class in ["dim-label", "success", "error"] {
            self.status.remove_css_class(class);
        }
    }

    /// Prefills a verified local file in a new connection dialog.
    pub fn apply_sqlite_file(&self, file: &crate::sqlite_open::SqliteFile) -> bool {
        let Some(index) = self
            .choices
            .iter()
            .position(|choice| choice.id == crate::config::SQLITE_DRIVER_ID)
            .and_then(|index| u32::try_from(index).ok())
        else {
            return false;
        };
        self.driver_row.set_selected(index);
        self.apply_selection(index);
        self.alias_row.set_text(&file.name);
        self.path_row.set_text(&file.path);
        self.existing_file.replace(Some(file.identity.clone()));
        self.set_pending(false);
        true
    }

    /// 用已保存连接预填输入行（#139：启动工作区侧栏点击一条连接）。
    ///
    /// 只填非敏感字段；已有 `credential_ref` 时保留它，密码行留空——后端会从系统
    /// 凭据库读取密码。**不**发起连接：用户仍需点「测试连接」/「保存并连接」。
    pub fn apply_saved(&self, saved: &SavedConnection) -> Result<(), String> {
        let index = self
            .choices
            .iter()
            .position(|choice| choice.id == saved.driver)
            .ok_or_else(|| {
                crate::l10n::tf(
                    "dialogs.saved_driver_unavailable",
                    &[("driver", saved.driver.clone())],
                )
            })?;
        // 预填 = 编辑已有连接：标题与底部按钮要跟着变（#175 追加要求）。
        self.set_editing(true);
        let index = u32::try_from(index).unwrap_or(0);
        self.driver_row.set_selected(index);
        self.apply_selection(index);

        self.alias_row.set_text(saved.alias.trim());
        self.password_row.set_text("");
        self.name_override
            .replace(saved.alias.is_empty().then(|| saved.name.clone()));
        self.existing_profile.replace(Some(saved.clone()));
        if !self
            .selected_choice()
            .is_some_and(|choice| choice.form.fields().password)
        {
            self.path_row.set_text(&saved.file_path);
            self.read_only_row.set_active(saved.read_only);
            self.clear_status();
        } else {
            self.write_server_inputs(&ServerInputs {
                host: saved.host.clone(),
                port: saved.port.to_string(),
                database: saved.database.clone(),
                username: saved.username.clone(),
                tls_mode: TlsMode::from_config_value(&saved.tls_mode).unwrap_or_default(),
            });
            let notice = if saved.credential_ref.is_empty() {
                "dialogs.prefill_needs_password"
            } else {
                "dialogs.prefill_from_store"
            };
            self.show_status(crate::l10n::t(notice), StatusKind::Info);
        }
        Ok(())
    }

    /// 用 QA 档案填充输入行（与用户输入完全相同的控件），密码取自环境变量。
    ///
    /// 只用于无人值守验证：不绕过对话框，也不直接调 gRPC。返回值是失败原因
    /// （例如后端没有该驱动），由调用方记录并让进程以非 0 退出。
    pub fn apply_profile(&self, profile: &QaProfile) -> Result<(), String> {
        let index = self
            .choices
            .iter()
            .position(|choice| choice.id == profile.driver)
            .ok_or_else(|| {
                format!(
                    "后端 ListDrivers 未返回驱动「{}」：档案无法生效",
                    profile.driver
                )
            })?;
        let index = u32::try_from(index).unwrap_or(0);
        self.driver_row.set_selected(index);
        // `set_selected` 在序号未变时不会触发 notify：显式再应用一次，保证字段可见性正确。
        self.apply_selection(index);

        if self
            .selected_choice()
            .is_some_and(|choice| choice.form.fields().password)
        {
            self.write_server_inputs(&ServerInputs {
                host: profile.host.clone(),
                port: profile.port.to_string(),
                database: profile.database.clone(),
                username: profile.username.clone(),
                tls_mode: profile
                    .tls_mode
                    .as_deref()
                    .and_then(TlsMode::from_config_value)
                    .unwrap_or_default(),
            });
            if let Some(password) = crate::qa::password() {
                self.password_row.set_text(&password);
            }
        } else {
            self.path_row
                .set_text(profile.path.as_deref().unwrap_or_default());
            self.read_only_row.set_active(profile.read_only);
        }
        self.name_override.replace(profile.name.clone());
        Ok(())
    }

    /// 触发与「保存并连接」按钮完全相同的回调（QA 自动化入口）。
    pub fn submit_save(self: &Rc<Self>) {
        self.request(true);
    }

    /// 触发与「测试连接」按钮完全相同的回调（QA 自动化入口）。
    pub fn submit_test(self: &Rc<Self>) {
        self.request(false);
    }

    /// 组装并校验草稿；校验失败时返回可直接展示的中文原因。
    ///
    /// 规则全部在 [`crate::driver_form::build_draft`]：本方法只做「读控件」。
    fn draft(&self) -> Result<ConnectionDraft, String> {
        let driver_id = self
            .selected_driver_id()
            .ok_or_else(|| crate::l10n::t("dialogs.pick_driver_first").to_owned())?;
        let server = self.read_server_inputs();
        let existing_profile = self.existing_profile.borrow();
        let saved_credential = existing_profile.as_ref().filter(|saved| {
            saved.driver == driver_id
                && !saved.credential_ref.is_empty()
                && server.matches_saved_server_and_user(saved)
        });
        let saved_database_changed =
            saved_credential.is_some_and(|saved| server.database.trim() != saved.database.trim());
        let credential_ref = saved_credential
            .filter(|_| !saved_database_changed)
            .map(|saved| saved.credential_ref.clone());
        let input = FormInput {
            driver_id: driver_id.to_owned(),
            host: server.host,
            port: server.port,
            database: server.database,
            username: server.username,
            file_path: self.path_row.text().to_string(),
            read_only: self.read_only_row.is_active(),
            existing_only: self.existing_file.borrow().is_some(),
            tls_mode: server.tls_mode,
            credential_ref,
            saved_database_changed,
            password: self.password_row.text().to_string(),
            name_override: self.name_override.borrow().clone(),
        };
        let mut draft = driver_form::build_draft(&input)?;
        // 别名是纯客户端字段（不进 gRPC 参数）：在这里补，`driver_form` 不管它。
        draft.alias = self.alias_row.text().trim().to_owned();
        draft.existing_profile = existing_profile.clone();
        draft.file_identity = self.existing_file.borrow().clone();
        Ok(draft)
    }

    /// 校验 → 置为进行中 → 调用注册的回调。
    fn request(self: &Rc<Self>, save: bool) {
        let draft = match self.draft() {
            Ok(draft) => draft,
            Err(message) => {
                self.show_status(&message, StatusKind::Error);
                return;
            }
        };
        let handler = if save {
            self.save_handler.borrow().clone()
        } else {
            self.test_handler.borrow().clone()
        };
        let Some(handler) = handler else {
            self.show_status(
                crate::l10n::t("dialogs.internal_no_handler"),
                StatusKind::Error,
            );
            return;
        };
        self.pending_test.set((!save).then(Uuid::new_v4));
        // Preserve the dialog until the worker settles a dispatched save.
        self.dialog.set_can_close(!save);
        self.set_pending(true);
        self.show_status(
            if save {
                crate::l10n::t("startup.desc_saving")
            } else {
                crate::l10n::t("startup.desc_testing")
            },
            StatusKind::Info,
        );
        handler(draft);
    }
}

/// 按驱动能力生成 TLS 下拉框的标签，并给出 `current` 档位在新列表里的序号。
///
/// 遇到目标驱动不支持的加密档位时选其完整校验，仍尊重显式禁用。
fn tls_model_for(
    current: TlsMode,
    capabilities: &[String],
    modes: &[TlsMode],
) -> (Vec<String>, u32) {
    let labels: Vec<String> = modes
        .iter()
        .map(|mode| mode.label_for(capabilities))
        .collect();
    let selected = modes
        .iter()
        .position(|mode| *mode == current)
        .or_else(|| modes.iter().position(|mode| *mode == TlsMode::VerifyFull))
        .unwrap_or(0);
    (labels, u32::try_from(selected).unwrap_or(0))
}

/// TLS 行的副标题：只有「选了 `verify-ca` 且驱动做不到只校链」时才有说明。
///
/// 其余情况返回空串，让行副标题不占位。判断依据是驱动能力串，不认驱动的具体
/// ID：将来支持 chain-only 的驱动不需要在前端再加分支。
fn tls_subtitle_for(mode: TlsMode, capabilities: &[String]) -> &'static str {
    if mode != effective_tls_mode(mode, capabilities) {
        crate::l10n::t("dialogs.tls_chain_note")
    } else {
        ""
    }
}

fn effective_tls_mode(mode: TlsMode, capabilities: &[String]) -> TlsMode {
    if mode == TlsMode::VerifyCa && !supports_chain_only_verify_ca(capabilities) {
        TlsMode::VerifyFull
    } else {
        mode
    }
}

/// 打开系统文件选择器，把选中的路径写进输入行。
///
/// 用 `GtkFileDialog`（GTK 4.10+，本工程已启用 `v4_16`）：对话框是 `AdwDialog`
/// 而不是 `gtk::Window`，因此不传父窗口（GTK 允许），避免为了一个父窗口引入
/// 额外的 surface 依赖。
fn open_file_chooser(path_row: &adw::EntryRow) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(crate::l10n::t("dialogs.file_filter_name")));
    for pattern in ["*.db", "*.sqlite", "*.sqlite3"] {
        filter.add_pattern(pattern);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title(crate::l10n::t("dialogs.file_chooser_title"))
        .modal(true)
        .filters(&filters)
        .build();
    let path_row = path_row.clone();
    dialog.open(
        None::<&gtk::Window>,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(file) => {
                let Some(path) = file.path() else {
                    eprintln!("[sqarvo-desktop] 所选文件没有本地路径（非本地文件），忽略");
                    return;
                };
                path_row.set_text(&path.display().to_string());
            }
            Err(error) => {
                // 用户取消不算错误：只有真的失败才记一行。
                if !error.matches(gtk::DialogError::Dismissed)
                    && !error.matches(gtk::DialogError::Cancelled)
                    && !error.matches(gio::IOErrorEnum::Cancelled)
                {
                    eprintln!("[sqarvo-desktop] 选择数据库文件失败");
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_text_is_multi_line_and_keeps_code() {
        // 这只是文案形状检查（不构造 GTK）：主标题 + 后端文案 + 稳定错误码。
        let failure = ConnectionFailure::AuthFailed {
            message: "数据库认证失败（用户名或密码错误）".to_owned(),
        };
        let rendered = format!(
            "{}\n{} [{}]",
            failure.headline(),
            failure.detail(),
            failure.code()
        );
        assert!(rendered.contains("认证失败"));
        assert!(rendered.contains("mariadb.auth_failed"));
        assert_eq!(rendered.lines().count(), 2);
    }

    /// 测试用驱动摘要。
    fn driver(driver_id: &str, display_name: &str, capabilities: &[&str]) -> DriverSummary {
        DriverSummary {
            driver_id: driver_id.to_owned(),
            display_name: display_name.to_owned(),
            version: "0.1.0".to_owned(),
            capabilities: capabilities.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    /// 注册表组件 dialogs.connection.driver、dialogs.connection.fields、
    /// dialogs.connection.fields.port、dialogs.connection.fields.database、
    /// dialogs.connection.fields.password、dialogs.connection.fields.tls。
    /// 合成注册表只验表单与请求映射，不连接数据库。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn registered_server_drivers_use_their_own_connection_parameters() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let dialog = ConnectionDialog::build(&[
                driver("mysql", "MySQL", &[]),
                driver("postgresql", "PostgreSQL", &[]),
                driver("sqlserver", "SQL Server", &[]),
                driver("oracle", "Oracle", &[]),
                driver("sqlite", "SQLite", &[]),
            ]);
            assert_eq!(dialog.selected_driver_id(), Some("mysql"));
            assert_eq!(
                dialog
                    .choices
                    .iter()
                    .map(|choice| choice.id.as_str())
                    .collect::<Vec<_>>(),
                ["mysql", "postgresql", "sqlserver", "sqlite"],
            );
            assert_eq!(dialog.port_row.text(), "3306");
            dialog.tls_row.set_selected(TlsMode::Disabled.index());
            dialog.driver_row.set_selected(1);
            assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::VerifyFull);
            dialog.driver_row.set_selected(0);
            dialog.tls_row.set_selected(TlsMode::VerifyCa.index());
            dialog.port_row.set_text("13306");
            dialog.password_row.set_text("synthetic-password");
            assert_eq!(
                dialog.database_row.title(),
                crate::l10n::t("dialogs.row_database")
            );

            for (index, id, port) in [(1, "postgresql", 5432), (2, "sqlserver", 1433)] {
                dialog.driver_row.set_selected(index);
                assert_eq!(dialog.selected_driver_id(), Some(id));
                assert_eq!(dialog.port_row.text(), port.to_string());
                assert!(dialog.port_row.is_visible());
                assert!(dialog.database_row.is_visible());
                assert!(dialog.password_row.is_visible());
                assert!(!dialog.path_row.is_visible());
                assert_ne!(
                    dialog.database_row.title(),
                    crate::l10n::t("dialogs.row_database")
                );
                assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::VerifyFull);
                assert_eq!(dialog.tls_row.model().unwrap().n_items(), 2);
                assert!(dialog.password_row.text().is_empty());
                dialog.username_row.set_text("synthetic-user");
                dialog.password_row.set_text("synthetic-password");
                let draft = dialog.draft().unwrap();
                assert!(draft.needs_credential());
                let params = draft.params("synthetic-reference");
                assert_eq!(params.driver_id, id);
                assert_eq!(params.port, port);
                assert_eq!(params.credential_ref, "synthetic-reference");
                assert!(params.database.is_empty());
            }
            dialog.driver_row.set_selected(1);
            dialog.tls_row.set_selected(1);
            assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::Disabled);
            dialog.driver_row.set_selected(2);
            assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::VerifyFull);
            dialog.tls_row.set_selected(1);
            assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::Required);
            let tls_items = dialog
                .tls_row
                .model()
                .unwrap()
                .downcast::<gtk::StringList>()
                .unwrap();
            assert_eq!(
                tls_items.string(1).as_deref(),
                Some(crate::l10n::t("dialogs.tls_sqlserver_required"))
            );

            let saved = SavedConnection {
                driver: "mysql".into(),
                host: "localhost".into(),
                port: 13307,
                database: "example".into(),
                username: "synthetic-user".into(),
                credential_ref: "existing-reference".into(),
                tls_mode: "verify-ca".into(),
                tls_server_name: "original.example".into(),
                ..Default::default()
            };
            dialog.apply_saved(&saved).unwrap();
            assert_eq!(dialog.port_row.text(), "13307");
            assert!(dialog.password_row.text().is_empty());
            let draft = dialog.draft().unwrap();
            assert_eq!(draft.database, "example");
            assert_eq!(draft.credential_ref.as_deref(), Some("existing-reference"));
            dialog.driver_row.set_selected(1);
            dialog.host_row.set_text("other.example");
            dialog.port_row.set_text("15432");
            dialog.database_row.set_text("other_db");
            dialog.username_row.set_text("other_user");
            dialog.tls_row.set_selected(1);
            assert_eq!(
                dialog.draft().unwrap_err(),
                crate::l10n::t("dialogs.form_password_required")
            );
            dialog.driver_row.set_selected(0);
            let restored = dialog.draft().unwrap();
            assert_eq!(restored.host, saved.host);
            assert_eq!(restored.port, saved.port);
            assert_eq!(restored.database, saved.database);
            assert_eq!(restored.username, saved.username);
            assert_eq!(restored.tls_mode, TlsMode::VerifyCa);
            assert_eq!(
                restored.params("existing-reference").tls_server_name,
                saved.tls_server_name
            );
            assert_eq!(
                restored.credential_ref.as_deref(),
                Some("existing-reference")
            );

            for (row, value, original, message) in [
                (
                    &dialog.port_row,
                    "13308",
                    "13307",
                    "dialogs.form_password_required",
                ),
                (
                    &dialog.database_row,
                    "changed_db",
                    saved.database.as_str(),
                    "dialogs.form_password_required_database_changed",
                ),
                (
                    &dialog.username_row,
                    "changed_user",
                    saved.username.as_str(),
                    "dialogs.form_password_required",
                ),
            ] {
                row.set_text(value);
                assert_eq!(dialog.draft().unwrap_err(), crate::l10n::t(message));
                row.set_text(original);
            }

            dialog.host_row.set_text("changed.example");
            dialog.driver_row.set_selected(1);
            dialog.driver_row.set_selected(0);
            assert_eq!(dialog.host_row.text(), "changed.example");
            assert_eq!(
                dialog.draft().unwrap_err(),
                crate::l10n::t("dialogs.form_password_required")
            );
        });
    }

    /// 注册表组件 dialogs.connection.fields.port、dialogs.connection.fields.tls。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn sqlite_profile_does_not_overwrite_server_fields() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let dialog = ConnectionDialog::build(&[
                driver("postgresql", "PostgreSQL", &[]),
                driver("sqlite", "SQLite", &[]),
            ]);
            dialog
                .apply_saved(&SavedConnection {
                    driver: "sqlite".into(),
                    host: ":memory:".into(),
                    file_path: ":memory:".into(),
                    tls_mode: "disabled".into(),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(dialog.draft().unwrap().params("").port, 0);
            dialog.driver_row.set_selected(0);
            assert_eq!(dialog.host_row.text(), "127.0.0.1");
            assert_eq!(dialog.port_row.text(), "5432");
            assert_eq!(dialog.read_server_inputs().tls_mode, TlsMode::VerifyFull);
        });
    }

    /// 注册表组件 dialogs.connection.actions.test、dialogs.connection.status。
    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn late_test_reply_preserves_the_current_dialog_operation() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let window = adw::Window::new();
            window.present();
            let drivers = [driver("sqlite", "SQLite", &[])];
            let original = ConnectionDialog::build(&drivers);
            original.path_row.set_text(":memory:");
            original.set_test_handler(Rc::new(|_| {}));
            original.present(&window);
            original.test_button.emit_clicked();
            let original_request = original.pending_test().unwrap();
            original.close();
            assert!(!original.is_open());

            let current = ConnectionDialog::build(&drivers);
            current.path_row.set_text(":memory:");
            current.set_save_handler(Rc::new(|_| {}));
            current.present(&window);
            current.save_button.emit_clicked();
            let saving = crate::l10n::t("startup.desc_saving");
            assert_eq!(current.observed_status(), saving);

            let report = TestReport {
                credential_ref: "stale-reference".to_owned(),
                latency_millis: 1,
                server_version: "Synthetic".to_owned(),
                warnings: Vec::new(),
            };
            current.finish_test(original_request, Ok(report.clone()));
            assert!(!current.path_row.is_sensitive());
            assert!(!current.save_button.is_sensitive());
            assert_eq!(current.observed_status(), saving);
            assert!(current.draft().unwrap().credential_ref.is_none());

            current.set_pending(false);
            current.set_test_handler(Rc::new(|_| {}));
            current.test_button.emit_clicked();
            let current_request = current.pending_test().unwrap();
            current.finish_test(original_request, Ok(report));
            assert!(!current.path_row.is_sensitive());
            assert_eq!(
                current.observed_status(),
                crate::l10n::t("startup.desc_testing")
            );
            current.finish_test(
                current_request,
                Err(ConnectionFailure::backend_unavailable()),
            );
            assert!(current.path_row.is_sensitive());
            assert!(current.observed_status().contains("backend.unavailable"));
            current.close();
            window.close();
        });
    }

    #[test]
    fn driver_choice_uses_registered_display_name_and_form() {
        let choice = DriverChoice::from_summary(&driver("mariadb", "MariaDB", &[])).unwrap();
        assert_eq!(choice.form, FormDriver::MariaDb);
        assert_eq!(choice.label, "MariaDB（mariadb）");
        assert!(DriverChoice::from_summary(&driver("oracle", "Oracle", &[])).is_none());
    }

    /// 注册表组件 dialogs.connection、dialogs.connection.driver。
    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn unsupported_only_registry_cannot_prefill_or_submit() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            let dialog = ConnectionDialog::build(&[driver("oracle", "Oracle", &[])]);
            let saved = SavedConnection {
                driver: "oracle".to_owned(),
                ..Default::default()
            };
            assert!(dialog.apply_saved(&saved).unwrap_err().contains("oracle"));
            assert!(dialog.selected_driver_id().is_none());
            assert_eq!(
                dialog.observed_status(),
                crate::l10n::t("dialogs.no_drivers_status"),
            );
            assert!(!dialog.driver_row.is_sensitive());
            assert!(!dialog.test_button.is_sensitive());
            assert!(!dialog.save_button.is_sensitive());
        });
    }

    #[test]
    fn verify_ca_label_marks_degradation_only_without_chain_only_capability() {
        // MariaDB：能力串不含 `tls_verify_ca_chain_only` → verify-ca 实为 verify-full。
        let mariadb = driver("mariadb", "MariaDB", &[]);
        let (labels, _) = tls_model_for(TlsMode::VerifyCa, &mariadb.capabilities, &TlsMode::ALL);
        let verify_ca = &labels[TlsMode::VerifyCa.index() as usize];
        assert!(verify_ca.contains("等同 verify-full"), "{verify_ca}");

        // 声明了 chain-only 的驱动：标注必须自动消失，不能按驱动 ID 硬编码。
        let chain_only = driver("postgresql", "PostgreSQL", &["tls_verify_ca_chain_only"]);
        let (labels, _) = tls_model_for(TlsMode::VerifyCa, &chain_only.capabilities, &TlsMode::ALL);
        assert_eq!(
            labels[TlsMode::VerifyCa.index() as usize],
            TlsMode::VerifyCa.label()
        );
        assert!(
            !labels
                .iter()
                .any(|label| label.contains("等同 verify-full")),
            "{labels:?}"
        );
        // 其余四档在两种驱动下文案都不变（能力只影响 verify-ca）。
        for mode in [
            TlsMode::Disabled,
            TlsMode::Preferred,
            TlsMode::Required,
            TlsMode::VerifyFull,
        ] {
            assert_eq!(
                labels[mode.index() as usize],
                mode.label_for(&mariadb.capabilities)
            );
        }
    }

    #[test]
    fn tls_selection_maps_to_same_mode_after_driver_switch() {
        let mariadb = driver("mariadb", "MariaDB", &[]);
        let chain_only = driver("postgresql", "PostgreSQL", &["tls_verify_ca_chain_only"]);
        for mode in TlsMode::ALL {
            // 选中档位 → 新列表序号的映射必须回到同一个档位（标签变长变短都不许错位）。
            let (labels, selected) = tls_model_for(mode, &mariadb.capabilities, &TlsMode::ALL);
            assert_eq!(TlsMode::from_index(selected), mode);
            assert_eq!(labels.len(), TlsMode::ALL.len());
            assert_eq!(
                labels[selected as usize],
                mode.label_for(&mariadb.capabilities)
            );

            // 切到另一个驱动：重建后仍是同一档位，且标签取自新驱动。
            let (labels, selected) = tls_model_for(
                TlsMode::from_index(selected),
                &chain_only.capabilities,
                &TlsMode::ALL,
            );
            assert_eq!(TlsMode::from_index(selected), mode);
            assert_eq!(
                labels[selected as usize],
                mode.label_for(&chain_only.capabilities)
            );
        }
        // 换 model 后 `selected` 会变成无效位置：此时回落到默认档，不越界。
        assert_eq!(TlsMode::from_index(u32::MAX), TlsMode::Preferred);
    }

    #[test]
    fn verify_ca_subtitle_only_shows_when_chain_only_is_unavailable() {
        let mariadb = driver("mariadb", "MariaDB", &[]);
        let chain_only = driver("postgresql", "PostgreSQL", &["tls_verify_ca_chain_only"]);
        assert_eq!(
            tls_subtitle_for(TlsMode::VerifyCa, &mariadb.capabilities),
            "本驱动无法只校验证书链：仍会校验主机名"
        );
        assert!(
            tls_subtitle_for(TlsMode::VerifyCa, &chain_only.capabilities).is_empty(),
            "支持 chain-only 的驱动不该出现退化说明"
        );
        // 别的档位不谈「只校链」，副标题必须是空的。
        for mode in [
            TlsMode::Disabled,
            TlsMode::Preferred,
            TlsMode::Required,
            TlsMode::VerifyFull,
        ] {
            assert!(tls_subtitle_for(mode, &mariadb.capabilities).is_empty());
        }
    }
}
