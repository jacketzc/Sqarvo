//! Shared by the desktop and backend Cargo build scripts. Uses only the host Rust standard library.

use std::env;
use std::path::Path;

pub fn emit_build_version(repo_root: &Path) {
    let source = repo_root.join("VERSION");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=SQARVO_BUILD_VERSION");

    let contents = std::fs::read_to_string(&source)
        .unwrap_or_else(|error| panic!("Could not read {}: {error}", source.display()));
    let product = contents.trim();
    let parts: Vec<_> = product.split('.').collect();
    assert!(
        (2..=4).contains(&parts.len())
            && parts.iter().all(|part| {
                !part.is_empty()
                    && (part.len() == 1 || !part.starts_with('0'))
                    && part.bytes().all(|byte| byte.is_ascii_digit())
            }),
        "VERSION must contain a numeric product version with two to four components"
    );

    let build = match env::var("SQARVO_BUILD_VERSION") {
        Ok(build) => build,
        Err(env::VarError::NotPresent) => product.to_owned(),
        Err(env::VarError::NotUnicode(_)) => panic!("SQARVO_BUILD_VERSION must be UTF-8"),
    };
    assert!(
        build == product || is_nightly(&build, product),
        "SQARVO_BUILD_VERSION must match VERSION or be a Nightly of that version"
    );
    println!("cargo:rustc-env=SQARVO_BUILD_VERSION={build}");
}

fn is_nightly(build: &str, product: &str) -> bool {
    let Some((stamp, sha)) = build
        .strip_prefix(product)
        .and_then(|suffix| suffix.strip_prefix("~nightly."))
        .and_then(|nightly| nightly.split_once('.'))
    else {
        return false;
    };
    stamp.len() == 14
        && stamp.bytes().all(|byte| byte.is_ascii_digit())
        && (7..=40).contains(&sha.len())
        && sha
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
