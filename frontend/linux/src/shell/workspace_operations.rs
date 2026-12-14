//! Native row commands for the active workspace.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::data_page::{DataState, PagerAction, RowOp, RowOpsState, SelectionMode, StatusSnapshot};
use crate::proto::services::v1::{ObjectRef, TotalKind};
use crate::{icons, l10n, layout};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpsContext {
    Table,
    Query,
    None,
}

pub(super) fn cancel_copy(context: OpsContext) -> (&'static str, Option<&'static str>) {
    match context {
        OpsContext::Query => (
            l10n::t("status_bar.cancel_query_tip"),
            Some(l10n::t("status_bar.cancel_query_idle")),
        ),
        OpsContext::Table => (
            l10n::t("status_bar.table_stop"),
            Some(l10n::t("status_bar.stop_idle")),
        ),
        OpsContext::None => (l10n::t("status_bar.cancel_batch_tip"), None),
    }
}

struct Command {
    op: RowOp,
    icon: &'static str,
    table_label: &'static str,
    shared_label: &'static str,
    idle_reason: &'static str,
}

const COMMANDS: [Command; 7] = [
    Command {
        op: RowOp::Add,
        icon: icons::ADD_ROW,
        table_label: "status_bar.table_add",
        shared_label: "status_bar.op_add_tip",
        idle_reason: "status_bar.add_blocked",
    },
    Command {
        op: RowOp::Delete,
        icon: icons::DELETE_ROWS,
        table_label: "status_bar.table_delete",
        shared_label: "status_bar.op_delete_tip",
        idle_reason: "status_bar.delete_blocked",
    },
    Command {
        op: RowOp::Apply,
        icon: icons::APPLY_CHANGES,
        table_label: "status_bar.table_apply",
        shared_label: "status_bar.op_apply_tip",
        idle_reason: "data_page.no_pending_changes",
    },
    Command {
        op: RowOp::Undo,
        icon: icons::UNDO_CHANGE,
        table_label: "status_bar.table_undo",
        shared_label: "status_bar.table_undo",
        idle_reason: "status_bar.undo_idle",
    },
    Command {
        op: RowOp::Discard,
        icon: icons::DISCARD_ALL,
        table_label: "status_bar.table_discard",
        shared_label: "status_bar.op_discard_tip",
        idle_reason: "data_page.no_pending_changes",
    },
    Command {
        op: RowOp::Refresh,
        icon: icons::REFRESH_PAGE,
        table_label: "status_bar.table_refresh",
        shared_label: "status_bar.query_refresh",
        idle_reason: "data_page.browse_rejected",
    },
    Command {
        op: RowOp::Cancel,
        icon: icons::STOP,
        table_label: "status_bar.table_stop",
        shared_label: "status_bar.cancel_batch_tip",
        idle_reason: "status_bar.stop_idle",
    },
];

const APPLY: usize = 2;
const UNDO: usize = 3;
const STOP: usize = 6;
const PAGER_LABELS: [&str; 4] = [
    "status_bar.pager_first",
    "status_bar.pager_previous",
    "status_bar.pager_next",
    "status_bar.pager_last",
];
const OVERFLOW_ORDER: [usize; 5] = [4, UNDO, 5, 1, 0];

pub(super) struct WorkspaceOperations {
    pub viewport: gtk::ScrolledWindow,
    pub row: gtk::Box,
    pub left: gtk::Box,
    pub right: gtk::Box,
    groups: [gtk::Box; 3],
    buttons: [gtk::Button; COMMANDS.len()],
    more: gtk::MenuButton,
    popup: gtk::Popover,
    entries: [gtk::Button; COMMANDS.len()],
    pager: gtk::Box,
    pager_buttons: [gtk::Button; 4],
    summary: gtk::Label,
    detail: gtk::ToggleButton,
    range: gtk::Label,
    selected: gtk::Label,
    context: Cell<OpsContext>,
    object: RefCell<Option<ObjectRef>>,
    last_width: Cell<i32>,
    tier: Cell<Option<layout::Tier>>,
    overflow_focus: Cell<Option<usize>>,
}

impl WorkspaceOperations {
    pub fn new(on_command: Rc<dyn Fn(RowOp)>, on_page: Rc<dyn Fn(PagerAction)>) -> Rc<Self> {
        let horizontal = || gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let left = horizontal();
        left.set_valign(gtk::Align::Center);
        let groups = std::array::from_fn(|_| {
            let group = horizontal();
            left.append(&group);
            group
        });
        let buttons = std::array::from_fn(|index| {
            let spec = &COMMANDS[index];
            let button = icon_button(&operation_image(spec.icon));
            button.set_sensitive(false);
            groups[if index < 2 {
                0
            } else if index < 5 {
                1
            } else {
                2
            }]
            .append(&button);
            let dispatch = Rc::clone(&on_command);
            let op = spec.op;
            button.connect_clicked(move |_| dispatch(op));
            button
        });
        buttons[APPLY].add_css_class("table-bottom-apply");
        buttons[STOP].add_css_class("table-bottom-stop");

        let more = gtk::MenuButton::new();
        more.add_css_class("flat");
        more.add_css_class("table-bottom-more");
        more.set_child(Some(&gtk::Image::from_icon_name("view-more-symbolic")));
        name_control(&more, l10n::t("status_bar.table_more"), None);
        more.set_visible(false);
        let popup = gtk::Popover::new();
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let entries = std::array::from_fn(|index| {
            let spec = &COMMANDS[index];
            let content = gtk::Box::new(
                gtk::Orientation::Horizontal,
                layout::metrics().table_bottom_item_gap,
            );
            content.append(&operation_image(spec.icon));
            content.append(&gtk::Label::new(None));
            let item = gtk::Button::builder().child(&content).build();
            item.add_css_class("flat");
            list.append(&item);
            let dispatch = Rc::clone(&on_command);
            let popup = popup.downgrade();
            let op = spec.op;
            item.connect_clicked(move |_| {
                if let Some(popup) = popup.upgrade() {
                    popup.popdown();
                }
                dispatch(op);
            });
            item
        });
        popup.set_child(Some(&list));
        more.set_popover(Some(&popup));
        left.append(&more);

        let right = horizontal();
        right.set_valign(gtk::Align::Center);
        let range = readout();
        let selected = readout();
        right.append(&range);
        right.append(&selected);
        let detail = gtk::ToggleButton::new();
        detail.add_css_class("flat");
        detail.add_css_class("table-bottom-action");
        detail.set_child(Some(&operation_image(icons::detail_toggle(
            layout::current_tier(),
        ))));
        detail.set_sensitive(false);
        detail.connect_clicked(move |_| on_command(RowOp::ToggleDetail));
        right.append(&detail);

        let pager = horizontal();
        pager.add_css_class("sqarvo-pager");
        let summary = readout();
        summary.add_css_class("sqarvo-pager-label");
        let pager_buttons = [
            (icons::FIRST_PAGE, PagerAction::First),
            (icons::PAGE_PREV, PagerAction::Previous),
            (icons::PAGE_NEXT, PagerAction::Next),
            (icons::LAST_PAGE, PagerAction::Last),
        ]
        .map(|(icon, action)| {
            if action == PagerAction::Next {
                pager.append(&summary);
            }
            let button = icon_button(&gtk::Image::from_icon_name(icon));
            button.set_sensitive(false);
            name_control(&button, action.label(), None);
            let dispatch = Rc::clone(&on_page);
            button.connect_clicked(move |_| dispatch(action));
            pager.append(&button);
            button
        });
        right.append(&pager);

        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        row.update_property(&[gtk::accessible::Property::Label(l10n::t(
            "shell.layout_operations",
        ))]);
        row.add_css_class("sqarvo-status-bar");
        row.add_css_class("sqarvo-workspace-ops");
        row.append(&left);
        let spacer = horizontal();
        spacer.set_hexpand(true);
        row.append(&spacer);
        row.append(&right);

        // Allocate against the actual central region. Optional children do not
        // contribute to the Shell minimum before they can be moved into More.
        let viewport = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&row)
            .build();
        viewport.set_focusable(false);

        let toolbar = Rc::new(Self {
            viewport,
            row,
            left,
            right,
            groups,
            buttons,
            more,
            popup,
            entries,
            pager,
            pager_buttons,
            summary,
            detail,
            range,
            selected,
            context: Cell::new(OpsContext::None),
            object: RefCell::new(None),
            last_width: Cell::new(0),
            tier: Cell::new(None),
            overflow_focus: Cell::new(None),
        });
        let weak = Rc::downgrade(&toolbar);
        toolbar.viewport.add_tick_callback(move |viewport, _| {
            let Some(toolbar) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let width = viewport.width();
            if width != toolbar.last_width.get()
                || toolbar.tier.get() != Some(layout::current_tier())
            {
                toolbar.reflow();
            }
            glib::ControlFlow::Continue
        });
        let weak = Rc::downgrade(&toolbar);
        toolbar.popup.connect_closed(move |_| {
            if let Some(toolbar) = weak.upgrade() {
                toolbar.reflow();
            }
        });
        toolbar
    }

    pub fn apply_table(&self, snapshot: &StatusSnapshot) {
        self.context.set(OpsContext::Table);
        self.pager.set_visible(true);
        let object = snapshot.table.as_ref().map(|table| &table.reference);
        if self.object.borrow().as_ref() != object {
            self.object.replace(object.cloned());
            self.popup.popdown();
        }
        self.detail.set_active(snapshot.detail_mode);
        self.update_commands(
            &snapshot.row_ops,
            snapshot.pending,
            snapshot.browse_block_reason,
        );
        let text = match (&snapshot.table, snapshot.state) {
            (None, _) => String::new(),
            (_, DataState::Disconnected) => l10n::t("status_bar.pager_disconnected").to_owned(),
            (_, DataState::Loading) if !snapshot.has_page => {
                l10n::t("status_bar.pager_loading").to_owned()
            }
            (_, DataState::Error) if !snapshot.has_page => {
                l10n::t("status_bar.pager_error").to_owned()
            }
            (_, _) if snapshot.has_page => {
                let count = match (snapshot.total_kind, snapshot.page_count) {
                    (TotalKind::Exact, Some(count)) => count.to_string(),
                    (TotalKind::Estimate, Some(count)) => format!("≈{count}"),
                    _ => "?".to_owned(),
                };
                format!("{} / {count}", snapshot.page_index)
            }
            _ => String::new(),
        };
        self.summary.set_visible(!text.is_empty());
        self.summary.set_text(&text);
        for ((button, enabled), label) in self
            .pager_buttons
            .iter()
            .zip([
                snapshot.can_first,
                snapshot.can_previous,
                snapshot.can_next,
                snapshot.can_last,
            ])
            .zip(PAGER_LABELS)
        {
            let reason = (!enabled).then(|| {
                snapshot
                    .browse_block_reason
                    .unwrap_or_else(|| l10n::t("status_bar.page_boundary"))
            });
            button.set_sensitive(enabled);
            name_control(button, l10n::t(label), reason);
        }
        self.range.set_text(
            &if snapshot.has_page && snapshot.state != DataState::Disconnected {
                let total = snapshot
                    .total_text
                    .as_deref()
                    .unwrap_or_else(|| l10n::t("status_bar.page_range_unavailable"));
                format!("{} · {total}", snapshot.position_text)
            } else {
                String::new()
            },
        );
        self.update_selection(
            (snapshot.selection_mode, snapshot.selected_count),
            snapshot.detail_row_number,
        );
        self.reflow();
    }

    pub fn apply_query(
        &self,
        ops: &RowOpsState,
        selection: (SelectionMode, usize),
        detail: bool,
        detail_row: Option<u64>,
    ) {
        if self.context.replace(OpsContext::Query) != OpsContext::Query {
            self.popup.popdown();
        }
        self.object.replace(None);
        self.pager.set_visible(false);
        self.range.set_text("");
        self.summary.set_text("");
        self.summary.set_visible(false);
        self.detail.set_active(detail);
        self.update_selection(selection, detail_row);
        self.update_commands(ops, 0, None);
        self.reflow();
    }

    fn update_selection(&self, (mode, count): (SelectionMode, usize), detail_row: Option<u64>) {
        let key = match mode {
            SelectionMode::Cells => "status_bar.selected_cell_count",
            _ => "status_bar.selected_row_count",
        };
        let selection = if let Some(row) = detail_row {
            l10n::tf("status_bar.detail_row", &[("row", row.to_string())])
        } else if count > 0 {
            l10n::tf_n(key, count as i64, &[("n", count.to_string())])
        } else {
            String::new()
        };
        self.selected.set_text(&selection);
    }

    pub fn apply_shared(&self, context: OpsContext, ops: &RowOpsState) {
        self.context.set(context);
        self.pager.set_visible(true);
        self.object.replace(None);
        self.popup.popdown();
        self.detail.set_active(false);
        self.range.set_text("");
        self.selected.set_text("");
        self.summary.set_text("");
        self.summary.set_visible(false);
        for (button, label) in self.pager_buttons.iter().zip(PAGER_LABELS) {
            button.set_sensitive(false);
            name_control(button, l10n::t(label), ops.reason.as_deref());
        }
        self.update_commands(ops, 0, None);
        self.reflow();
    }

    pub fn activate_stop(&self) -> bool {
        if !self.buttons[STOP].get_sensitive() {
            return false;
        }
        self.buttons[STOP].emit_clicked();
        true
    }

    fn update_commands(&self, ops: &RowOpsState, pending: usize, browse_reason: Option<&str>) {
        let context = self.context.get();
        for (index, enabled) in [
            ops.add,
            ops.delete,
            ops.apply,
            ops.undo,
            ops.discard,
            ops.refresh,
            ops.cancel,
        ]
        .into_iter()
        .enumerate()
        {
            let spec = &COMMANDS[index];
            let (base, reason) = if spec.op == RowOp::Cancel {
                let (base, idle) = cancel_copy(context);
                let reason = if context == OpsContext::Query {
                    idle
                } else {
                    ops.reason.as_deref().or(idle)
                };
                (base, reason)
            } else if context == OpsContext::Table {
                let specific = match spec.op {
                    RowOp::Refresh => browse_reason,
                    RowOp::Delete if ops.delete_needs_refresh => {
                        Some(l10n::t("data_page.row_refresh_before_edit"))
                    }
                    _ => None,
                };
                (
                    l10n::t(spec.table_label),
                    specific
                        .or(ops.reason.as_deref())
                        .or_else(|| Some(l10n::t(spec.idle_reason))),
                )
            } else {
                (l10n::t(spec.shared_label), ops.reason.as_deref())
            };
            let reason = (!enabled).then_some(reason).flatten();
            let button = &self.buttons[index];
            let entry = &self.entries[index];
            button.set_sensitive(enabled);
            entry.set_sensitive(enabled);
            if let Some(label) = entry
                .child()
                .and_then(|content| content.last_child())
                .and_downcast::<gtk::Label>()
            {
                label.set_text(base);
            }
            name_control(button, base, reason);
            name_control(entry, base, reason);
            if spec.op == RowOp::Apply && enabled && pending > 0 {
                button.set_tooltip_text(Some(&l10n::tf(
                    "status_bar.table_apply_pending",
                    &[("base", base.to_owned()), ("count", pending.to_string())],
                )));
            }
        }
        let active = self.detail.is_active();
        self.detail.set_sensitive(ops.detail);
        let base = l10n::t(if active {
            "status_bar.detail_switch_back"
        } else {
            "status_bar.detail_tip"
        });
        let reason = (!ops.detail).then(|| {
            ops.reason
                .as_deref()
                .unwrap_or_else(|| l10n::t("data_page.detail_need_selection"))
        });
        name_control(&self.detail, base, reason);
    }

    fn reflow(&self) {
        let width = self.viewport.width();
        if self.popup.is_visible() || width <= 0 {
            return;
        }
        self.reflow_for_width(width, layout::current_tier());
    }

    fn reflow_for_width(&self, width: i32, tier: layout::Tier) {
        self.last_width.set(width);
        let m = layout::Metrics::for_tier(tier);
        if self.tier.replace(Some(tier)) != Some(tier) {
            self.left.set_spacing(m.table_bottom_group_gap);
            self.left.set_margin_end(m.table_bottom_group_gap);
            self.right.set_spacing(m.table_bottom_group_gap);
            self.pager.set_spacing(m.table_bottom_item_gap);
            for group in &self.groups {
                group.set_spacing(m.table_bottom_item_gap);
            }
            if let Some(image) = self.detail.child().and_downcast::<gtk::Image>() {
                image.set_icon_name(Some(icons::detail_toggle(tier)));
                image.set_pixel_size(m.table_bottom_icon);
            }
            for child in self
                .buttons
                .iter()
                .chain(&self.pager_buttons)
                .filter_map(gtk::Button::child)
                .chain(self.more.child())
            {
                if let Ok(image) = child.downcast::<gtk::Image>() {
                    image.set_pixel_size(m.table_bottom_icon);
                }
            }
            for content in self
                .entries
                .iter()
                .filter_map(|entry| entry.child().and_downcast::<gtk::Box>())
            {
                content.set_spacing(m.table_bottom_item_gap);
                if let Some(image) = content.first_child().and_downcast::<gtk::Image>() {
                    image.set_pixel_size(m.table_bottom_icon);
                }
            }
        }
        let mut direct = [true; COMMANDS.len()];
        let mut overflow = [false; COMMANDS.len()];
        direct[UNDO] = self.context.get() != OpsContext::None;
        let mut range = !self.range.text().is_empty();
        let mut selected = !self.selected.text().is_empty();
        let text_width = |label: &gtk::Label| {
            label
                .create_pango_layout(Some(&label.text()))
                .pixel_size()
                .0
        };
        let summary_width = if self.summary.is_visible() {
            text_width(&self.summary) + m.table_bottom_item_gap
        } else {
            0
        };
        let fixed = 2 * m.table_bottom_padding
            + 2 * m.table_bottom_group_gap
            + m.table_bottom_button
            + if self.pager.is_visible() {
                4 * m.table_bottom_button + 3 * m.table_bottom_item_gap + summary_width
            } else {
                0
            };
        let needed = |direct: &[bool; COMMANDS.len()], more: bool, range: bool, selected: bool| {
            let mut groups = [0, 0, 0];
            for (count, group) in groups
                .iter_mut()
                .zip([&direct[..2], &direct[2..5], &direct[5..]])
            {
                *count = group.iter().filter(|visible| **visible).count() as i32;
            }
            let groups_width: i32 = groups
                .into_iter()
                .filter(|count| *count > 0)
                .map(|count| {
                    count * m.table_bottom_button
                        + (count - 1) * m.table_bottom_item_gap
                        + m.table_bottom_group_gap
                })
                .sum();
            fixed + groups_width - m.table_bottom_group_gap
                + if more {
                    m.table_bottom_button + m.table_bottom_group_gap
                } else {
                    0
                }
                + if range {
                    text_width(&self.range) + m.table_bottom_group_gap
                } else {
                    0
                }
                + if selected {
                    text_width(&self.selected) + m.table_bottom_group_gap
                } else {
                    0
                }
        };
        if needed(&direct, false, range, selected) > width {
            range = false;
        }
        if needed(&direct, false, range, selected) > width {
            selected = false;
        }
        let mut more = false;
        for index in OVERFLOW_ORDER {
            if needed(&direct, more, range, selected) <= width {
                break;
            }
            if direct[index] {
                direct[index] = false;
                overflow[index] = true;
                more = true;
            }
        }
        if more {
            self.more.set_visible(true);
        }
        for (index, (button, entry)) in self.buttons.iter().zip(&self.entries).enumerate() {
            if overflow[index] && button.has_focus() {
                self.overflow_focus.set(Some(index));
                self.more.grab_focus();
            }
            button.set_visible(direct[index]);
            entry.set_visible(overflow[index]);
        }
        for (group, direct) in self
            .groups
            .iter()
            .zip([&direct[..2], &direct[2..5], &direct[5..]])
        {
            group.set_visible(direct.contains(&true));
        }
        if !more && self.more.is_visible() {
            let more_focused = self
                .more
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| focus.is_ancestor(&self.more) || focus == self.more);
            if more_focused {
                let index = self
                    .overflow_focus
                    .take()
                    .filter(|index| direct[*index])
                    .unwrap_or(APPLY);
                if !self.buttons[index].grab_focus() {
                    self.detail.grab_focus();
                }
            }
            self.more.set_visible(false);
        }
        self.range.set_visible(range);
        self.selected.set_visible(selected);
        let full_readout = [self.range.text(), self.selected.text()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        self.summary
            .set_tooltip_text((!full_readout.is_empty()).then_some(full_readout.as_str()));
        self.summary
            .update_property(&[gtk::accessible::Property::Description(&full_readout)]);
    }
}

fn readout() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class("dim-label");
    label.set_valign(gtk::Align::Center);
    label.set_visible(false);
    label
}

fn operation_image(icon: &str) -> gtk::Image {
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(layout::metrics().table_bottom_icon);
    // Allocate the image at its own size. A fill-aligned GtkImage centers the
    // icon when drawing, which introduces a half-pixel offset in an odd box.
    image.set_halign(gtk::Align::Center);
    image.set_valign(gtk::Align::Center);
    image
}

fn icon_button(image: &gtk::Image) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_child(Some(image));
    button.add_css_class("flat");
    button.add_css_class("table-bottom-action");
    button
}

fn name_control(
    widget: &(impl IsA<gtk::Widget> + IsA<gtk::Accessible>),
    label: &str,
    reason: Option<&str>,
) {
    let tooltip = reason.map(|reason| {
        l10n::tf(
            "status_bar.row_op_unavailable",
            &[("base", label.to_owned()), ("reason", reason.to_owned())],
        )
    });
    widget.set_tooltip_text(Some(tooltip.as_deref().unwrap_or(label)));
    widget.update_property(&[
        gtk::accessible::Property::Label(label),
        gtk::accessible::Property::Description(reason.unwrap_or_default()),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn detail_toggle_keeps_the_symbolic_resource_for_each_density() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            icons::install();
            let toolbar = WorkspaceOperations::new(Rc::new(|_| {}), Rc::new(|_| {}));
            let image = toolbar.detail.child().and_downcast::<gtk::Image>().unwrap();
            let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
            let mut ops = crate::tabs::TabSet::empty_row_ops();
            ops.detail = true;
            for (tier, expected) in [
                (
                    layout::Tier::Compact,
                    "sqarvo-row-detail-detail-16-symbolic",
                ),
                (
                    layout::Tier::Comfortable,
                    "sqarvo-row-detail-detail-20-symbolic",
                ),
                (layout::Tier::Large, "sqarvo-row-detail-detail-24-symbolic"),
                (
                    layout::Tier::Compact,
                    "sqarvo-row-detail-detail-16-symbolic",
                ),
            ] {
                toolbar.reflow_for_width(1000, tier);
                for (active, tooltip) in [
                    (false, "status_bar.detail_tip"),
                    (true, "status_bar.detail_switch_back"),
                ] {
                    toolbar.detail.set_active(active);
                    toolbar.update_commands(&ops, 0, None);
                    assert_eq!(toolbar.detail.child().as_ref(), Some(image.upcast_ref()));
                    assert_eq!(image.icon_name().as_deref(), Some(expected));
                    assert_eq!(
                        toolbar.detail.tooltip_text().as_deref(),
                        Some(l10n::t(tooltip))
                    );
                    let resolved = theme.lookup_icon(
                        expected,
                        &[],
                        image.pixel_size(),
                        image.scale_factor(),
                        gtk::TextDirection::None,
                        gtk::IconLookupFlags::empty(),
                    );
                    let uri = format!(
                        "resource://{}/scalable/actions/{expected}.svg",
                        icons::RESOURCE_PATH
                    );
                    assert_eq!(resolved.file().unwrap().uri().as_str(), uri);
                    assert!(resolved.is_symbolic());
                }
            }
        });
    }

    #[test]
    #[ignore = "requires the isolated GTK display"]
    fn narrow_bottom_keeps_core_and_routes_overflow_commands() {
        gtk::test_synced(|| {
            adw::init().unwrap();
            icons::install();
            let sent = Rc::new(Cell::new(None));
            let handler = Rc::clone(&sent);
            let toolbar =
                WorkspaceOperations::new(Rc::new(move |op| handler.set(Some(op))), Rc::new(|_| {}));
            let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
            for ((button, entry), expected) in toolbar.buttons.iter().zip(&toolbar.entries).zip([
                "sqarvo-data-add-row-symbolic",
                "sqarvo-data-delete-rows-symbolic",
                "sqarvo-data-apply-changes-symbolic",
                "sqarvo-data-undo-change-symbolic",
                "sqarvo-data-discard-all-symbolic",
                "sqarvo-data-refresh-page-symbolic",
                "sqarvo-data-stop-symbolic",
            ]) {
                for image in [
                    button.child(),
                    entry.child().and_then(|row| row.first_child()),
                ] {
                    let image = image.and_downcast::<gtk::Image>().unwrap();
                    assert_eq!(image.icon_name().as_deref(), Some(expected));
                }
                let uri = format!(
                    "resource://{}/scalable/actions/{expected}.svg",
                    icons::RESOURCE_PATH
                );
                for tier in [
                    layout::Tier::Compact,
                    layout::Tier::Comfortable,
                    layout::Tier::Large,
                ] {
                    let resolved = theme.lookup_icon(
                        expected,
                        &[],
                        layout::Metrics::for_tier(tier).table_bottom_icon,
                        1,
                        gtk::TextDirection::None,
                        gtk::IconLookupFlags::empty(),
                    );
                    assert_eq!(resolved.file().unwrap().uri().as_str(), uri);
                    assert!(resolved.is_symbolic());
                }
            }
            let mut child = toolbar.pager.first_child();
            for expected in [
                toolbar.pager_buttons[0].clone().upcast::<gtk::Widget>(),
                toolbar.pager_buttons[1].clone().upcast(),
                toolbar.summary.clone().upcast(),
                toolbar.pager_buttons[2].clone().upcast(),
                toolbar.pager_buttons[3].clone().upcast(),
            ] {
                assert_eq!(child.as_ref(), Some(&expected));
                child = expected.next_sibling();
            }
            assert!(child.is_none());
            for (tier, narrow, no_readouts, wide) in [
                (layout::Tier::Compact, 335, 475, 850),
                (layout::Tier::Comfortable, 420, 575, 1050),
                (layout::Tier::Large, 500, 675, 1260),
            ] {
                toolbar.context.set(OpsContext::Table);
                let mut ops = crate::tabs::TabSet::empty_row_ops();
                ops.discard = true;
                ops.undo = true;
                ops.detail = true;
                toolbar.update_commands(&ops, 0, None);
                toolbar.summary.set_text("3 / 45");
                toolbar.summary.set_visible(true);
                toolbar.range.set_text("第 1001–1500 行 · 共 22000 行");
                toolbar.selected.set_text("已选中 1 个单元格");

                toolbar.reflow_for_width(wide, tier);
                assert!(toolbar.range.is_visible() && toolbar.selected.is_visible());
                assert!(!toolbar.more.is_visible());
                toolbar.reflow_for_width(no_readouts, tier);
                assert!(!toolbar.range.is_visible());
                assert!(!toolbar.more.is_visible());
                toolbar.reflow_for_width(narrow, tier);
                assert!(!toolbar.range.is_visible() && !toolbar.selected.is_visible());
                assert!(toolbar.more.is_visible());
                assert!(!toolbar.buttons[4].is_visible());
                assert!(toolbar.entries[4].get_visible() && toolbar.entries[4].get_sensitive());
                assert!(toolbar.buttons[APPLY].is_visible() && toolbar.buttons[STOP].is_visible());
                assert!(toolbar.detail.is_visible());
                assert!(toolbar.pager_buttons.iter().all(WidgetExt::is_visible));
                toolbar.entries[4].emit_clicked();
                assert_eq!(sent.take(), Some(RowOp::Discard));
                toolbar.reflow_for_width(wide, tier);
                assert!(toolbar.buttons[4].is_visible() && !toolbar.entries[4].get_visible());
            }
        });
    }
}
