//! Copies the tutorial's bot for its test, `tests/suggestion_box.rs`, which
//! includes the file to reach its private functions. A file that starts
//! with `//!` cannot be included, so the copy has plain comments.

use std::path::Path;

fn main() {
    let example = "examples/suggestion_box.rs";
    println!("cargo::rerun-if-changed={example}");
    let code = std::fs::read_to_string(example).expect("the example exists");
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    std::fs::write(
        Path::new(&out).join("suggestion_box.rs"),
        code.replace("//!", "//"),
    )
    .expect("OUT_DIR is writable");
}
