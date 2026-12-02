//! 导出交互（#120 / v0.2.5 SQL 导出）：种类 → 范围 → 文件选择 → 口径确认 →
//! 覆盖确认 → 进度/取消 → 完成提示。
//!
//! 真正写文件的是 [`export::ExportSink`]（临时文件 → 成功后改名）。本模块只做：
//!
//! - **三种出口（[`ExportKind`]）**：CSV、一行一条 INSERT 的 SQL 脚本、转储表
//!   （建表语句 + 全部数据的 INSERT）。表标签三种都给；查询结果只给前两种，范围
//!   固定「已加载的行」（结果集没有「整张表」语义）。
//! - **范围如实陈述，由用户显式选择**：表数据的导出先问「当前页 / 整张表」——默认
//!   当前页，整张表是显式动作；查询结果写「已加载的 N 行」，客户端上限 / 仍在加载 /
//!   取消时明说「文件不是全部结果」。转储表天然是整表，不再问范围。
//! - **逐行写、可取消**：
//!   - 当前页 / 查询结果：每条 `glib` 定时回调最多写 [`ROWS_PER_TICK`] 行，取消标志
//!     在行与行之间检查；取消后丢弃 sink，临时文件由它的 `Drop` 删除。
//!   - 整张表：交给 worker 侧的后台线程 offset 逐页读取、流式写入同一个文件（见
//!     [`crate::backend::worker::Command::ExportTable`]）；界面只轮询进度与结果，
//!     不碰 RPC、不碰磁盘。取消是置位一个 `Arc<AtomicBool>`（幂等：重复取消不报错）。
//!     转储表的建表语句也在这个线程里读（DDL 与数据同一个会话）。
//! - **默认不覆盖**：目标已存在时必须再经过一次「覆盖已有文件？」确认。
//! - 成功后给出**可选中的完整路径**与「复制路径」按钮。
//!
//! 行数据来源：查询结果按位置从 `ResultsView` 取（不复制整份结果）；表当前页在
//! 建立计划时取一份 `Vec<Vec<ColumnValue>>` 快照（最多一页，`TABLE_PAGE_SIZE` 行），
//! 导出期间即使刷新页面也不会写出半新半旧的数据；整表导出不使用这份快照——它读的是
//! 数据库里**已提交**的值，所以确认框会明确说「本页未提交编辑不在文件中」。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;

use crate::backend::worker::Command;
use crate::data_page::DataPage;
use crate::export::{
    self, ExportProgress, ExportRow, ExportSink, Field, FormatOptions, TargetState,
};
use crate::l10n;
use crate::layout::{Gap, gap};
use crate::proto::common::v1::ColumnValue;
use crate::results::{ResultsView, RunState};

/// 每个定时回调写多少行：几百行的格式化 + 写盘在毫秒级，GTK 仍能处理取消点击。
const ROWS_PER_TICK: usize = 512;

/// 整表导出时界面轮询进度 / 结果的间隔（进度事件本身按页限流）。
const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 导出数据来源。
#[derive(Clone)]
pub enum ExportSource {
    /// 查询结果标签：按位置读取已加载行。
    Query(Rc<ResultsView>),
    /// 表数据标签：建立计划时取当前页的值快照。
    Table(Rc<DataPage>),
    /// 对象树里的表：**没有标签**，只有「转储表」（整表 + 建表语句）。
    ///
    /// 它不走标签会话：行由 worker 用对象引用里的浏览会话按 offset 逐页读，
    /// 列名与建表语句也在后台线程里读（同一会话，不会跨连接错位）。
    Object {
        /// 目标表（含浏览会话 ID）。
        reference: Box<crate::proto::services::v1::ObjectRef>,
        /// 驱动 ID（SQL 引号风格）。
        driver: String,
    },
}

/// 导出种类（工具条菜单里的项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// CSV（RFC 4180）。
    Csv,
    /// 一行一条 `INSERT INTO … VALUES (…);` 的 SQL 脚本。
    Insert,
    /// 转储表：建表语句 + 全部数据的 INSERT（固定整表，不再问范围）。
    Dump,
}

impl ExportKind {
    /// 真正写出的格式（转储表也是 INSERT 脚本，只是多了建表语句）。
    #[must_use]
    fn format(self) -> export::Format {
        match self {
            Self::Csv => export::Format::Csv,
            Self::Insert | Self::Dump => export::Format::InsertSql,
        }
    }

    /// 界面文案里的写法（对话框标题 / 完成提示）。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Insert => l10n::t("dialogs.export_kind_insert"),
            Self::Dump => l10n::t("dialogs.export_kind_dump"),
        }
    }

    /// 是否在文件头写建表语句。
    #[must_use]
    fn with_ddl(self) -> bool {
        self == Self::Dump
    }
}

/// 导出的范围说明（界面文案的唯一来源）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportScope {
    /// 查询结果：`partial` 为 `Some(原因)` 时必须明说「不是全部结果」。
    Query {
        /// 结果集身份变更后停止读取旧导出计划。
        revision: u64,
        /// Draft revision used to avoid exporting a mix of different local values.
        draft_revision: Option<u64>,
        /// Each exclusion is expressed in the numbering of exported rows.
        /// Repeated offsets correspond to adjacent deleted source rows.
        exclusions: Vec<usize>,
        dirty_rows: usize,
        has_insert: bool,
        /// 已加载行数。
        loaded: u64,
        /// 为什么不是全部（`None` = 已读完整个结果集）。
        partial: Option<&'static str>,
    },
    /// 表数据：当前 offset 页。
    TablePage {
        /// 页码（1 起）。
        page_index: u64,
        /// 本页第一行的行号（1 起）。
        first_row: u64,
        /// 本页导出的行数。
        loaded: usize,
        /// 有未提交编辑的行数（导出的是当前值）。
        dirty_rows: usize,
        /// 是否有「新增行」草稿（不在文件里）。
        has_insert: bool,
    },
    /// 整张表：按当前排序与筛选 offset 逐页读取（不设行数上限，可取消）。
    TableAll {
        /// 页面已知的总行数（总数未知 / 未统计时为 `None`，此时不编造）。
        total: Option<u64>,
        /// 本页有未提交编辑的行数（整表读的是数据库已提交值，不含这些编辑）。
        dirty_rows: usize,
        /// 是否有「新增行」草稿（不在文件里）。
        has_insert: bool,
    },
}

impl ExportScope {
    /// 是否是整张表（走后台分页线程，而不是界面逐行写）。
    #[must_use]
    pub fn is_whole_table(&self) -> bool {
        matches!(self, Self::TableAll { .. })
    }

    /// 一行范围描述（确认对话框标题下方与完成提示都用它）。
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::Query { loaded, .. } => l10n::tf(
                "dialogs.export_scope_query",
                &[("loaded", loaded.to_string())],
            ),
            Self::TablePage {
                page_index,
                first_row,
                loaded,
                ..
            } => l10n::tf(
                "dialogs.export_scope_table_page",
                &[
                    ("page_index", page_index.to_string()),
                    ("first_row", first_row.to_string()),
                    ("loaded", loaded.to_string()),
                ],
            ),
            Self::TableAll {
                total: Some(total), ..
            } => l10n::tf(
                "dialogs.export_scope_table_all",
                &[("total", total.to_string())],
            ),
            Self::TableAll { total: None, .. } => {
                l10n::t("dialogs.export_scope_table_all_unknown").to_owned()
            }
        }
    }

    /// 必须展示的「不是全部」说明（没有就返回 `None`）。
    #[must_use]
    pub fn partial_note(&self) -> Option<String> {
        match self {
            Self::Query {
                partial: Some(reason),
                loaded,
                ..
            } => Some(l10n::tf(
                "dialogs.export_partial_query",
                &[
                    ("loaded", loaded.to_string()),
                    ("reason", (*reason).to_owned()),
                ],
            )),
            Self::Query { partial: None, .. } => None,
            Self::TablePage { .. } => Some(l10n::t("dialogs.export_partial_page").to_owned()),
            // 整表导出就是全部行：没有「不是全部」的说明，但它有别的必须说明的事。
            Self::TableAll { .. } => None,
        }
    }

    /// 表页 / 整表的编辑态说明（查询结果没有）。
    fn table_note(&self) -> Option<String> {
        match self {
            Self::Query {
                dirty_rows,
                has_insert,
                ..
            }
            | Self::TablePage {
                dirty_rows,
                has_insert,
                ..
            } => {
                let mut notes = Vec::new();
                if *dirty_rows > 0 {
                    notes.push(l10n::tf(
                        "dialogs.export_note_page_dirty",
                        &[("dirty_rows", dirty_rows.to_string())],
                    ));
                }
                if *has_insert {
                    notes.push(l10n::t("dialogs.export_note_insert_draft").to_owned());
                }
                if notes.is_empty() {
                    None
                } else {
                    Some(notes.join("\n"))
                }
            }
            Self::TableAll {
                dirty_rows,
                has_insert,
                ..
            } => {
                let mut notes = Vec::new();
                if *dirty_rows > 0 {
                    notes.push(l10n::tf(
                        "dialogs.export_note_all_dirty",
                        &[("dirty_rows", dirty_rows.to_string())],
                    ));
                }
                if *has_insert {
                    notes.push(l10n::t("dialogs.export_note_insert_draft").to_owned());
                }
                if notes.is_empty() {
                    None
                } else {
                    Some(notes.join("\n"))
                }
            }
        }
    }
}

/// 一次导出的完整计划（行数、表头、范围、表页值快照）。
pub struct ExportPlan {
    /// 表头（不含行号列）。
    pub titles: Vec<String>,
    /// 行数。
    pub row_count: usize,
    /// 被服务端截断的单元格数（确认对话框要警告）。
    pub truncated_cells: u64,
    /// 范围说明。
    pub scope: ExportScope,
    /// 表数据页的行快照；查询结果为 `None`（按需从 `ResultsView` 读）。
    table_rows: Option<Vec<Vec<ColumnValue>>>,
}

impl ExportSource {
    fn same_query_result(&self, plan: &ExportPlan) -> bool {
        match (self, &plan.scope) {
            (
                Self::Query(results),
                ExportScope::Query {
                    revision,
                    draft_revision,
                    ..
                },
            ) => {
                results.result_revision() == *revision
                    && results.edit().map(|edit| edit.revision()) == *draft_revision
            }
            _ => true,
        }
    }

    /// 建立导出计划（不写任何文件）。查询结果只读列名与计数，不复制行。
    #[must_use]
    pub fn plan(&self) -> ExportPlan {
        match self {
            Self::Query(results) => {
                let edit = results.edit();
                let exclusions: Vec<_> = edit.as_ref().map_or_else(Vec::new, |edit| {
                    edit.removed_indices()
                        .into_iter()
                        .enumerate()
                        .map(|(skipped, source)| source - skipped)
                        .collect()
                });
                let loaded = results.rows_len() - exclusions.len();
                let partial = match results.state() {
                    RunState::Complete | RunState::Idle => None,
                    RunState::Limited => Some(l10n::t("dialogs.export_reason_limited")),
                    RunState::Streaming => Some(l10n::t("dialogs.export_reason_streaming")),
                    RunState::Cancelling => Some(l10n::t("tabs.query_state_cancelling")),
                    RunState::CancelUnconfirmed => {
                        Some(l10n::t("tabs.query_state_cancel_unconfirmed"))
                    }
                    RunState::Cancelled => Some(l10n::t("dialogs.export_reason_cancelled")),
                    RunState::Error => Some(l10n::t("dialogs.export_reason_error")),
                    RunState::Disconnected => Some(l10n::t("dialogs.export_reason_disconnected")),
                    RunState::Empty | RunState::NoResultSet => {
                        Some(l10n::t("dialogs.export_reason_empty"))
                    }
                    RunState::Loading => Some(l10n::t("dialogs.export_reason_loading")),
                    RunState::Undelivered => Some(l10n::t("dialogs.export_reason_undelivered")),
                };
                ExportPlan {
                    titles: results.column_names(),
                    row_count: loaded,
                    truncated_cells: results.truncated_cells(),
                    scope: ExportScope::Query {
                        revision: results.result_revision(),
                        draft_revision: edit.as_ref().map(|edit| edit.revision()),
                        exclusions,
                        dirty_rows: edit.as_ref().map_or(0, |edit| edit.dirty_rows()),
                        has_insert: edit.as_ref().is_some_and(|edit| edit.has_insert()),
                        loaded: loaded as u64,
                        partial,
                    },
                    table_rows: None,
                }
            }
            Self::Table(data) => {
                let rows = data.export_values();
                let truncated_cells = rows
                    .iter()
                    .flat_map(|row| row.iter())
                    .filter(|value| value.truncated)
                    .count() as u64;
                let pager = data.pager_state();
                let (dirty_rows, has_insert) = data.export_edit_summary();
                ExportPlan {
                    titles: data.export_columns(),
                    row_count: rows.len(),
                    truncated_cells,
                    scope: ExportScope::TablePage {
                        page_index: pager.page_index(),
                        first_row: pager.first_row(),
                        loaded: rows.len(),
                        dirty_rows,
                        has_insert,
                    },
                    table_rows: Some(rows),
                }
            }
            // 对象树里的表没有「当前页」这个概念：计划就是整表。
            Self::Object { .. } => self.plan_whole_table(),
        }
    }

    /// 按位置取一行的导出字段与截断列（下标与表头对齐）。
    fn row_fields(&self, plan: &ExportPlan, index: usize) -> ExportRow {
        let width = plan.titles.len();
        let empty = || ExportRow {
            fields: vec![Field::Null; width],
            values: vec![ColumnValue::default(); width],
            truncated_columns: Vec::new(),
        };
        let build = |values: &[ColumnValue]| ExportRow::from_values(values, width);
        match self {
            Self::Query(results) => {
                let ExportScope::Query { exclusions, .. } = &plan.scope else {
                    return empty();
                };
                let skipped = exclusions.partition_point(|offset| *offset <= index);
                results
                    .row_at(index + skipped)
                    .map_or_else(empty, |row| build(&row.values))
            }
            Self::Table(_) => plan.table_rows.as_ref().map_or_else(empty, |rows| {
                rows.get(index).map_or_else(empty, |values| build(values))
            }),
            // 对象树的转储一律走整表后台线程，不会逐行读这里。
            Self::Object { .. } => empty(),
        }
    }

    /// 建立「整张表」的计划：只读列名、总数与编辑态，**不**复制任何行。
    ///
    /// 行由 worker 侧按当前排序/筛选 offset 逐页读取，界面不持有整表快照。
    #[must_use]
    pub fn plan_whole_table(&self) -> ExportPlan {
        match self {
            // 查询结果没有「整表」语义：退回已加载行（范围对话框不会提供这一项）。
            Self::Query(_) => self.plan(),
            Self::Table(data) => {
                let total = data.pager_state().total;
                let total = if total.is_known() {
                    Some(total.rows)
                } else {
                    None
                };
                let (dirty_rows, has_insert) = data.export_edit_summary();
                ExportPlan {
                    titles: data.export_columns(),
                    row_count: 0,
                    truncated_cells: 0,
                    scope: ExportScope::TableAll {
                        total,
                        dirty_rows,
                        has_insert,
                    },
                    table_rows: None,
                }
            }
            // 没有标签：列名与总数都在后台线程里读（这里不编造）。
            Self::Object { .. } => ExportPlan {
                titles: Vec::new(),
                row_count: 0,
                truncated_cells: 0,
                scope: ExportScope::TableAll {
                    total: None,
                    dirty_rows: 0,
                    has_insert: false,
                },
                table_rows: None,
            },
        }
    }

    /// 目标表的对象引用（整表导出用它定位所属标签的会话；查询结果为 `None`）。
    #[must_use]
    pub fn object_reference(&self) -> Option<crate::proto::services::v1::ObjectRef> {
        match self {
            Self::Query(_) => None,
            Self::Table(data) => data.table_reference(),
            Self::Object { reference, .. } => Some((**reference).clone()),
        }
    }

    /// SQL 导出的目标表（表名 + 方言 + 可选的文件头说明）。
    ///
    /// - 表数据：表名与驱动都来自这个标签，含义明确。
    /// - 查询结果：使用驱动证实的目标。缺少证明时使用带说明的 `result` 占位名。
    #[must_use]
    pub fn sql_table(&self) -> Option<crate::export::SqlTable> {
        match self {
            Self::Table(data) => {
                let object = data.table_reference()?;
                Some(crate::export::SqlTable {
                    name: object.name,
                    dialect: crate::export::SqlDialect::from_driver(
                        data.driver_id().as_deref().unwrap_or(""),
                    ),
                    comment: None,
                    prelude: None,
                })
            }
            Self::Object { reference, driver } => Some(crate::export::SqlTable {
                name: reference.name.clone(),
                dialect: crate::export::SqlDialect::from_driver(driver),
                comment: None,
                prelude: None,
            }),
            Self::Query(results) => {
                let detected = results.edit().map(|edit| edit.object.name.clone());
                let comment = detected
                    .is_none()
                    .then(|| l10n::t("dialogs.export_sql_table_comment").to_owned());
                Some(crate::export::SqlTable {
                    name: detected.unwrap_or_else(|| "result".to_owned()),
                    dialect: results.dialect(),
                    comment,
                    prelude: None,
                })
            }
        }
    }
}

/// 导出范围（表数据点 EX 时先选它；查询结果没有这个选择）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportRange {
    /// 当前页 / 已加载的行：界面逐行写，与 #120 的行为一致。
    Page,
    /// 整张表：worker 侧按当前排序与筛选 offset 逐页读取，流式写同一个文件。
    WholeTable,
}

/// 入口（导出菜单 / 菜单项 / 快捷键）：按种类分派。
///
/// 表数据先选范围（转储表例外：它天然是整表）；查询结果直接选目标文件。
pub fn begin(parent: &gtk::Widget, source: ExportSource, kind: ExportKind) {
    match (&source, kind) {
        // 转储表：整表 + 建表语句，没有「当前页」这个选项。
        (ExportSource::Table(_), ExportKind::Dump) => {
            if source.object_reference().is_none() {
                show_notice(
                    parent,
                    l10n::t("dialogs.export_notice_dump_no_table_title"),
                    l10n::t("dialogs.export_notice_dump_no_table_body"),
                );
                return;
            }
            eprintln!(
                "[export] 转储表：{}（整表 + 建表语句）",
                source
                    .sql_table()
                    .map_or_else(|| "未知表".to_owned(), |table| table.name)
            );
            let plan = Rc::new(source.plan_whole_table());
            pick_target(parent, source, plan, kind, false);
        }
        // 对象树里的表：只有一个出口——转储表（整表 + 建表语句）。
        (ExportSource::Object { .. }, _) => {
            eprintln!(
                "[export] 对象树转储表：{}（整表 + 建表语句）",
                source
                    .sql_table()
                    .map_or_else(|| "未知表".to_owned(), |table| table.name)
            );
            let plan = Rc::new(source.plan_whole_table());
            pick_target(parent, source, plan, ExportKind::Dump, false);
        }
        // 查询结果：没有「整表」语义，范围固定为已加载行。
        (ExportSource::Query(_), _) => {
            let plan = source.plan();
            if plan.row_count == 0 {
                show_notice(
                    parent,
                    l10n::t("dialogs.export_notice_no_rows_title"),
                    l10n::t("dialogs.export_notice_query_no_rows_body"),
                );
                return;
            }
            pick_target(parent, source, Rc::new(plan), kind, false);
        }
        // 表数据：先选范围（当前页 / 整张表）。
        (ExportSource::Table(_), _) => choose_range(parent, source, kind),
    }
}

/// 对象树右键「转储表」的入口：没有标签，直接按对象引用 + 会话转储。
///
/// `driver` 决定 SQL 引号风格（由树的连接注册表按会话查得）；空串按标准写法。
pub fn begin_object_dump(
    parent: &gtk::Widget,
    reference: crate::proto::services::v1::ObjectRef,
    driver: &str,
) {
    begin(
        parent,
        ExportSource::Object {
            reference: Box::new(reference),
            driver: driver.to_owned(),
        },
        ExportKind::Dump,
    );
}

/// 表数据的范围选择：默认「当前页」，整张表是显式选项（AGENTS.md / workspace-model §6.1）。
fn choose_range(parent: &gtk::Widget, source: ExportSource, kind: ExportKind) {
    // 还没打开表：连范围都没得选，直接说清楚。
    if source.object_reference().is_none() {
        show_notice(
            parent,
            l10n::t("dialogs.export_notice_no_rows_title"),
            l10n::t("dialogs.export_notice_table_not_open_body"),
        );
        return;
    }
    let page_plan = source.plan();
    let page_rows = page_plan.row_count;
    let body = l10n::tf(
        "dialogs.export_range_body",
        &[
            ("kind", kind.label().to_owned()),
            ("page_rows", page_rows.to_string()),
        ],
    );
    let dialog = adw::AlertDialog::new(Some(l10n::t("dialogs.export_range_title")), Some(&body));
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("page", l10n::t("dialogs.export_range_btn_page"));
    dialog.add_response("table", l10n::t("dialogs.export_range_btn_table"));
    // 默认是「当前页」：整张表必须是用户显式选择，不能一点 EX 就开跑。
    dialog.set_default_response(Some("page"));
    dialog.set_close_response("cancel");
    {
        let parent = parent.clone();
        let handled = Rc::new(Cell::new(false));
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if handled.replace(true) {
                return;
            }
            let range = match response {
                "page" => ExportRange::Page,
                "table" => ExportRange::WholeTable,
                _ => {
                    eprintln!("[export] 用户取消范围选择，未写任何文件");
                    return;
                }
            };
            eprintln!(
                "[export] 用户选择导出范围：{}（{}）",
                if range == ExportRange::WholeTable {
                    "整张表"
                } else {
                    "当前页"
                },
                kind.label()
            );
            let plan = match range {
                ExportRange::Page => source.plan(),
                ExportRange::WholeTable => source.plan_whole_table(),
            };
            // 明确知道没有行时如实说，不要把用户送进文件选择器再建一个只有表头的文件。
            let empty = match plan.scope {
                ExportScope::TableAll { total: Some(0), .. } => true,
                ExportScope::TableAll { .. } => false,
                _ => plan.row_count == 0,
            };
            if empty {
                show_notice(
                    &parent,
                    l10n::t("dialogs.export_notice_no_rows_title"),
                    l10n::t("dialogs.export_notice_table_empty_body"),
                );
                return;
            }
            pick_target(&parent, source.clone(), Rc::new(plan), kind, false);
        });
    }
    dialog.present(Some(parent));
}

/// 选目标文件 → 进入确认（不写任何文件）。
///
/// 过滤器、默认文件名与标题按种类给：CSV 是 `*.csv`，INSERT / 转储是 `*.sql`
/// （转储默认用 `<表名>.sql`，用户不用先删一遍默认名）。
fn pick_target(
    parent: &gtk::Widget,
    source: ExportSource,
    plan: Rc<ExportPlan>,
    kind: ExportKind,
    qa: bool,
) {
    let format = kind.format();
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(if format == export::Format::Csv {
        l10n::t("dialogs.export_filter_csv")
    } else {
        l10n::t("dialogs.export_filter_sql")
    }));
    filter.add_pattern(&format!("*.{}", format.extension()));
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let initial_name = if kind == ExportKind::Dump {
        source.sql_table().map_or_else(
            || format.default_file_name().to_owned(),
            |table| format!("{}.{}", table.name, format.extension()),
        )
    } else {
        format.default_file_name().to_owned()
    };
    let dialog = gtk::FileDialog::builder()
        .title(l10n::tf(
            "dialogs.export_file_title",
            &[("kind", kind.label().to_owned())],
        ))
        .modal(true)
        .initial_name(initial_name)
        .filters(&filters)
        .build();
    let parent = parent.clone();
    dialog.save(
        None::<&gtk::Window>,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(file) => {
                let Some(path) = file.path() else {
                    eprintln!("[export] 所选目标没有本地路径（非本地文件），忽略");
                    return;
                };
                let source = source.clone();
                confirm(&parent, source, Rc::clone(&plan), path, qa, kind);
            }
            Err(error) => {
                if !error.matches(gio::IOErrorEnum::Cancelled) {
                    eprintln!("[export] 选择目标文件失败：{error}");
                }
            }
        },
    );
}

/// QA（`--qa-export`）：跳过文件选择器与范围对话框，直接走确认 → 导出。
///
/// 范围由 `--qa-export-scope page|table` 决定（默认当前页，语义与 #120 一致）；
/// `--qa-export-hold` 停在确认框。
pub fn begin_qa(parent: &gtk::Widget, source: ExportSource, target: PathBuf) {
    let kind = match crate::qa::export_format() {
        crate::qa::ExportFormatArg::Csv => ExportKind::Csv,
        crate::qa::ExportFormatArg::Insert => ExportKind::Insert,
        crate::qa::ExportFormatArg::Dump => ExportKind::Dump,
    };
    let range = if kind == ExportKind::Dump {
        ExportRange::WholeTable
    } else {
        match crate::qa::export_scope() {
            crate::qa::ExportScopeArg::Table => ExportRange::WholeTable,
            crate::qa::ExportScopeArg::Page => ExportRange::Page,
        }
    };
    let plan = match (range, &source) {
        // 查询结果没有整表语义：范围参数只对表数据生效。
        (ExportRange::WholeTable, ExportSource::Table(_)) => source.plan_whole_table(),
        _ => source.plan(),
    };
    let plan = Rc::new(plan);
    eprintln!(
        "[export] QA 触发：目标 {}，格式 {}，范围 {}，{}，截断单元格 {}，公式注入防护 {}",
        target.display(),
        kind.label(),
        if plan.scope.is_whole_table() {
            "整张表"
        } else {
            "当前页"
        },
        plan.scope.title(),
        plan.truncated_cells,
        if crate::qa::export_raw_values() {
            "关闭（原始值）"
        } else {
            "开启"
        }
    );
    // 转储表允许空表（只写建表语句）；其它格式没有行就没东西可写。
    let empty = match plan.scope {
        ExportScope::TableAll { total: Some(0), .. } => kind != ExportKind::Dump,
        ExportScope::TableAll { .. } => false,
        _ => plan.row_count == 0,
    };
    if empty {
        eprintln!("[export] QA 跳过：没有可导出的行");
        return;
    }
    confirm(parent, source, plan, target, true, kind);
}

/// 确认导出范围 + 写出口径；确认后才创建临时文件。
fn confirm(
    parent: &gtk::Widget,
    source: ExportSource,
    plan: Rc<ExportPlan>,
    target: PathBuf,
    qa: bool,
    kind: ExportKind,
) {
    let mut body = plan.scope.title();
    if let Some(note) = plan.scope.partial_note() {
        body.push_str("\n\n");
        body.push_str(&note);
    }
    if plan.scope.is_whole_table() {
        body.push_str(l10n::t("dialogs.export_whole_table_note"));
    }
    match kind.format() {
        export::Format::Csv => body.push_str(l10n::t("dialogs.export_csv_scope")),
        export::Format::InsertSql => {
            if kind.with_ddl() {
                body.push_str(l10n::t("dialogs.export_dump_content"));
            } else {
                body.push_str(l10n::t("dialogs.export_insert_scope"));
            }
        }
    }
    if plan.truncated_cells > 0 {
        body.push_str(&l10n::tf_n(
            "dialogs.export_truncated_warning",
            plan.truncated_cells as i64,
            &[("truncated_cells", plan.truncated_cells.to_string())],
        ));
    }
    if let Some(note) = plan.scope.table_note() {
        body.push_str("\n\n");
        body.push_str(&note);
    }
    body.push_str(&l10n::tf(
        "dialogs.export_target_line",
        &[("target", target.display().to_string())],
    ));

    let title = match kind {
        ExportKind::Csv if plan.scope.is_whole_table() => {
            l10n::t("dialogs.export_confirm_csv_all").to_owned()
        }
        ExportKind::Csv => l10n::tf_n(
            "dialogs.export_confirm_csv_rows",
            plan.row_count as i64,
            &[("rows", plan.row_count.to_string())],
        ),
        ExportKind::Insert if plan.scope.is_whole_table() => {
            l10n::t("dialogs.export_confirm_insert_all").to_owned()
        }
        ExportKind::Insert => l10n::tf_n(
            "dialogs.export_confirm_insert_rows",
            plan.row_count as i64,
            &[("rows", plan.row_count.to_string())],
        ),
        ExportKind::Dump => {
            let name = source.sql_table().map_or_else(
                || l10n::t("dialogs.export_dump_name_fallback").to_owned(),
                |table| table.name,
            );
            l10n::tf("dialogs.export_confirm_dump", &[("name", name)])
        }
    };
    let dialog = adw::AlertDialog::new(Some(&title), Some(&body));
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("export", l10n::t("dialogs.export_btn_export"));
    dialog.set_response_appearance("export", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("export"));
    dialog.set_close_response("cancel");

    // #137：公式注入防护开关。默认开启；关掉就写原始值（由用户明确承担风险）。
    // QA 的 `--qa-export-raw-values` 拨的就是这个开关，走的仍是同一份写出口径。
    // SQL 导出不经过表格软件，开关对它没有意义：只给 CSV 显示（但仍保留一个控件，
    // 让确认回调读同一份 options）。
    let guard = adw::SwitchRow::builder()
        .title(l10n::t("dialogs.export_guard_title"))
        .subtitle(l10n::t("dialogs.export_guard_subtitle"))
        .active(!crate::qa::export_raw_values())
        .build();
    if kind.format() == export::Format::Csv {
        dialog.set_extra_child(Some(&guard));
    }

    {
        let parent = parent.clone();
        let source = source.clone();
        let plan = Rc::clone(&plan);
        let target = target.clone();
        let guard = guard.clone();
        let handled = Rc::new(Cell::new(false));
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if handled.replace(true) {
                return;
            }
            if response == "export" {
                let options = FormatOptions {
                    guard_formulas: guard.is_active(),
                };
                eprintln!(
                    "[export] 用户确认导出：{}（{}，目标 {}，公式注入防护 {}）",
                    plan.scope.title(),
                    kind.label(),
                    target.display(),
                    if options.guard_formulas {
                        "开启"
                    } else {
                        "关闭（原始值）"
                    }
                );
                after_confirm(
                    &parent,
                    source.clone(),
                    Rc::clone(&plan),
                    target.clone(),
                    qa,
                    options,
                    kind,
                );
            } else {
                eprintln!("[export] 用户在确认对话框取消，未写任何文件");
            }
        });
    }
    if qa && !crate::qa::export_hold() {
        let dialog_for_qa = dialog.clone();
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            let value = glib::Value::from("export");
            dialog_for_qa.emit_by_name::<()>("response", &[&value]);
            dialog_for_qa.force_close();
        });
    }
    dialog.present(Some(parent));
}

/// 目标已存在时再确认一次（默认不覆盖）。
fn after_confirm(
    parent: &gtk::Widget,
    source: ExportSource,
    plan: Rc<ExportPlan>,
    target: PathBuf,
    qa: bool,
    options: FormatOptions,
    kind: ExportKind,
) {
    match export::inspect_target(&target) {
        Err(error) => show_notice(
            parent,
            l10n::t("dialogs.export_cannot_title"),
            &error.message(),
        ),
        Ok(TargetState::New) => run_export(parent, source, plan, target, false, options, kind),
        Ok(TargetState::Existing) => {
            let dialog = adw::AlertDialog::new(
                Some(l10n::t("dialogs.export_overwrite_title")),
                Some(&l10n::tf(
                    "dialogs.export_overwrite_body",
                    &[("target", target.display().to_string())],
                )),
            );
            dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
            dialog.add_response("overwrite", l10n::t("dialogs.export_btn_overwrite"));
            dialog.set_response_appearance("overwrite", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            {
                let parent = parent.clone();
                let source = source.clone();
                let plan = Rc::clone(&plan);
                let target = target.clone();
                let handled = Rc::new(Cell::new(false));
                dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
                    if handled.replace(true) {
                        return;
                    }
                    if response == "overwrite" {
                        eprintln!("[export] 用户确认覆盖：{}", target.display());
                        run_export(
                            &parent,
                            source.clone(),
                            Rc::clone(&plan),
                            target.clone(),
                            true,
                            options,
                            kind,
                        );
                    } else {
                        eprintln!("[export] 用户放弃覆盖，未写任何文件");
                    }
                });
            }
            if qa && !crate::qa::export_hold() {
                let dialog_for_qa = dialog.clone();
                glib::timeout_add_local_once(Duration::from_millis(250), move || {
                    let value = glib::Value::from("overwrite");
                    dialog_for_qa.emit_by_name::<()>("response", &[&value]);
                    dialog_for_qa.force_close();
                });
            }
            dialog.present(Some(parent));
        }
    }
}

/// 导出任务：进度对话框 + 每 tick 写一批行。
struct ExportJob {
    parent: gtk::Widget,
    source: ExportSource,
    plan: Rc<ExportPlan>,
    target: PathBuf,
    /// 写出口径（完成提示要如实说明是否做了公式注入防护）。
    options: FormatOptions,
    /// 导出种类（进度 / 完成文案与 sink 的格式都由它决定）。
    kind: ExportKind,
    sink: RefCell<Option<ExportSink>>,
    index: Cell<usize>,
    cancelled: Cell<bool>,
    finished: Cell<bool>,
    dialog: adw::AlertDialog,
    progress: gtk::ProgressBar,
    status: gtk::Label,
}

fn run_export(
    parent: &gtk::Widget,
    source: ExportSource,
    plan: Rc<ExportPlan>,
    target: PathBuf,
    allow_overwrite: bool,
    options: FormatOptions,
    kind: ExportKind,
) {
    if !source.same_query_result(&plan) {
        show_notice(
            parent,
            l10n::t("dialogs.export_cancelled_title"),
            l10n::t("tabs.query_execute_context_unavailable"),
        );
        return;
    }
    if plan.scope.is_whole_table() {
        // 整表：交给 worker 侧的后台线程（逐页读、流式写），界面只轮询进度。
        run_whole_table_export(
            parent,
            &source,
            plan,
            target,
            allow_overwrite,
            options,
            kind,
        );
        return;
    }
    let created = match kind.format() {
        export::Format::Csv => ExportSink::create_with_options(&target, allow_overwrite, options)
            .map_err(|error| error.message()),
        export::Format::InsertSql => match source.sql_table() {
            Some(table) => ExportSink::create_sql(&target, allow_overwrite, table)
                .map_err(|error| error.message()),
            None => Err(l10n::t("dialogs.export_insert_no_table").to_owned()),
        },
    };
    let mut sink = match created {
        Ok(sink) => sink,
        Err(message) => {
            eprintln!("[export] 创建临时文件失败：{message}");
            show_notice(parent, l10n::t("dialogs.export_cannot_title"), &message);
            return;
        }
    };
    let proven_titles;
    let titles = if kind.format() == export::Format::InsertSql
        && let ExportSource::Query(results) = &source
        && let Some(edit) = results.edit()
    {
        proven_titles = edit
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        &proven_titles
    } else {
        &plan.titles
    };
    if let Err(error) = sink.header(titles) {
        eprintln!("[export] 写表头失败：{}", error.message());
        show_notice(
            parent,
            l10n::t("dialogs.export_failed_title"),
            &error.message(),
        );
        return;
    }

    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    progress.set_fraction(0.0);
    let status = gtk::Label::new(Some(&l10n::tf_n(
        "dialogs.export_written_total",
        plan.row_count as i64,
        &[
            ("written", "0".to_owned()),
            ("total", plan.row_count.to_string()),
            ("suffix", String::new()),
        ],
    )));
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    status.add_css_class("caption");
    let path_label = gtk::Label::new(Some(&target.display().to_string()));
    path_label.set_xalign(0.0);
    path_label.set_selectable(true);
    path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path_label.add_css_class("monospace");
    path_label.add_css_class("caption");
    let content = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Md));
    content.append(&path_label);
    content.append(&progress);
    content.append(&status);

    let mut body = plan.scope.title();
    if let Some(note) = plan.scope.partial_note() {
        body.push_str("\n\n");
        body.push_str(&note);
    }
    let dialog = adw::AlertDialog::new(
        Some(&l10n::tf(
            "dialogs.export_running_title",
            &[("kind", kind.label().to_owned())],
        )),
        Some(&body),
    );
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_extra_child(Some(&content));

    let job = Rc::new(ExportJob {
        parent: parent.clone(),
        source,
        plan,
        target: target.clone(),
        options,
        kind,
        sink: RefCell::new(Some(sink)),
        index: Cell::new(0),
        cancelled: Cell::new(false),
        finished: Cell::new(false),
        dialog: dialog.clone(),
        progress,
        status,
    });
    {
        let job = Rc::clone(&job);
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if response != "cancel" || job.finished.get() || job.cancelled.get() {
                return;
            }
            eprintln!("[export] 用户取消导出（已写 {} 行）", job.index.get());
            job.cancelled.set(true);
            job.dialog.force_close();
        });
    }
    dialog.present(Some(parent));

    eprintln!(
        "[export] 开始导出：{}（{}），目标 {}，已加载 {} 行，公式注入防护 {}",
        job.plan.scope.title(),
        kind.label(),
        job.target.display(),
        job.plan.row_count,
        if options.guard_formulas {
            "开启"
        } else {
            "关闭（原始值）"
        }
    );
    let job_for_tick = Rc::clone(&job);
    glib::timeout_add_local(Duration::from_millis(1), move || {
        if job_for_tick.finished.get() {
            return glib::ControlFlow::Break;
        }
        if job_for_tick.cancelled.get() {
            job_for_tick.abort("用户取消");
            return glib::ControlFlow::Break;
        }
        if !job_for_tick.source.same_query_result(&job_for_tick.plan) {
            job_for_tick.abort("查询结果已变化");
            return glib::ControlFlow::Break;
        }
        let total = job_for_tick.plan.row_count;
        let start = job_for_tick.index.get();
        let mut end = (start + ROWS_PER_TICK).min(total);
        let mut cancel_after = false;
        // QA：`--qa-export-cancel-after-rows N` 在写满 N 行后走与「取消」同一条清理路径。
        if let Some(limit) = crate::qa::export_cancel_after_rows() {
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            if start >= limit {
                cancel_after = true;
                end = start;
            } else if end >= limit {
                end = limit;
                cancel_after = true;
            }
        }
        if end > start {
            let mut guard = job_for_tick.sink.borrow_mut();
            let Some(sink) = guard.as_mut() else {
                return glib::ControlFlow::Break;
            };
            for index in start..end {
                let row = job_for_tick.source.row_fields(&job_for_tick.plan, index);
                if let Err(error) = sink.record_row(&row) {
                    drop(guard);
                    job_for_tick.fail(&error);
                    return glib::ControlFlow::Break;
                }
            }
        }
        job_for_tick.index.set(end);
        let fraction = if total == 0 {
            1.0
        } else {
            end as f64 / total as f64
        };
        job_for_tick.progress.set_fraction(fraction);
        job_for_tick.status.set_text(&l10n::tf_n(
            "dialogs.export_written_total",
            total as i64,
            &[
                ("written", end.to_string()),
                ("total", total.to_string()),
                ("suffix", String::new()),
            ],
        ));

        if cancel_after {
            job_for_tick.abort("按 QA 设定的行数取消");
            return glib::ControlFlow::Break;
        }
        if end >= total {
            job_for_tick.succeed();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

impl ExportJob {
    /// 取消：丢弃 sink（临时文件在 `Drop` 里删除），提示「已取消」而不是错误。
    fn abort(&self, reason: &str) {
        if self.finished.replace(true) {
            return;
        }
        let rows = self.index.get();
        self.sink.borrow_mut().take();
        self.dialog.force_close();
        eprintln!(
            "[export] 已取消（{reason}）：已写 {rows} 行，临时文件已清理，目标未创建 {}",
            self.target.display()
        );
        show_notice(
            &self.parent,
            l10n::t("dialogs.export_cancelled_title"),
            &l10n::tf("dialogs.export_abort_body", &[("rows", rows.to_string())]),
        );
    }

    /// 写入失败：丢弃 sink 并给出可读原因。
    fn fail(&self, error: &export::ExportError) {
        if self.finished.replace(true) {
            return;
        }
        self.sink.borrow_mut().take();
        self.dialog.force_close();
        eprintln!(
            "[export] 写入失败（已写 {} 行）：{}",
            self.index.get(),
            error.message()
        );
        show_notice(
            &self.parent,
            l10n::t("dialogs.export_failed_title"),
            &error.message(),
        );
    }

    /// 完成：flush + rename，再给「已导出 N 行」的提示与可复制路径。
    fn succeed(&self) {
        if self.finished.replace(true) {
            return;
        }
        let Some(sink) = self.sink.borrow_mut().take() else {
            return;
        };
        let report = match sink.finish() {
            Ok(report) => report,
            Err(error) => {
                self.dialog.force_close();
                eprintln!("[export] 落盘失败：{}", error.message());
                show_notice(
                    &self.parent,
                    l10n::t("dialogs.export_failed_title"),
                    &error.message(),
                );
                return;
            }
        };
        self.dialog.force_close();
        eprintln!(
            "[export] 完成：{} 行，{} 字节，目标 {}（{}，{}）",
            report.rows,
            report.bytes,
            report.target.display(),
            self.plan.scope.title(),
            self.kind.label()
        );
        show_completion(
            &self.parent,
            &self.plan,
            &report,
            self.options,
            self.plan.truncated_cells,
            self.kind,
        );
    }
}

/// 整表导出的进度与结果：界面只轮询后台线程，不碰 RPC、不碰磁盘。
struct WholeTableJob {
    parent: gtk::Widget,
    dialog: adw::AlertDialog,
    progress: gtk::ProgressBar,
    status: gtk::Label,
    /// 已知总行数（未知时用脉冲进度条，不编造百分比）。
    total: Option<u64>,
    /// 与 worker 共享的取消位（置位是一个原子写，重复置位无副作用）。
    cancel: Arc<AtomicBool>,
    finished: Cell<bool>,
    cancelling: Cell<bool>,
    /// 已写入行数（进度事件带来的最后一个值）。
    written: Cell<u64>,
    target: PathBuf,
    plan: Rc<ExportPlan>,
    options: FormatOptions,
    /// 导出种类（CSV / INSERT / 转储）。
    kind: ExportKind,
}

/// 整表导出：建进度对话框 → 把命令投给 worker → 轮询进度/结果。
///
/// 为什么不在界面线程写文件：整表可能有几百万行，界面线程只能分片写，期间每次
/// 点击都要等下一片；而分片期间用户改排序、关标签、断连都会让「写到一半」的状态
/// 没人负责。这里把整件事交给一个后台线程，界面只剩「显示进度」和「置取消位」。
fn run_whole_table_export(
    parent: &gtk::Widget,
    source: &ExportSource,
    plan: Rc<ExportPlan>,
    target: PathBuf,
    allow_overwrite: bool,
    options: FormatOptions,
    kind: ExportKind,
) {
    let Some(object) = source.object_reference() else {
        show_notice(
            parent,
            l10n::t("dialogs.export_cannot_title"),
            l10n::t("dialogs.export_no_table_for_whole"),
        );
        return;
    };
    if object.session_id.is_empty() {
        // 第一页还没回来时对象引用里没有会话 ID：定位不到后台会话，如实说清楚。
        show_notice(
            parent,
            l10n::t("dialogs.export_cannot_title"),
            l10n::t("dialogs.export_table_not_loaded"),
        );
        return;
    }
    let Some(port) = crate::backend::worker::command_port() else {
        show_notice(
            parent,
            l10n::t("dialogs.export_cannot_title"),
            l10n::t("dialogs.export_backend_not_ready"),
        );
        return;
    };
    let total = match plan.scope {
        ExportScope::TableAll { total, .. } => total,
        _ => None,
    };

    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    if total.is_some() {
        progress.set_fraction(0.0);
    } else {
        // 总数未知：脉冲模式，不假装有百分比。
        progress.pulse();
    }
    let status = gtk::Label::new(Some(&l10n::tf_n(
        "dialogs.export_written_rows",
        0,
        &[("written", "0".to_owned()), ("suffix", String::new())],
    )));
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    status.add_css_class("caption");
    let path_label = gtk::Label::new(Some(&target.display().to_string()));
    path_label.set_xalign(0.0);
    path_label.set_selectable(true);
    path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path_label.add_css_class("monospace");
    path_label.add_css_class("caption");
    let content = gtk::Box::new(gtk::Orientation::Vertical, gap(Gap::Md));
    content.append(&path_label);
    content.append(&progress);
    content.append(&status);

    let mut body = plan.scope.title();
    if let Some(note) = plan.scope.table_note() {
        body.push_str("\n\n");
        body.push_str(&note);
    }
    let dialog = adw::AlertDialog::new(
        Some(match kind {
            ExportKind::Csv => l10n::t("dialogs.export_running_csv"),
            ExportKind::Insert => l10n::t("dialogs.export_running_insert"),
            ExportKind::Dump => l10n::t("dialogs.export_running_dump"),
        }),
        Some(&body),
    );
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_extra_child(Some(&content));

    let (sender, receiver) = std::sync::mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let sql = match kind.format() {
        export::Format::Csv => None,
        export::Format::InsertSql => source.sql_table(),
    };
    let queued = port.send(Command::ExportTable {
        object: Box::new(object),
        target: target.clone(),
        titles: plan.titles.clone(),
        options,
        sql,
        with_ddl: kind.with_ddl(),
        // 表标签：用标签里冻结的排序 / 筛选（worker 自己按会话 ID 找标签）。
        // 对象树：没有标签，给一份「第一页、无排序无筛选」，表名与会话在对象引用里。
        base: match source {
            ExportSource::Object { .. } => Some(crate::backend::table::BrowseQuery::first_page(
                crate::backend::table::TABLE_PAGE_SIZE,
                false,
            )),
            _ => None,
        },
        allow_overwrite,
        cancel: Arc::clone(&cancel),
        progress: sender,
        // QA：写满 N 行后走与「取消」同一条清理路径（同一份实现，不另开分支）。
        cancel_after_rows: crate::qa::export_cancel_after_rows(),
    });
    if queued.is_err() {
        show_notice(
            parent,
            l10n::t("dialogs.export_cannot_title"),
            l10n::t("dialogs.export_backend_disconnected"),
        );
        return;
    }

    let job = Rc::new(WholeTableJob {
        parent: parent.clone(),
        dialog: dialog.clone(),
        progress,
        status,
        total,
        cancel,
        finished: Cell::new(false),
        cancelling: Cell::new(false),
        written: Cell::new(0),
        target: target.clone(),
        plan: Rc::clone(&plan),
        options,
        kind,
    });
    {
        let job = Rc::clone(&job);
        dialog.connect_response(None, move |_dialog: &adw::AlertDialog, response: &str| {
            if response == "cancel" {
                job.request_cancel();
            }
        });
    }
    dialog.present(Some(parent));
    eprintln!(
        "[export] 整表导出已交给后台：{}（{}），目标 {}，公式注入防护 {}",
        plan.scope.title(),
        kind.label(),
        target.display(),
        if options.guard_formulas {
            "开启"
        } else {
            "关闭（原始值）"
        }
    );
    let poll_job = Rc::clone(&job);
    glib::timeout_add_local(PROGRESS_POLL_INTERVAL, move || poll_job.poll(&receiver));
}

impl WholeTableJob {
    /// 用户点「取消」：只置位，不销毁对话框——让后台先删临时文件再回话。
    ///
    /// 幂等：第二次点击只记一行日志（不报错、不崩、不改结果）。
    fn request_cancel(&self) {
        if self.finished.get() {
            return;
        }
        if self.cancelling.replace(true) {
            eprintln!(
                "[export] 重复取消（已写 {} 行）：取消位已置位，等待后台停下",
                self.written.get()
            );
            return;
        }
        eprintln!(
            "[export] 用户取消整表导出（已写 {} 行），等待后台清理临时文件",
            self.written.get()
        );
        self.cancel.store(true, Ordering::Relaxed);
        let written = self.written.get();
        self.status.set_text(&l10n::tf_n(
            "dialogs.export_cancelling_status",
            written as i64,
            &[("written", written.to_string())],
        ));
        // 取消已经生效：按钮不再可点，避免「取消后还能再取消一次」的错觉。
        self.dialog.set_response_enabled("cancel", false);
    }

    /// 轮询一条消息；返回是否继续轮询。
    fn poll(&self, receiver: &Receiver<ExportProgress>) -> glib::ControlFlow {
        loop {
            match receiver.try_recv() {
                Ok(ExportProgress::Page {
                    written,
                    truncated_cells,
                }) => {
                    self.written.set(written);
                    self.show_progress(written, truncated_cells);
                }
                Ok(ExportProgress::Finished {
                    report,
                    truncated_cells,
                }) => {
                    self.finish_with_report(&report, truncated_cells);
                    return glib::ControlFlow::Break;
                }
                Ok(ExportProgress::Cancelled { written }) => {
                    self.finish_cancelled(written);
                    return glib::ControlFlow::Break;
                }
                Ok(ExportProgress::Failed { message }) => {
                    self.finish_failed(&message);
                    return glib::ControlFlow::Break;
                }
                Err(TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(TryRecvError::Disconnected) => {
                    self.finish_interrupted();
                    return glib::ControlFlow::Break;
                }
            }
        }
    }

    /// 进度：已知总数时按比例，未知时脉冲（不出假百分比）。
    ///
    /// 截断单元格数一并显示：整表导出的截断只有一路读到才数得出来，
    /// 用户不必等完成提示才知道文件里有不完整的值。
    fn show_progress(&self, written: u64, truncated_cells: u64) {
        let suffix = if truncated_cells > 0 {
            l10n::tf_n(
                "dialogs.export_truncated_suffix",
                truncated_cells as i64,
                &[("truncated_cells", truncated_cells.to_string())],
            )
        } else {
            String::new()
        };
        match self.total {
            Some(total) if total > 0 => {
                let fraction = (written as f64 / total as f64).min(1.0);
                self.progress.set_fraction(fraction);
                self.status.set_text(&l10n::tf_n(
                    "dialogs.export_written_total",
                    total as i64,
                    &[
                        ("written", written.to_string()),
                        ("total", total.to_string()),
                        ("suffix", suffix.clone()),
                    ],
                ));
            }
            Some(_) => {
                self.progress.set_fraction(1.0);
                self.status.set_text(&l10n::tf_n(
                    "dialogs.export_written_rows",
                    written as i64,
                    &[("written", written.to_string()), ("suffix", suffix.clone())],
                ));
            }
            None => {
                self.progress.pulse();
                self.status.set_text(&l10n::tf_n(
                    "dialogs.export_written_rows",
                    written as i64,
                    &[("written", written.to_string()), ("suffix", suffix.clone())],
                ));
            }
        }
    }

    /// 后台报成功：文件已经落盘（临时文件已改名）。
    fn finish_with_report(&self, report: &export::ExportReport, truncated_cells: u64) {
        if self.finished.replace(true) {
            return;
        }
        self.dialog.force_close();
        eprintln!(
            "[export] 整表导出完成：{} 行，{} 字节，目标 {}（{}，{}）",
            report.rows,
            report.bytes,
            report.target.display(),
            self.plan.scope.title(),
            self.kind.label()
        );
        show_completion(
            &self.parent,
            &self.plan,
            report,
            self.options,
            truncated_cells,
            self.kind,
        );
    }

    /// 后台报取消：临时文件此时已删除，目标路径没有新文件。
    fn finish_cancelled(&self, written: u64) {
        if self.finished.replace(true) {
            return;
        }
        self.dialog.force_close();
        eprintln!(
            "[export] 整表导出已取消：已写入 {written} 行，临时文件已删除，目标 {} 未创建",
            self.target.display()
        );
        show_notice(
            &self.parent,
            l10n::t("dialogs.export_cancelled_title"),
            &l10n::tf_n(
                "dialogs.export_cancelled_written_body",
                written as i64,
                &[("written", written.to_string())],
            ),
        );
    }

    /// 后台报失败：文案已含错误码与人话，目标路径没有新文件。
    fn finish_failed(&self, message: &str) {
        if self.finished.replace(true) {
            return;
        }
        self.dialog.force_close();
        eprintln!(
            "[export] 整表导出失败（已写 {} 行）：{message}",
            self.written.get()
        );
        show_notice(
            &self.parent,
            l10n::t("dialogs.export_failed_title"),
            &l10n::tf(
                "dialogs.export_failed_body",
                &[("message", message.to_owned())],
            ),
        );
    }

    /// 进度通道断了（后台线程没了，却没有给出结果）——如实说「没完成」。
    fn finish_interrupted(&self) {
        if self.finished.replace(true) {
            return;
        }
        self.dialog.force_close();
        eprintln!(
            "[export] 整表导出中断（已写 {} 行）：后台任务已退出，没有结果回报",
            self.written.get()
        );
        show_notice(
            &self.parent,
            l10n::t("dialogs.export_interrupted_title"),
            l10n::t("dialogs.export_interrupted_body"),
        );
    }
}

/// 完成提示：行数、范围、截断警告、可选中的路径与「复制路径」。
fn show_completion(
    parent: &gtk::Widget,
    plan: &ExportPlan,
    report: &export::ExportReport,
    options: FormatOptions,
    truncated_cells: u64,
    kind: ExportKind,
) {
    let mut body = l10n::tf_n(
        "dialogs.export_done_body",
        report.rows as i64,
        &[
            ("scope", plan.scope.title()),
            ("rows", report.rows.to_string()),
            ("bytes", human_bytes(report.bytes)),
            ("kind", kind.label().to_owned()),
        ],
    );
    match kind.format() {
        export::Format::Csv => {
            body.push_str(l10n::t("dialogs.export_done_csv_note"));
        }
        export::Format::InsertSql => {
            body.push_str(if kind.with_ddl() {
                l10n::t("dialogs.export_done_dump_note")
            } else {
                l10n::t("dialogs.export_done_insert_note")
            });
        }
    }
    if let Some(note) = plan.scope.partial_note() {
        body.push_str("\n\n");
        body.push_str(&note);
    }
    if kind.format() == export::Format::Csv {
        if options.guard_formulas {
            body.push_str(l10n::t("dialogs.export_done_guard_on"));
        } else {
            body.push_str(l10n::t("dialogs.export_done_guard_off"));
        }
    }
    if truncated_cells > 0 {
        let prefix = if kind.format() == export::Format::Csv {
            "# sqarvo:"
        } else {
            "-- sqarvo:"
        };
        body.push_str(&l10n::tf_n(
            "dialogs.export_done_truncated",
            truncated_cells as i64,
            &[
                ("truncated_cells", truncated_cells.to_string()),
                ("prefix", prefix.to_owned()),
            ],
        ));
    }
    let dialog = adw::AlertDialog::new(Some(l10n::t("dialogs.export_done_title")), Some(&body));
    dialog.add_response("close", l10n::t("dialogs.export_close_btn"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");

    let path_text = report.target.display().to_string();
    let path_label = gtk::Label::new(Some(&path_text));
    path_label.set_xalign(0.0);
    path_label.set_selectable(true);
    path_label.set_wrap(true);
    path_label.add_css_class("monospace");
    path_label.add_css_class("caption");
    let copy = gtk::Button::with_label(l10n::t("dialogs.logs_copy_btn"));
    copy.add_css_class("flat");
    {
        let path_text = path_text.clone();
        let button = copy.clone();
        let target = button.clone();
        button.connect_clicked(move |_| {
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&path_text);
                target.set_label(l10n::t("dialogs.logs_copied_tooltip"));
            }
        });
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
    row.append(&path_label);
    path_label.set_hexpand(true);
    row.append(&copy);
    dialog.set_extra_child(Some(&row));
    // QA：退出步骤需要收起这个模态框（否则 `window.close()` 被拦住）。
    if crate::qa::enabled() {
        crate::qa::register_modal(&dialog);
    }
    dialog.present(Some(parent));
}

/// 信息/错误提示（关闭按钮即可，不假装提供其它动作）。
fn show_notice(parent: &gtk::Widget, title: &str, body: &str) {
    eprintln!("[export] {title}：{body}");
    let dialog = adw::AlertDialog::new(Some(title), Some(body));
    dialog.add_response("close", l10n::t("dialogs.export_close_btn"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(parent));
    // 无人值守（`--qa-exit-after-ms`）时模态框会拦住窗口关闭：提示类对话框自动收起。
    // 完成提示不走这里（截图需要它留在画面上），由用户/退出流程关闭。
    if crate::qa::enabled() {
        let dialog = dialog.clone();
        glib::timeout_add_local_once(Duration::from_millis(2_500), move || {
            if dialog.is_visible() {
                dialog.force_close();
            }
        });
    }
}

fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kib = bytes as f64 / 1024.0;
    if kib < 1024.0 {
        return format!("{kib:.1} KiB");
    }
    format!("{:.1} MiB", kib / 1024.0)
}
