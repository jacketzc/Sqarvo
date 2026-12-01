//! Functional probes for the reusable editor, enabled explicitly in isolated QA.

use adw::prelude::*;
use gtk::gio;
use sourceview5::prelude::*;

use crate::layout;
use crate::sql_editor::{EditorMode, SqlEditor};

/// Reads native properties and scroll ranges without reading or logging SQL.
pub(crate) fn describe(editor: &SqlEditor) -> String {
    let view = editor.view();
    let source = editor.source_view();
    let buffer = editor.buffer();
    let cursor = buffer.iter_at_offset(buffer.cursor_position());
    let wrap = match view.wrap_mode() {
        gtk::WrapMode::None => "none",
        gtk::WrapMode::WordChar => "word-char",
        _ => "other",
    };
    let language = buffer.language().map(|language| language.id());
    let scheme = buffer.style_scheme().map(|scheme| scheme.id());
    let horizontal = editor.scroll().hadjustment();
    let vertical = editor.scroll().vadjustment();
    format!(
        "tier={} dialect={} language={} scheme={} scheme_dark={} editable={} monospace={} \
         line_numbers={} highlight_current_line={} match_brackets={} wrap={wrap} \
         logical_lines={} cursor_line={} cursor_column={} can_undo={} can_redo={} \
         h_scroll={} h_page={} h_upper={} v_scroll={} v_page={} v_upper={}",
        layout::current_tier().id(),
        editor.dialect_id(),
        language.as_deref().unwrap_or("none"),
        scheme.as_deref().unwrap_or("none"),
        adw::StyleManager::default().is_dark(),
        view.is_editable(),
        view.is_monospace(),
        source.shows_line_numbers(),
        source.is_highlight_current_line(),
        buffer.is_highlight_matching_brackets(),
        buffer.line_count(),
        cursor.line() + 1,
        cursor.line_offset() + 1,
        buffer.can_undo(),
        buffer.can_redo(),
        horizontal.value(),
        horizontal.page_size(),
        horizontal.upper(),
        vertical.value(),
        vertical.page_size(),
        vertical.upper(),
    )
}

/// Mounts non-query configurations with synthetic SQL and no business callbacks.
pub(crate) fn install_fixtures(app: &adw::Application, parent: &gtk::Window) {
    for (action_name, mode, sql) in [
        (
            "qa-sql-editor-read-only",
            EditorMode::ReadOnly,
            "SELECT '只读🧪';\nSELECT 2;",
        ),
        (
            "qa-sql-editor-view",
            EditorMode::View,
            "SELECT '视图🧪';\nSELECT 2;",
        ),
    ] {
        let action = gio::SimpleAction::new(action_name, None);
        let parent = parent.downgrade();
        action.connect_activate(move |_, _| {
            let Some(parent) = parent.upgrade() else {
                return;
            };
            let editor = SqlEditor::new(mode);
            editor.set_sql(sql);
            let window = gtk::Window::builder()
                .title("SQL 编辑器能力验证")
                .transient_for(&parent)
                .modal(true)
                .destroy_with_parent(true)
                .default_width(500)
                .default_height(250)
                .child(editor.widget())
                .build();
            window.set_application(parent.application().as_ref());
            window.present();
            editor.view().grab_focus();
        });
        app.add_action(&action);
    }
}
