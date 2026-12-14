//! `include_skus!`: a constant per SKU of a `skus.lock` file.
//!
//! The format is the one of `rda_model::sku_lock`; this crate cannot
//! depend on the model, so the few lines that read it are repeated here,
//! and a test in `rda` checks that both read a file the same way.

use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::{LitStr, Path as SynPath, Token};

struct Input {
    file: LitStr,
    krate: SynPath,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let file = input.parse()?;
        let mut krate = syn::parse_quote!(::rda);
        if input.parse::<Option<Token![,]>>()?.is_some() && !input.is_empty() {
            input.parse::<Token![crate]>()?;
            input.parse::<Token![=]>()?;
            krate = input.parse()?;
        }
        Ok(Self { file, krate })
    }
}

/// One `NAME = ID KIND` line.
struct Line {
    name: String,
    id: u64,
    kind: &'static str,
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<Input>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let fail = |message: String| syn::Error::new(input.file.span(), message).to_compile_error();
    let path = match locate(&input.file.value()) {
        Ok(path) => path,
        Err(message) => return fail(message),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            return fail(format!(
                "cannot read `{}`: {error}; write it from Discord's SKU list with \
                 `rda_model::sku_lock::render`",
                input.file.value()
            ));
        }
    };
    let lines = match parse(&text) {
        Ok(lines) => lines,
        Err(message) => return fail(message),
    };
    let krate = &input.krate;
    let constants = lines.iter().map(|line| {
        let name = format_ident!("{}", line.name, span = Span::call_site());
        let id = line.id;
        let doc = format!("The {} SKU `{}` ({id}).", line.kind, line.name);
        quote! {
            #[doc = #doc]
            pub const #name: #krate::model::id::SkuId = match #krate::model::id::SkuId::new(#id) {
                ::core::option::Option::Some(id) => id,
                ::core::option::Option::None => ::core::panic!("a SKU ID is not zero"),
            };
        }
    });
    let path = path.display().to_string();
    quote! {
        /// The SKUs of the application, from its `skus.lock` file.
        pub mod skus {
            #(#constants)*
            /// The lock file's text, for
            /// `rda::monetization::verify_skus` at start-up.
            pub const LOCK: &str = ::core::include_str!(#path);
        }
    }
}

/// The lock file `file`, relative to the crate; it must stay inside it.
fn locate(file: &str) -> Result<PathBuf, String> {
    let manifest = std::env::var("CARGO_MANIFEST_DIR")
        .map_err(|_| "CARGO_MANIFEST_DIR is not set; build with cargo".to_owned())?;
    let manifest = PathBuf::from(manifest);
    let path = manifest.join(file);
    let canonical = |path: &Path| {
        path.canonicalize().map_err(|error| {
            format!(
                "cannot read `{file}`: {error}; write it from Discord's SKU list with \
                 `rda_model::sku_lock::render`"
            )
        })
    };
    let path = canonical(&path)?;
    if !path.starts_with(canonical(&manifest)?) {
        return Err(format!(
            "`{file}` is outside the crate; keep the lock file inside it"
        ));
    }
    Ok(path)
}

/// Reads the lines of a lock file (see `rda_model::sku_lock`).
fn parse(text: &str) -> Result<Vec<Line>, String> {
    let mut lines: Vec<Line> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let error = |message: String| format!("skus.lock line {}: {message}", index + 1);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let shape = || error("expected `NAME = ID KIND`".to_owned());
        let (name, rest) = line.split_once('=').ok_or_else(shape)?;
        let name = name.trim();
        // `_` is no constant name, and `LOCK` is the lock text below.
        if name == "_" || name == "LOCK" {
            return Err(error(format!(
                "`{name}` is reserved; choose another name for this SKU"
            )));
        }
        let valid = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Err(error(format!(
                "`{name}` is not an upper-case constant name"
            )));
        }
        let mut words = rest.split_whitespace();
        let (Some(id), Some(kind), None) = (words.next(), words.next(), words.next()) else {
            return Err(shape());
        };
        let id = id
            .parse::<u64>()
            .ok()
            .filter(|id| *id != 0)
            .ok_or_else(|| error(format!("`{id}` is not a SKU ID")))?;
        let kind = match kind {
            "durable" => "durable",
            "consumable" => "consumable",
            "subscription" => "subscription",
            other => {
                return Err(error(format!(
                    "unknown kind `{other}`; expected durable, consumable or subscription"
                )));
            }
        };
        if lines.iter().any(|line| line.name == name) {
            return Err(error(format!("`{name}` is used twice")));
        }
        lines.push(Line {
            name: name.to_owned(),
            id,
            kind,
        });
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_and_mistakes_named() {
        let lines = parse("# comment\n\nPRO = 12 subscription\nCOINS = 13 consumable\n").unwrap();
        let read: Vec<_> = lines
            .iter()
            .map(|line| (line.name.as_str(), line.id, line.kind))
            .collect();
        assert_eq!(
            read,
            [("PRO", 12, "subscription"), ("COINS", 13, "consumable")]
        );
        for (text, problem) in [
            ("pro = 1 durable", "not an upper-case constant name"),
            ("1PRO = 1 durable", "not an upper-case constant name"),
            ("PRO 1 durable", "expected `NAME = ID KIND`"),
            ("PRO = 1", "expected `NAME = ID KIND`"),
            ("PRO = 0 durable", "not a SKU ID"),
            ("PRO = 1 group", "unknown kind `group`"),
            ("LOCK = 1 durable", "`LOCK` is reserved"),
            ("_ = 1 durable", "`_` is reserved"),
            (
                "PRO = 1 durable\nPRO = 2 durable",
                "line 2: `PRO` is used twice",
            ),
        ] {
            let error = parse(text).err().unwrap_or_default();
            assert!(error.contains(problem), "{text}: {error}");
        }
    }
}
