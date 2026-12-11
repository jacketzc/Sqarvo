//! Route file manager and object-tree requests through the same single-file flow.

use std::path::PathBuf;
use std::rc::Weak;

use super::*;
use crate::sqlite_open::SqliteFile;

thread_local! {
    static WINDOW_STATE: RefCell<Weak<UiState>> = const { RefCell::new(Weak::new()) };
}

#[derive(Default)]
pub(super) struct FileOpen {
    profiles_ready: Cell<Option<bool>>,
    pending: RefCell<Option<PathBuf>>,
    inspecting: Cell<bool>,
}

pub(super) fn attach(state: &Rc<UiState>) {
    WINDOW_STATE.with(|slot| slot.replace(Rc::downgrade(state)));
}

pub fn open_sqlite_files(app: &adw::Application, files: &[gio::File]) {
    activate(app);
    if let Some(state) = WINDOW_STATE.with(|slot| slot.borrow().upgrade()) {
        request(&state, files);
    }
}

pub(super) fn install_drop(state: &Rc<UiState>, tree: &TreePanel) {
    let state = Rc::downgrade(state);
    crate::sqlite_open::install_drop(tree.widget(), move |files| {
        if let Some(state) = state.upgrade() {
            request(&state, files);
        }
    });
}

fn request(state: &Rc<UiState>, files: &[gio::File]) {
    if state.sqlite_open.profiles_ready.get() == Some(false) {
        message(state, "dialogs.sqlite_open_unavailable");
        return;
    }
    let [file] = files else {
        message(state, "dialogs.sqlite_open_one_file");
        return;
    };
    let Some(path) = file.path().filter(|_| file.is_native()) else {
        message(state, "dialogs.sqlite_open_path");
        return;
    };
    if state.sqlite_open.inspecting.get()
        || state.sqlite_open.pending.borrow().is_some()
        || connection_dialog_open(state)
    {
        message(state, "dialogs.sqlite_open_busy");
        return;
    }
    state.sqlite_open.pending.replace(Some(path));
    start_if_ready(state);
}

pub(super) fn profiles_loading(state: &UiState) {
    state.sqlite_open.profiles_ready.set(None);
}

pub(super) fn profiles_loaded(state: &Rc<UiState>, available: bool) {
    state.sqlite_open.profiles_ready.set(Some(available));
    if available {
        start_if_ready(state);
    } else {
        state.sqlite_open.pending.take();
    }
}

fn connection_dialog_open(state: &UiState) -> bool {
    state
        .dialog
        .borrow()
        .as_ref()
        .is_some_and(|dialog| dialog.is_open())
}

fn start_if_ready(state: &Rc<UiState>) {
    if !state.backend_ready.get() || state.sqlite_open.profiles_ready.get() != Some(true) {
        return;
    }
    let Some(path) = state.sqlite_open.pending.take() else {
        return;
    };
    if connection_dialog_open(state) {
        message(state, "dialogs.sqlite_open_busy");
        return;
    }
    let Some(registry) = state.registry.borrow().clone() else {
        message(state, "dialogs.sqlite_open_unavailable");
        return;
    };
    let Some(worker) = state.worker.borrow().as_ref().cloned() else {
        message(state, "dialogs.sqlite_open_unavailable");
        return;
    };
    let profiles = registry
        .snapshots()
        .into_iter()
        .filter(|row| row.driver == crate::config::SQLITE_DRIVER_ID)
        .filter_map(|row| registry.saved(&row.key))
        .collect();
    state.sqlite_open.inspecting.set(true);

    let state = Rc::downgrade(state);
    glib::spawn_future_local(async move {
        let inspected = gio::spawn_blocking(move || SqliteFile::inspect(&path)).await;
        let result = match inspected {
            Ok(Ok(file)) => worker
                .inspect_sqlite_file(file.clone(), profiles)
                .await
                .map(|duplicate| (file, duplicate))
                .map_err(|failure| match failure.code() {
                    "sqlite.invalid_file" | "sqlite.open_failed" => "dialogs.sqlite_open_invalid",
                    "sqlite.file_changed" => "dialogs.sqlite_open_changed",
                    "sqlite.identity_unavailable" => "dialogs.sqlite_open_identity_unavailable",
                    "sqlite.duplicate_unverified" => "dialogs.sqlite_open_duplicate_unverified",
                    "sqlite.busy" | "credential.unavailable" => "dialogs.sqlite_open_unreadable",
                    _ => "dialogs.sqlite_open_unavailable",
                }),
            Ok(Err(reason)) => Err(reason),
            Err(_) => Err("dialogs.sqlite_open_unreadable"),
        };
        let Some(state) = state.upgrade() else {
            return;
        };
        state.sqlite_open.inspecting.set(false);
        if state.window.is_visible() {
            match result {
                Ok((file, duplicate)) => finish(&state, file, duplicate),
                Err(reason) => message(&state, reason),
            }
        }
    });
}

fn finish(
    state: &Rc<UiState>,
    file: SqliteFile,
    duplicate: Option<crate::config::SavedConnection>,
) {
    if !state.backend_ready.get() || state.sqlite_open.profiles_ready.get() != Some(true) {
        message(state, "dialogs.sqlite_open_unavailable");
        return;
    }
    if connection_dialog_open(state) {
        message(state, "dialogs.sqlite_open_busy");
        return;
    }
    if let Some(duplicate) = duplicate
        && state
            .registry
            .borrow()
            .as_ref()
            .and_then(|registry| registry.saved(&duplicate.profile_id))
            .is_some_and(|profile| {
                profile.file_path == duplicate.file_path
                    && profile.properties == duplicate.properties
            })
    {
        let dialog = adw::AlertDialog::new(
            Some(l10n::t("dialogs.sqlite_open_title")),
            Some(l10n::t("dialogs.sqlite_open_duplicate")),
        );
        dialog.add_response("close", l10n::t("dialogs.msg_btn_ok"));
        dialog.add_response("locate", l10n::t("dialogs.sqlite_open_locate"));
        dialog.set_close_response("close");
        let key = duplicate.profile_id;
        let weak_state = Rc::downgrade(state);
        dialog.connect_response(Some("locate"), move |_, _| {
            if let Some(state) = weak_state.upgrade()
                && let Some(workspace) = state.workspace.borrow().clone()
            {
                workspace.tree.reveal_target(ActionTarget::new(&key, None));
            }
        });
        dialog.present(Some(&state.window));
    } else {
        open_connection_dialog_with_file(state, None, None, Some(&file));
    }
}

fn message(state: &Rc<UiState>, reason: &'static str) {
    show_message(state, l10n::t("dialogs.sqlite_open_title"), l10n::t(reason));
}
