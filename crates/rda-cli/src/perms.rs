//! `rda perms calc|explain`: converts between permission names and the
//! integers Discord uses in invite links, roles and overwrites.
//!
//! Names are accepted as RDA and Discord's API spell them
//! (`BAN_MEMBERS`), in any case with spaces or dashes (`ban-members`), or
//! as Discord's client shows them (`Timeout Members` for
//! `MODERATE_MEMBERS`), so a name copied from either place works.

use std::ffi::OsString;

use rda_model::permissions::Permissions;

use crate::args::Args;
use crate::{EXIT_OK, Streams, usage_error};

/// The help text of `rda perms`.
pub(crate) const USAGE: &str = "\
Usage: rda perms calc <NAME>...
       rda perms explain <VALUE>

  calc      Add up permissions by name: BAN_MEMBERS, ban-members or
            \"Timeout Members\" (the name Discord's client shows)
  explain   List the permissions in a value, decimal or 0x hex, as found
            in invite links, roles and overwrites

Options:
  -h, --help   Show this help

Exit codes: 0 on success, 2 for a wrong command line, such as an unknown
permission.";

/// Runs `rda perms <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let args = match Args::parse(args, &[], &[]) {
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if args.help {
        let _ = writeln!(streams.out, "{USAGE}");
        return EXIT_OK;
    }
    let words: Vec<String> = args
        .positionals
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let result = match words.split_first() {
        Some((command, names)) if command == "calc" => calc(names),
        Some((command, values)) if command == "explain" => match values {
            [value] => explain(value),
            [] => Err("`explain` needs a permission value".to_owned()),
            _ => Err("`explain` takes one value".to_owned()),
        },
        Some((command, _)) => Err(format!("unknown perms command `{command}`")),
        None => Err("missing the perms command: calc or explain".to_owned()),
    };
    match result {
        Ok(text) => {
            let _ = write!(streams.out, "{text}");
            EXIT_OK
        }
        Err(message) => usage_error(streams, USAGE, &message),
    }
}

/// Finds the permission called `name`.
///
/// # Errors
///
/// A message naming the unknown permission and a close match, if any.
pub(crate) fn lookup(name: &str) -> Result<Permissions, String> {
    let wanted = normalize(name);
    for (flag_name, flag) in Permissions::all().iter_names() {
        if normalize(flag_name) == wanted || normalize(&flag.names().to_string()) == wanted {
            return Ok(flag);
        }
    }
    let hint = Permissions::all()
        .iter_names()
        .map(|(flag_name, _)| flag_name)
        .find(|flag_name| {
            let flag_name = normalize(flag_name);
            !wanted.is_empty() && (flag_name.contains(&wanted) || wanted.contains(&flag_name))
        })
        .map(|flag_name| format!("; did you mean {flag_name}?"))
        .unwrap_or_default();
    Err(format!("unknown permission `{name}`{hint}"))
}

/// Upper case with `_` for spaces and dashes: `ban-members` → `BAN_MEMBERS`.
fn normalize(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| match c {
            ' ' | '-' => '_',
            c => c.to_ascii_uppercase(),
        })
        .collect()
}

/// Parses a permission value: decimal, or hex with `0x`.
///
/// # Errors
///
/// A message when it is neither.
pub(crate) fn parse_value(text: &str) -> Result<Permissions, String> {
    let text = text.trim();
    let bits = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u128::from_str_radix(hex, 16),
        None => text.parse::<u128>(),
    };
    bits.map(Permissions::from_bits_retain)
        .map_err(|_| format!("`{text}` is not a permission value (a number such as 2048)"))
}

/// One line per permission in `permissions`, then unknown bits.
pub(crate) fn describe(permissions: Permissions) -> String {
    let mut out = String::new();
    for (flag_name, flag) in permissions.iter_names() {
        let bit = flag.bits().trailing_zeros();
        out.push_str(&format!(
            "  {flag_name:<36} {:<28} bit {bit}\n",
            flag.names()
        ));
    }
    let unknown = permissions.bits() & !Permissions::all().bits();
    if unknown != 0 {
        out.push_str(&format!(
            "  unknown bits {unknown:#x} (permissions newer than this tool)\n"
        ));
    }
    out
}

/// `rda perms calc`.
fn calc(names: &[String]) -> Result<String, String> {
    if names.is_empty() {
        return Err("`calc` needs at least one permission name".to_owned());
    }
    // Names may also come comma-separated: `calc "Kick Members, Ban Members"`.
    let mut permissions = Permissions::empty();
    for name in names.iter().flat_map(|name| name.split(',')) {
        if !name.trim().is_empty() {
            permissions |= lookup(name)?;
        }
    }
    Ok(format!("{}\n{}", permissions.bits(), describe(permissions)))
}

/// `rda perms explain`.
fn explain(value: &str) -> Result<String, String> {
    let permissions = parse_value(value)?;
    if permissions.is_empty() {
        return Ok("0: no permissions\n".to_owned());
    }
    Ok(format!(
        "{} ({:#x}):\n{}",
        permissions.bits(),
        permissions.bits(),
        describe(permissions)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_every_spelling() {
        for name in [
            "BAN_MEMBERS",
            "ban_members",
            "ban-members",
            "Ban Members",
            " ban members ",
        ] {
            assert_eq!(lookup(name).unwrap(), Permissions::BAN_MEMBERS, "{name}");
        }
        assert_eq!(
            lookup("Timeout Members").unwrap(),
            Permissions::MODERATE_MEMBERS
        );
        assert_eq!(
            lookup("MODERATE_MEMBERS").unwrap(),
            Permissions::MODERATE_MEMBERS
        );
        assert_eq!(
            lookup("ban").unwrap_err(),
            "unknown permission `ban`; did you mean BAN_MEMBERS?"
        );
        assert_eq!(lookup("fly").unwrap_err(), "unknown permission `fly`");
    }

    #[test]
    fn calc_adds_up() {
        let text = calc(&["kick_members".into(), "Ban Members, SEND_MESSAGES".into()]).unwrap();
        let expected =
            Permissions::KICK_MEMBERS | Permissions::BAN_MEMBERS | Permissions::SEND_MESSAGES;
        assert!(
            text.starts_with(&format!("{}\n", expected.bits())),
            "{text}"
        );
        assert!(text.contains("BAN_MEMBERS"), "{text}");
        assert!(text.contains("Send Messages"), "{text}");
        assert!(calc(&[]).is_err());
        assert!(calc(&["fly".into()]).is_err());
    }

    #[test]
    fn explain_lists_bits() {
        let text = explain("0x6").unwrap();
        assert!(text.starts_with("6 (0x6):\n"), "{text}");
        assert!(
            text.contains("KICK_MEMBERS") && text.contains("bit 1"),
            "{text}"
        );
        assert!(
            text.contains("BAN_MEMBERS") && text.contains("bit 2"),
            "{text}"
        );
        assert_eq!(explain("0").unwrap(), "0: no permissions\n");
        let future = explain(&(1u128 << 70 | 8).to_string()).unwrap();
        assert!(future.contains("ADMINISTRATOR"), "{future}");
        assert!(
            future.contains("unknown bits 0x400000000000000000"),
            "{future}"
        );
        assert!(
            explain("lots")
                .unwrap_err()
                .contains("not a permission value")
        );
    }
}
