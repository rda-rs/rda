//! The SKU lock file: an application's SKUs pinned by name, so code can
//! refer to `skus::PRO` instead of a bare ID.
//!
//! The file (usually `skus.lock`, next to `Cargo.toml`) is written from
//! Discord's SKU list with [`render`] and kept in the repository.
//! `rda::include_skus!` reads it at compile time and makes a constant of
//! each SKU; a missing or malformed file is a compile error. At startup,
//! [`check`] compares the file with Discord's current list, so a SKU
//! deleted or changed in the Developer Portal is reported before a
//! customer hits it.
//!
//! # Format
//!
//! One SKU per line, `NAME = ID KIND`, where `NAME` is a Rust constant
//! name (`A`–`Z`, `0`–`9`, `_`, not starting with a digit), `ID` the SKU
//! ID and `KIND` one of `durable`, `consumable`, `subscription`. Blank
//! lines and lines starting with `#` are ignored.
//!
//! Two names are reserved: `_`, which is not a constant name in Rust,
//! and [`LOCK`](RESERVED_NAMES), which `include_skus!` uses for the lock
//! file's text in the same module.
//!
//! ```text
//! # The SKUs of application 1200000000000000000.
//! PRO = 1200000000000000001 subscription
//! COINS_100 = 1200000000000000002 consumable
//! ```
//!
//! # Examples
//!
//! ```
//! use rda_model::sku_lock::{check, parse};
//!
//! let lock = parse("PRO = 1200000000000000001 subscription\n").unwrap();
//! assert_eq!(lock[0].name, "PRO");
//! // Discord no longer lists the SKU:
//! assert_eq!(check(&lock, &[]), ["`PRO` (SKU 1200000000000000001) no longer exists"]);
//! ```

use std::fmt;

use crate::id::SkuId;
use crate::monetization::{Sku, SkuKind};

/// One SKU of a lock file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct LockedSku {
    /// The constant name, such as `PRO`.
    pub name: String,
    /// The SKU's ID.
    pub id: SkuId,
    /// The SKU's kind.
    pub kind: SkuKind,
}

/// A lock file line that does not follow the [format](self#format).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkuLockError {
    /// The line number, from 1.
    pub line: usize,
    /// What is wrong with it.
    pub message: String,
}

impl fmt::Display for SkuLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "skus.lock line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for SkuLockError {}

/// Names a SKU cannot have in a lock file: `_` is not a Rust constant
/// name, and `include_skus!` defines `skus::LOCK` itself (the file's
/// text), next to the SKU constants.
pub const RESERVED_NAMES: [&str; 2] = ["_", "LOCK"];

/// Whether `name` may name a SKU: upper-case letters, digits and `_`,
/// not starting with a digit, and not [reserved](RESERVED_NAMES).
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && !RESERVED_NAMES.contains(&name)
}

/// The lock file word for `kind`; `None` for kinds a lock does not hold
/// (subscription groups, unknown kinds).
fn kind_word(kind: SkuKind) -> Option<&'static str> {
    match kind {
        SkuKind::Durable => Some("durable"),
        SkuKind::Consumable => Some("consumable"),
        SkuKind::Subscription => Some("subscription"),
        _ => None,
    }
}

/// The constant name for a SKU called `name`: letters and digits upper
/// case, everything else an underscore, never empty, starting with a
/// digit or [reserved](RESERVED_NAMES): those get the prefix `SKU_`.
/// `"Pro Monthly"` becomes `PRO_MONTHLY`, `"Lock"` becomes `SKU_LOCK`.
pub fn constant_name(name: &str) -> String {
    let mut constant = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            constant.push(character.to_ascii_uppercase());
        } else if !constant.is_empty() && !constant.ends_with('_') {
            constant.push('_');
        }
    }
    let constant = constant.trim_end_matches('_').to_owned();
    if !valid_name(&constant) {
        // `SKU_` plus letters, digits and single underscores is always
        // valid: it starts with a letter and is neither `_` nor `LOCK`.
        format!("SKU_{constant}")
    } else {
        constant
    }
}

/// Renders `skus` (Discord's list) as a lock file, ordered by ID. The
/// system-generated subscription groups are left out (use the
/// subscription itself everywhere), and so are kinds this version does
/// not know. Names come from [`constant_name`]; a repeated name gets the
/// suffix `_2`, `_3`, ….
pub fn render(skus: &[Sku]) -> String {
    let mut skus: Vec<&Sku> = skus
        .iter()
        .filter(|sku| kind_word(sku.kind).is_some())
        .collect();
    skus.sort_by_key(|sku| sku.id);
    let mut text = String::from("# Written from Discord's SKU list; edit names only.\n");
    let mut used = Vec::new();
    for sku in skus {
        let base = constant_name(&sku.name);
        let mut name = base.clone();
        let mut n = 2;
        while used.contains(&name) {
            name = format!("{base}_{n}");
            n += 1;
        }
        let kind = kind_word(sku.kind).unwrap_or_default();
        text.push_str(&format!("{name} = {} {kind}\n", sku.id));
        used.push(name);
    }
    text
}

/// Reads a lock file.
///
/// # Errors
///
/// The first line that does not follow the [format](self#format), or a
/// name used twice.
pub fn parse(text: &str) -> Result<Vec<LockedSku>, SkuLockError> {
    let mut skus: Vec<LockedSku> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let error = |message: String| SkuLockError {
            line: index + 1,
            message,
        };
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = line.split_once('=') else {
            return Err(error("expected `NAME = ID KIND`".to_owned()));
        };
        let name = name.trim();
        if RESERVED_NAMES.contains(&name) {
            return Err(error(format!(
                "`{name}` is reserved; choose another name for this SKU"
            )));
        }
        if !valid_name(name) {
            return Err(error(format!(
                "`{name}` is not an upper-case constant name"
            )));
        }
        let mut words = rest.split_whitespace();
        let (Some(id), Some(kind), None) = (words.next(), words.next(), words.next()) else {
            return Err(error("expected `NAME = ID KIND`".to_owned()));
        };
        let Some(id) = id.parse().ok().and_then(SkuId::new) else {
            return Err(error(format!("`{id}` is not a SKU ID")));
        };
        let kind = match kind {
            "durable" => SkuKind::Durable,
            "consumable" => SkuKind::Consumable,
            "subscription" => SkuKind::Subscription,
            other => {
                return Err(error(format!(
                    "unknown kind `{other}`; expected durable, consumable or subscription"
                )));
            }
        };
        if skus.iter().any(|sku| sku.name == name) {
            return Err(error(format!("`{name}` is used twice")));
        }
        skus.push(LockedSku {
            name: name.to_owned(),
            id,
            kind,
        });
    }
    Ok(skus)
}

/// Compares a lock with Discord's current SKU list and returns what no
/// longer matches, one sentence each: SKUs that no longer exist and SKUs
/// whose kind changed. Empty when the lock is up to date. SKUs Discord
/// lists that the lock does not name are fine.
pub fn check(lock: &[LockedSku], current: &[Sku]) -> Vec<String> {
    lock.iter()
        .filter_map(
            |locked| match current.iter().find(|sku| sku.id == locked.id) {
                None => Some(format!(
                    "`{}` (SKU {}) no longer exists",
                    locked.name, locked.id
                )),
                Some(sku) if sku.kind != locked.kind => Some(format!(
                    "`{}` (SKU {}) is a {} SKU now, not a {} one",
                    locked.name,
                    locked.id,
                    kind_word(sku.kind).unwrap_or("different"),
                    kind_word(locked.kind).unwrap_or_default(),
                )),
                Some(_) => None,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::FromJson as _;

    // discord: developers/resources/sku.mdx, "List SKUs" example.
    fn skus() -> Vec<Sku> {
        let mut json = br#"[
            {"id": "1088510058284990888", "type": 5, "dependent_sku_id": null,
             "application_id": "788708323867885999", "manifest_labels": null, "access_type": 1,
             "name": "Test Premium", "features": [], "release_date": null, "premium": false,
             "slug": "test-premium", "flags": 128, "show_age_gate": false},
            {"id": "1088510053054906777", "type": 6, "application_id": "788708323867885999",
             "name": "Test Premium", "slug": "test-premium", "flags": 128}
        ]"#
        .to_vec();
        Vec::<Sku>::from_json(&mut json).unwrap()
    }

    #[test]
    fn rendered_locks_parse_and_check_clean() {
        let text = render(&skus());
        assert!(
            text.contains("TEST_PREMIUM = 1088510058284990888 subscription\n"),
            "{text}"
        );
        assert!(
            !text.contains("1088510053054906777"),
            "no subscription group"
        );
        let lock = parse(&text).unwrap();
        assert_eq!(lock.len(), 1);
        assert!(check(&lock, &skus()).is_empty());
    }

    #[test]
    fn rendered_names_avoid_reserved_ones() {
        let mut list = skus();
        list.truncate(1);
        list[0].name = "Lock".into();
        let mut second = list[0].clone();
        second.id = SkuId::new(1_088_510_058_284_990_999).unwrap();
        second.name = "Sku Lock".into();
        list.push(second);
        let text = render(&list);
        let lock = parse(&text).unwrap();
        let names: Vec<&str> = lock.iter().map(|sku| sku.name.as_str()).collect();
        assert_eq!(names, ["SKU_LOCK", "SKU_LOCK_2"], "{text}");
    }

    #[test]
    fn names_and_problems_are_reported() {
        assert_eq!(constant_name("Pro (monthly)!"), "PRO_MONTHLY");
        assert_eq!(constant_name("100 Coins"), "SKU_100_COINS");
        assert_eq!(constant_name("Über"), "BER");
        assert_eq!(constant_name("Lock"), "SKU_LOCK");
        assert_eq!(constant_name("!!"), "SKU_");
        for reserved in RESERVED_NAMES {
            let error = parse(&format!("{reserved} = 1 durable")).unwrap_err();
            assert!(error.message.contains("reserved"), "{error}");
        }
        let error = parse("\n# ok\npro = 1 durable\n").unwrap_err();
        assert_eq!(
            error.to_string(),
            "skus.lock line 3: `pro` is not an upper-case constant name"
        );
        assert!(
            parse("A = 1 durable\nA = 2 durable")
                .unwrap_err()
                .message
                .contains("twice")
        );
        assert!(
            parse("A = 1 group")
                .unwrap_err()
                .message
                .contains("unknown kind")
        );
        assert!(parse("A = x durable").is_err() && parse("A = 1").is_err());
        let changed = parse("PRO = 1088510058284990888 consumable").unwrap();
        assert_eq!(
            check(&changed, &skus()),
            ["`PRO` (SKU 1088510058284990888) is a subscription SKU now, not a consumable one"]
        );
    }
}
