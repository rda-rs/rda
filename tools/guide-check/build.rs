//! Turns every ```` ```rust ```` block of `docs/guide/*.md` and of the error
//! pages `docs/guide/errors/*.md` into a function that `src/lib.rs`
//! compiles.
//!
//! Each block becomes one file in `OUT_DIR`, named after its page and line
//! (`commands_l120.rs`, or `errors_cooldown_l12.rs` for an error page, where 120 is the page line of the block's first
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

    let mut modules = String::new();
    for (folder, prefix) in [("", ""), ("errors", "errors_")] {
        let dir = guide.join(folder);
        println!("cargo::rerun-if-changed={}", dir.display());
        for page in pages(&dir) {
            add_page(&page, folder, prefix, &out, &mut modules);
        }
    }
    fs::write(out.join("guide.rs"), modules).expect("OUT_DIR is writable");
}

/// The Markdown files of a folder, sorted.
fn pages(dir: &Path) -> Vec<PathBuf> {
    let mut pages: Vec<PathBuf> = fs::read_dir(dir)
        .expect("the guide folder exists")
        .map(|entry| entry.expect("the guide folder is readable").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    pages.sort();
    pages
}

/// Writes the blocks of `page` (in `docs/guide/<folder>`) to `out` and
/// their modules to `modules`.
fn add_page(page: &Path, folder: &str, prefix: &str, out: &Path, modules: &mut String) {
    let text = fs::read_to_string(page)
        .expect("guide pages are UTF-8")
        .replace("\r\n", "\n");
    let stem = page
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("guide page names are UTF-8")
        .replace('-', "_")
        .to_lowercase();
    println!("cargo::rerun-if-changed={}", page.display());
    let source = match folder {
        "" => format!("docs/guide/{}", file_name(page)),
        _ => format!("docs/guide/{folder}/{}", file_name(page)),
    };
    for (line, code) in blocks(&text) {
        let name = format!("{prefix}{stem}_l{line}");
        let file = out.join(format!("{name}.rs"));
        fs::write(&file, wrap(&source, line, &code)).expect("OUT_DIR is writable");
        let _ = writeln!(
            modules,
            "mod {name} {{ include!(concat!(env!(\"OUT_DIR\"), \"/{name}.rs\")); }}"
        );
    }
}

/// The file name of a page.
fn file_name(page: &Path) -> &str {
    page.file_name()
        .and_then(|name| name.to_str())
        .expect("guide page names are UTF-8")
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
fn wrap(source: &str, line: usize, code: &str) -> String {
    let wrapped = format!(
        "// {source}:{line}\n\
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
