//! `#[command]`: an async function becomes a unit struct implementing
//! `Command`.
//!
//! The function body is not rewritten. It moves, unchanged and in the same
//! module, into an associated function `run` of a unit struct named like
//! the function, so paths in the body resolve exactly as before and the
//! struct's name is the value users register (`router.register(roll)`). A
//! unit struct and a function cannot share a name (both live in the value
//! namespace), which is why the function becomes `roll::run`.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Attribute, Expr, FnArg, ItemFn, Lit, LitStr, Meta, Pat, Path, Type};

use crate::inline_choices::{self, InlineChoices};
use crate::limits::{COMMAND_DESCRIPTION, COMMAND_NAME, COMMAND_OPTIONS};
use crate::settings::{KEYS, TopLevel};

/// What kind of command the attribute asks for.
enum Kind {
    Slash,
    UserMenu(LitStr),
    MessageMenu(LitStr),
    EntryPoint,
}

/// The parsed `#[command(..)]` keys.
struct Args {
    name: Option<LitStr>,
    desc: Option<LitStr>,
    kind: Kind,
    top: TopLevel,
    krate: Path,
    /// `prefix`: also invoked from messages; the key's span.
    prefix: Option<Span>,
    /// `prefix_only`: invoked from messages only, never registered as a
    /// slash command.
    prefix_only: bool,
    /// `aliases = [..]`: other names for prefix invocations.
    aliases: Vec<LitStr>,
    /// `typing`: the typing indicator stays on while a prefix use runs;
    /// the key's span.
    typing: Option<Span>,
}

/// One option parameter (or `#[derive(Args)]` field).
pub(crate) struct OptionParam {
    pub(crate) binding: syn::Ident,
    pub(crate) ty: Type,
    pub(crate) name: String,
    pub(crate) desc: String,
    min: Option<Expr>,
    max: Option<Expr>,
    min_length: Option<Expr>,
    max_length: Option<Expr>,
    /// `channel_types = [..]`, as the names of the `ChannelType` variants.
    channel_types: Option<Vec<&'static str>>,
    /// `choices = [..]`: the only values a text or number option has.
    choices: Option<InlineChoices>,
    /// `types = [..]`: the file types an attachment option allows.
    pub(crate) file_types: Option<Vec<String>>,
    pub(crate) autocomplete: Option<Path>,
    /// `checks = ..`: whether the built-in checks run before the
    /// completer (`None`: not set, they do).
    checks: Option<bool>,
    optional: bool,
    pub(crate) span: Span,
    /// A destructuring pattern (`State(db): State<Db>`): only an extractor
    /// can fill it, and it adds no option.
    pub(crate) extractor_only: bool,
    /// `#[option(rest)]`: a prefix invocation fills it with the rest of
    /// the text.
    rest: bool,
    /// `#[option(greedy)]`: a prefix invocation fills the `Vec` with as
    /// many arguments as parse.
    greedy: bool,
    /// `#[option(flag)]`: a prefix invocation sets a `bool` with `--name`
    /// and any other type with `--name value`, anywhere in the text.
    flag: bool,
    /// `#[option(default = ..)]`: the value used when the option is left
    /// out; the parameter has the plain type and the option is optional.
    default: Option<Expr>,
}

/// The types that are recognizably a single option.
const KNOWN_OPTIONS: [&str; 38] = [
    "String",
    "i8",
    "i16",
    "i32",
    "i64",
    "isize",
    "u8",
    "u16",
    "u32",
    "u64",
    "usize",
    "f64",
    "bool",
    "UserId",
    "ChannelId",
    "RoleId",
    "AttachmentId",
    "User",
    "Member",
    "UserOrMember",
    "GuildRole",
    "Role",
    "Mentionable",
    "Attachment",
    "ResolvedChannel",
    "TextChannel",
    "VoiceChannel",
    "Thread",
    "ForumChannel",
    "CategoryChannel",
    "TimeZone",
    "Duration",
    "Timestamp",
    "Color",
    "EmojiId",
    "AnyEmoji",
    "MessageLink",
    "InviteCode",
];

impl OptionParam {
    /// An option named after `binding`, with no keys set yet.
    pub(crate) fn new(binding: syn::Ident, ty: Type, span: Span) -> Self {
        let name = binding.to_string().trim_start_matches("r#").to_owned();
        Self {
            desc: name.clone(),
            name,
            optional: is_option(&ty),
            binding,
            ty,
            min: None,
            max: None,
            min_length: None,
            max_length: None,
            channel_types: None,
            choices: None,
            file_types: None,
            autocomplete: None,
            checks: None,
            span,
            extractor_only: false,
            rest: false,
            greedy: false,
            flag: false,
            default: None,
        }
    }

    /// The type the option is read as: `Option<T>` for a parameter with a
    /// default, which is filled in after reading.
    pub(crate) fn read_ty(&self) -> Type {
        let ty = &self.ty;
        match self.default {
            Some(_) => syn::parse_quote!(::core::option::Option<#ty>),
            None => ty.clone(),
        }
    }

    /// The statement replacing a missing value of the read binding with
    /// the default, if the option has one.
    pub(crate) fn fill_default(&self) -> Option<TokenStream> {
        let default = self.default.as_ref()?;
        let OptionParam { binding, ty, .. } = self;
        // A string literal converts, so `default = "en"` works for
        // `String` and other owned string types.
        let value = match default {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(_), ..
            }) => quote!(::core::convert::Into::into(#default)),
            _ => quote!(#default),
        };
        Some(quote_spanned! {default.span()=>
            let #binding: #ty = match #binding {
                ::core::option::Option::Some(value) => value,
                ::core::option::Option::None => #value,
            };
        })
    }

    /// The `#[option]` key that only prefix commands read, if one is set.
    pub(crate) fn prefix_key(&self) -> Option<&'static str> {
        if self.rest {
            Some("rest")
        } else if self.greedy {
            Some("greedy")
        } else if self.flag {
            Some("flag")
        } else {
            None
        }
    }

    /// Its `choices`, if it has any.
    pub(crate) fn choices(&self) -> Option<&InlineChoices> {
        self.choices.as_ref()
    }

    /// Whether the option can be left out.
    pub(crate) fn is_optional(&self) -> bool {
        self.optional
    }

    /// Whether the parameter is a plain `bool`; a `flag` of any other type
    /// takes a value.
    fn is_bool(&self) -> bool {
        last_segment(&self.ty).is_some_and(|name| name == "bool")
    }

    /// Whether the parameter is a `Duration`, whose `min` and `max` are
    /// durations too and are checked by the framework.
    fn is_duration(&self) -> bool {
        innermost_segment(&self.ty).is_some_and(|name| name == "Duration")
    }

    /// Whether a key that only a single option can take is set; such a
    /// parameter is read as a `SlashOption`, never as `Args`.
    fn is_single(&self) -> bool {
        self.min.is_some()
            || self.max.is_some()
            || self.min_length.is_some()
            || self.max_length.is_some()
            || self.channel_types.is_some()
            || self.choices.is_some()
            || self.file_types.is_some()
            || self.autocomplete.is_some()
            || self.default.is_some()
    }

    /// Whether `checks = false` turned the built-in checks off for the
    /// option's completer.
    pub(crate) fn unchecked(&self) -> bool {
        self.checks == Some(false)
    }

    /// Whether the type is recognizably a single option, for the option
    /// order check (`Args` structs are checked when the command is
    /// validated).
    fn is_known_option(&self) -> bool {
        self.is_single()
            || self.optional
            || last_segment(&self.ty).is_some_and(|name| KNOWN_OPTIONS.contains(&name.as_str()))
    }
}

/// The option definition expression for `option` as a `SlashOption`.
pub(crate) fn option_spec(option: &OptionParam, krate: &Path) -> TokenStream {
    if let Some(choices) = &option.choices {
        return choices.spec(option, krate);
    }
    let OptionParam { name, desc, .. } = option;
    let ty = option.read_ty();
    let mut spec = quote!(<#ty as #krate::__private::SlashOption>::option(#name, #desc));
    // Each bound is set on its own, so one bound keeps the other one the
    // type already set (an integer type's range, for example).
    // Discord sends a duration as text, which it cannot compare.
    let is_number = !option.is_duration();
    if let Some(min) = option.min.as_ref().filter(|_| is_number) {
        spec = quote!(#spec.min_value((#min) as f64));
    }
    if let Some(max) = option.max.as_ref().filter(|_| is_number) {
        spec = quote!(#spec.max_value((#max) as f64));
    }
    if let Some(min) = &option.min_length {
        spec = quote!(#spec.min_length(#min));
    }
    if let Some(max) = &option.max_length {
        spec = quote!(#spec.max_length(#max));
    }
    if let Some(types) = &option.channel_types {
        let types = types.iter().map(|name| format_ident!("{name}"));
        spec = quote!(#spec.channel_types([#(#krate::__private::ChannelType::#types),*]));
    }
    if let Some(types) = &option.file_types {
        spec = quote!(#spec.file_types([#(#types),*]));
    }
    if option.autocomplete.is_some() {
        spec = quote!(#spec.autocomplete());
    }
    spec
}

/// The statement checking a read attachment option against its `types`,
/// if it has any.
pub(crate) fn file_type_check(option: &OptionParam, krate: &Path) -> Option<TokenStream> {
    let types = option.file_types.as_ref()?;
    let OptionParam { binding, name, .. } = option;
    let ty = option.read_ty();
    Some(quote_spanned! {ty.span()=>
        <#ty as #krate::__private::FileTypesImpl>::check_file_types(&#binding, #name, &[#(#types),*])?;
    })
}

// discord: developers/reference.mdx, "File Type Filtering": up to 10
// values, each `image`, `video`, `audio` or a dot-prefixed extension.
const FILE_TYPES_MAX: usize = 10;

/// `["image", ".zip"]` as checked file types.
pub(crate) fn parse_file_types(input: syn::parse::ParseStream<'_>) -> syn::Result<Vec<String>> {
    let list: syn::ExprArray = input.parse()?;
    let mut types = Vec::new();
    for element in &list.elems {
        let value = match element {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(text),
                ..
            }) => text.value().to_ascii_lowercase(),
            _ => return Err(syn::Error::new(element.span(), "expected a string")),
        };
        let extension = value.strip_prefix('.').is_some_and(|extension| {
            !extension.is_empty()
                && extension
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        });
        if !matches!(value.as_str(), "image" | "video" | "audio") && !extension {
            let hint = if value.contains('/') {
                "MIME types are not supported; "
            } else {
                ""
            };
            return Err(syn::Error::new(
                element.span(),
                format!(
                    "{hint}a file type is `image`, `video`, `audio` or a dot-prefixed \
                     extension such as `.pdf`"
                ),
            ));
        }
        types.push(value);
    }
    if types.is_empty() || types.len() > FILE_TYPES_MAX {
        return Err(syn::Error::new(
            list.span(),
            format!("list 1-{FILE_TYPES_MAX} file types"),
        ));
    }
    Ok(types)
}

// discord: developers/resources/channel.mdx, "Channel Types": the names
// without their `GUILD_` prefix, lowercase.
// `stage`, as everybody calls the channel, is a second name for `stage_voice`.
const CHANNEL_TYPES: [(&str, &str); 14] = [
    ("text", "GuildText"),
    ("dm", "Dm"),
    ("voice", "GuildVoice"),
    ("group_dm", "GroupDm"),
    ("category", "GuildCategory"),
    ("announcement", "GuildAnnouncement"),
    ("announcement_thread", "AnnouncementThread"),
    ("public_thread", "PublicThread"),
    ("private_thread", "PrivateThread"),
    ("stage_voice", "GuildStageVoice"),
    ("stage", "GuildStageVoice"),
    ("directory", "GuildDirectory"),
    ("forum", "GuildForum"),
    ("media", "GuildMedia"),
];

/// `[text, voice]` as the names of the `ChannelType` variants.
pub(crate) fn parse_channel_types(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<Vec<&'static str>> {
    let list: syn::ExprArray = input.parse()?;
    let mut types = Vec::new();
    for element in &list.elems {
        let name = match element {
            Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
            _ => None,
        };
        let found = name.as_deref().and_then(|name| {
            CHANNEL_TYPES
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| *value)
        });
        match found {
            Some(value) => types.push(value),
            None => {
                let names: Vec<_> = CHANNEL_TYPES.iter().map(|(name, _)| *name).collect();
                return Err(syn::Error::new(
                    element.span(),
                    format!("unknown channel type; expected one of {}", names.join(", ")),
                ));
            }
        }
    }
    if types.is_empty() {
        return Err(syn::Error::new(
            list.span(),
            "list at least one channel type, or leave `channel_types` out to allow all",
        ));
    }
    Ok(types)
}

/// `match` arms calling the completers of `options`, on `&focused`, in an
/// async block that returns a `Result`.
pub(crate) fn completer_arms(options: &[OptionParam], krate: &Path) -> Vec<TokenStream> {
    options.iter().filter_map(|option| {
        let function = option.autocomplete.as_ref()?;
        let name = &option.name;
        Some(quote! {
            ::core::option::Option::Some(focused) if focused.name == #name => {
                ::core::option::Option::Some(#krate::__private::IntoSuggestions::try_into_suggestions(
                    #function(interaction.clone(), focused.raw.clone()).await,
                )?)
            }
        })
    })
    .collect()
}

/// Collects every error so they are reported together.
#[derive(Default)]
pub(crate) struct Errors(pub(crate) Option<syn::Error>);

impl Errors {
    pub(crate) fn push(&mut self, error: syn::Error) {
        match &mut self.0 {
            Some(errors) => errors.combine(error),
            None => self.0 = Some(error),
        }
    }

    pub(crate) fn at(&mut self, span: Span, message: impl std::fmt::Display) {
        self.push(syn::Error::new(span, message));
    }
}

/// Refuses a handler that returns nothing: without this the generated
/// code fails with "no method named `map_err` found for unit type `()`".
/// `what` names the handler with its article, such as "a command".
pub(crate) fn check_returns_result(sig: &syn::Signature, what: &str, errors: &mut Errors) {
    let nothing = match &sig.output {
        syn::ReturnType::Default => true,
        syn::ReturnType::Type(_, ty) => {
            matches!(&**ty, Type::Tuple(tuple) if tuple.elems.is_empty())
        }
    };
    if nothing {
        errors.at(
            sig.ident.span(),
            format!(
                "{what} must return `Result`: write `-> Result` after the parameters and end the \
                 function with `Ok(())`"
            ),
        );
    }
}

/// Refuses a reference to a context in `input`, the parameter for it: other
/// libraries pass one, and the generated code would only fail with mismatched
/// types.
pub(crate) fn check_context(input: Option<&FnArg>, errors: &mut Errors) {
    let Some(FnArg::Typed(param)) = input else {
        return;
    };
    let Type::Reference(reference) = &*param.ty else {
        return;
    };
    let Some(name) = last_segment(&reference.elem) else {
        return;
    };
    if name.ends_with("Ctx") || name == "IncomingInteraction" || name == "Flow" {
        errors.at(
            param.ty.span(),
            format!("a handler takes its context by value: write `{name}` instead of `&{name}`"),
        );
    }
}

/// Reports a type that is never an option and says which one to write. The
/// compiler would only list the types that are.
pub(crate) fn check_option_type(option: &OptionParam, errors: &mut Errors) {
    let ty = option_value(&option.ty).unwrap_or(&option.ty);
    let message = if let Type::Reference(reference) = ty {
        let Some(name) = last_segment(&reference.elem) else {
            return;
        };
        let owned = if name == "str" {
            "String"
        } else {
            name.as_str()
        };
        // A reference to a type of the bot can be an extractor.
        if !KNOWN_OPTIONS.contains(&owned) {
            return;
        }
        format!("an option is an owned value: write `{owned}` instead of `&{name}`")
    } else {
        match last_segment(ty).as_deref() {
            Some("f32") => "an option with decimals is an `f64`",
            Some("i128") => "the largest integer option is an `i64`",
            Some("u128") => "the largest integer option is a `u64`",
            Some("char") => "take a character as `#[option(max_length = 1)]` and `String`",
            Some("Vec") if !option.greedy => {
                "an option holds one value, as Discord has no list options: take several options \
                 or split a `String`; a `prefix_only` command reads a list with \
                 `#[option(greedy)]`"
            }
            _ => return,
        }
        .to_owned()
    };
    errors.at(ty.span(), message);
}

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let args = parse_args(attr, &mut errors);
    let function = match syn::parse2::<ItemFn>(item) {
        Ok(function) => function,
        Err(error) => return error.to_compile_error(),
    };
    let private = private(&args.krate);
    let (vis, ident) = (function.vis.clone(), function.sig.ident.clone());
    let output = generate(args, function, &mut errors);
    match errors.0 {
        Some(error) => stub(&error, &vis, &ident, &command_stub(&private, &ident)),
        None => output,
    }
}

/// The path of what the generated code uses.
pub(crate) fn private(krate: &Path) -> TokenStream {
    quote!(#krate::__private)
}

/// What a macro makes of an item with an `error`: the error, and beside it
/// the struct the item would have become, so that its uses elsewhere are not
/// errors too. `imp` is its trait impl, whose methods never run.
pub(crate) fn stub(
    error: &syn::Error,
    vis: &syn::Visibility,
    ident: &syn::Ident,
    imp: &TokenStream,
) -> TokenStream {
    let error = error.to_compile_error();
    quote! {
        #error

        #[allow(non_camel_case_types, dead_code, missing_docs)]
        #[derive(Clone, Copy, Debug)]
        #vis struct #ident;

        #imp
    }
}

/// The impl of a command for [`stub`].
pub(crate) fn command_stub(private: &TokenStream, ident: &syn::Ident) -> TokenStream {
    quote! {
        impl #ident {
            #[doc(hidden)]
            #[allow(dead_code)]
            pub const __RDA_TOP_LEVEL_SETTINGS: bool = false;
        }

        impl #private::Command for #ident {
            fn spec(&self) -> #private::CommandSpec {
                ::core::unimplemented!()
            }

            fn call(
                &self,
                _: #private::IncomingInteraction,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::core::unimplemented!()
            }
        }
    }
}

fn parse_args(attr: TokenStream, errors: &mut Errors) -> Args {
    let mut args = Args {
        name: None,
        desc: None,
        kind: Kind::Slash,
        top: TopLevel::default(),
        krate: syn::parse_quote!(::rda),
        prefix: None,
        prefix_only: false,
        aliases: Vec::new(),
        typing: None,
    };
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        match key.as_str() {
            "name" => args.name = Some(meta.value()?.parse()?),
            "desc" | "description" => args.desc = Some(description(&meta)?),
            "user_menu" => args.kind = Kind::UserMenu(meta.value()?.parse()?),
            "message_menu" => args.kind = Kind::MessageMenu(meta.value()?.parse()?),
            "entry_point" => args.kind = Kind::EntryPoint,
            "crate" => args.krate = meta.value()?.parse()?,
            "typing" => args.typing = Some(meta.path.span()),
            "prefix" => args.prefix = Some(meta.path.span()),
            "prefix_only" => {
                args.prefix = Some(meta.path.span());
                args.prefix_only = true;
            }
            "aliases" => {
                let content;
                let value = meta.value()?;
                syn::bracketed!(content in value);
                let aliases =
                    syn::punctuated::Punctuated::<LitStr, syn::Token![,]>::parse_terminated(
                        &content,
                    )?;
                args.aliases.extend(aliases);
            }
            _ => {
                if !args.top.parse(&key, &meta)? {
                    return Err(meta.error(format!(
                        "unknown `#[command]` key; expected name, desc, user_menu, message_menu, entry_point, \
                         prefix, prefix_only, aliases, typing, {KEYS} or crate"
                    )));
                }
            }
        }
        Ok(())
    });
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    args
}

fn generate(args: Args, mut function: ItemFn, errors: &mut Errors) -> TokenStream {
    let sig = &function.sig;
    if sig.asyncness.is_none() {
        errors.at(sig.fn_token.span, "a command must be an `async fn`");
    }
    if !sig.generics.params.is_empty() {
        errors.at(sig.generics.span(), "a command cannot be generic");
    }
    check_returns_result(sig, "a command", errors);
    check_context(sig.inputs.first(), errors);
    let ident = sig.ident.clone();
    let own_name_taken = crate::own_name::is_taken(sig);
    let krate = &args.krate;

    // Parameters: the interaction first, options after.
    let mut inputs = function.sig.inputs.iter_mut();
    let interaction_ty = match inputs.next() {
        Some(FnArg::Typed(first)) => {
            take_doc_description(&mut first.attrs);
            Some(first.ty.clone())
        }
        Some(FnArg::Receiver(receiver)) => {
            errors.at(receiver.span(), "a command cannot take `self`");
            None
        }
        None => {
            errors.at(
                function.sig.paren_token.span.join(),
                "a command takes `Ctx` or `IncomingInteraction` as its first parameter",
            );
            None
        }
    };
    let mut options = Vec::new();
    for (index, input) in inputs.enumerate() {
        let FnArg::Typed(param) = input else { continue };
        let doc = take_doc_description(&mut param.attrs);
        let Pat::Ident(pat) = &*param.pat else {
            // A pattern such as `State(db): State<Db>` is an extractor.
            for attr in param
                .attrs
                .extract_if(.., |attr| attr.path().is_ident("option"))
            {
                errors.at(
                    attr.span(),
                    "`#[option]` goes on an option, and a parameter with a pattern is not one; \
                     name the parameter to make it an option",
                );
            }
            let binding = format_ident!("__param{}", index);
            let mut option = OptionParam::new(binding, (*param.ty).clone(), param.span());
            option.extractor_only = true;
            options.push(option);
            continue;
        };
        let mut option = OptionParam::new(pat.ident.clone(), (*param.ty).clone(), param.span());
        // `#[option(desc = ..)]` replaces it.
        if let Some(doc) = doc {
            option.desc = doc;
        }
        param.attrs.retain(|attr| {
            if !attr.path().is_ident("option") {
                return true;
            }
            if let Err(error) = parse_option_attr(attr, &mut option) {
                errors.push(error);
            }
            false
        });
        // `Option<Target<Member>>` looks like an optional option.
        let menu = matches!(args.kind, Kind::UserMenu(_) | Kind::MessageMenu(_));
        if menu
            && option_value(&option.ty)
                .and_then(last_segment)
                .is_some_and(|name| name == "Target")
        {
            option.extractor_only = true;
        }
        options.push(option);
    }

    let doc = doc_description(&function.attrs);
    let (name, name_source) = match (&args.name, &args.kind) {
        (Some(name), _) => (name.value(), TokenStream::new()),
        // A menu has its own name for members.
        (None, Kind::Slash | Kind::EntryPoint) => crate::naming::command_name(&ident, errors),
        (None, _) => (ident.to_string(), TokenStream::new()),
    };
    let name_span = args
        .name
        .as_ref()
        .map_or_else(|| ident.span(), LitStr::span);
    let constructor = match &args.kind {
        Kind::Slash => {
            check_slash_name(&name, name_span, errors);
            let desc = args.desc.as_ref().map(LitStr::value).or(doc);
            let desc = desc.unwrap_or_else(|| {
                errors.at(
                    ident.span(),
                    "a slash command needs a description: add a doc comment or `desc = \"..\"`",
                );
                String::new()
            });
            check_description(
                &desc,
                args.desc.as_ref().map_or(ident.span(), LitStr::span),
                errors,
            );
            quote!(#krate::__private::CommandSpec::slash(#name, #desc))
        }
        Kind::UserMenu(menu) | Kind::MessageMenu(menu) => {
            let length = menu.value().chars().count();
            if !(1..=COMMAND_NAME).contains(&length) {
                errors.at(
                    menu.span(),
                    format!("menu names are 1-{COMMAND_NAME} characters"),
                );
            }
            if let Some(option) = options
                .iter()
                .find(|option| !option.extractor_only && option.is_known_option())
            {
                errors.at(
                    option.span,
                    "a context-menu command takes no options; what it was used on is a \
                     `Target<User>`, `Target<Member>` or `Target<Message>` parameter",
                );
            }
            // A doc comment is fine: it is for the reader of the code.
            let unused = [
                (
                    &args.name,
                    "`name` has no use here: members see the name in `user_menu` or `message_menu`",
                ),
                (
                    &args.desc,
                    "`desc` has no use here: Discord shows no description for a menu command",
                ),
            ];
            for (key, message) in unused {
                if let Some(key) = key {
                    errors.at(key.span(), message);
                }
            }
            let method = match &args.kind {
                Kind::UserMenu(_) => format_ident!("user"),
                _ => format_ident!("message"),
            };
            quote!(#krate::__private::CommandSpec::#method(#menu))
        }
        Kind::EntryPoint => {
            let length = name.chars().count();
            if !(1..=COMMAND_NAME).contains(&length) {
                errors.at(
                    name_span,
                    format!("command names are 1-{COMMAND_NAME} characters"),
                );
            }
            let desc = args.desc.as_ref().map(LitStr::value).or(doc);
            let desc = desc.unwrap_or_else(|| {
                errors.at(
                    ident.span(),
                    "an entry point command needs a description: add a doc comment or \
                     `desc = \"..\"`",
                );
                String::new()
            });
            check_description(
                &desc,
                args.desc.as_ref().map_or(ident.span(), LitStr::span),
                errors,
            );
            if let Some(option) = options.iter().find(|option| option.is_known_option()) {
                errors.at(option.span, "an entry point command takes no options");
            }
            quote!(#krate::__private::CommandSpec::entry_point(#name, #desc))
        }
    };

    // Only parameters that are recognizably one option count: extractors
    // add none, and an `Args` group adds however many fields it has, which
    // only the type knows (the command's validation counts those).
    let single_options = options
        .iter()
        .filter(|option| !option.extractor_only && option.is_known_option())
        .count();
    if single_options > COMMAND_OPTIONS {
        errors.at(
            ident.span(),
            format!("a command has at most {COMMAND_OPTIONS} options"),
        );
    }
    let mut optional_seen = false;
    for option in options.iter().filter(|option| !option.extractor_only) {
        check_slash_name(&option.name, option.span, errors);
        check_description(&option.desc, option.span, errors);
        check_option_type(option, errors);
        check_integer_bounds(option, errors);
        if !option.is_known_option() {
            continue;
        }
        // Text that is no value of an optional option is left for the next
        // one, so a command that Discord never sees can have any order.
        if !option.optional && optional_seen && !args.prefix_only {
            errors.at(
                option.span,
                "required options must come before optional ones (Discord rejects the command)",
            );
        }
        optional_seen |= option.optional;
    }

    let option_specs = options
        .iter()
        .filter(|option| !option.extractor_only && !option.greedy)
        .map(|option| {
            if option.is_single() {
                let spec = option_spec(option, krate);
                quote!(.option(#spec))
            } else {
                let OptionParam { ty, name, desc, .. } = option;
                quote!(.options(<#ty as #krate::__private::Param<_>>::param_options(#name, #desc)))
            }
        });
    // Autocomplete: the parameters' own completers first, then any `Args`
    // group that completes the focused option.
    let arms = completer_arms(&options, krate);
    let groups = options
        .iter()
        .filter(|option| !option.is_single() && !option.extractor_only && !option.greedy)
        .map(|option| {
        let ty = &option.ty;
        quote! {
            if found.is_none() {
                found = <#ty as #krate::__private::Param<_>>::param_complete(interaction, focused);
            }
        }
    });
    // The command's `check` functions run before the completer, unless
    // the focused option opted out with `checks = false`.
    let checks = args
        .top
        .autocomplete_checks(&quote!(#krate::__private))
        .map(|checks| {
            quote! {
                let interaction = if __checked {
                    let __ctx = #krate::__private::Ctx::new(interaction)?;
                    #checks
                    #krate::__private::take_interaction(__ctx)?
                } else {
                    interaction
                };
            }
        });
    let checked = checks.as_ref().map(|_| {
        quote!(let __checked = #krate::__private::Command::autocomplete_checks_at(self, &interaction, 0);)
    });
    let unchecked: Vec<_> = options
        .iter()
        .filter(|option| option.unchecked())
        .map(|option| &option.name)
        .collect();
    let unchecked_groups: Vec<_> = options
        .iter()
        .filter(|option| {
            !option.is_single()
                && !option.extractor_only
                && !option.greedy
                && !option.is_known_option()
        })
        .map(|option| &option.ty)
        .collect();
    let autocomplete_checks_at = (!unchecked.is_empty() || !unchecked_groups.is_empty()).then(|| {
        quote! {
            fn autocomplete_checks_at(
                &self,
                interaction: &#krate::__private::IncomingInteraction,
                _depth: usize,
            ) -> bool {
                let ::core::option::Option::Some(focused) =
                    #krate::__private::Options::of(interaction).focused()
                else {
                    return true;
                };
                let name = focused.name.as_str();
                let unchecked: &[&str] = &[#(#unchecked),*];
                !unchecked.contains(&name)
                    #(&& !<#unchecked_groups as #krate::__private::Param<_>>::param_autocomplete_unchecked(name))*
            }
        }
    });
    let autocomplete = quote! {
        fn autocomplete(
            &self,
            interaction: #krate::__private::IncomingInteraction,
        ) -> #krate::__private::BoxFuture<'static, #krate::__private::Result> {
            #checked
            ::std::boxed::Box::pin(async move {
                #checks
                let __autocomplete = #krate::__private::AutocompleteCtx::new(interaction)?;
                let interaction = &__autocomplete;
                let focused = interaction.options().focused();
                let own: ::core::option::Option<::std::vec::Vec<#krate::__private::Suggestion>> =
                    match &focused {
                        #(#arms)*
                        _ => ::core::option::Option::None,
                    };
                let suggestions = match (own, &focused) {
                    (::core::option::Option::Some(own), _) => own,
                    (::core::option::Option::None, ::core::option::Option::Some(focused)) => {
                        #[allow(unused_mut)]
                        let mut found: ::core::option::Option<
                            #krate::__private::BoxFuture<
                                '_,
                                #krate::__private::Result<
                                    ::std::vec::Vec<#krate::__private::Suggestion>,
                                >,
                            >,
                        > = ::core::option::Option::None;
                        #(#groups)*
                        match found {
                            ::core::option::Option::Some(future) => future.await?,
                            ::core::option::Option::None => ::std::vec::Vec::new(),
                        }
                    }
                    _ => ::std::vec::Vec::new(),
                };
                #krate::__private::suggest(&interaction.interaction().responder, suggestions).await?;
                ::core::result::Result::Ok(())
            })
        }

        #autocomplete_checks_at
    };
    let top_level = args.top.tokens(&quote!(#krate::__private));
    let response_settings = args.top.response_settings(&quote!(#krate::__private));
    let permissions = args
        .top
        .required_permissions(&quote!(#krate::__private))
        .map(|required| {
            quote! {
                fn permissions(&self) -> #krate::__private::RequiredPermissions {
                    #required
                }
            }
        });
    let scope = args.top.scope(&quote!(#krate::__private));
    let is_hidden = args.top.is_hidden();
    let category = args.top.category();
    let help = args.top.help();
    let bindings: Vec<_> = options.iter().map(|option| &option.binding).collect();
    let reads = options.iter().map(|option| {
        let OptionParam {
            binding, ty, name, ..
        } = option;
        if option.extractor_only {
            quote!(let #binding: #ty = <#ty as #krate::__private::Extract>::extract(&__ctx).await?;)
        } else if option.greedy {
            // Only in `prefix_only` commands, which Discord never calls.
            quote!(let #binding: #ty = #krate::__private::prefix_only_option(#name)?;)
        } else if option.is_single() {
            let check = file_type_check(option, krate);
            let bounds = duration_bounds(option, &private(krate));
            let known = option
                .choices
                .as_ref()
                .map(|choices| choices.known(option, &private(krate)));
            let read_ty = option.read_ty();
            let fill = option.fill_default();
            quote! {
                let #binding: #read_ty = __ctx.options().get::<#read_ty>(#name)?;
                #check #bounds #known #fill
            }
        } else {
            quote! {
                let #binding: #ty =
                    <#ty as #krate::__private::Param<_>>::param_read(&__ctx, #name).await?;
            }
        }
    });

    let needs = needs_states(
        &private(krate),
        options
            .iter()
            .filter(|option| option.extractor_only)
            .map(|option| &option.ty),
        options
            .iter()
            .filter(|option| {
                !option.extractor_only
                    && !option.greedy
                    && !option.is_single()
                    && !option.is_known_option()
            })
            .map(|option| &option.ty),
    );

    let prepare =
        args.top
            .checks_around(&quote!(#krate::__private), &quote!(#(#reads)*), &bindings);

    let prefix = prefix_methods(&args, &name, interaction_ty.as_deref(), &options, errors);

    // The function moves into `impl #ident` unchanged, renamed to `run`.
    let vis = function.vis.clone();
    let docs: Vec<Attribute> = function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .cloned()
        .collect();
    function.sig.ident = format_ident!("run", span = ident.span());
    function.vis = syn::parse_quote!(pub);
    // Every option is a parameter, so a command with many options has many.
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));
    let interaction_ty = interaction_ty.unwrap_or_else(|| syn::parse_quote!(()));
    let settings_const = args.top.spec_settings_const();

    let imp = quote! {
        impl #ident {
            #settings_const

            #function
        }

        impl #krate::__private::Command for #ident {
            fn spec(&self) -> #krate::__private::CommandSpec {
                #constructor #(#option_specs)* #top_level
            }

            fn call(
                &self,
                interaction: #krate::__private::IncomingInteraction,
            ) -> #krate::__private::BoxFuture<'static, #krate::__private::Result> {
                ::std::boxed::Box::pin(async move {
                    let __ctx = #krate::__private::Ctx::new(interaction)?;
                    #prepare
                    let __entry = <#interaction_ty as #krate::__private::EntryImpl>::from_ctx(__ctx)?;
                    let __result = #ident::run(__entry, #(#bindings),*).await;
                    __result.map_err(::core::convert::Into::<#krate::__private::Error>::into)
                })
            }

            fn settings(&self) -> #krate::__private::ResponseSettings {
                #response_settings
            }

            #permissions

            #needs

            #scope

            #is_hidden

            #category

            #help

            #autocomplete

            #prefix
        }
    };
    let imp = crate::own_name::free(&ident, own_name_taken, imp);

    quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug)]
        #vis struct #ident;

        #name_source

        #imp
    }
}

/// The method that names the shared values a handler takes: of its
/// `extractors`, and of its other parameters, which may be extractors too.
/// `None` when it has neither.
pub(crate) fn needs_states<'a>(
    private: &TokenStream,
    extractors: impl Iterator<Item = &'a Type>,
    others: impl Iterator<Item = &'a Type>,
) -> Option<TokenStream> {
    let extractors: Vec<_> = extractors.collect();
    let others: Vec<_> = others.collect();
    if extractors.is_empty() && others.is_empty() {
        return None;
    }
    Some(quote! {
        fn needs_states(&self, needs: &mut #private::StateNeeds) {
            #(<#extractors as #private::Extract>::needs_states(needs);)*
            #(<#others as #private::Param<_>>::param_needs_states(needs);)*
        }
    })
}

/// `prefix` and `call_prefix` for a command with the `prefix` key: the
/// same handler, its options read from the message text.
fn prefix_methods(
    args: &Args,
    name: &str,
    first: Option<&Type>,
    options: &[OptionParam],
    errors: &mut Errors,
) -> Option<TokenStream> {
    let Some(span) = args.prefix else {
        args.top.check_without_prefix(errors);
        if let Some(alias) = args.aliases.first() {
            errors.at(
                alias.span(),
                "`aliases` are names for prefix uses; add `prefix` too",
            );
        }
        if let Some(option) = options.iter().find(|option| option.prefix_key().is_some()) {
            let key = option.prefix_key().unwrap_or_default();
            errors.at(
                option.span,
                format!("`{key}` is for prefix commands; add `prefix` to the command"),
            );
        }
        if let Some(typing) = args.typing {
            errors.at(
                typing,
                "`typing` shows the typing indicator during prefix uses; add `prefix` (a slash \
                 command shows \"thinking...\" with `ctx.defer()` instead)",
            );
        }
        return None;
    };
    if !matches!(args.kind, Kind::Slash) {
        errors.at(span, "only slash commands can also be prefix commands");
        return None;
    }
    if first.is_some_and(|ty| last_segment(ty).is_none_or(|name| name != "Ctx")) {
        errors.at(
            span,
            "a prefix command takes `Ctx` as its first parameter: a message has no `IncomingInteraction`",
        );
    }
    for alias in &args.aliases {
        let value = alias.value();
        if value.is_empty() || value.contains(char::is_whitespace) {
            errors.at(alias.span(), "an alias is one word without whitespace");
        }
    }
    let rests: Vec<_> = options.iter().filter(|option| option.rest).collect();
    if rests.len() > 1 {
        errors.at(
            rests[1].span,
            "only one parameter can take the rest of the text",
        );
    }
    let last_option = options.iter().rfind(|option| !option.extractor_only);
    if let Some(rest) = rests.first()
        && !last_option.is_some_and(|last| std::ptr::eq(last, *rest))
    {
        errors.at(rest.span, "the `rest` parameter must be the last option");
    }
    for option in options.iter().filter(|option| option.greedy) {
        if last_segment(&option.ty).is_none_or(|name| name != "Vec") {
            errors.at(option.span, "a `greedy` parameter is a `Vec<T>`");
        }
        if !args.prefix_only {
            errors.at(
                option.span,
                "Discord has no list options, so a `greedy` parameter needs a `prefix_only` \
                 command; for a slash form take a `String` and split it",
            );
        }
    }
    let krate = &args.krate;
    let private = quote!(#krate::__private);
    let aliases = &args.aliases;
    let flags: Vec<_> = options.iter().filter(|option| option.flag).collect();
    let flag_names = flags.iter().map(|option| {
        let (name, takes_value) = (&option.name, !option.is_bool());
        quote!((#name, #takes_value))
    });
    let take_flags = (!flags.is_empty()).then(|| {
        quote! {
            let (__text, __flags) = #private::prefix_flags(&__text, &[#(#flag_names),*])?;
        }
    });
    let usage = options
        .iter()
        .filter(|option| !option.extractor_only)
        .map(|option| prefix_arg(option, &private));
    let rules = args.top.prefix_rules(&private);
    let bindings: Vec<_> = options.iter().map(|option| &option.binding).collect();
    // What is left after it is read is left for nothing else.
    let last_text = options
        .iter()
        .rfind(|option| !option.extractor_only && !option.flag);
    let reads = options.iter().map(|option| {
        let OptionParam { binding, .. } = option;
        let ty = option.read_ty();
        if option.extractor_only {
            return quote! {
                let #binding: #ty = <#ty as #private::PrefixParam<_>>::prefix_read(
                    &__ctx, &mut __args,
                ).await?;
            };
        }
        if let Some(choices) = option
            .choices
            .as_ref()
            .filter(|_| !option.rest && !option.flag)
        {
            let last = last_text.is_some_and(|last| std::ptr::eq(last, option));
            let read = choices.read(option, &quote!(&mut __args), last, &private);
            let fill = option.fill_default();
            return quote!(let #binding: #ty = #read; #fill);
        }
        let read = if option.rest {
            quote!(<#ty as #private::PrefixRest<_>>::prefix_rest(&__ctx, &mut __args)?)
        } else if option.greedy {
            quote!(<#ty as #private::PrefixGreedy<_>>::prefix_greedy(&__ctx, &mut __args).await?)
        } else if option.flag {
            let index = flags
                .iter()
                .position(|flag| std::ptr::eq(*flag, option))
                .unwrap_or_default();
            read_flag(option, index, &private)
        } else {
            quote!(<#ty as #private::PrefixParam<_>>::prefix_read(&__ctx, &mut __args).await?)
        };
        let read = match &option.choices {
            Some(choices) => choices.check(option, &read, &private),
            None => read,
        };
        let files = file_type_check(option, krate);
        let bounds = prefix_bounds(option, &private);
        let fill = option.fill_default();
        quote!(let #binding: #ty = #read; #files #bounds #fill)
    });
    let prepare = args.top.checks_around(
        &private,
        &quote! {
            let __text = #private::prefix_text(&__ctx)?;
            #take_flags
            #[allow(unused_mut)]
            let mut __args = #private::prefix_args(&__text)?;
            #(#reads)*
            #private::prefix_finish(&__args)?;
        },
        &bindings,
    );
    let ident = format_ident!("run");
    // Started once the options are read: a use refused for its text
    // answers at once. The guard lives until the handler returns.
    let typing = args
        .typing
        .map(|_| quote!(let __typing = __ctx.typing_guard();));
    let prefix_only = args.prefix_only.then(|| {
        quote! {
            fn is_prefix_only(&self) -> bool {
                true
            }
        }
    });
    Some(quote! {
        #prefix_only

        fn prefix(&self) -> ::core::option::Option<#private::PrefixSpec> {
            ::core::option::Option::Some(
                #private::PrefixSpec::new(#name)
                    .aliases::<&str>([#(#aliases),*])
                    .args(::std::vec::Vec::<::std::vec::Vec<#private::PrefixArg>>::from([
                        #(#usage),*
                    ]).concat())
                    #rules
            )
        }

        fn call_prefix(
            &self,
            __ctx: #private::Ctx,
        ) -> #private::BoxFuture<'static, #private::Result> {
            ::std::boxed::Box::pin(async move {
                #prepare
                #private::prefix_started(&__ctx);
                #typing
                let __result = Self::#ident(__ctx, #(#bindings),*).await;
                __result.map_err(::core::convert::Into::<#private::Error>::into)
            })
        }
    })
}

/// Reads flag number `index` as the option's `read_ty`.
fn read_flag(option: &OptionParam, index: usize, private: &TokenStream) -> TokenStream {
    if option.is_bool() {
        return quote!(::core::option::Option::Some(__flags[#index].is_some()));
    }
    let name = &option.name;
    let value_ty = option_value(&option.ty).unwrap_or(&option.ty);
    let value = quote! {
        #private::prefix_flag_value::<#value_ty, _>(
            &__ctx, #name, __flags[#index].as_deref(),
        ).await?
    };
    if option.optional {
        value
    } else {
        quote!(#private::prefix_required_flag(#name, #value)?)
    }
}

/// The `PrefixArg`s of a parameter, as a `Vec`: how the help shows it in the
/// usage line. Only a group has more than one.
pub(crate) fn prefix_arg(option: &OptionParam, private: &TokenStream) -> TokenStream {
    let OptionParam { name, desc, .. } = option;
    let ty = option.read_ty();
    let (kind, hint) = if option.rest {
        (
            quote!(Rest),
            quote!(<#ty as #private::PrefixRest<_>>::USAGE_HINT),
        )
    } else if option.greedy {
        (
            quote!(Greedy),
            quote!(<#ty as #private::PrefixGreedy<_>>::USAGE_HINT),
        )
    } else if option.flag {
        if option.is_bool() {
            (quote!(Flag), quote!(::core::option::Option::None))
        } else {
            (
                quote!(ValueFlag),
                quote!(<#ty as #private::PrefixParam<_>>::USAGE_HINT),
            )
        }
    } else {
        let required = !option.optional && option.default.is_none();
        return quote! {
            <#ty as #private::PrefixParam<_>>::usage(
                #private::PrefixArg::new(#name, #private::PrefixArgKind::One)
                    .description(#desc)
                    .required_if(#required),
            )
        };
    };
    let required = !option.optional && option.default.is_none();
    quote! {
        ::std::vec![
            #private::PrefixArg::new(#name, #private::PrefixArgKind::#kind)
                .description(#desc)
                .required_if(#required)
                .hint_if(#hint)
        ]
    }
}

/// A check of the option's `min`, `max`, `min_length` and `max_length`,
/// which Discord enforces only for slash commands.
pub(crate) fn prefix_bounds(option: &OptionParam, private: &TokenStream) -> Option<TokenStream> {
    let bound = |expr: Option<&Expr>, cast: TokenStream| match expr {
        Some(expr) => quote!(::core::option::Option::Some((#expr) as #cast)),
        None => quote!(::core::option::Option::None),
    };
    if option.is_duration() {
        return duration_bounds(option, private);
    }
    if option.min.is_none()
        && option.max.is_none()
        && option.min_length.is_none()
        && option.max_length.is_none()
    {
        return None;
    }
    let OptionParam { binding, name, .. } = option;
    let min = bound(option.min.as_ref(), quote!(f64));
    let max = bound(option.max.as_ref(), quote!(f64));
    let min_length = bound(option.min_length.as_ref(), quote!(usize));
    let max_length = bound(option.max_length.as_ref(), quote!(usize));
    Some(quote! {
        #private::check_bounds(&#binding, #name, #min, #max, #min_length, #max_length)?;
    })
}

/// A check of the `min` and `max` of a `Duration` option, for the slash form
/// as well as the prefix form. The bounds can be written as `mins(5)`.
pub(crate) fn duration_bounds(option: &OptionParam, private: &TokenStream) -> Option<TokenStream> {
    if !option.is_duration() || (option.min.is_none() && option.max.is_none()) {
        return None;
    }
    let bound = |expr: &Option<Expr>| match expr {
        Some(expr) => quote!(::core::option::Option::Some(#expr)),
        None => quote!(::core::option::Option::None),
    };
    let OptionParam { binding, name, .. } = option;
    let (min, max) = (bound(&option.min), bound(&option.max));
    Some(quote! {
        let #binding = {
            #[allow(unused_imports)]
            use #private::{days, hours, mins, ms, secs};
            #private::field_within(#binding, #name, #min, #max)?
        };
    })
}

/// Reports a fractional `min` or `max` literal on an integer parameter:
/// Discord takes whole numbers as an INTEGER option's bounds, and the
/// value would otherwise only be rejected when the command is validated.
fn check_integer_bounds(option: &OptionParam, errors: &mut Errors) {
    const INTEGERS: [&str; 10] = [
        "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize",
    ];
    let is_integer =
        innermost_segment(&option.ty).is_some_and(|name| INTEGERS.contains(&name.as_str()));
    if !is_integer {
        return;
    }
    for bound in [&option.min, &option.max].into_iter().flatten() {
        let fractional = match bound {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Float(float),
                ..
            }) => float
                .base10_parse::<f64>()
                .is_ok_and(|value| value.fract() != 0.0),
            _ => false,
        };
        if fractional {
            errors.at(
                bound.span(),
                "an integer option's `min` and `max` are whole numbers",
            );
        }
    }
}

/// The last path segment of `ty`, looking through `Option<..>`.
pub(crate) fn innermost_segment(ty: &Type) -> Option<String> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident == "Option"
        && let syn::PathArguments::AngleBracketed(arguments) = &last.arguments
        && let Some(syn::GenericArgument::Type(inner)) = arguments.args.first()
    {
        return innermost_segment(inner);
    }
    Some(last.ident.to_string())
}

/// The `T` of an `Option<T>`.
pub(crate) fn option_value(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    match &last.arguments {
        syn::PathArguments::AngleBracketed(arguments) if last.ident == "Option" => {
            match arguments.args.first()? {
                syn::GenericArgument::Type(inner) => Some(inner),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `Option<..>` by its last path segment: the macro cannot resolve types,
/// and this decides only the option order check (the runtime uses the
/// type's own `REQUIRED`).
fn is_option(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|name| name == "Option")
}

fn last_segment(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) => Some(path.path.segments.last()?.ident.to_string()),
        _ => None,
    }
}

pub(crate) fn parse_option_attr(attr: &Attribute, option: &mut OptionParam) -> syn::Result<()> {
    let mut seen = Seen::default();
    attr.parse_nested_meta(|meta| {
        seen.check(&meta)?;
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        match key.as_str() {
            "name" => option.name = meta.value()?.parse::<LitStr>()?.value(),
            "desc" | "description" => option.desc = description(&meta)?.value(),
            "min" => option.min = Some(meta.value()?.parse()?),
            "max" => option.max = Some(meta.value()?.parse()?),
            "min_length" => option.min_length = Some(meta.value()?.parse()?),
            "max_length" => option.max_length = Some(meta.value()?.parse()?),
            "autocomplete" => option.autocomplete = Some(meta.value()?.parse()?),
            "checks" => option.checks = Some(meta.value()?.parse::<syn::LitBool>()?.value),
            "channel_types" => {
                option.channel_types = Some(parse_channel_types(meta.value()?)?);
            }
            "choices" => {
                option.choices = Some(inline_choices::parse(meta.value()?, &option.ty)?);
            }
            "types" => option.file_types = Some(parse_file_types(meta.value()?)?),
            "rest" => option.rest = true,
            "greedy" => option.greedy = true,
            "flag" => option.flag = true,
            "default" => option.default = Some(meta.value()?.parse()?),
            _ => {
                return Err(meta.error(
                    "unknown `#[option]` key; expected name, desc, min, max, min_length, \
                     max_length, choices, channel_types, types, autocomplete, checks, default, \
                     rest, greedy or flag",
                ));
            }
        }
        Ok(())
    })?;
    if [option.rest, option.greedy, option.flag]
        .iter()
        .filter(|set| **set)
        .count()
        > 1
    {
        return Err(syn::Error::new_spanned(
            attr,
            "`rest`, `greedy` and `flag` exclude each other",
        ));
    }
    if option.flag && innermost_segment(&option.ty).is_some_and(|name| name == "bool") {
        if !option.is_bool() || option.default.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "a `flag` without a value is a plain `bool`, `false` unless the text has \
                 `--name`; remove `default` and `Option`",
            ));
        }
        // The slash form is an optional boolean option.
        option.default = Some(syn::parse_quote!(false));
    }
    if option.default.is_some() {
        if is_option(&option.ty) {
            return Err(syn::Error::new_spanned(
                &option.ty,
                "an option with a `default` takes the plain type: write `T`, not `Option<T>`",
            ));
        }
        // With a default the option may be left out.
        option.optional = true;
    }
    if option.choices.is_some()
        && (option.min.is_some()
            || option.max.is_some()
            || option.min_length.is_some()
            || option.max_length.is_some()
            || option.channel_types.is_some()
            || option.file_types.is_some()
            || option.autocomplete.is_some()
            || option.greedy)
    {
        return Err(syn::Error::new_spanned(
            attr,
            "`choices` already are the only values of the option; next to them only `name`, \
             `desc`, `default`, `rest` and `flag` make sense",
        ));
    }
    if option.checks.is_some() && option.autocomplete.is_none() {
        return Err(syn::Error::new_spanned(
            attr,
            "`checks` only applies to an option's completer; add `autocomplete = ..` or remove it",
        ));
    }
    // A typed channel parameter registers its own channel types and turns
    // every other type into an error; types of its own would offer
    // channels it cannot read, or replace the ones it can.
    if option.channel_types.is_some()
        && let Some(name) = innermost_segment(&option.ty)
        && TYPED_CHANNELS.contains(&name.as_str())
    {
        return Err(syn::Error::new_spanned(
            attr,
            format!(
                "`{name}` already limits the channel types; take `ResolvedChannel` or `ChannelId` \
                 with `channel_types = [..]`, or leave `channel_types` out"
            ),
        ));
    }
    Ok(())
}

/// The channel parameter types that limit the channel types themselves.
pub(crate) const TYPED_CHANNELS: [&str; 5] = [
    "TextChannel",
    "VoiceChannel",
    "Thread",
    "ForumChannel",
    "CategoryChannel",
];

/// The first paragraph of the doc comment, lines joined with spaces.
pub(crate) fn doc_description(attrs: &[Attribute]) -> Option<String> {
    let mut lines = Vec::new();
    for attr in attrs {
        if let Meta::NameValue(pair) = &attr.meta
            && pair.path.is_ident("doc")
            && let Expr::Lit(expr) = &pair.value
            && let Lit::Str(text) = &expr.lit
        {
            lines.push(text.value().trim().to_owned());
        }
    }
    let paragraph: Vec<_> = lines
        .iter()
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .map(String::as_str)
        .collect();
    (!paragraph.is_empty()).then(|| paragraph.join(" "))
}

/// The first paragraph of a parameter's doc comment, which is taken off the
/// parameter: Rust allows no documentation there, and the compiler looks
/// only at what the macro leaves.
fn take_doc_description(attrs: &mut Vec<Attribute>) -> Option<String> {
    let description = doc_description(attrs);
    attrs.retain(|attr| !attr.path().is_ident("doc"));
    description
}

/// Discord's slash name rule, applied per character: lowercasing the whole
/// string can turn one capital letter (such as U+0130) into two code points
/// and compare wrongly.
// discord: developers/interactions/application-commands.mdx, "Application
// Command Naming".
pub(crate) fn slash_name_problem(name: &str) -> Option<&'static str> {
    let length = name.chars().count();
    if !(1..=COMMAND_NAME).contains(&length) {
        return Some("names are 1-32 characters");
    }
    // `\p{L}` and `\p{N}` approximated by the Alphabetic and Numeric
    // properties (std has no General_Category), plus the Devanagari and
    // Thai scripts by their ranges. Alphabetic also takes some combining
    // marks, which are no letters: those of the generic combining blocks
    // are left out; the vowel signs inside other scripts' blocks still
    // pass here, and Discord refuses them when the command is registered.
    let combining = |c: char| {
        matches!(c,
            '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}')
    };
    let allowed = |c: char| {
        (c.is_alphanumeric() && !combining(c))
            || matches!(c,
                '-' | '_' | '\u{02BC}'
                | '\u{0900}'..='\u{0950}'
                | '\u{0955}'..='\u{0963}'
                | '\u{0966}'..='\u{097F}'
                | '\u{A8E0}'..='\u{A8FF}'
                | '\u{11B00}'..='\u{11B09}'
                | '\u{0E01}'..='\u{0E3A}'
                | '\u{0E40}'..='\u{0E5B}')
    };
    if !name.chars().all(allowed) {
        return Some("names contain only letters, digits, '-' and '_'");
    }
    // A letter with a lowercase form must be written in it; comparing
    // with that form also catches titlecase letters.
    if !name.chars().all(|c| c.to_lowercase().eq([c])) {
        return Some("names must be lowercase");
    }
    None
}

pub(crate) fn check_slash_name(name: &str, span: Span, errors: &mut Errors) {
    if let Some(problem) = slash_name_problem(name) {
        let instead = allowed_name(name)
            .map(|name| format!("; write `{name}`"))
            .unwrap_or_default();
        errors.at(span, format!("invalid name `{name}`: {problem}{instead}"));
    }
}

/// `name` in lowercase and with `-` for spaces, if Discord takes that.
fn allowed_name(name: &str) -> Option<String> {
    let name = name.to_lowercase();
    let name = name.split_whitespace().collect::<Vec<_>>().join("-");
    slash_name_problem(&name).is_none().then_some(name)
}

/// The keys an attribute has given, to refuse one given twice: the last
/// would silently win.
#[derive(Default)]
pub(crate) struct Seen(Vec<String>);

impl Seen {
    pub(crate) fn check(&mut self, meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
        let Some(key) = meta.path.get_ident().map(ToString::to_string) else {
            return Ok(());
        };
        // These add up, or refuse a second use themselves.
        if [
            "check",
            "cooldown",
            "middleware",
            "aliases",
            "on_error",
            "subcommands",
        ]
        .contains(&key.as_str())
        {
            return Ok(());
        }
        // Two names of one key.
        let known = if key == "description" { "desc" } else { &key };
        if self.0.iter().any(|seen| seen == known) {
            return Err(meta.error(format!("`{key}` is given twice")));
        }
        self.0.push(known.to_owned());
        Ok(())
    }
}

/// The value of a `desc` key, which must say something.
fn description(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<LitStr> {
    let text: LitStr = meta.value()?.parse()?;
    if text.value().trim().is_empty() {
        return Err(syn::Error::new(
            text.span(),
            "a description cannot be empty",
        ));
    }
    Ok(text)
}

pub(crate) fn check_description(desc: &str, span: Span, errors: &mut Errors) {
    let length = desc.chars().count();
    if desc.is_empty() {
        return; // already reported as missing
    }
    if length > COMMAND_DESCRIPTION {
        errors.at(
            span,
            format!(
                "descriptions are at most {COMMAND_DESCRIPTION} characters, this one has {length}"
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_channels_take_no_channel_types() {
        let attr: Attribute = syn::parse_quote!(#[option(channel_types = [text])]);
        for ty in [
            quote!(TextChannel),
            quote!(Option<rda::interaction::resolved::VoiceChannel>),
        ] {
            let mut option = OptionParam::new(
                format_ident!("target"),
                syn::parse2(ty).unwrap(),
                Span::call_site(),
            );
            let error = parse_option_attr(&attr, &mut option).unwrap_err();
            assert!(error.to_string().contains("already limits"), "{error}");
        }
        let mut option = OptionParam::new(
            format_ident!("target"),
            syn::parse_quote!(ResolvedChannel),
            Span::call_site(),
        );
        parse_option_attr(&attr, &mut option).unwrap();
    }

    #[test]
    fn a_handler_without_a_result_is_told_what_to_write() {
        let refused = |output: TokenStream| {
            let sig: syn::Signature = syn::parse_quote!(async fn ping(ctx: Ctx) #output);
            let mut errors = Errors::default();
            check_returns_result(&sig, "a command", &mut errors);
            errors.0.map(|error| error.to_string())
        };
        for nothing in [quote!(), quote!(-> ())] {
            let error = refused(nothing).unwrap();
            assert!(
                error.starts_with("a command must return `Result`"),
                "{error}"
            );
        }
        assert_eq!(refused(quote!(-> Result)), None);
        assert_eq!(refused(quote!(-> Result<(), MyError>)), None);
    }

    #[test]
    fn slash_names_follow_discords_pattern() {
        assert_eq!(slash_name_problem("ban-member"), None);
        assert_eq!(slash_name_problem("über"), None);
        assert_eq!(
            slash_name_problem("\u{01C5}a"),
            Some("names must be lowercase")
        );
        assert_eq!(slash_name_problem("Ban"), Some("names must be lowercase"));
        assert_eq!(slash_name_problem("\u{0928}\u{0947}"), None);
        assert!(slash_name_problem("\u{0E3F}").is_some());
        assert!(slash_name_problem("a b").is_some());
        // U+0345 is Alphabetic, but a combining mark, not a letter.
        assert!(slash_name_problem("a\u{0345}").is_some());
    }

    #[test]
    fn the_option_limit_counts_only_single_options() {
        let command = |extra: TokenStream, count: usize| {
            let params = (0..count).map(|index| {
                let name = format_ident!("o{}", index);
                quote!(#name: String)
            });
            expand(
                quote!(),
                quote! {
                    /// Many options
                    async fn many(ctx: Ctx, #(#params,)* #extra) -> Result {
                        Ok(())
                    }
                },
            )
            .to_string()
        };
        let limit = "at most 25 options";
        let extractors = command(
            quote!(State(db): State<Db>, config: Config, location: Location),
            25,
        );
        assert!(!extractors.contains(limit), "{extractors}");
        let too_many = command(quote!(), 26);
        assert!(too_many.contains(limit), "{too_many}");
    }

    #[test]
    fn fractional_bounds_on_integers_are_reported() {
        let expanded = expand(
            quote!(),
            quote! {
                /// Roll a die
                async fn roll(ctx: Ctx, #[option(min = 1.5, max = 6)] sides: Option<i64>) -> Result {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(expanded.contains("whole numbers"), "{expanded}");
        let fine = expand(
            quote!(),
            quote! {
                /// Scale
                async fn scale(ctx: Ctx, #[option(min = 0.5)] factor: f64) -> Result {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(!fine.contains("compile_error"), "{fine}");
    }

    #[test]
    fn checks_needs_a_completer() {
        let mut option = OptionParam::new(
            format_ident!("region"),
            syn::parse_quote!(String),
            Span::call_site(),
        );
        let attr: Attribute = syn::parse_quote!(#[option(checks = false)]);
        let error = parse_option_attr(&attr, &mut option).unwrap_err();
        assert!(error.to_string().contains("add `autocomplete"), "{error}");

        let attr: Attribute = syn::parse_quote!(#[option(autocomplete = names, checks = false)]);
        parse_option_attr(&attr, &mut option).unwrap();
        assert!(option.unchecked());
    }

    #[test]
    fn a_default_makes_the_plain_type_optional() {
        let attr: Attribute = syn::parse_quote!(#[option(default = 6)]);
        let mut option = OptionParam::new(
            format_ident!("sides"),
            syn::parse_quote!(u8),
            Span::call_site(),
        );
        parse_option_attr(&attr, &mut option).unwrap();
        assert!(option.optional && option.is_single());
        let read_ty = option.read_ty();
        assert_eq!(
            quote!(#read_ty).to_string(),
            quote!(::core::option::Option<u8>).to_string()
        );
        assert!(option.fill_default().is_some());

        let mut option = OptionParam::new(
            format_ident!("sides"),
            syn::parse_quote!(Option<u8>),
            Span::call_site(),
        );
        let error = parse_option_attr(&attr, &mut option).unwrap_err();
        assert!(error.to_string().contains("not `Option<T>`"), "{error}");
    }

    #[test]
    fn slash_names_are_checked_per_character() {
        assert_eq!(slash_name_problem("roll"), None);
        assert_eq!(slash_name_problem("info"), None);
        assert_eq!(slash_name_problem("don\u{02BC}t"), None);
        assert!(slash_name_problem("Über").is_some());
        assert!(slash_name_problem("Roll").is_some());
        assert!(slash_name_problem("two words").is_some());
        assert!(slash_name_problem("").is_some());
        assert!(slash_name_problem(&"a".repeat(33)).is_some());
    }

    #[test]
    fn the_description_is_the_first_doc_paragraph() {
        let function: ItemFn = syn::parse_quote! {
            /// Rolls
            /// a die
            ///
            /// More help.
            async fn roll() {}
        };
        assert_eq!(
            doc_description(&function.attrs).as_deref(),
            Some("Rolls a die")
        );
    }

    #[test]
    fn types_that_are_no_option_come_with_one_that_is() {
        let command = |ty: TokenStream| {
            expand(
                quote!(),
                quote! {
                    /// Repeats a text
                    async fn echo(ctx: Ctx, value: #ty) -> R { Ok(()) }
                },
            )
            .to_string()
        };
        for (ty, message) in [
            (quote!(&str), "write `String` instead of `&str`"),
            (
                quote!(Option<&'static str>),
                "write `String` instead of `&str`",
            ),
            (quote!(&User), "write `User` instead of `&User`"),
            (quote!(f32), "is an `f64`"),
            (quote!(Option<u128>), "is a `u64`"),
            (quote!(char), "max_length = 1"),
            (quote!(Vec<UserId>), "`#[option(greedy)]`"),
        ] {
            let output = command(ty);
            assert!(output.contains(message), "{message}: {output}");
        }
        for ty in [quote!(usize), quote!(Choices), quote!(&'static Config)] {
            let output = command(ty);
            assert!(!output.contains("compile_error"), "{output}");
        }
    }

    #[test]
    fn a_borrowed_context_is_refused() {
        let output = expand(
            quote!(),
            quote! {
                /// Answers
                async fn ping(ctx: &Ctx) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("write `Ctx` instead of `&Ctx`"), "{output}");
    }

    #[test]
    fn a_refused_name_comes_with_an_allowed_one() {
        assert_eq!(allowed_name("Ban"), Some("ban".to_owned()));
        assert_eq!(allowed_name(" Ban  Member"), Some("ban-member".to_owned()));
        assert_eq!(allowed_name("what?"), None);
        assert_eq!(allowed_name(""), None);

        let mut errors = Errors::default();
        check_slash_name("Ban Member", Span::call_site(), &mut errors);
        let error = errors.0.expect("a space is refused").to_string();
        assert!(error.ends_with("; write `ban-member`"), "{error}");

        let mut errors = Errors::default();
        check_slash_name("what?", Span::call_site(), &mut errors);
        let error = errors.0.expect("a question mark is refused").to_string();
        assert!(error.ends_with("'-' and '_'"), "{error}");
    }

    #[test]
    fn a_doc_comment_describes_an_option() {
        let output = expand(
            quote!(),
            quote! {
                /// Bans a member
                async fn ban(
                    /// Where the command was used
                    ctx: Ctx,
                    /// Who to
                    /// ban
                    ///
                    /// Never the owner.
                    user: User,
                    /// The text for the log
                    #[option(desc = "Why")]
                    reason: Option<String>,
                    /// Where bans are kept
                    State(db): State<Db>,
                    days: Option<u8>,
                ) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(!output.contains("compile_error"), "{output}");
        for option in [
            r#"param_options ("user" , "Who to ban")"#,
            r#"param_options ("reason" , "Why")"#,
            r#"param_options ("days" , "days")"#,
        ] {
            assert!(output.contains(option), "{option}: {output}");
        }
        // The compiler refuses a doc comment left on a parameter.
        for text in [
            "Where the command was used",
            "Never the owner",
            "The text for the log",
            "Where bans are kept",
        ] {
            assert!(!output.contains(text), "{text}: {output}");
        }
    }

    #[test]
    fn required_permissions_take_flags_only() {
        let output = expand(
            quote!(user_permissions = admins_only),
            quote! {
                /// Clears messages
                async fn purge(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(
            output.contains("user_permissions = ADMINISTRATOR"),
            "{output}"
        );
        let output = expand(
            quote!(bot_permissions = "BAN_MEMBERS"),
            quote! {
                /// Bans a member
                async fn ban(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("expected permission flags"), "{output}");
        let output = expand(
            quote!(
                bot_permissions = BAN_MEMBERS | KICK_MEMBERS,
                user_permissions = BAN_MEMBERS
            ),
            quote! {
                /// Bans a member
                async fn ban(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("fn permissions"), "{output}");
        assert!(!output.contains("compile_error"), "{output}");
    }

    #[test]
    fn prefix_commands_are_checked() {
        let expand_with = |attr: TokenStream, item: TokenStream| expand(attr, item).to_string();
        let output = expand_with(
            quote!(prefix, aliases = ["r"], guild_only),
            quote! {
                /// Rolls a die
                async fn roll(ctx: Ctx, #[option(min = 2)] sides: i64) -> R { Ok(()) }
            },
        );
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains("fn call_prefix"), "{output}");
        assert!(output.contains("check_bounds"), "{output}");
        assert!(output.contains("guild_only ()"), "{output}");
        let dm_only = expand_with(
            quote!(prefix, contexts = [bot_dm]),
            quote! {
                /// Shows your notes
                async fn notes(ctx: Ctx) -> R { Ok(()) }
            },
        );
        assert!(dm_only.contains("dm_only ()"), "{dm_only}");
        assert!(!dm_only.contains("guild_only ()"), "{dm_only}");
        // A private channel is not the DM with the bot.
        let private = expand_with(
            quote!(prefix, contexts = [guild, private_channel]),
            quote! {
                /// Shows your notes
                async fn notes(ctx: Ctx) -> R { Ok(()) }
            },
        );
        assert!(private.contains("guild_only ()"), "{private}");
        let typing = expand_with(
            quote!(prefix, typing),
            quote! {
                /// Builds a report
                async fn report(ctx: Ctx) -> R { Ok(()) }
            },
        );
        assert!(typing.contains("typing_guard"), "{typing}");
        let failures = [
            (quote!(aliases = ["r"]), "add `prefix` too"),
            (quote!(prefix, aliases = ["two words"]), "one word"),
            (quote!(prefix, user_menu = "Roll"), "only slash commands"),
            (
                quote!(user_menu = "Roll", name = "roll"),
                "`name` has no use here",
            ),
            (
                quote!(message_menu = "Roll", desc = "Rolls"),
                "`desc` has no use here",
            ),
            (quote!(typing), "add `prefix`"),
            (quote!(rerun_on_edit = false), "add `prefix` too"),
            (quote!(desc = " "), "cannot be empty"),
            (quote!(name = "a", name = "b"), "`name` is given twice"),
            (
                quote!(default_permissions = admins_only | BAN_MEMBERS),
                "stands alone",
            ),
        ];
        for (attr, message) in failures {
            let output = expand_with(
                attr,
                quote! {
                    /// Rolls a die
                    async fn roll(ctx: Ctx) -> R { Ok(()) }
                },
            );
            assert!(output.contains(message), "{output}");
        }
        let output = expand_with(
            quote!(prefix),
            quote! {
                /// Rolls a die
                async fn roll(interaction: IncomingInteraction) -> R { Ok(()) }
            },
        );
        assert!(output.contains("takes `Ctx`"), "{output}");
        let output = expand_with(
            quote!(prefix),
            quote! {
                /// Repeats a text
                async fn echo(ctx: Ctx, #[option(rest)] text: String, times: i64) -> R { Ok(()) }
            },
        );
        assert!(output.contains("must be the last option"), "{output}");
        let tag = |attr: TokenStream, params: TokenStream| {
            expand_with(
                attr,
                quote! {
                    /// Tags users
                    async fn tag(ctx: Ctx, #params) -> R { Ok(()) }
                },
            )
        };
        let output = tag(
            quote!(prefix_only),
            quote!(#[option(greedy)] users: Vec<UserId>, #[option(flag)] silent: bool),
        );
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains("prefix_greedy"), "{output}");
        assert!(output.contains("prefix_flags"), "{output}");
        assert!(output.contains("PrefixArgKind :: Greedy"), "{output}");
        assert!(output.contains("PrefixArgKind :: Flag"), "{output}");
        assert!(
            output.contains("PrefixGreedy < _ >> :: USAGE_HINT"),
            "{output}"
        );
        let output = tag(
            quote!(prefix),
            quote!(#[option(flag)] id: u64, #[option(flag)] days: Option<u8>),
        );
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains("PrefixArgKind :: ValueFlag"), "{output}");
        assert!(
            output.contains("prefix_flag_value :: < u8 , _ >"),
            "{output}"
        );
        assert!(output.contains("prefix_required_flag (\"id\""), "{output}");
        let failures = [
            (
                quote!(prefix),
                quote!(#[option(greedy)] users: Vec<UserId>),
                "`prefix_only`",
            ),
            (
                quote!(prefix_only),
                quote!(#[option(greedy)] user: UserId),
                "is a `Vec<T>`",
            ),
            (
                quote!(),
                quote!(#[option(flag)] silent: bool),
                "`flag` is for prefix",
            ),
            (
                quote!(prefix),
                quote!(#[option(flag)] silent: Option<bool>),
                "plain `bool`",
            ),
            (
                quote!(prefix),
                quote!(#[option(flag, default = true)] silent: bool),
                "plain `bool`",
            ),
            (
                quote!(prefix),
                quote!(#[option(flag, rest)] silent: bool),
                "exclude each other",
            ),
        ];
        for (attr, params, message) in failures {
            let output = tag(attr, params);
            assert!(output.contains(message), "{message}: {output}");
        }
    }

    #[test]
    fn install_and_defer_reach_the_definition_and_the_settings() {
        let expand = |attr| {
            expand(
                attr,
                quote! {
                    /// Shows the weather
                    async fn weather(ctx: Ctx) -> R { Ok(()) }
                },
            )
            .to_string()
        };
        let output = expand(quote!(install = [guild, user], defer = auto));
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains(". integration_types (["), "{output}");
        assert!(
            output.contains("ApplicationIntegrationType :: GuildInstall ,"),
            "{output}"
        );
        assert!(
            output.contains("ApplicationIntegrationType :: UserInstall])"),
            "{output}"
        );
        assert!(output.contains("Defer :: Auto)"), "{output}");

        let plain = expand(quote!());
        assert!(!plain.contains("integration_types"), "{plain}");
        assert!(!plain.contains("Defer ::"), "{plain}");

        for (attr, message) in [
            (quote!(install = [server]), "expected one of: guild, user"),
            (quote!(defer = later), "`defer = auto`"),
        ] {
            let output = expand(attr);
            assert!(output.contains(message), "{output}");
        }
    }

    #[test]
    fn on_error_and_middleware_fill_the_scope() {
        let output = expand(
            quote!(on_error = explain, middleware = audit, middleware = timing),
            quote! {
                /// Searches the archive
                async fn search(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("fn scope"), "{output}");
        assert!(output.contains(". on_error (explain)"), "{output}");
        assert!(output.contains("command_middleware (audit)"), "{output}");
        assert!(output.contains("command_middleware (timing)"), "{output}");
        let output = expand(
            quote!(on_error = explain, on_error = report),
            quote! {
                /// Searches the archive
                async fn search(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("`on_error` is given twice"), "{output}");
        let plain = expand(
            quote!(),
            quote! {
                /// Searches the archive
                async fn search(interaction: I) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(!plain.contains("fn scope"), "{plain}");
    }

    #[test]
    fn the_category_key_overrides_category() {
        let item = || {
            quote!(
                /** Bans someone */
                async fn ban(ctx: Ctx) -> Result {
                    Ok(())
                }
            )
        };
        let output = expand(quote!(category = "Moderation"), item()).to_string();
        assert!(output.contains("fn category"), "{output}");
        let plain = expand(quote!(), item()).to_string();
        assert!(!plain.contains("fn category"), "{plain}");
        let empty = expand(quote!(category = " "), item()).to_string();
        assert!(empty.contains("a category cannot be empty"), "{empty}");
    }

    #[test]
    fn the_hidden_key_overrides_is_hidden() {
        let item = || {
            quote! {
                /// Restarts the bot
                async fn restart(interaction: I) -> R { Ok(()) }
            }
        };
        let output = expand(quote!(hidden, owners_only), item()).to_string();
        assert!(output.contains("fn is_hidden"), "{output}");
        assert!(!output.contains("compile_error"), "{output}");
        let plain = expand(quote!(owners_only), item()).to_string();
        assert!(!plain.contains("fn is_hidden"), "{plain}");
    }

    #[test]
    fn the_order_is_checked_for_every_option_type() {
        for ty in ["Duration", "Timestamp", "Color", "AnyEmoji", "InviteCode"] {
            let ty = syn::Ident::new(ty, proc_macro2::Span::call_site());
            let output = expand(
                quote!(),
                quote! {
                    /// Waits
                    async fn wait(
                        ctx: Ctx,
                        #[option(desc = "Why")] why: Option<String>,
                        #[option(desc = "What")] what: #ty,
                    ) -> R { Ok(()) }
                },
            )
            .to_string();
            assert!(
                output.contains("required options must come before"),
                "{output}"
            );
        }
    }

    #[test]
    fn a_prefix_only_command_has_its_options_in_any_order() {
        let warn = |attr: TokenStream| {
            expand(
                attr,
                quote! {
                    /// Warns a member, or the author of the message replied to
                    async fn warn(
                        ctx: Ctx,
                        user: Option<UserId>,
                        #[option(rest)] reason: String,
                    ) -> R { Ok(()) }
                },
            )
            .to_string()
        };
        let output = warn(quote!(prefix_only));
        assert!(!output.contains("compile_error"), "{output}");
        // This one has a slash form too.
        let output = warn(quote!(prefix));
        assert!(
            output.contains("required options must come before"),
            "{output}"
        );
    }

    #[test]
    fn an_option_attribute_on_a_pattern_says_what_is_wrong() {
        let output = expand(
            quote!(),
            quote! {
                /// Counts
                async fn count(ctx: Ctx, #[option(desc = "Store")] State(db): State<Db>) -> R {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(
            output.contains("a parameter with a pattern is not one"),
            "{output}"
        );
        assert!(!output.contains("# [option"), "{output}");
    }

    #[test]
    fn errors_are_reported_together() {
        let output = expand(
            quote!(),
            quote! {
                async fn Bad(interaction: I, a: Option<i64>, b: i64) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(output.contains("must be lowercase"), "{output}");
        assert!(output.contains("needs a description"), "{output}");
        assert!(
            output.contains("required options must come before"),
            "{output}"
        );
    }

    #[test]
    fn channel_types_take_known_names() {
        let output = expand(
            quote!(),
            quote! {
                /// Moves a talk
                async fn moves(
                    interaction: I,
                    #[option(channel_types = [text, stage_voice])] to: C,
                ) -> R { Ok(()) }
            },
        )
        .to_string();
        assert!(
            output.contains("ChannelType :: GuildText ,")
                && output.contains("ChannelType :: GuildStageVoice])"),
            "{output}"
        );
        let output = expand(
            quote!(),
            quote! {
                /// Moves a talk
                async fn moves(interaction: I, #[option(channel_types = [stage])] to: C) -> R {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(
            output.contains("ChannelType :: GuildStageVoice])"),
            "{output}"
        );
        let output = expand(
            quote!(),
            quote! {
                /// Moves a talk
                async fn moves(interaction: I, #[option(channel_types = [txt])] to: C) -> R {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(output.contains("unknown channel type"), "{output}");
    }

    #[test]
    fn file_types_are_groups_or_extensions() {
        let output = expand(
            quote!(),
            quote! {
                /// Shares a file
                async fn share(interaction: I, #[option(types = ["image", ".ZIP"])] file: A) -> R {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(
            output.contains(r#"file_types (["image" , ".zip"])"#),
            "{output}"
        );
        assert!(output.contains("check_file_types"), "{output}");
        let output = expand(
            quote!(),
            quote! {
                /// Shares a file
                async fn share(interaction: I, #[option(types = ["image/png"])] file: A) -> R {
                    Ok(())
                }
            },
        )
        .to_string();
        assert!(output.contains("MIME types are not supported"), "{output}");
    }
}
