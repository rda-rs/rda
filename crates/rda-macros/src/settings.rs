//! Keys only a top-level command has: where it can be used and who sees
//! it. Shared by `#[command]` and `#[group]` (on a group they apply to
//! every subcommand, as Discord applies them to the whole command).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::meta::ParseNestedMeta;
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, Token};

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
    pub(crate) checks: Vec<syn::Path>,
    /// `defer = off | auto | ephemeral`.
    defer: Option<Ident>,
    /// `ephemeral`: answers are seen only by the user.
    ephemeral: bool,
}

/// The keys [`TopLevel::parse`] accepts, for error messages.
pub(crate) const KEYS: &str =
    "guild_only, nsfw, default_permissions, contexts, install, check, defer, ephemeral";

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

impl TopLevel {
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
            "contexts" => self.contexts = Some(list(meta, &CONTEXTS)?),
            "install" => self.install = Some(list(meta, &INSTALLS)?),
            "check" => self.checks.push(meta.value()?.parse()?),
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
            _ => return Ok(false),
        }
        if self.guild_only && self.contexts.is_some() {
            return Err(meta.error("use either `guild_only` or `contexts`, not both"));
        }
        Ok(true)
    }

    /// Statements running the checks on `__ctx`, stopping at the first
    /// failure.
    pub(crate) fn run_checks(&self) -> TokenStream {
        let checks = &self.checks;
        quote!(#( #checks(::core::clone::Clone::clone(&__ctx)).await?; )*)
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
        if let Some(expr) = &self.permissions {
            let flags = permissions(expr, private).unwrap_or_default();
            tokens.extend(quote!(.default_member_permissions(#flags)));
        }
        if self.nsfw {
            tokens.extend(quote!(.nsfw()));
        }
        tokens
    }
}
