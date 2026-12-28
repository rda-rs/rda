//! Fields whose Rust type is not the one their JSON form suggests, such as
//! a time sent as a number of seconds (`[wire_type]` in `overrides.toml`).

use proc_macro2::TokenStream;
use quote::quote;

use crate::types::RustType;

/// A form in which Discord sends a value, with a reader and writer of the
/// same name in `rda-model`'s `wire` module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// A color as a number.
    ColorNumber,
    /// A role's color as a number, where 0 means none.
    RoleColor,
    /// Colors as `#rrggbb` texts.
    HexColors,
    /// Colors as `rrggbb` texts.
    BareHexColors,
    /// Two numbers that are never negative, as a list.
    Pair,
    /// A time in Unix seconds.
    UnixSecs,
    /// A time in Unix milliseconds.
    UnixMillis,
}

impl Form {
    /// The type of the field.
    pub fn value(self) -> TokenStream {
        match self {
            Self::ColorNumber => quote! { crate::color::Color },
            Self::RoleColor => quote! { Option<crate::color::Color> },
            Self::HexColors | Self::BareHexColors => quote! { Vec<crate::color::Color> },
            Self::Pair => quote! { [u32; 2] },
            Self::UnixSecs | Self::UnixMillis => quote! { crate::timestamp::Timestamp },
        }
    }

    /// The type that reads and writes the form.
    pub fn path(self) -> TokenStream {
        match self {
            Self::ColorNumber => quote! { crate::wire::ColorNumber },
            Self::RoleColor => quote! { crate::wire::RoleColor },
            Self::HexColors => quote! { crate::wire::HexColors },
            Self::BareHexColors => quote! { crate::wire::BareHexColors },
            Self::Pair => quote! { crate::wire::Pair },
            Self::UnixSecs => quote! { crate::wire::UnixSecs },
            Self::UnixMillis => quote! { crate::wire::UnixMillis },
        }
    }

    /// Whether a missing value has an obvious stand-in: no color.
    pub fn has_default(self) -> bool {
        matches!(
            self,
            Self::RoleColor | Self::HexColors | Self::BareHexColors
        )
    }
}

/// The type that the entry `name` of `[wire_type]` stands for.
///
/// # Errors
///
/// Fails for a name that is none.
pub fn named(name: &str) -> Result<RustType, String> {
    Ok(RustType::Wire(match name {
        "u32" => return Ok(RustType::UInt32),
        "u64" => return Ok(RustType::UInt64),
        "color" => Form::ColorNumber,
        "role_color" => Form::RoleColor,
        "hex_colors" => Form::HexColors,
        "bare_hex_colors" => Form::BareHexColors,
        "pair" => Form::Pair,
        "unix_secs" => Form::UnixSecs,
        "unix_millis" => Form::UnixMillis,
        other => return Err(format!("[wire_type] there is no form `{other}`")),
    }))
}

/// The expression that writes `value` (a reference to the field) in the
/// form of `ty`.
pub fn written(ty: &RustType, value: &TokenStream) -> TokenStream {
    let RustType::Wire(form) = ty else {
        return value.clone();
    };
    let path = form.path();
    quote! { &crate::wire::Write::<#path>(#value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overrides::Overrides;

    #[test]
    fn the_table_names_the_form_of_a_field() {
        let overrides: Overrides = toml::from_str(
            "[wire_type]\n\"{A,B}.time\" = \"unix_secs\"\n\"A.count\" = \"u32\"\n\"A.odd\" = \"x\"",
        )
        .unwrap();
        let time = Some(RustType::Wire(Form::UnixSecs));
        assert_eq!(overrides.wire_type("A", "time"), Ok(time.clone()));
        assert_eq!(overrides.wire_type("B", "time"), Ok(time));
        assert_eq!(
            overrides.wire_type("A", "count"),
            Ok(Some(RustType::UInt32))
        );
        assert_eq!(overrides.wire_type("C", "time"), Ok(None));
        assert!(overrides.wire_type("A", "odd").is_err());
    }

    #[test]
    fn a_map_has_the_keys_its_field_names() {
        let overrides: Overrides =
            toml::from_str("[map_key]\nnames = \"Locale\"\n\"A.users\" = \"User\"").unwrap();
        let locale = overrides.map_key("A", "names").tokens().to_string();
        assert_eq!(locale, "crate :: user :: Locale");
        let user = RustType::Id("User".to_owned());
        assert_eq!(overrides.map_key("A", "users"), user);
        assert_eq!(overrides.map_key("B", "users"), RustType::Str);
    }
}
