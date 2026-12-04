use sourceview5::prelude::*;

use crate::sql_editor::{EditorMode, SqlEditor};

/// Runs inside the same isolated GTK runner as product functional tests.
#[test]
#[ignore = "requires the isolated GTK display"]
fn sql_editor_controlled_load_and_buffer_isolation() {
    adw::init().expect("isolated GTK display");

    let query = SqlEditor::new(EditorMode::Query);
    let view = SqlEditor::new(EditorMode::View);
    let read_only = SqlEditor::new(EditorMode::ReadOnly);
    let contents = |editor: &SqlEditor| {
        let buffer = editor.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    };

    query.set_sql("SELECT '查询🙂';");
    view.set_sql("SELECT '视图é';");
    read_only.set_sql("SELECT '只读🧪';");
    assert!(query.view().is_editable());
    assert!(view.view().is_editable());
    assert!(!read_only.view().is_editable());
    assert!(!read_only.buffer().enables_undo());

    query.view().emit_by_name::<()>("insert-at-cursor", &[&" "]);
    assert_eq!(contents(&query), "SELECT '查询🙂'; ");
    assert!(query.buffer().can_undo());
    assert!(!view.buffer().can_undo());
    assert_eq!(contents(&view), "SELECT '视图é';");

    let buffer = read_only.buffer();
    buffer.select_range(&buffer.end_iter(), &buffer.start_iter());
    read_only
        .view()
        .emit_by_name::<()>("insert-at-cursor", &[&"覆盖"]);
    read_only.view().emit_by_name::<()>("cut-clipboard", &[]);
    buffer.insert(&mut buffer.start_iter(), "blocked");
    buffer.delete(&mut buffer.start_iter(), &mut buffer.end_iter());
    assert_eq!(contents(&read_only), "SELECT '只读🧪';");
    assert!(!buffer.can_undo());
    assert!(!buffer.can_redo());

    read_only.set_sql("SELECT '新的定义';");
    assert_eq!(contents(&read_only), "SELECT '新的定义';");
    assert!(!buffer.can_undo());

    // A view editor switches between editable and read-only snapshots in place.
    let view_buffer = view.buffer();
    view.view().set_editable(false);
    view_buffer.insert(&mut view_buffer.start_iter(), "blocked");
    view_buffer.delete(&mut view_buffer.start_iter(), &mut view_buffer.end_iter());
    assert_eq!(contents(&view), "SELECT '视图é';");
    view.set_sql("CREATE VIEW sample AS VALUES (7)");
    assert_eq!(contents(&view), "CREATE VIEW sample AS VALUES (7)");
    view.view().set_editable(true);
    view_buffer.insert(&mut view_buffer.end_iter(), ";");
    assert_eq!(contents(&view), "CREATE VIEW sample AS VALUES (7);");

    query.set_sql("SELECT 42;");
    assert_eq!(contents(&query), "SELECT 42;");
    assert!(!query.buffer().can_undo());
    assert!(!query.buffer().can_redo());

    query.set_sql("SELECT 'é'; -- comment");
    let buffer = query.buffer();
    buffer.ensure_highlight(&buffer.start_iter(), &buffer.end_iter());
    assert!(buffer.iter_has_context_class(&buffer.iter_at_offset(8), "string"));
    assert!(buffer.iter_has_context_class(&buffer.iter_at_offset(15), "comment"));
}
