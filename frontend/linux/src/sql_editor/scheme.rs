//! Native syntax schemes for SQL buffers.

use adw::prelude::*;
use gtk::{gio, glib};
use sourceview5::{Buffer, StyleSchemeManager, prelude::*};

const SCHEME_DIR: &str = "resource:///io/sqarvo/sql-editor/styles";

thread_local! {
    static SQL_RESOURCES: bool = {
        if let Err(error) = gio::resources_register_include!("sqarvo-sql-editor.gresource") {
            eprintln!("[sql editor] 无法注册 SQL 编辑器资源：{error}");
            false
        } else {
            true
        }
    };
    static SQL_SCHEMES: Option<StyleSchemeManager> = load_schemes();
}

pub(super) fn resources_registered() -> bool {
    SQL_RESOURCES.with(|registered| *registered)
}

/// Apply the editor theme and follow the system appearance for this buffer.
pub(super) fn bind(manager: &adw::StyleManager, buffer: &Buffer) {
    apply(manager, buffer);
    for signal in ["notify::dark", "notify::high-contrast"] {
        manager.connect_closure(
            signal,
            false,
            glib::closure_local!(
                #[watch]
                buffer,
                move |manager: adw::StyleManager, _property: glib::ParamSpec| {
                    apply(&manager, buffer);
                }
            ),
        );
    }
}

fn load_schemes() -> Option<StyleSchemeManager> {
    // The library added GResource URIs to scheme search paths in 5.16.
    // Older supported versions continue to use their installed schemes.
    if !sourceview5::check_version(5, 16, 0) || !resources_registered() {
        return None;
    }
    let manager = StyleSchemeManager::new();
    manager.prepend_search_path(SCHEME_DIR);
    Some(manager)
}

fn apply(manager: &adw::StyleManager, buffer: &Buffer) {
    let (custom, native) = if manager.is_dark() {
        ("sqarvo-sql-dark", ["Adwaita-dark", "oblivion"])
    } else {
        ("sqarvo-sql-light", ["Adwaita", "classic"])
    };
    let custom_scheme = if manager.is_high_contrast() {
        None
    } else {
        SQL_SCHEMES.with(|schemes| schemes.as_ref()?.scheme(custom))
    };
    let scheme = custom_scheme.or_else(|| {
        let schemes = StyleSchemeManager::default();
        native.into_iter().find_map(|id| schemes.scheme(id))
    });
    buffer.set_style_scheme(scheme.as_ref());
}
