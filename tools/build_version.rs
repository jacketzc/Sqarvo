//! Shared by the desktop and backend Cargo build scripts. Uses only the host Rust standard library.

use std::env;
use std::path::Path;
use std::process::Command;

pub fn emit_build_version(repo_root: &Path) {
    let source = repo_root.join("VERSION");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=SQARVO_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=SQARVO_EXPECTED_SOURCE_COMMIT");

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
    let commit = source_commit(repo_root);
    println!(
        "cargo:rustc-env=SQARVO_BUILD_INFO={{\"build_version\":\"{build}\",\"source_commit\":\"{commit}\"}}"
    );
}

fn source_commit(repo_root: &Path) -> String {
    let expected = match env::var("SQARVO_EXPECTED_SOURCE_COMMIT") {
        Ok(expected) => expected,
        Err(env::VarError::NotPresent) => return "unknown".to_owned(),
        Err(env::VarError::NotUnicode(_)) => panic!("Expected source commit must be UTF-8"),
    };
    assert!(
        expected.len() == 40
            && expected
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Expected source commit must be a full lowercase Git SHA"
    );

    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo_root)
            .arg("--no-optional-locks")
            .args(args)
            .output()
            .expect("Could not run Git to verify build provenance");
        assert!(
            output.status.success(),
            "Could not verify build provenance with Git"
        );
        output.stdout
    };
    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"]);
    assert_eq!(
        String::from_utf8_lossy(&head).trim_end(),
        expected,
        "Expected source commit does not match checkout HEAD"
    );
    assert!(
        git(&[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])
        .is_empty(),
        "Verified build requires a clean Git checkout"
    );

    // Recheck provenance even if Cargo is reusing an official build at the same
    // HEAD and a change elsewhere would only recompile a dependent crate.
    let paths = git(&["ls-files", "-z"]);
    for path in paths
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = std::str::from_utf8(path).expect("Tracked build paths must be UTF-8");
        assert!(
            !path.contains(['\n', '\r']),
            "Tracked build paths must fit on one line"
        );
        println!("cargo:rerun-if-changed={}", repo_root.join(path).display());
    }
    // These build inputs are discovered by scanning their directories.
    for dir in ["proto", "l10n", "frontend/linux/resources"] {
        let dir = repo_root.join(dir);
        if dir.is_dir() {
            println!("cargo:rerun-if-changed={}", dir.display());
        }
    }
    expected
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
