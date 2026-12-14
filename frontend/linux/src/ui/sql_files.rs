//! Native file selection and confirmation for editor import and one-shot script execution.

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{UiState, Workspace, show_message, target_copy};
use crate::l10n;
use crate::tabs::sql_files::ConfirmedScript;
use crate::workspace_context::{ActionTarget, TargetState};
use adw::prelude::*;
use gtk::{gio, glib};
use std::rc::Rc;

// Fits inside the normal gRPC request limit, including Protobuf overhead.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

struct RunTarget {
    action: ActionTarget,
    revision: u64,
    browse_session: Option<String>,
    catalog: String,
}

impl RunTarget {
    fn capture(
        state: &UiState,
        workspace: &Workspace,
        row: Option<crate::proto::services::v1::ObjectRef>,
    ) -> Option<Self> {
        let registry = state.registry.borrow();
        let registry = registry.as_ref()?;
        let (action, browse_session) = if let Some(row) = row {
            let profile = registry.key_for_session(&row.session_id)?;
            if !registry.tree_reference_is_current(&profile, &row) {
                return None;
            }
            let action = ActionTarget::new(&profile, Some(&row));
            (action, Some(row.session_id))
        } else {
            let target = super::toolbar_target(state, workspace);
            let TargetState::Available(action) = target.action else {
                return None;
            };
            (action, target.browse_session)
        };
        let catalog = if registry.has_database_schema(&action.profile_id) {
            crate::backend::database_scope::database(action.scope.as_ref()?)?
        } else {
            action.scope_name()?
        }
        .to_owned();
        let revision = registry.saved(&action.profile_id)?.revision;
        Some(Self {
            action,
            revision,
            browse_session,
            catalog,
        })
    }

    fn is_current(&self, state: &UiState) -> bool {
        state.backend_ready.get()
            && state.registry.borrow().as_ref().is_some_and(|registry| {
                registry
                    .saved(&self.action.profile_id)
                    .is_some_and(|profile| profile.revision == self.revision)
                    && self.browse_session.as_ref().is_none_or(|session| {
                        registry.key_for_session(session).as_deref()
                            == Some(self.action.profile_id.as_str())
                    })
                    && registry.params_for_key(&self.action.profile_id).is_some()
            })
    }
}

pub(super) fn install(state: &Rc<UiState>) -> (gio::SimpleAction, gio::SimpleAction) {
    let actions = [false, true].map(|run| {
        let action =
            gio::SimpleAction::new(if run { "run-sql-file" } else { "open-sql-file" }, None);
        let weak = Rc::downgrade(state);
        action.connect_activate(move |_, _| {
            if let Some(state) = weak.upgrade() {
                choose(&state, run, None);
            }
        });
        state.window.add_action(&action);
        action
    });
    let [open, run] = actions;
    (open, run)
}

pub(super) fn choose(
    state: &Rc<UiState>,
    run: bool,
    row: Option<crate::proto::services::v1::ObjectRef>,
) {
    let Some(workspace) = state
        .workspace
        .borrow()
        .clone()
        .filter(|_| state.backend_ready.get())
    else {
        return;
    };
    if state.sql_file_busy.get() {
        return;
    }
    let target = if run {
        let Some(target) = RunTarget::capture(state, &workspace, row) else {
            show_message(
                state,
                l10n::t("dialogs.sql_file_error"),
                l10n::t("dialogs.sql_file_target"),
            );
            return;
        };
        Some(target)
    } else {
        None
    };
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(l10n::t("dialogs.sql_file_filter")));
    filter.add_suffix("sql");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let picker = gtk::FileDialog::builder()
        .title(l10n::t(if run {
            "shell.menu.run_sql_file"
        } else {
            "shell.menu.open_sql_file"
        }))
        .filters(&filters)
        .modal(true)
        .build();

    state.sql_file_busy.set(true);
    let weak = Rc::downgrade(state);
    let workspace = Rc::downgrade(&workspace);
    picker.open(
        Some(&state.window),
        None::<&gio::Cancellable>,
        move |result| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            let path = match result {
                Ok(file) => file.path().ok_or("dialogs.sql_file_local"),
                Err(error)
                    if error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gtk::DialogError::Cancelled) =>
                {
                    state.sql_file_busy.set(false);
                    eprintln!("[sql-file] 已取消文件选择");
                    return;
                }
                Err(_) => Err("dialogs.sql_file_read_failed"),
            };
            let weak = Rc::downgrade(&state);
            glib::spawn_future_local(async move {
                let result = match path {
                    Ok(path) => gio::spawn_blocking(move || load(path, run))
                        .await
                        .unwrap_or(Err("dialogs.sql_file_read_failed")),
                    Err(key) => Err(key),
                };
                let Some(state) = weak.upgrade() else {
                    return;
                };
                state.sql_file_busy.set(false);
                let Some(workspace) = workspace.upgrade().filter(|workspace| {
                    state.backend_ready.get()
                        && state
                            .workspace
                            .borrow()
                            .as_ref()
                            .is_some_and(|current| Rc::ptr_eq(workspace, current))
                        && state.window.is_visible()
                }) else {
                    return;
                };
                match result {
                    Ok((name, sql)) => {
                        eprintln!("[sql-file] 已读取 SQL 文件");
                        if let Some(target) = target {
                            confirm(&state, &workspace, target, name, sql);
                        } else if let Err(reason) = workspace.tabs.open_sql_file(&sql) {
                            show_message(&state, l10n::t("dialogs.sql_file_error"), &reason);
                        }
                    }
                    Err(key) => {
                        show_message(&state, l10n::t("dialogs.sql_file_error"), l10n::t(key))
                    }
                }
            });
        },
    );
}

fn confirm(
    state: &Rc<UiState>,
    workspace: &Rc<Workspace>,
    target: RunTarget,
    name: String,
    sql: String,
) {
    if !target.is_current(state) {
        show_message(
            state,
            l10n::t("dialogs.sql_file_error"),
            l10n::t("dialogs.sql_file_target_changed"),
        );
        return;
    }
    let (_, details) = target_copy(
        state,
        workspace,
        &TargetState::Available(target.action.clone()),
    );
    let body = l10n::tf(
        "dialogs.sql_file_run_body",
        &[("file", name), ("target", details.unwrap_or_default())],
    );
    let dialog = adw::AlertDialog::new(Some(l10n::t("dialogs.sql_file_run")), Some(&body));
    dialog.add_response("cancel", l10n::t("dialogs.btn_cancel"));
    dialog.add_response("run", l10n::t("dialogs.sql_file_run_action"));
    dialog.set_response_appearance("run", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = Rc::downgrade(state);
    let workspace = Rc::downgrade(workspace);
    let source = std::cell::RefCell::new(Some(sql));
    dialog.connect_response(None, move |_, response| {
        eprintln!("[sql-file] 运行确认响应：{response}");
        let Some(sql) = source.take().filter(|_| response == "run") else {
            return;
        };
        let (Some(state), Some(workspace)) = (weak.upgrade(), workspace.upgrade()) else {
            return;
        };
        if !target.is_current(&state)
            || !state
                .workspace
                .borrow()
                .as_ref()
                .is_some_and(|current| Rc::ptr_eq(&workspace, current))
        {
            show_message(
                &state,
                l10n::t("dialogs.sql_file_error"),
                l10n::t("dialogs.sql_file_target_changed"),
            );
            return;
        }
        let script = ConfirmedScript {
            profile: target.action.profile_id.clone(),
            revision: target.revision,
            catalog: target.catalog.clone(),
            sql,
        };
        if let Err(reason) = workspace.tabs.run_sql_file(target.action.clone(), script) {
            show_message(&state, l10n::t("dialogs.sql_file_error"), &reason);
        }
    });
    dialog.present(Some(&state.window));
    eprintln!("[sql-file] 已显示运行确认");
}

fn load(path: PathBuf, run: bool) -> Result<(String, String), &'static str> {
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("sql"))
    {
        return Err("dialogs.sql_file_extension");
    }
    let read_error = "dialogs.sql_file_read_failed";
    let file_type = std::fs::metadata(&path)
        .map_err(|_| read_error)?
        .file_type();
    if !file_type.is_file() {
        return Err("dialogs.sql_file_local");
    }
    // Nonblocking prevents a FIFO swapped in after the path check from hanging this worker.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| read_error)?;
    let metadata = file.metadata().map_err(|_| read_error)?;
    if !metadata.is_file() {
        return Err("dialogs.sql_file_local");
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err("dialogs.sql_file_limit");
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| read_error)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("dialogs.sql_file_limit");
    }
    let mut sql = String::from_utf8(bytes).map_err(|_| "dialogs.sql_file_encoding")?;
    if sql.starts_with('\u{feff}') {
        sql.drain(..'\u{feff}'.len_utf8());
    }
    if sql.contains('\0') {
        return Err("dialogs.sql_file_encoding");
    }
    if run && sql.trim().is_empty() {
        return Err("tabs.query_empty_sql");
    }
    Ok((file_name(&path), sql))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn load_sql_file_checks_format_before_dispatch() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let sql = dir.path().join("fixture.SQL");
        std::fs::write(&sql, b"\xef\xbb\xbfSELECT ';';")?;
        assert_eq!(
            load(sql.clone(), true),
            Ok(("fixture.SQL".into(), "SELECT ';';".into()))
        );

        std::fs::write(&sql, b"\xff\0")?;
        assert_eq!(load(sql.clone(), true), Err("dialogs.sql_file_encoding"));

        std::fs::write(&sql, b" \n")?;
        assert_eq!(load(sql.clone(), true), Err("tabs.query_empty_sql"));
        assert!(load(sql.clone(), false).is_ok());

        let mut file = std::fs::File::create(&sql)?;
        file.write_all(b"SELECT 1;")?;
        file.set_len(MAX_FILE_BYTES + 1)?;
        assert_eq!(load(sql, true), Err("dialogs.sql_file_limit"));
        assert_eq!(
            load(dir.path().join("fixture.txt"), true),
            Err("dialogs.sql_file_extension")
        );
        Ok(())
    }
}
