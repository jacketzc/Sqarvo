#[path = "../../../tools/build_version.rs"]
mod build_version;

fn main() {
    build_version::emit_build_version(std::path::Path::new("../../../"));
}
