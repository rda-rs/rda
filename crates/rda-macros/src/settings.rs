//! Keys only a top-level command has: where it can be used and who sees
//! it. Shared by `#[command]` and `#[group]` (on a group they apply to
//! every subcommand, as Discord applies them to the whole command).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::meta::ParseNestedMeta;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned as _;
use syn::{Expr, Ident, LitBool, LitStr, Token};

use crate::command::Errors;

/// The parsed top-level keys.
#[derive(Default)]
pub(crate) struct TopLevel {
    guild_only: bool,
    nsfw: bool,
    permissions: Option<Expr>,
    contexts: Option<Vec<Ident>>,
    install: Option<Vec<Ident>>,
    /// `check = path` (repeatable): `async fn(Ctx) -> Result`s that must
    /// all pass before the handler runs.
    pub(crate) checks: Vec<Check>,
    /// `defer = off | auto | ephemeral`.
    defer: Option<Ident>,
    /// `ephemeral`: answers are seen only by the user.
    ephemeral: bool,
    /// `cooldown = per_user(secs(5))` (repeatable): `Cooldown` constructor
    /// calls; a use must pass all of them.
    cooldowns: Vec<Expr>,
    /// `concurrency = per_guild(1)`: a `Concurrency` constructor call.
    concurrency: Option<Expr>,
    /// `user_permissions = MANAGE_MESSAGES`: what the invoking user needs.
    user_permissions: Option<Expr>,
    /// `bot_permissions = BAN_MEMBERS`: what the bot needs.
    bot_permissions: Option<Expr>,
    /// `permissions = BAN_MEMBERS`: the default member permissions, the
    /// user's and the bot's requirement at once; each separate key wins
    /// over it.
    shorthand: Option<Expr>,
    /// `owners_only`: only the application's owners may use it.
    owners_only: bool,
    /// `hidden`: left out of help listings.
    pub(crate) hidden: bool,
    /// `category = "..."`: the heading in help listings.
    category: Option<LitStr>,
    /// `help = "..."`: what help listings say about it in more words.
    help: Option<LitStr>,
    /// `requires_sku = expr`: a `SkuId` the user must be entitled to.
    requires_sku: Option<Expr>,
    /// `on_error = path`: an `async fn(ErrorCtx) -> Result` that gets the
    /// command's (or every subcommand's) errors first.
    on_error: Option<syn::Path>,
    /// `middleware = path` (repeatable): `async fn(Ctx, Next) -> Result`s
    /// that run around the command's (or every subcommand's) uses.
    middleware: Vec<syn::Path>,
    /// `rerun_on_edit`: an edit of the message runs the prefix command again;
    /// `rerun_on_edit = false` for a subcommand of a group that has the key.
    pub(crate) rerun_on_edit: Option<LitBool>,
}

/// The keys [`TopLevel::parse`] accepts, for error messages.
pub(crate) const KEYS: &str = "guild_only, nsfw, permissions, default_permissions, user_permissions, bot_permissions, owners_only, requires_sku, contexts, \
     install, check, cooldown, concurrency, defer, ephemeral, hidden, category, help, on_error, middleware, rerun_on_edit";

// discord: developers/interactions/application-commands.mdx, "Interaction
// Context Types" (GUILD 0, BOT_DM 1, PRIVATE_CHANNEL 2) and resources/
// application.mdx, "Application Integration Types" (GUILD_INSTALL 0,
// USER_INSTALL 1).
const CONTEXTS: [(&str, &str); 3] = [
    ("guild", "Guild"),
    ("bot_dm", "BotDm"),
    ("private_channel", "PrivateChannel"),
];
const INSTALLS: [(&str, &str); 2] = [("guild", "GuildInstall"), ("user", "UserInstall")];

fn list(meta: &ParseNestedMeta<'_>, allowed: &[(&str, &str)]) -> syn::Result<Vec<Ident>> {
    let content;
    let value = meta.value()?;
    syn::bracketed!(content in value);
    let names = Punctuated::<Ident, Token![,]>::parse_terminated(&content)?;
    let expected: Vec<_> = allowed.iter().map(|(name, _)| *name).collect();
    names
        .iter()
        .map(|name| {
            allowed
                .iter()
                .find(|(key, _)| name == key)
                .map(|(_, variant)| format_ident!("{}", variant, span = name.span()))
                .ok_or_else(|| {
                    syn::Error::new(
                        name.span(),
                        format!("expected one of: {}", expected.join(", ")),
                    )
                })
        })
        .collect()
}

/// `BAN_MEMBERS | KICK_MEMBERS` with the flags resolved on `Permissions`.
fn permissions(expr: &Expr, private: &TokenStream) -> syn::Result<TokenStream> {
    match expr {
        Expr::Path(path) if path.path.get_ident().is_some() => {
            let flag = path
                .path
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            if flag == "admins_only" {
                return Ok(quote!(#private::Permissions::empty()));
            }
            Ok(quote!(#private::Permissions::#path))
        }
        // `admins_only` is an empty set, so other flags would replace it.
        Expr::Binary(_) if mentions_admins_only(expr) => Err(syn::Error::new_spanned(
            expr,
            "`admins_only` stands alone; it cannot be combined with permission flags",
        )),
        Expr::Binary(binary) if matches!(binary.op, syn::BinOp::BitOr(_)) => {
            let (left, right) = (
                permissions(&binary.left, private)?,
                permissions(&binary.right, private)?,
            );
            Ok(quote!(#left | #right))
        }
        _ => Err(syn::Error::new_spanned(
            expr,
            "expected permission flags such as `BAN_MEMBERS | KICK_MEMBERS`, or `admins_only`",
        )),
    }
}

/// A `user_permissions` / `bot_permissions` value: flags only, since an
/// empty requirement (`admins_only`) means nothing at run time.
fn required(meta: &ParseNestedMeta<'_>, key: &str) -> syn::Result<Expr> {
    let expr: Expr = meta.value()?.parse()?;
    if mentions_admins_only(&expr) {
        return Err(syn::Error::new_spanned(
            expr,
            format!(
                "`admins_only` is for `default_permissions`; write `{key} = ADMINISTRATOR` \
                 to require administrators"
            ),
        ));
    }
    permissions(&expr, &TokenStream::new())?;
    Ok(expr)
}

/// The keys [`TopLevel::parse_routed`] accepts, for error messages.
pub(crate) const ROUTED_KEYS: &str = "guild_only, permissions, user_permissions, bot_permissions, \
     owners_only, requires_sku, check, cooldown, concurrency, ephemeral, on_error, middleware";

fn mentions_admins_only(expr: &Expr) -> bool {
    match expr {
        Expr::Path(path) => path.path.is_ident("admins_only"),
        Expr::Binary(binary) => {
            mentions_admins_only(&binary.left) || mentions_admins_only(&binary.right)
        }
        _ => false,
    }
}

impl TopLevel {
    /// The `default_permissions` value, or the `permissions` shorthand's.
    fn default_permissions(&self) -> Option<&Expr> {
        self.permissions.as_ref().or(self.shorthand.as_ref())
    }

    /// The `user_permissions` value, or the `permissions` shorthand's.
    fn user_permissions(&self) -> Option<&Expr> {
        self.user_permissions.as_ref().or(self.shorthand.as_ref())
    }

    /// The `bot_permissions` value, or the `permissions` shorthand's.
    fn bot_permissions(&self) -> Option<&Expr> {
        self.bot_permissions.as_ref().or(self.shorthand.as_ref())
    }

    /// Parses `key` if it is a top-level key; `false` if it is not one.
    pub(crate) fn parse(&mut self, key: &str, meta: &ParseNestedMeta<'_>) -> syn::Result<bool> {
        match key {
            "guild_only" => self.guild_only = true,
            "nsfw" => self.nsfw = true,
            "default_permissions" => {
                let expr: Expr = meta.value()?.parse()?;
                // Checked now, resolved against the `crate` path later.
                permissions(&expr, &TokenStream::new())?;
                self.permissions = Some(expr);
            }
            "user_permissions" => self.user_permissions = Some(required(meta, key)?),
            "permissions" => self.shorthand = Some(required(meta, key)?),
            "owners_only" => self.owners_only = true,
            "requires_sku" => self.requires_sku = Some(meta.value()?.parse()?),
            "bot_permissions" => self.bot_permissions = Some(required(meta, key)?),
            "contexts" => self.contexts = Some(list(meta, &CONTEXTS)?),
            "install" => self.install = Some(list(meta, &INSTALLS)?),
            "check" => self.checks.push(Check::parse(&meta.value()?.parse()?)?),
            "defer" => {
                let mode: Ident = meta.value()?.parse()?;
                if !["off", "auto", "ephemeral"].contains(&mode.to_string().as_str()) {
                    return Err(syn::Error::new(
                        mode.span(),
                        "expected `defer = off`, `defer = auto` or `defer = ephemeral`",
                    ));
                }
                self.defer = Some(mode);
            }
            "ephemeral" => self.ephemeral = true,
            "hidden" => self.hidden = true,
            "category" => {
                let text: LitStr = meta.value()?.parse()?;
                if text.value().trim().is_empty() {
                    return Err(syn::Error::new(text.span(), "a category cannot be empty"));
                }
                self.category = Some(text);
            }
            "help" => {
                let text: LitStr = meta.value()?.parse()?;
                if text.value().trim().is_empty() {
                    return Err(syn::Error::new(text.span(), "a help text cannot be empty"));
                }
                self.help = Some(text);
            }
            "on_error" => {
                if self.on_error.is_some() {
                    return Err(meta.error("`on_error` is given twice; there is one error handler"));
                }
                self.on_error = Some(meta.value()?.parse()?);
            }
            "middleware" => self.middleware.push(meta.value()?.parse()?),
            "rerun_on_edit" => {
                self.rerun_on_edit = Some(if meta.input.peek(Token![=]) {
                    meta.value()?.parse()?
                } else {
                    LitBool::new(true, meta.path.span())
                });
            }
            "cooldown" => {
                let expr: Expr = meta.value()?.parse()?;
                if !starts_with_call(&expr) {
                    return Err(syn::Error::new_spanned(
                        expr,
                        "expected a cooldown such as `per_user(secs(5))`, `per_guild(mins(1)).uses(3)` \
                         or `global(secs(10))`",
                    ));
                }
                self.cooldowns.push(expr);
            }
            "concurrency" => {
                let expr: Expr = meta.value()?.parse()?;
                if !starts_with_call(&expr) {
                    return Err(syn::Error::new_spanned(
                        expr,
                        "expected a limit such as `per_guild(1)`, `per_user(2)` or \
                         `global(3).queue()`",
                    ));
                }
                self.concurrency = Some(expr);
            }
            _ => return Ok(false),
        }
        if self.guild_only && self.contexts.is_some() {
            return Err(meta.error("use either `guild_only` or `contexts`, not both"));
        }
        Ok(true)
    }

    /// Parses `key` if it is one of the keys a component or modal handler
    /// shares with commands: those that say who may use it and how often,
    /// who sees its answers, and what runs around it.
    pub(crate) fn parse_routed(
        &mut self,
        key: &str,
        meta: &ParseNestedMeta<'_>,
    ) -> syn::Result<bool> {
        if !ROUTED_KEYS.split(',').any(|known| known.trim() == key) {
            return Ok(false);
        }
        self.parse(key, meta)
    }

    /// For a component or modal handler: the statement that refuses
    /// `interaction` for a missing permission, which the router does for
    /// commands.
    pub(crate) fn check_permissions(&self, private: &TokenStream) -> Option<TokenStream> {
        self.required_permissions(private)
            .map(|required| quote!(#required.check(&interaction)?;))
    }

    /// For a component or modal handler: the statement that refuses a use
    /// outside a server, which Discord does for commands.
    pub(crate) fn check_guild(&self) -> Option<TokenStream> {
        self.guild_only.then(|| quote!(__ctx.guild_id()?;))
    }

    /// Whether a key that changes the registered definition and that
    /// Discord applies only to a whole command is set: `guild_only`,
    /// `nsfw`, `default_permissions`, `contexts` or `install`. A
    /// subcommand cannot have them.
    pub(crate) fn has_spec_settings(&self) -> bool {
        self.guild_only
            || self.nsfw
            || self.default_permissions().is_some()
            || self.contexts.is_some()
            || self.install.is_some()
    }

    /// The hidden associated constant `#[group]` reads to reject a listed
    /// subcommand with [`has_spec_settings`](Self::has_spec_settings), for
    /// the inherent `impl` of the command's struct.
    pub(crate) fn spec_settings_const(&self) -> TokenStream {
        let value = self.has_spec_settings();
        quote! {
            #[doc(hidden)]
            #[allow(dead_code)]
            pub const __RDA_TOP_LEVEL_SETTINGS: bool = #value;
        }
    }

    /// Whether anything runs before the handler: checks or a cooldown.
    pub(crate) fn has_guards(&self) -> bool {
        !self.checks.is_empty() || !self.cooldowns.is_empty() || self.concurrency.is_some()
    }

    /// For an autocomplete request: statements answering with no
    /// suggestions and returning when one of the `check` functions on
    /// `__ctx` fails, or `None` without checks. Cooldowns and concurrency
    /// limits do not apply to autocomplete.
    pub(crate) fn autocomplete_checks(&self, private: &TokenStream) -> Option<TokenStream> {
        if self.checks.is_empty() {
            return None;
        }
        let checks = self.checks.iter().map(|check| check.tokens(private));
        Some(quote! {
            let __checks: #private::Result = async {
                #( #checks?; )*
                ::core::result::Result::Ok(())
            }
            .await;
            if let ::core::result::Result::Err(error) = __checks {
                #private::withhold_suggestions(#private::require_interaction(&__ctx)?, error).await?;
                return ::core::result::Result::Ok(());
            }
        })
    }

    /// Statements running the checks on `__ctx`, stopping at the first
    /// failure, then the [limits](Self::limits). Used inside an `impl` of the
    /// command, where `Self` names it.
    pub(crate) fn run_checks(&self, private: &TokenStream) -> TokenStream {
        self.checks_around(private, &TokenStream::new(), &[])
    }

    /// Like [`run_checks`](Self::run_checks), with `reads`, which define
    /// `bindings`, between the checks and the limits: a use whose arguments
    /// cannot be read costs nothing.
    pub(crate) fn checks_around(
        &self,
        private: &TokenStream,
        reads: &TokenStream,
        bindings: &[&syn::Ident],
    ) -> TokenStream {
        let checks = self.checks.iter().map(|check| check.tokens(private));
        let checks = quote!(#( #checks?; )*);
        if self.cooldowns.is_empty() && self.concurrency.is_none() {
            return quote!(#checks #reads);
        }
        let limits = self.limits(private);
        if bindings.is_empty() {
            return quote!(#checks #reads #limits);
        }
        // The arguments get their names after the limits, whose expressions
        // could mean something else by one of them.
        quote! {
            #checks
            let __arguments = {
                #reads
                (#(#bindings,)*)
            };
            #limits
            let (#(#bindings,)*) = __arguments;
        }
    }

    /// Statements that take a slot of the concurrency limit, then record a
    /// use against the cooldowns: a use refused because others are running
    /// costs nothing.
    fn limits(&self, private: &TokenStream) -> TokenStream {
        let exprs = &self.cooldowns;
        let cooldowns = (!exprs.is_empty()).then(|| {
            quote! {
                #private::command_cooldowns(
                    &__ctx,
                    ::core::any::TypeId::of::<Self>(),
                    ::core::any::type_name::<Self>(),
                    || {
                    #[allow(unused_imports)]
                    use #private::{days, hours, mins, ms, secs};
                    ::std::vec![#( #private::Cooldown::#exprs ),*]
                })
                .await?;
            }
        });
        let concurrency = self.concurrency.as_ref().map(|expr| {
            quote! {
                let __concurrency_permit = #private::command_concurrency(
                    &__ctx,
                    ::core::any::TypeId::of::<Self>(),
                    || #private::Concurrency::#expr,
                )
                .await?;
            }
        });
        quote!(#concurrency #cooldowns)
    }

    /// An expression for the concurrency permit `run_checks` took (`()`
    /// without a limit), for code that must keep it beyond a block.
    pub(crate) fn held_permit(&self) -> TokenStream {
        if self.concurrency.is_some() {
            quote!(__concurrency_permit)
        } else {
            quote!(())
        }
    }

    /// An expression for the `ResponseSettings` set by `defer` and
    /// `ephemeral`.
    pub(crate) fn response_settings(&self, private: &TokenStream) -> TokenStream {
        let mut tokens = quote!(#private::ResponseSettings::new());
        if let Some(mode) = &self.defer {
            let variant = match mode.to_string().as_str() {
                "off" => quote!(Off),
                "auto" => quote!(Auto),
                _ => quote!(Ephemeral),
            };
            tokens.extend(quote!(.defer(#private::Defer::#variant)));
        }
        if self.ephemeral {
            tokens.extend(quote!(.ephemeral(true)));
        }
        tokens
    }

    /// An expression for the `RequiredPermissions` set by
    /// `user_permissions` and `bot_permissions`, or `None` when neither is
    /// set (the trait's default then applies).
    pub(crate) fn required_permissions(&self, private: &TokenStream) -> Option<TokenStream> {
        if self.user_permissions().is_none()
            && self.bot_permissions().is_none()
            && !self.owners_only
            && self.requires_sku.is_none()
        {
            return None;
        }
        let mut tokens = quote!(#private::RequiredPermissions::new());
        if let Some(expr) = self.user_permissions() {
            let flags = permissions(expr, private).unwrap_or_default();
            tokens.extend(quote!(.user(#flags)));
        }
        if let Some(expr) = self.bot_permissions() {
            let flags = permissions(expr, private).unwrap_or_default();
            tokens.extend(quote!(.bot(#flags)));
        }
        if self.owners_only {
            tokens.extend(quote!(.owners_only()));
        }
        if let Some(sku) = &self.requires_sku {
            tokens.extend(quote!(.requires_sku(#sku)));
        }
        Some(tokens)
    }

    /// A `fn is_hidden` for the `Command` impl when `hidden` is set;
    /// `None` otherwise (the trait's default, not hidden, then applies).
    pub(crate) fn is_hidden(&self) -> Option<TokenStream> {
        self.hidden.then(|| {
            quote! {
                fn is_hidden(&self) -> bool {
                    true
                }
            }
        })
    }

    /// A `fn category` for the `Command` impl when `category` is set.
    pub(crate) fn category(&self) -> Option<TokenStream> {
        self.category.as_ref().map(|category| {
            quote! {
                fn category(&self) -> ::core::option::Option<::std::string::String> {
                    ::core::option::Option::Some(::std::string::String::from(#category))
                }
            }
        })
    }

    /// A `fn help` for the `Command` impl when `help` is set.
    pub(crate) fn help(&self) -> Option<TokenStream> {
        self.help.as_ref().map(|help| {
            quote! {
                fn help(&self) -> ::core::option::Option<::std::string::String> {
                    ::core::option::Option::Some(::std::string::String::from(#help))
                }
            }
        })
    }

    /// A `fn scope` for the `Command` impl, built from `on_error` and
    /// `middleware`; `None` when neither is set (the trait's default, an
    /// empty scope, then applies).
    pub(crate) fn scope(&self, private: &TokenStream) -> Option<TokenStream> {
        self.scope_of(private, &format_ident!("command_middleware"))
    }

    /// [`scope`](Self::scope) of a handler whose middleware functions the
    /// private item `adapter` turns into middleware.
    pub(crate) fn scope_of(&self, private: &TokenStream, adapter: &Ident) -> Option<TokenStream> {
        if self.on_error.is_none() && self.middleware.is_empty() {
            return None;
        }
        let on_error = self
            .on_error
            .as_ref()
            .map(|handler| quote!(.on_error(#handler)));
        let middleware = &self.middleware;
        Some(quote! {
            fn scope(&self) -> #private::Scope {
                #private::Scope::new()
                    #on_error
                    #( .middleware(#private::#adapter(#middleware)) )*
            }
        })
    }

    /// Whether answers are ephemeral by default.
    pub(crate) fn is_ephemeral(&self) -> bool {
        self.ephemeral
    }

    /// The builder calls that apply the keys to a `CommandSpec`.
    pub(crate) fn tokens(&self, private: &TokenStream) -> TokenStream {
        let mut tokens = TokenStream::new();
        if self.guild_only {
            tokens.extend(quote!(.contexts([#private::InteractionContextType::Guild])));
        }
        if let Some(contexts) = &self.contexts {
            tokens.extend(quote!(.contexts([#(#private::InteractionContextType::#contexts),*])));
        }
        if let Some(install) = &self.install {
            tokens.extend(
                quote!(.integration_types([#(#private::ApplicationIntegrationType::#install),*])),
            );
        }
        if let Some(expr) = self.default_permissions() {
            let flags = permissions(expr, private).unwrap_or_default();
            tokens.extend(quote!(.default_member_permissions(#flags)));
        }
        if self.nsfw {
            tokens.extend(quote!(.nsfw()));
        }
        tokens
    }
}

impl TopLevel {
    /// The `PrefixSpec` builder calls for the rules the framework enforces
    /// for prefix uses: the contexts (a message in a server is the `Guild`
    /// context, one in a DM with the bot the `BotDm` context), the age
    /// restriction and the default permissions.
    pub(crate) fn prefix_rules(&self, private: &TokenStream) -> TokenStream {
        let mut tokens = TokenStream::new();
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Context Types": GUILD is a server, BOT_DM the DM
        // with the app's bot user, PRIVATE_CHANNEL group DMs and DMs other
        // than the bot's, which a bot never receives messages from.
        let allows = |wanted: &str| {
            self.contexts
                .as_ref()
                .is_none_or(|contexts| contexts.iter().any(|context| context == wanted))
        };
        if self.guild_only || !allows("BotDm") {
            tokens.extend(quote!(.guild_only()));
        }
        if !allows("Guild") {
            tokens.extend(quote!(.dm_only()));
        }
        if self.nsfw {
            tokens.extend(quote!(.nsfw()));
        }
        if let Some(expr) = self.default_permissions() {
            let flags = permissions(expr, private).unwrap_or_default();
            tokens.extend(quote!(.default_permissions(#flags)));
        }
        if let Some(on) = &self.rerun_on_edit {
            tokens.extend(quote!(.rerun_on_edit(#on)));
        }
        tokens
    }

    /// Reports a `rerun_on_edit` key without `prefix`: only a message can
    /// be edited.
    pub(crate) fn check_without_prefix(&self, errors: &mut Errors) {
        if let Some(on) = &self.rerun_on_edit {
            errors.at(
                on.span(),
                "`rerun_on_edit` is about edited messages, which only prefix uses have; \
                 add `prefix` too",
            );
        }
    }
}

/// Whether `expr` is a call like `per_user(..)`, possibly followed by
/// method calls: the macro puts `Cooldown::` in front of it.
fn starts_with_call(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => {
            matches!(&*call.func, Expr::Path(path) if path.path.get_ident().is_some())
        }
        Expr::MethodCall(call) => starts_with_call(&call.receiver),
        _ => false,
    }
}

/// A `check = ..` value: a check function, or `all(..)` / `any(..)` of
/// checks.
pub(crate) enum Check {
    /// `path`: an `async fn(Ctx) -> Result`.
    Function(syn::Path),
    /// `all(a, b, ..)`: every check must pass; the first rejection counts.
    All(Vec<Check>),
    /// `any(a, b, ..)`: one check must pass; if none does, the last
    /// rejection counts (write the most helpful check last).
    Any(Vec<Check>),
    /// `requires_role(role)` or `any_role(a, b, ..)`: the member needs one
    /// of the roles, `RoleId` expressions.
    Roles(Vec<Expr>),
}

impl Check {
    fn parse(expr: &Expr) -> syn::Result<Self> {
        match expr {
            Expr::Path(path) => Ok(Self::Function(path.path.clone())),
            Expr::Call(call) => {
                let Expr::Path(function) = &*call.func else {
                    return Err(syn::Error::new_spanned(&call.func, CHECK_SHAPE));
                };
                if function.path.is_ident("requires_role") {
                    if call.args.len() != 1 {
                        return Err(syn::Error::new_spanned(
                            call,
                            "`requires_role` takes one role; use `any_role(a, b, ..)` for \
                             several",
                        ));
                    }
                    return Ok(Self::Roles(call.args.iter().cloned().collect()));
                }
                if function.path.is_ident("any_role") {
                    if call.args.is_empty() {
                        return Err(syn::Error::new_spanned(call, "list at least one role"));
                    }
                    return Ok(Self::Roles(call.args.iter().cloned().collect()));
                }
                let children = call
                    .args
                    .iter()
                    .map(Self::parse)
                    .collect::<syn::Result<Vec<_>>>()?;
                if children.is_empty() {
                    return Err(syn::Error::new_spanned(call, "list at least one check"));
                }
                if function.path.is_ident("all") {
                    Ok(Self::All(children))
                } else if function.path.is_ident("any") {
                    Ok(Self::Any(children))
                } else {
                    Err(syn::Error::new_spanned(&call.func, CHECK_SHAPE))
                }
            }
            _ => Err(syn::Error::new_spanned(expr, CHECK_SHAPE)),
        }
    }

    /// An expression evaluating to the check's `Result`, inside an async
    /// block where `__ctx` is the `Ctx`.
    fn tokens(&self, private: &TokenStream) -> TokenStream {
        match self {
            Self::Function(path) => quote!(#path(::core::clone::Clone::clone(&__ctx)).await),
            Self::Roles(roles) => {
                quote!(#private::any_role([#(#roles),*]).check(&__ctx))
            }
            Self::All(children) => fold(children, quote!(is_err), private),
            Self::Any(children) => fold(children, quote!(is_ok), private),
        }
    }
}

const CHECK_SHAPE: &str = "expected a check function, `all(check, ..)`, `any(check, ..)`, \
     `requires_role(role)` or `any_role(role, ..)`";

/// Runs `children` in order, stopping at the first whose result satisfies
/// `stop` (`is_err` for `all`, `is_ok` for `any`); otherwise the last
/// result.
fn fold(children: &[Check], stop: TokenStream, private: &TokenStream) -> TokenStream {
    let (last, rest) = children.split_last().expect("checked to be non-empty");
    rest.iter()
        .rev()
        .fold(last.tokens(private), |inner, child| {
            let child = child.tokens(private);
            quote! {{
                let __result = #child;
                if __result.#stop() { __result } else { #inner }
            }}
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(expr: Expr) -> syn::Result<String> {
        Check::parse(&expr).map(|check| check.tokens(&quote!(p)).to_string())
    }

    #[test]
    fn role_checks_take_role_expressions() {
        let one = tokens(syn::parse_quote!(requires_role(MODERATOR))).unwrap();
        assert!(one.contains("p :: any_role ([MODERATOR])"), "{one}");
        let nested = tokens(syn::parse_quote!(any(
            is_owner,
            any_role(A, RoleId::new(5).unwrap())
        )))
        .unwrap();
        assert!(nested.contains("is_owner"), "{nested}");
        assert!(nested.contains("p :: any_role ([A , RoleId :: new (5) . unwrap ()])"));
        assert!(tokens(syn::parse_quote!(requires_role(A, B))).is_err());
        assert!(tokens(syn::parse_quote!(any_role())).is_err());
        assert!(tokens(syn::parse_quote!(has_role(A))).is_err());
    }

    fn top_level(attr: proc_macro2::TokenStream) -> syn::Result<TopLevel> {
        let mut top = TopLevel::default();
        let parser = syn::meta::parser(|meta| {
            let key = meta
                .path
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            assert!(top.parse(&key, &meta)?, "{key} is a top-level key");
            Ok(())
        });
        syn::parse::Parser::parse2(parser, attr)?;
        Ok(top)
    }

    #[test]
    fn the_permissions_shorthand_sets_all_three() {
        let top = top_level(quote!(permissions = BAN_MEMBERS)).unwrap();
        let spec = top.tokens(&quote!(p)).to_string();
        assert!(
            spec.contains("default_member_permissions (p :: Permissions :: BAN_MEMBERS)"),
            "{spec}"
        );
        let required = top.required_permissions(&quote!(p)).unwrap().to_string();
        assert!(
            required.contains(". user (p :: Permissions :: BAN_MEMBERS)"),
            "{required}"
        );
        assert!(
            required.contains(". bot (p :: Permissions :: BAN_MEMBERS)"),
            "{required}"
        );
        assert!(top.has_spec_settings());

        // A separate key wins over the shorthand, in any order.
        let top = top_level(quote!(
            bot_permissions = BAN_MEMBERS | MANAGE_ROLES,
            permissions = BAN_MEMBERS
        ))
        .unwrap();
        let required = top.required_permissions(&quote!(p)).unwrap().to_string();
        assert!(
            required.contains(". user (p :: Permissions :: BAN_MEMBERS)"),
            "{required}"
        );
        assert!(required.contains("MANAGE_ROLES"), "{required}");

        assert!(top_level(quote!(permissions = admins_only)).is_err());
    }
}
