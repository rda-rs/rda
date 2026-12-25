//! Copies the examples that have tests of their own (`tests/`), which
//! include the file to reach its private functions. A file that starts with
//! `//!` cannot be included, so the copy has plain comments.

use std::path::Path;

fn main() {
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    for name in ["cookbook_role_menu.rs", "suggestion_box.rs"] {
        let example = format!("examples/{name}");
        println!("cargo::rerun-if-changed={example}");
        let code = std::fs::read_to_string(&example).expect("the example exists");
        std::fs::write(Path::new(&out).join(name), code.replace("//!", "//"))
            .expect("OUT_DIR is writable");
    }
}
