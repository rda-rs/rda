//! The names of commands and groups that are not given: those of the
//! function or struct, in the style that the crate's `Cargo.toml` asks for.
//!
//! ```toml
//! [package.metadata.rda]
//! command-names = "kebab-case"
//! ```

use proc_macro2::{Ident, TokenStream};
use quote::quote;
use syn::ext::IdentExt;

use crate::command::Errors;

/// How the name of an item becomes that of its command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Style {
    /// `level_roles`, as it is written.
    #[default]
    Snake,
    /// `level-roles`
    Kebab,
}

/// The name of the command `ident`, and what the macro adds to its output
/// so that the crate is built again when the setting changes.
pub(crate) fn command_name(ident: &Ident, errors: &mut Errors) -> (String, TokenStream) {
    let name = ident.unraw().to_string();
    // The style changes nothing here, so the file need not be read.
    if !name.contains('_') {
        return (name, TokenStream::new());
    }
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|dir| std::path::PathBuf::from(dir).join("Cargo.toml"))
        .and_then(|path| std::fs::read_to_string(path).ok());
    // Other build systems have no such file: the default then.
    let Some(manifest) = manifest else {
        return (name, TokenStream::new());
    };
    let style = style(&manifest).unwrap_or_else(|problem| {
        errors.at(ident.span(), problem);
        Style::default()
    });
    let name = match style {
        Style::Snake => name,
        Style::Kebab => name.replace('_', "-"),
    };
    let watched = quote! {
        const _: &[u8] = ::core::include_bytes!(::core::concat!(
            ::core::env!("CARGO_MANIFEST_DIR"),
            "/Cargo.toml"
        ));
    };
    (name, watched)
}

/// The parts of a dotted key or a header: `package.metadata."rda"`.
fn parts(key: &str) -> impl Iterator<Item = &str> {
    key.split('.')
        .map(|part| part.trim().trim_matches(['"', '\'']))
        .filter(|part| !part.is_empty())
}

/// The style in the text of a `Cargo.toml`. Reads only the one line it is
/// about; everything else is cargo's to check.
fn style(manifest: &str) -> Result<Style, String> {
    const SETTING: [&str; 4] = ["package", "metadata", "rda", "command-names"];
    let mut section: Vec<&str> = Vec::new();
    for line in manifest.lines().map(str::trim) {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            section = parts(line.trim_matches(['[', ']'])).collect();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let path: Vec<&str> = section.iter().copied().chain(parts(key)).collect();
        let value = value.trim();
        if path != SETTING {
            // The setting inside braces, at `rda` or above it.
            let around = SETTING.starts_with(&path) && value.starts_with('{');
            if around
                && value.contains("command-names")
                && (path.len() == 3 || value.contains("rda"))
            {
                return Err(
                    "`command-names` in Cargo.toml is read only from a section of its own:\n\
                     [package.metadata.rda]\ncommand-names = \"kebab-case\""
                        .to_owned(),
                );
            }
            continue;
        }
        return match value.trim_matches(['"', '\'']) {
            "kebab-case" => Ok(Style::Kebab),
            "snake_case" => Ok(Style::Snake),
            _ => Err(format!(
                "`command-names` in `[package.metadata.rda]` of Cargo.toml is {value}; it can be \
                 \"kebab-case\" (`/level-roles`) or \"snake_case\" (`/level_roles`)"
            )),
        };
    }
    Ok(Style::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_style_is_read_from_its_section_only() {
        assert_eq!(style("[package]\nname = \"bot\"\n"), Ok(Style::Snake));
        let kebab = "[package]\r\nname = 'b'\r\n\r\n[package.metadata.rda] # names\r\n\
                     command-names = 'kebab-case' # as Discord's own\r\n";
        assert_eq!(style(kebab), Ok(Style::Kebab));
        let elsewhere = "[package.metadata.other]\ncommand-names = \"kebab-case\"\n";
        assert_eq!(style(elsewhere), Ok(Style::Snake));
        let closed = "[package.metadata.rda]\n[features]\ncommand-names = \"kebab-case\"\n";
        assert_eq!(style(closed), Ok(Style::Snake));
        let written = "[package.metadata.rda]\ncommand-names = \"snake_case\"\n";
        assert_eq!(style(written), Ok(Style::Snake));
    }

    #[test]
    fn every_way_to_write_the_setting_counts() {
        for manifest in [
            "[package.metadata]\nrda.command-names = \"kebab-case\"\n",
            "[package]\nmetadata.rda.command-names = \"kebab-case\"\n",
            "[package.metadata.\"rda\"]\ncommand-names = \"kebab-case\"\n",
            "[ package . metadata . rda ]\n\"command-names\" = \"kebab-case\"\n",
        ] {
            assert_eq!(style(manifest), Ok(Style::Kebab), "{manifest}");
        }
        // An inline table is not read, but not passed over either.
        let inline = "[package.metadata]\nrda = { command-names = \"kebab-case\" }\n";
        let problem = style(inline).unwrap_err();
        assert!(problem.contains("[package.metadata.rda]"), "{problem}");
        for elsewhere in [
            "[package.metadata]\nother = { command-names = \"kebab-case\" }\n",
            "[package.metadata]\n# rda = { command-names = \"kebab-case\" }\n",
            "[package.metadata]\nrda = { other = 1 } # command-names\n",
        ] {
            assert_eq!(style(elsewhere), Ok(Style::Snake), "{elsewhere}");
        }
    }

    #[test]
    fn an_unknown_style_is_named() {
        let problem = style("[package.metadata.rda]\ncommand-names = \"camelCase\"\n").unwrap_err();
        assert!(problem.contains("camelCase"), "{problem}");
        assert!(problem.contains("kebab-case"), "{problem}");
    }

    #[test]
    fn raw_names_lose_their_prefix() {
        let ident = Ident::new_raw("move", proc_macro2::Span::call_site());
        let (name, _) = command_name(&ident, &mut Errors::default());
        assert_eq!(name, "move");
    }
}
