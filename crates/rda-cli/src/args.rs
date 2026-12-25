//! A small command-line parser shared by the commands of `rda`.
//!
//! Each command declares the flags (options without a value) and the
//! options (with a value) it knows; anything else starting with `-` is an
//! error, so a typo never passes silently. Values are given as
//! `--name value` or `--name=value`, the last one wins when an option is
//! repeated, and `--` ends the options: the remaining arguments are kept
//! apart (`rda dev` passes them to the bot).

use std::ffi::OsString;

/// The parsed command line of one command.
#[derive(Debug, Default)]
pub(crate) struct Args {
    /// `-h` or `--help` was given.
    pub(crate) help: bool,
    /// The arguments that are not options, in order.
    pub(crate) positionals: Vec<OsString>,
    /// The arguments after `--`.
    pub(crate) rest: Vec<OsString>,
    flags: Vec<&'static str>,
    options: Vec<(&'static str, String)>,
}

impl Args {
    /// Parses `args` with the known `flags` and value-taking `options`
    /// (both spelled with their dashes, such as `--apply`).
    ///
    /// # Errors
    ///
    /// A message for the user: an unknown option, an option without its
    /// value, or a value given to a flag.
    pub(crate) fn parse(
        args: &[OsString],
        flags: &[&'static str],
        options: &[&'static str],
    ) -> Result<Self, String> {
        let mut parsed = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(text) = arg
                .to_str()
                .filter(|text| text.starts_with('-') && *text != "-")
            else {
                parsed.positionals.push(arg.clone());
                continue;
            };
            if text == "--" {
                parsed.rest = args.cloned().collect();
                break;
            }
            let (name, inline) = match text.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (text, None),
            };
            if matches!(name, "-h" | "--help") && inline.is_none() {
                parsed.help = true;
            } else if let Some(flag) = flags.iter().find(|flag| **flag == name) {
                if inline.is_some() {
                    return Err(format!("`{name}` takes no value"));
                }
                parsed.flags.push(flag);
            } else if let Some(option) = options.iter().find(|option| **option == name) {
                let value = match inline {
                    Some(value) => value.to_owned(),
                    None => args
                        .next()
                        .map(|next| next.to_string_lossy().into_owned())
                        .ok_or_else(|| format!("`{name}` needs a value"))?,
                };
                parsed.options.push((option, value));
            } else {
                return Err(format!("unknown option `{name}`"));
            }
        }
        Ok(parsed)
    }

    /// Whether the flag `name` was given.
    pub(crate) fn flag(&self, name: &str) -> bool {
        self.flags.contains(&name)
    }

    /// The value of the option `name`, the last one when repeated.
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .rev()
            .find(|(option, _)| *option == name)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of the option `name`, in order, for an option that may
    /// be repeated.
    pub(crate) fn values(&self, name: &str) -> impl Iterator<Item = &str> {
        self.options
            .iter()
            .filter(move |(option, _)| *option == name)
            .map(|(_, value)| value.as_str())
    }

    /// Fails when more than `max` positional arguments were given.
    ///
    /// # Errors
    ///
    /// A message naming the first extra argument.
    pub(crate) fn at_most(&self, max: usize) -> Result<(), String> {
        match self.positionals.get(max) {
            Some(extra) => Err(format!("unexpected argument `{}`", extra.to_string_lossy())),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        Args::parse(&args, &["--apply", "--global"], &["--bin", "--guild"])
    }

    #[test]
    fn flags_options_and_positionals() {
        let args = parse(&[
            "diff",
            "--apply",
            "--bin",
            "bot",
            "--guild=5",
            "--bin=other",
        ])
        .unwrap();
        assert!(args.flag("--apply"));
        assert!(!args.flag("--global"));
        assert_eq!(args.value("--bin"), Some("other"));
        assert_eq!(args.values("--bin").collect::<Vec<_>>(), ["bot", "other"]);
        assert_eq!(args.value("--guild"), Some("5"));
        assert_eq!(args.positionals, ["diff"]);
        assert!(!args.help);
        assert!(args.at_most(1).is_ok());
        assert_eq!(args.at_most(0).unwrap_err(), "unexpected argument `diff`");
    }

    #[test]
    fn double_dash_ends_the_options() {
        let args = parse(&["--global", "--", "--apply", "x"]).unwrap();
        assert!(args.flag("--global"));
        assert!(!args.flag("--apply"));
        assert_eq!(args.rest, ["--apply", "x"]);
        assert!(parse(&["-h"]).unwrap().help);
        assert!(parse(&["--help"]).unwrap().help);
        // A lone dash is a value, as for tools that read stdin.
        assert_eq!(parse(&["-"]).unwrap().positionals, ["-"]);
    }

    #[test]
    fn mistakes_are_explained() {
        assert_eq!(parse(&["--aply"]).unwrap_err(), "unknown option `--aply`");
        assert_eq!(parse(&["--bin"]).unwrap_err(), "`--bin` needs a value");
        assert_eq!(
            parse(&["--apply=yes"]).unwrap_err(),
            "`--apply` takes no value"
        );
    }
}
