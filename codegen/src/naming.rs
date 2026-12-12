//! Turning schema names into Rust names.

/// Cleans up a schema name into a Rust type name: strips a `Response` or `Enum`
/// suffix, turns a `Types` suffix into `Type`, and writes acronyms as words
/// (`GuildMFALevel` becomes `GuildMfaLevel`). Explicit renames are applied by the
/// caller before this.
pub fn type_name(schema: &str) -> String {
    let mut name = schema;
    for suffix in ["Response", "Enum"] {
        if let Some(stripped) = name.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            name = stripped;
        }
    }
    let name = match name.strip_suffix("Types") {
        Some(stem) if !stem.is_empty() => format!("{stem}Type"),
        _ => name.to_owned(),
    };
    words_from_acronyms(&name)
}

/// Rewrites runs of capitals as words: `MFALevel` → `MfaLevel`, `SKU` → `Sku`,
/// `OAuth2` stays `OAuth2` (a single capital before a lowercase letter starts a
/// word).
fn words_from_acronyms(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len());
    for (i, &c) in chars.iter().enumerate() {
        let previous_upper = i > 0 && chars[i - 1].is_ascii_uppercase();
        let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
        if c.is_ascii_uppercase() && previous_upper && !next_lower {
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Converts an enum constant title such as `GUILD_TEXT` or `en-US` into a variant
/// name (`GuildText`, `EnUs`).
///
/// # Errors
///
/// Fails when the title has no letters or digits, or starts with a digit.
pub fn variant_name(title: &str) -> Result<String, String> {
    let name: String = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let mut chars = lower.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect();
    match name.chars().next() {
        Some(first) if first.is_ascii_alphabetic() => Ok(name),
        _ => Err(format!(
            "enum constant `{title}` does not give a valid variant name"
        )),
    }
}

/// An `UpperCamelCase` name from a `snake_case` one (`list_messages` becomes
/// `ListMessages`).
pub fn pascal_case(snake: &str) -> String {
    snake
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

/// A Rust function or argument name for a `snake_case` API name: keywords get
/// a suffix (`type` becomes `kind`, others get `_`).
pub fn value_name(name: &str) -> String {
    match name {
        "type" => "kind".to_owned(),
        "match" | "as" | "async" | "await" | "box" | "const" | "crate" | "dyn" | "enum" | "fn"
        | "for" | "if" | "impl" | "in" | "loop" | "mod" | "move" | "mut" | "ref" | "return"
        | "self" | "static" | "struct" | "super" | "trait" | "use" | "where" | "while"
        | "yield" => format!("{name}_"),
        other => other.to_owned(),
    }
}

/// A `snake_case` name from an `UpperCamelCase` one (`GuildMfaLevel` becomes
/// `guild_mfa_level`).
pub fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_case_names() {
        assert_eq!(snake_case("GuildMfaLevel"), "guild_mfa_level");
        assert_eq!(snake_case("OAuth2Scope"), "o_auth2_scope");
        assert_eq!(snake_case("User"), "user");
    }

    #[test]
    fn type_names() {
        assert_eq!(type_name("ChannelTypes"), "ChannelType");
        assert_eq!(type_name("UserResponse"), "User");
        assert_eq!(type_name("AvailableLocalesEnum"), "AvailableLocales");
        assert_eq!(type_name("GuildMFALevel"), "GuildMfaLevel");
        assert_eq!(
            type_name("SKUIneligibilityReason"),
            "SkuIneligibilityReason"
        );
        // Plurals other than `Types` are fixed through overrides.toml.
        assert_eq!(type_name("OAuth2Scopes"), "OAuth2Scopes");
        assert_eq!(type_name("UserPIIResponse"), "UserPii");
        assert_eq!(type_name("Response"), "Response");
    }

    #[test]
    fn variant_names() {
        assert_eq!(variant_name("GUILD_TEXT").unwrap(), "GuildText");
        assert_eq!(variant_name("en-US").unwrap(), "EnUs");
        assert_eq!(variant_name("TIER_1").unwrap(), "Tier1");
        assert!(variant_name("1ST").is_err());
        assert!(variant_name("--").is_err());
    }
}
