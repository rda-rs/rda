//! Turns every ```` ```rust ```` block of `docs/guide/*.md` into a function
//! that `src/lib.rs` compiles.
//!
//! Each block becomes one file in `OUT_DIR`, named after its page and line
//! (`commands_l120.rs`, where 120 is the page line of the block's first
//! code line), so a compiler error names the block it is in. The wrapper
//! adds `HEADER_LINES` lines before the code: line `n` of the file is line
//! `120 + n - HEADER_LINES - 1` of the page.
//!
//! A block is the body of an `async fn` returning `rda::Result`, as a
//! handler does, with `rda::prelude::*` in scope, so `?` works on RDA's
//! errors and on any standard error, and items (functions, structs,
//! commands) may sit next to statements. Lines starting with `# ` are part
//! of the code but hidden by the site, as in rustdoc: they hold the setup a
//! reader does not need to see. Blocks marked `rust,ignore` are skipped,
//! and so are blocks right after a `<!-- file: PATH -->` marker: they are
//! copies of whole example files, which build as examples, and a test keeps
//! each copy identical to its file.
//!
//! One helper is in scope in every block: `any::<T>()` (from `src/lib.rs`),
//! a value of any type for hidden setup whose construction does not matter,
//! e.g. `# let ctx: Ctx = any();`. It is never called: the blocks are only
//! compiled, not run.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// Lines of the wrapper before the block's first line.
const HEADER_LINES: usize = 7;

fn main() {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    println!("cargo::rerun-if-changed={}", guide.display());

    let mut pages: Vec<PathBuf> = fs::read_dir(&guide)
        .expect("docs/guide exists")
        .map(|entry| entry.expect("docs/guide is readable").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    pages.sort();

    let mut modules = String::new();
    for page in pages {
        let text = fs::read_to_string(&page)
            .expect("guide pages are UTF-8")
            .replace("\r\n", "\n");
        let stem = page
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("guide page names are UTF-8")
            .replace('-', "_");
        println!("cargo::rerun-if-changed={}", page.display());
        for (line, code) in blocks(&text) {
            let name = format!("{stem}_l{line}");
            let file = out.join(format!("{name}.rs"));
            fs::write(&file, wrap(&page, line, &code)).expect("OUT_DIR is writable");
            let _ = writeln!(
                modules,
                "mod {name} {{ include!(concat!(env!(\"OUT_DIR\"), \"/{name}.rs\")); }}"
            );
        }
    }
    fs::write(out.join("guide.rs"), modules).expect("OUT_DIR is writable");
}

/// The ```` ```rust ```` blocks of a page: the line of their first code line
/// (1-based) and their code, hidden lines included without their `# `.
fn blocks(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut lines = text.lines().enumerate();
    // The last non-blank line before the current one.
    let mut previous = "";
    while let Some((_, line)) = lines.next() {
        let fence = line.trim_start();
        let Some(info) = fence.strip_prefix("```") else {
            if !fence.is_empty() {
                previous = fence;
            }
            continue;
        };
        let indent = line.len() - fence.len();
        let copy_of_file = previous.starts_with("<!-- file:");
        previous = "";
        let wanted = info.trim() == "rust" && !copy_of_file;
        let mut code = String::new();
        let mut first = None;
        for (number, line) in lines.by_ref() {
            let line = line.get(indent..).unwrap_or_else(|| line.trim_start());
            if line.trim_end() == "```" {
                break;
            }
            first.get_or_insert(number + 1);
            let line = match line {
                "#" => "",
                _ => line.strip_prefix("# ").unwrap_or(line),
            };
            code.push_str(line);
            code.push('\n');
        }
        if let (true, Some(first)) = (wanted, first) {
            found.push((first, code));
        }
    }
    found
}

/// The block as the body of a function, with a comment naming its source.
///
/// The `;` after the block ends a trailing expression (a client builder, a
/// value), so the function can return `Ok(())` whatever the block ends with.
fn wrap(page: &Path, line: usize, code: &str) -> String {
    let name = page
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("?");
    let wrapped = format!(
        "// docs/guide/{name}:{line}\n\
         #[allow(unused_imports)] use crate::any;\n\
         #[allow(warnings, clippy::all, clippy::pedantic, unused_must_use)]\n\
         pub(crate) async fn block()\n\
         -> ::rda::Result\n\
         {{\n\
         use ::rda::prelude::*;\n\
         {code}\
         ;\n\
         Ok(())\n\
         }}\n"
    );
    debug_assert_eq!(
        wrapped.lines().position(|l| l == "use ::rda::prelude::*;"),
        Some(HEADER_LINES - 1)
    );
    wrapped
}
