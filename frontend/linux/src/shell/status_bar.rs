//! The active workspace's read or dispatch snapshot, alongside the MCP management entry.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::glib;

use super::workspace_operations::{OpsContext, WorkspaceOperations};
use crate::backend::execution::ExecutionSnapshot;
use crate::browse_view::relative_age;
use crate::data_page::{DataRead, PagerAction, RowOp, RowOpsState, SelectionMode, StatusSnapshot};
use crate::l10n;
use crate::layout::{Gap, gap, metrics};
use crate::sql_editor::{EditorMode, SqlEditor};

const SQL_PREFIX: &str = "status_bar.sql_prefix";
const PREVIEW_CHARS: usize = 160;

#[derive(Clone)]
enum Summary {
    Browse { read: DataRead, stale: bool },
    Query(Arc<ExecutionSnapshot>),
}

impl Summary {
    fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Browse { read, stale },
                Self::Browse {
                    read: next,
                    stale: next_stale,
                },
            ) => Rc::ptr_eq(&read.summary, &next.summary) && stale == next_stale,
            (Self::Query(run), Self::Query(next)) => Arc::ptr_eq(run, next),
            _ => false,
        }
    }

    fn title(&self) -> &'static str {
        l10n::t(match self {
            Self::Browse { .. } => "status_bar.browse_sql_title",
            Self::Query(_) => "status_bar.dispatched_sql_title",
        })
    }

    fn sql(&self) -> &str {
        match self {
            Self::Browse { read, .. } => &read.summary,
            Self::Query(run) => &run.sql,
        }
    }

    fn driver(&self) -> Option<&str> {
        match self {
            Self::Browse { read, .. } => read.driver.as_deref(),
            Self::Query(run) => Some(&run.driver_id),
        }
    }

    fn refresh_text(&self) -> Option<(String, String)> {
        let Self::Browse { read, stale } = self else {
            return None;
        };
        let relative = relative_age(read.completed_at.elapsed().as_secs());
        let local = format_read_time(read.wall_time).unwrap_or_else(|| relative.clone());
        let mut description = l10n::tf("status_bar.last_refresh_tip", &[("time", local)]);
        if *stale {
            description.push('\n');
            description.push_str(l10n::t("status_bar.last_refresh_stale"));
        }
        let label = l10n::tf("status_bar.last_refresh", &[("age", relative)]);
        Some((label, description))
    }
}

/// Window-wide status row and the existing, separately mounted workspace controls.
pub struct StatusBar {
    root: gtk::Box,
    operations: Rc<WorkspaceOperations>,
    row: gtk::Box,
    summary: RefCell<Option<Summary>>,
    sql_button: gtk::Button,
    popover: gtk::Popover,
    sql_label: gtk::Label,
    last_refresh: gtk::Label,
    mcp_indicator: gtk::Button,
}

impl StatusBar {
    pub(super) fn new(on_row_op: Rc<dyn Fn(RowOp)>, on_page: Rc<dyn Fn(PagerAction)>) -> Rc<Self> {
        let sql_label = gtk::Label::new(None);
        sql_label.set_xalign(0.0);
        sql_label.set_width_chars(l10n::t(SQL_PREFIX).chars().count() as i32);
        sql_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sql_label.set_single_line_mode(true);
        let sql_button = gtk::Button::builder()
            .child(&sql_label)
            .visible(false)
            .halign(gtk::Align::Start)
            .hexpand(true)
            .css_classes(["flat"])
            .build();
        sql_button.update_property(&[gtk::accessible::Property::HasPopup(true)]);
        let popover = gtk::Popover::builder()
            .position(gtk::PositionType::Top)
            .autohide(true)
            .build();
        popover.set_parent(&sql_button);

        let last_refresh = gtk::Label::new(None);
        last_refresh.set_single_line_mode(true);
        last_refresh.set_ellipsize(gtk::pango::EllipsizeMode::End);
        last_refresh.add_css_class("dim-label");
        last_refresh.set_visible(false);

        let mcp_indicator = gtk::Button::builder()
            .action_name("win.mcp-management")
            .css_classes(["flat"])
            .build();

        // This spacer aligns MCP to the right even when the SQL slot is absent.
        let left = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::None));
        left.set_hexpand(true);
        left.append(&sql_button);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Md));
        row.add_css_class("sqarvo-status-row");
        row.append(&left);
        row.append(&last_refresh);
        row.append(&mcp_indicator);

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        root.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.layout_status",
        ))]);
        root.add_css_class("sqarvo-status-bar");
        root.add_css_class("sqarvo-status-right");
        root.set_valign(gtk::Align::End);
        root.append(&row);

        let status = Rc::new(Self {
            root,
            operations: WorkspaceOperations::new(on_row_op, on_page),
            row,
            summary: RefCell::new(None),
            sql_button,
            popover,
            sql_label,
            last_refresh,
            mcp_indicator,
        });
        let weak = Rc::downgrade(&status);
        status.sql_button.connect_clicked(move |_| {
            let Some(status) = weak.upgrade() else { return };
            if status.popover.is_visible() {
                status.popover.popdown();
            } else if let Some(body) = status.summary_content() {
                status.popover.set_child(Some(&body));
                status.popover.popup();
            }
        });
        status.popover.connect_closed(|popover| {
            popover.set_child(None::<&gtk::Widget>);
        });
        let weak = Rc::downgrade(&status);
        status.mcp_indicator.connect_label_notify(move |_| {
            if let Some(status) = weak.upgrade() {
                status.reflow();
            }
        });
        status
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(super) fn workspace_operations(&self) -> &gtk::ScrolledWindow {
        &self.operations.viewport
    }

    pub fn audit_groups(&self) -> Vec<(&'static str, gtk::Widget)> {
        vec![
            ("状态栏 行1 整行", self.operations.row.clone().upcast()),
            ("工作区底栏 行操作", self.operations.left.clone().upcast()),
            (
                "状态栏 行1 右组(分页器)",
                self.operations.right.clone().upcast(),
            ),
            ("状态栏 行2 整行", self.row.clone().upcast()),
        ]
    }

    pub fn apply_snapshot(&self, snapshot: &StatusSnapshot) {
        self.operations.apply_table(snapshot);
        self.operations.viewport.set_visible(true);
        self.set_summary(snapshot.data_read.clone().map(|read| Summary::Browse {
            read,
            stale: snapshot.data_read_stale,
        }));
    }

    pub fn show_query_ops(
        &self,
        ops: &RowOpsState,
        selection: (SelectionMode, usize),
        detail: bool,
        detail_row: Option<u64>,
        dispatched_sql: Option<Arc<ExecutionSnapshot>>,
    ) {
        self.operations
            .apply_query(ops, selection, detail, detail_row);
        self.operations.viewport.set_visible(true);
        self.set_summary(dispatched_sql.map(Summary::Query));
    }

    pub fn activate_cancel(&self) -> bool {
        self.operations.activate_stop()
    }

    pub fn show_no_table(&self, reason: &str) {
        self.clear_workspace_ops(reason);
        self.operations.viewport.set_visible(true);
    }

    pub fn show_table_design(&self) {
        self.clear_workspace_ops(l10n::t("status_bar.no_table_objects"));
        self.operations.viewport.set_visible(false);
    }

    pub fn clear_summary(&self) {
        self.set_summary(None);
    }

    fn clear_workspace_ops(&self, reason: &str) {
        self.clear_summary();
        let mut ops = crate::tabs::TabSet::empty_row_ops();
        ops.reason = Some(reason.to_owned());
        self.operations.apply_shared(OpsContext::None, &ops);
    }

    pub fn mcp_indicator(&self) -> &gtk::Button {
        &self.mcp_indicator
    }

    fn set_summary(&self, summary: Option<Summary>) {
        match (self.summary.borrow().as_ref(), summary.as_ref()) {
            (None, None) => return,
            (Some(old), Some(new)) if old.same_source(new) => return,
            _ => {}
        }
        if self.popover.is_visible() {
            self.popover.popdown();
        }
        self.summary.replace(summary);
        let summary = self.summary.borrow();
        self.sql_button.set_visible(summary.is_some());
        if let Some(summary) = summary.as_ref() {
            let preview = sql_preview(summary.sql());
            let description = summary.refresh_text().map_or_else(
                || summary.title().to_owned(),
                |(_, time)| format!("{}\n{time}", summary.title()),
            );
            self.sql_label.set_text(&preview);
            self.sql_button.update_property(&[
                gtk::accessible::Property::Label(&preview),
                gtk::accessible::Property::Description(&description),
            ]);
        } else {
            self.sql_label.set_text("");
        }
        drop(summary);
        self.tick_relative_time();
    }

    pub(super) fn tick_relative_time(&self) {
        let refresh = self
            .summary
            .borrow()
            .as_ref()
            .and_then(Summary::refresh_text);
        if let Some((label, tooltip)) = refresh {
            self.last_refresh.set_text(&label);
            self.last_refresh.set_tooltip_text(Some(&tooltip));
            self.last_refresh
                .update_property(&[gtk::accessible::Property::Description(&tooltip)]);
        } else {
            self.last_refresh.set_text("");
            self.last_refresh.set_tooltip_text(None);
        }
        self.reflow();
    }

    /// Keep the three semantic elements in one row. GTK ellipsizes SQL first.
    /// If even the compact SQL entry would not fit, move the time into that entry.
    pub(super) fn reflow(&self) {
        let has_read = !self.last_refresh.text().is_empty();
        let width = self.root.width() - 2 * gap(Gap::Xl);
        let time_width = self
            .last_refresh
            .create_pango_layout(Some(&self.last_refresh.text()))
            .pixel_size()
            .0;
        let (sql_min, _, _, _) = self.sql_button.measure(gtk::Orientation::Horizontal, -1);
        let (mcp_min, _, _, _) = self.mcp_indicator.measure(gtk::Orientation::Horizontal, -1);
        let fits = width <= 0 || width >= sql_min + time_width + mcp_min + 2 * self.row.spacing();
        self.last_refresh.set_visible(has_read && fits);
        let summary = self.summary.borrow();
        let tooltip = summary.as_ref().map(|summary| {
            if fits {
                summary.title().to_owned()
            } else if let Some(time) = self.last_refresh.tooltip_text() {
                format!("{}\n{time}", summary.title())
            } else {
                summary.title().to_owned()
            }
        });
        self.sql_button.set_tooltip_text(tooltip.as_deref());
    }

    fn summary_content(&self) -> Option<gtk::Box> {
        let summary = self.summary.borrow().clone()?;
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(gap(Gap::Sm))
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        body.update_property(&[gtk::accessible::Property::Label(summary.title())]);
        let title = gtk::Label::new(Some(summary.title()));
        title.set_xalign(0.0);
        title.add_css_class("heading");
        body.append(&title);
        if let Summary::Browse { .. } = &summary {
            let note = gtk::Label::new(Some(l10n::t("status_bar.browse_sql_note")));
            note.set_xalign(0.0);
            note.set_wrap(true);
            body.append(&note);
        }

        let editor = SqlEditor::new(EditorMode::ReadOnly);
        editor
            .view()
            .update_property(&[gtk::accessible::Property::Label(l10n::t(
                "status_bar.sql_text",
            ))]);
        editor
            .scroll()
            .set_min_content_width(metrics().schema_dialog_small_width.min(self.row.width()));
        editor
            .scroll()
            .set_min_content_height(metrics().schema_dialog_sql_min_height);
        editor.set_dialect(summary.driver());
        editor.set_sql(summary.sql());
        body.append(editor.widget());
        if let Some((_, time)) = summary.refresh_text() {
            let label = gtk::Label::new(Some(&time));
            label.set_xalign(0.0);
            label.set_wrap(true);
            body.append(&label);
        }

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, gap(Gap::Sm));
        buttons.set_halign(gtk::Align::End);
        let copy = gtk::Button::with_label(l10n::t("status_bar.copy_sql"));
        copy.connect_clicked(move |button| button.clipboard().set_text(summary.sql()));
        let close = gtk::Button::with_label(l10n::t("status_bar.close_sql"));
        let weak = self.popover.downgrade();
        close.connect_clicked(move |_| {
            if let Some(popover) = weak.upgrade() {
                popover.popdown();
            }
        });
        buttons.append(&copy);
        buttons.append(&close);
        body.append(&buttons);
        Some(body)
    }
}

impl Drop for StatusBar {
    fn drop(&mut self) {
        // GtkButton owns its displayed label. The anchored popover is parented separately.
        self.popover.unparent();
    }
}

fn sql_preview(sql: &str) -> String {
    let mut preview = String::from(l10n::t(SQL_PREFIX));
    preview.push(' ');
    let mut chars = sql.trim().chars();
    preview.extend(
        chars
            .by_ref()
            .take(PREVIEW_CHARS)
            .map(|ch| if ch.is_whitespace() { ' ' } else { ch }),
    );
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

fn format_read_time(time: SystemTime) -> Option<String> {
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    glib::DateTime::from_unix_local(i64::try_from(seconds).ok()?)
        .ok()?
        .format("%F %T %Z")
        .ok()
        .map(|time| time.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn status_preview_is_single_line_without_altering_the_source() {
        let full = format!("SELECT '选区😀';\n-- {}", "x".repeat(PREVIEW_CHARS));
        let preview = sql_preview(&full);
        assert!(preview.starts_with("SQL: SELECT '选区😀'; -- "));
        assert!(preview.ends_with('…'));
        assert_eq!(preview.chars().count(), "SQL: ".len() + PREVIEW_CHARS + 1);
        assert!(full.contains("\n--"));
    }

    #[test]
    #[ignore = "requires the isolated GTK runner"]
    fn compressed_status_keeps_the_read_time_in_the_sql_entry() {
        gtk::test_synced(|| {
            let status = StatusBar::new(Rc::new(|_| {}), Rc::new(|_| {}));
            let mcp = l10n::t("status_bar.mcp_unavailable");
            status.mcp_indicator.set_label(mcp);
            let summary = Summary::Browse {
                read: DataRead {
                    summary: Rc::from("SELECT * FROM sample LIMIT 0, 500"),
                    driver: Some("sqlite".to_owned()),
                    completed_at: Instant::now(),
                    wall_time: SystemTime::now(),
                },
                stale: false,
            };
            let (_, expected_time) = summary.refresh_text().unwrap();
            status.set_summary(Some(summary));
            assert!(status.last_refresh.is_visible());

            let min_width =
                |widget: &gtk::Button| widget.measure(gtk::Orientation::Horizontal, -1).0;
            let compact_width = min_width(&status.sql_button)
                + min_width(&status.mcp_indicator)
                + status.row.spacing()
                + 2 * gap(Gap::Xl);
            status
                .root
                .allocate(compact_width, metrics().status_height, -1, None);
            status.reflow();

            assert!(!status.last_refresh.is_visible());
            assert!(status.sql_button.is_visible());
            assert_eq!(status.mcp_indicator.label().as_deref(), Some(mcp));
            assert!(
                status
                    .sql_button
                    .tooltip_text()
                    .unwrap()
                    .contains(&expected_time)
            );
            let body = status.summary_content().unwrap();
            assert!(
                body.observe_children()
                    .iter::<glib::Object>()
                    .any(|widget| {
                        widget
                            .ok()
                            .and_downcast::<gtk::Label>()
                            .is_some_and(|label| label.text().as_str() == expected_time)
                    })
            );
        });
    }

    #[test]
    fn sql_popover_lifetime_depends_on_the_retained_read() {
        let read = DataRead {
            summary: Rc::from("SELECT * FROM sample LIMIT 0, 500"),
            driver: Some("sqlite".to_owned()),
            completed_at: Instant::now(),
            wall_time: SystemTime::now(),
        };
        let original = Summary::Browse {
            read: read.clone(),
            stale: false,
        };
        assert!(original.same_source(&original.clone()));

        let new_tab = Summary::Browse {
            read: DataRead {
                summary: Rc::from(read.summary.as_ref()),
                ..read.clone()
            },
            stale: false,
        };
        assert!(!original.same_source(&new_tab));

        let invalidated = Summary::Browse { read, stale: true };
        assert!(!original.same_source(&invalidated));
        let (_, fresh_time) = original.refresh_text().unwrap();
        let (_, stale_time) = invalidated.refresh_text().unwrap();
        assert_eq!(stale_time.lines().next(), Some(fresh_time.as_str()));
        assert!(stale_time.contains(l10n::t("status_bar.last_refresh_stale")));
    }
}
