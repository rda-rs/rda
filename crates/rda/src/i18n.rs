//! Translations from [Fluent](https://projectfluent.org) files: command
//! names and descriptions in every language Discord shows, and messages in
//! the user's language.
//!
//! Put one folder per Discord locale under `locales/`, named exactly like
//! Discord's locale tags (`de`, `es-ES`, `pt-BR`, ...), with any number of
//! `.ftl` files in each:
//!
//! ```text
//! locales/
//!   en-US/main.ftl
//!   de/main.ftl
//! ```
//!
//! ```ftl
//! # locales/de/main.ftl
//! cmd-roll-name = wuerfeln
//! cmd-roll-desc = Wirf einen Wuerfel
//! cmd-roll-opt-sides-desc = Anzahl der Seiten
//! rolled = { $user } hat eine { $number } geworfen.
//! ```
//!
//! Load them with [`Locales::from_dir`] (read at start-up, so ship the
//! folder with the bot) or [`Locales::add`] with `include_str!` (built
//! into the binary), and hand them to
//! [`ClientBuilder::locales`](crate::client::ClientBuilder::locales):
//!
//! - Every command gets its translations from the keys described at
//!   [`CommandSpec::localized`](rda_model::command::CommandSpec::localized)
//!   (`cmd-roll-name`, `cmd-roll-desc`, `cmd-roll-opt-sides-desc`, ...).
//!   Translations set in code win, and `build()` checks the translated
//!   names against Discord's rules.
//! - Handlers translate messages with
//!   [`Ctx::t`](crate::interaction::ctx::Ctx::t), in the user's language.
//!
//! [`i18n!`](crate::i18n!) turns the files into typed keys at compile
//! time: one struct per message, with one field per `$variable`, so a
//! misspelled key or a missing argument is a compile error:
//!
//! ```ignore
//! rda::i18n!("locales");
//!
//! ctx.reply(ctx.t(msg::Rolled { user: &name, number: 4 })).await?;
//! let client = Client::builder(token).locales(msg::locales()?).build()?;
//! ```
//!
//! The default locale's texts are the fallback for a message missing in
//! the user's language; the default command texts are the ones in code.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use fluent_bundle::concurrent::FluentBundle;
use fluent_bundle::{FluentArgs, FluentResource, FluentValue};
use rda_model::command::CommandSpec;
use rda_model::user::Locale;

/// Translations for every loaded locale. Cheap to share with an `Arc`;
/// the client keeps one.
///
/// # Bidirectional isolation
///
/// Fluent can wrap every argument in Unicode isolation marks (U+2068 and
/// U+2069), so that a right-to-left value such as an Arabic or Hebrew
/// username cannot reorder the sentence around it. This is off by
/// default: Discord parses its markup in message text before it lays out
/// the text, and the invisible marks break markup built from arguments,
/// such as mentions (`<@{ $user }>`), timestamps (`<t:{ $time }:R>`),
/// custom emoji, links and anything used as a custom ID, while Discord's
/// clients already lay out mixed-direction text on their own. Turn it on
/// with [`isolating`](Self::isolating) for texts that never build markup
/// from arguments and show user-controlled right-to-left values inside
/// left-to-right sentences (or the other way round). To isolate a single
/// value, pass it through
/// [`format::isolate`](rda_model::format::isolate) instead.
pub struct Locales {
    default: Locale,
    bundles: BTreeMap<Locale, FluentBundle<FluentResource>>,
    isolating: bool,
    /// Other sets to look a key up in when the bundles lack it, in order.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    more: Vec<std::sync::Arc<Locales>>,
}

impl Locales {
    /// No translations yet, with `default` as the fallback locale for
    /// messages: usually the language the code's texts are in, such as
    /// `"en-US"` or [`Locale::EnUs`].
    ///
    /// # Errors
    ///
    /// [`I18nError::UnknownLocale`] when `default` is not a Discord locale.
    pub fn new(default: impl Into<Locale>) -> Result<Self, I18nError> {
        Ok(Self {
            default: supported(default.into())?,
            bundles: BTreeMap::new(),
            isolating: false,
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            more: Vec::new(),
        })
    }

    /// One set of several: a key comes from the first that has it, and the
    /// fallback locale is that of the first. `None` for no set.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn joined(sets: Vec<std::sync::Arc<Self>>) -> Option<Self> {
        let first = sets.first()?;
        Some(Self {
            default: first.default.clone(),
            bundles: BTreeMap::new(),
            isolating: first.isolating,
            more: sets,
        })
    }

    /// The sets a key is looked up in, in order.
    fn sets(&self) -> impl Iterator<Item = &Self> {
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        let more = self.more.iter().map(|set| &**set);
        #[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
        let more = std::iter::empty();
        std::iter::once(self).chain(more)
    }

    /// Wraps arguments in Unicode isolation marks, for every locale, loaded
    /// or added later. See
    /// [Bidirectional isolation](Self#bidirectional-isolation) for when
    /// to turn it on and why it breaks Discord markup.
    #[must_use]
    pub fn isolating(self) -> Self {
        self.isolating_if(true)
    }

    /// Wraps arguments in [isolation marks](Self::isolating) if `condition`
    /// is true, and leaves them as they are (the default) if it is false.
    #[must_use]
    pub fn isolating_if(mut self, condition: bool) -> Self {
        self.isolating = condition;
        for bundle in self.bundles.values_mut() {
            bundle.set_use_isolating(condition);
        }
        self
    }

    /// Loads `dir/<locale>/*.ftl` for every locale folder in `dir`, with
    /// `default` as the fallback locale. Files are read in name order. A
    /// folder that is not named after a locale is an error; files that do not
    /// end in `.ftl` are left out, and so is every file in `dir` itself, with
    /// a warning for an `.ftl` file, which belongs in the folder of its
    /// locale.
    ///
    /// # Errors
    ///
    /// [`I18nError::Io`] when a file cannot be read,
    /// [`I18nError::UnknownLocale`] for a folder that is not named after a
    /// Discord locale, and the errors of [`add`](Self::add).
    pub fn from_dir(dir: impl AsRef<Path>, default: impl Into<Locale>) -> Result<Self, I18nError> {
        let dir = dir.as_ref();
        let mut locales = Self::new(default)?;
        for folder in sorted_entries(dir)? {
            if !folder.is_dir() {
                if folder
                    .extension()
                    .is_some_and(|extension| extension == "ftl")
                {
                    tracing::warn!(
                        file = %folder.display(),
                        "this translation is not read: put it into a folder named after its \
                         locale, such as `de/bot.ftl`"
                    );
                }
                continue;
            }
            let name = folder.file_name().and_then(|name| name.to_str());
            let locale = supported(Locale::from(name.unwrap_or_default()))?;
            for file in sorted_entries(&folder)? {
                if file.extension().and_then(|extension| extension.to_str()) != Some("ftl") {
                    continue;
                }
                let source = std::fs::read_to_string(&file).map_err(|source| I18nError::Io {
                    path: file.clone(),
                    source,
                })?;
                locales = locales.add(&locale, source)?;
            }
        }
        Ok(locales)
    }

    /// Adds the Fluent `source` to `locale`; call it several times to add
    /// several files. Use it with `include_str!` to build the translations
    /// into the binary.
    ///
    /// # Errors
    ///
    /// [`I18nError::UnknownLocale`] when `locale` is not a Discord locale,
    /// [`I18nError::Syntax`] when `source` is not valid Fluent, and
    /// [`I18nError::Duplicate`] when a key is already defined for the
    /// locale.
    pub fn add(
        mut self,
        locale: impl Into<Locale>,
        source: impl Into<String>,
    ) -> Result<Self, I18nError> {
        let locale = supported(locale.into())?;
        let resource =
            FluentResource::try_new(source.into()).map_err(|(_, errors)| I18nError::Syntax {
                locale: locale.clone(),
                message: errors.first().map(ToString::to_string).unwrap_or_default(),
            })?;
        let isolating = self.isolating;
        let bundle = self.bundles.entry(locale.clone()).or_insert_with(|| {
            let tag = locale.value().parse().unwrap_or_default();
            let mut bundle = FluentBundle::new_concurrent(vec![tag]);
            bundle.set_use_isolating(isolating);
            bundle
        });
        bundle
            .add_resource(resource)
            .map_err(|errors| I18nError::Duplicate {
                locale,
                message: errors.first().map(ToString::to_string).unwrap_or_default(),
            })?;
        Ok(self)
    }

    /// The fallback locale.
    pub fn default_locale(&self) -> &Locale {
        &self.default
    }

    /// The locales that have translations, in tag order.
    pub fn locales(&self) -> impl Iterator<Item = &Locale> {
        let locales: std::collections::BTreeSet<&Locale> =
            self.sets().flat_map(|set| set.bundles.keys()).collect();
        locales.into_iter()
    }

    /// The text of `key` in exactly `locale`, without arguments or
    /// fallback; `None` when that locale lacks it.
    pub fn get(&self, locale: &Locale, key: &str) -> Option<String> {
        self.format(locale, key, None)
    }

    /// The message `key` in `locale`, with `args` filled in. Falls back to
    /// a related locale (`es-419` to `es-ES`), then to the default locale;
    /// when no locale has the key, returns the key itself, so a missing
    /// translation shows up instead of an empty message.
    ///
    /// Arguments are inserted as they are, unless
    /// [`isolating`](Self::isolating) is on.
    pub fn message(&self, locale: Option<&Locale>, key: &str, args: &[(&str, Arg<'_>)]) -> String {
        self.find(locale, key, args)
            .unwrap_or_else(|| key.to_owned())
    }

    /// [`message`](Self::message) without the last fallback: `None` when
    /// no locale in the chain has `key`.
    pub(crate) fn find(
        &self,
        locale: Option<&Locale>,
        key: &str,
        args: &[(&str, Arg<'_>)],
    ) -> Option<String> {
        let mut fluent = FluentArgs::new();
        for (name, value) in args {
            fluent.set(*name, value.to_fluent());
        }
        let args = (!args.is_empty()).then_some(&fluent);
        let chain = locale
            .into_iter()
            .chain(locale.and_then(related))
            .chain(self.sets().map(|set| &set.default));
        chain
            .into_iter()
            .find_map(|candidate| self.format(candidate, key, args))
    }

    /// The typed `message` (see [`i18n!`](crate::i18n!)) in `locale`,
    /// with the same fallback as [`message`](Self::message).
    pub fn translate<M: Message>(&self, locale: Option<&Locale>, message: &M) -> String {
        self.message(locale, M::KEY, &message.args())
    }

    /// `spec` with its translations from every loaded locale filled in;
    /// see [`CommandSpec::localized`] for the keys.
    pub fn localize(&self, spec: CommandSpec) -> CommandSpec {
        let locales: Vec<Locale> = self.locales().cloned().collect();
        spec.localized(&locales, |locale, key| self.get(locale, key))
    }

    fn format(&self, locale: &Locale, key: &str, args: Option<&FluentArgs<'_>>) -> Option<String> {
        self.sets()
            .find_map(|set| set.format_own(locale, key, args))
    }

    fn format_own(
        &self,
        locale: &Locale,
        key: &str,
        args: Option<&FluentArgs<'_>>,
    ) -> Option<String> {
        let bundle = self.bundles.get(locale)?;
        let pattern = bundle.get_message(key)?.value()?;
        let mut errors = Vec::new();
        let text = bundle.format_pattern(pattern, args, &mut errors);
        // A missing argument leaves a visible `{$name}` placeholder, which
        // is better than dropping the message.
        Some(text.into_owned())
    }
}

impl fmt::Debug for Locales {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Locales")
            .field("default", &self.default)
            .field("locales", &self.locales().collect::<Vec<_>>())
            .field("isolating", &self.isolating)
            .finish()
    }
}

/// A message with its arguments, usually a struct generated by
/// [`i18n!`](crate::i18n!). Pass it to
/// [`Ctx::t`](crate::interaction::ctx::Ctx::t) or
/// [`Locales::translate`].
pub trait Message {
    /// The Fluent key of the message.
    const KEY: &'static str;

    /// The values of its `$variables`, by name.
    fn args(&self) -> Vec<(&'static str, Arg<'_>)>;
}

/// A value that can fill a message's placeholder: text (`&str`, `String`,
/// `Str`), a number, a mention (`user.mention()`) or a time
/// (`timestamp.relative()`). Implement it to pass your own types.
pub trait ToArg {
    /// The value as a placeholder argument.
    fn to_arg(&self) -> Arg<'_>;
}

impl ToArg for str {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Borrowed(self))
    }
}

impl ToArg for String {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Borrowed(self))
    }
}

impl ToArg for rda_model::str::Str {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Borrowed(self))
    }
}

/// The mention as message markup, `<@id>`.
impl ToArg for rda_model::format::Mention {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Owned(self.to_string()))
    }
}

/// The time as message markup, which every reader sees in their own
/// language and time zone.
impl ToArg for rda_model::format::FormattedTimestamp {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Owned(self.to_string()))
    }
}

impl ToArg for Cow<'_, str> {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(Cow::Borrowed(self))
    }
}

impl ToArg for Arg<'_> {
    fn to_arg(&self) -> Arg<'_> {
        match self {
            Self::Text(text) => Arg::Text(Cow::Borrowed(text)),
            Self::Number(number) => Arg::Number(*number),
        }
    }
}

impl<T: ToArg + ?Sized> ToArg for &T {
    fn to_arg(&self) -> Arg<'_> {
        (**self).to_arg()
    }
}

macro_rules! number_to_args {
    ($($number:ty),*) => {$(
        impl ToArg for $number {
            fn to_arg(&self) -> Arg<'_> {
                Arg::from(*self)
            }
        }
    )*};
}

number_to_args!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64);

impl<Marker> ToArg for rda_model::id::Id<Marker> {
    /// The ID as text: Discord IDs are far beyond the integers a number
    /// argument holds exactly. Users see the digits; to name a user, a role
    /// or a channel, pass `id.mention()`.
    fn to_arg(&self) -> Arg<'_> {
        Arg::from(*self)
    }
}

/// A value for a placeholder in a message: text or a number.
///
/// Fluent numbers are `f64`, which hold every integer up to 2^53
/// exactly. A larger 64-bit integer, such as a snowflake, becomes
/// [`Text`](Self::Text) with all its digits instead, as do Discord IDs;
/// such a value no longer picks a plural form, which counts never reach.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Arg<'a> {
    /// Text, inserted as it is.
    Text(Cow<'a, str>),
    /// A number, which Fluent can also use to pick a plural form.
    Number(f64),
}

/// The largest integer every smaller one of which an `f64` holds exactly.
const EXACT_INTEGERS: u64 = 1 << 53;

impl Arg<'_> {
    fn to_fluent(&self) -> FluentValue<'_> {
        match self {
            Self::Text(text) => FluentValue::from(text.as_ref()),
            Self::Number(number) => FluentValue::from(*number),
        }
    }
}

impl<'a> From<&'a str> for Arg<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(Cow::Borrowed(text))
    }
}

impl From<String> for Arg<'_> {
    fn from(text: String) -> Self {
        Self::Text(Cow::Owned(text))
    }
}

macro_rules! number_args {
    ($($number:ty),*) => {$(
        impl From<$number> for Arg<'_> {
            fn from(number: $number) -> Self {
                // Counts and amounts in messages fit an f64 exactly up to 2^53.
                #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
                Self::Number(number as f64)
            }
        }
    )*};
}

number_args!(i8, i16, i32, u8, u16, u32, f32, f64);

macro_rules! wide_number_args {
    ($($number:ty),*) => {$(
        impl From<$number> for Arg<'_> {
            fn from(number: $number) -> Self {
                // `as u64` is lossless: no supported target has integers
                // wider than 64 bits.
                #[allow(clippy::cast_possible_truncation, clippy::cast_lossless)]
                let magnitude = number.unsigned_abs() as u64;
                if magnitude <= EXACT_INTEGERS {
                    #[allow(clippy::cast_precision_loss)]
                    Self::Number(number as f64)
                } else {
                    Self::Text(Cow::Owned(number.to_string()))
                }
            }
        }
    )*};
}

wide_number_args!(i64, isize);

macro_rules! wide_unsigned_args {
    ($($number:ty),*) => {$(
        impl From<$number> for Arg<'_> {
            fn from(number: $number) -> Self {
                #[allow(clippy::cast_possible_truncation, clippy::cast_lossless)]
                let magnitude = number as u64;
                if magnitude <= EXACT_INTEGERS {
                    #[allow(clippy::cast_precision_loss)]
                    Self::Number(number as f64)
                } else {
                    Self::Text(Cow::Owned(number.to_string()))
                }
            }
        }
    )*};
}

wide_unsigned_args!(u64, usize);

impl<Marker> From<rda_model::id::Id<Marker>> for Arg<'_> {
    fn from(id: rda_model::id::Id<Marker>) -> Self {
        Self::Text(Cow::Owned(id.get().to_string()))
    }
}

/// Why translations could not be loaded.
#[derive(Debug)]
#[non_exhaustive]
pub enum I18nError {
    /// A locale folder or tag is not one of the languages Discord has
    /// ([`Locale::is_supported`]).
    UnknownLocale(Locale),
    /// A file or folder could not be read.
    #[non_exhaustive]
    Io {
        /// The path.
        path: PathBuf,
        /// The operating system's error.
        source: std::io::Error,
    },
    /// A Fluent source has a syntax error.
    #[non_exhaustive]
    Syntax {
        /// The locale it was added to.
        locale: Locale,
        /// The first error, as Fluent describes it.
        message: String,
    },
    /// A key is defined twice for one locale.
    #[non_exhaustive]
    Duplicate {
        /// The locale.
        locale: Locale,
        /// The first error, as Fluent describes it.
        message: String,
    },
}

impl fmt::Display for I18nError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownLocale(locale) => write!(
                f,
                "`{locale}` is not a Discord locale; name locale folders exactly like Discord's \
                 locale tags, such as `de`, `es-ES` or `pt-BR`"
            ),
            Self::Io { path, source } => {
                write!(
                    f,
                    "cannot read the translations at `{}`: {source}",
                    path.display()
                )
            }
            Self::Syntax { locale, message } => {
                write!(
                    f,
                    "a `{locale}` translation file is not valid Fluent: {message}"
                )
            }
            Self::Duplicate { locale, message } => {
                write!(
                    f,
                    "a `{locale}` translation key is defined twice: {message}"
                )
            }
        }
    }
}

impl std::error::Error for I18nError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// `locale`, if Discord has it as a language.
fn supported(locale: Locale) -> Result<Locale, I18nError> {
    if locale.is_supported() {
        Ok(locale)
    } else {
        Err(I18nError::UnknownLocale(locale))
    }
}

/// The locale to try after `locale` before the default one.
fn related(locale: &Locale) -> Option<&'static Locale> {
    // Latin American Spanish reads European Spanish; Traditional Chinese
    // never falls back to Simplified.
    matches!(locale, Locale::Es419).then_some(&Locale::EsEs)
}

/// The entries of `dir`, sorted by name.
fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, I18nError> {
    let io = |source| I18nError::Io {
        path: dir.to_owned(),
        source,
    };
    let mut entries = std::fs::read_dir(dir)
        .map_err(io)?
        .map(|entry| entry.map(|entry| entry.path()).map_err(io))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use rda_model::command::{CommandOption, OptionKind};

    use super::*;

    fn locales() -> Locales {
        Locales::new("en-US")
            .unwrap()
            .add(
                "en-US",
                "rolled = { $user } rolled { $number }.\nhello = Hello!",
            )
            .unwrap()
            .add(
                "de",
                "cmd-roll-name = wuerfeln\ncmd-roll-opt-sides-desc = Anzahl der Seiten\n\
                 rolled = { $user } hat { $number } geworfen.",
            )
            .unwrap()
            .add("es-ES", "hello = ¡Hola!")
            .unwrap()
    }

    #[test]
    fn messages_fall_back_and_fill_in_arguments() {
        let locales = locales();
        let args = [("user", Arg::from("Ana")), ("number", Arg::from(4))];
        assert_eq!(
            locales.message(Some(&Locale::De), "rolled", &args),
            "Ana hat 4 geworfen."
        );
        assert_eq!(
            locales.message(Some(&Locale::Es419), "hello", &[]),
            "¡Hola!"
        );
        assert_eq!(locales.message(Some(&Locale::Fr), "hello", &[]), "Hello!");
        assert_eq!(locales.message(None, "hello", &[]), "Hello!");
        assert_eq!(
            locales.message(Some(&Locale::De), "missing", &[]),
            "missing"
        );
    }

    #[test]
    fn markup_built_from_arguments_survives_unless_isolation_is_on() {
        let source = "pinged = <@{ $user }> rolled at <t:{ $time }:R>.";
        let args = [
            ("user", Arg::from("80351110224678912")),
            ("time", Arg::from(1_700_000_000)),
        ];
        let plain = Locales::new("en-US").unwrap().add("en-US", source).unwrap();
        assert_eq!(
            plain.message(None, "pinged", &args),
            "<@80351110224678912> rolled at <t:1700000000:R>."
        );
        // Turned on before or after a locale is added, it applies to all.
        for isolated in [
            Locales::new("en-US")
                .unwrap()
                .isolating()
                .add("en-US", source)
                .unwrap(),
            plain.isolating(),
        ] {
            assert_eq!(
                isolated.message(None, "pinged", &args),
                "<@\u{2068}80351110224678912\u{2069}> rolled at <t:\u{2068}1700000000\u{2069}:R>."
            );
        }
    }

    #[test]
    fn large_integers_and_ids_keep_every_digit() {
        let locales = Locales::new("en-US")
            .unwrap()
            .add("en-US", "show = { $value }")
            .unwrap();
        let show = |value: Arg<'_>| locales.message(None, "show", &[("value", value)]);
        let snowflake: u64 = 80_351_110_224_678_913;
        assert_eq!(show(Arg::from(snowflake)), "80351110224678913");
        assert_eq!(
            show(Arg::from(-9_007_199_254_740_993_i64)),
            "-9007199254740993"
        );
        assert_eq!(show(Arg::from(u64::MAX)), "18446744073709551615");
        let user = rda_model::id::UserId::new(snowflake).unwrap();
        assert_eq!(show(user.to_arg()), "80351110224678913");
        // Up to 2^53 a number stays a number, for plural forms.
        assert_eq!(Arg::from(1_u64 << 53), Arg::Number(9_007_199_254_740_992.0));
        assert_eq!(show(Arg::from(4_u64)), "4");
    }

    #[test]
    fn commands_get_their_translations() {
        let spec = CommandSpec::slash("roll", "Roll a die").option(CommandOption::new(
            OptionKind::Integer,
            "sides",
            "Number of sides",
        ));
        let json = locales().localize(spec).normalized();
        let json = json.as_value();
        assert_eq!(json["name_localizations"]["de"], "wuerfeln");
        assert_eq!(
            json["options"][0]["description_localizations"]["de"],
            "Anzahl der Seiten"
        );
        assert!(json["name_localizations"].get("en-US").is_none());
    }

    #[test]
    fn bad_input_is_reported() {
        for unknown in ["english", "ar"] {
            assert!(matches!(
                Locales::new(unknown),
                Err(I18nError::UnknownLocale(locale)) if locale.value() == unknown
            ));
        }
        let base = Locales::new("en-US").unwrap();
        assert!(matches!(
            base.add("en-US", "= broken"),
            Err(I18nError::Syntax { .. })
        ));
        let twice = Locales::new("en-US")
            .unwrap()
            .add("en-US", "hello = Hi")
            .unwrap()
            .add("en-US", "hello = Hello");
        assert!(matches!(twice, Err(I18nError::Duplicate { .. })));
    }
}
