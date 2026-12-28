//! `#[group]`: a unit struct becomes a slash command made of subcommands.
//!
//! The listed subcommands are `#[command]`s (or nested `#[group]`s, at
//! most two levels, as Discord allows). The group's definition holds their
//! definitions as subcommand options, and a use is routed down the
//! subcommand path to the right one. Only the group is registered.

use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned as _;
use syn::{Fields, ItemStruct, LitStr, Path, Token};

use crate::command::{
    Errors, Seen, check_description, check_slash_name, command_stub, doc_description, stub,
};
use crate::limits::COMMAND_OPTIONS;
use crate::settings::{KEYS, TopLevel};

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let mut name: Option<LitStr> = None;
    let mut desc: Option<LitStr> = None;
    let mut subcommands: Vec<Path> = Vec::new();
    let mut top = TopLevel::default();
    let mut krate: Path = syn::parse_quote!(::rda);
    let mut prefix = false;
    let mut prefix_only = false;
    let mut aliases: Vec<LitStr> = Vec::new();
    let mut seen = Seen::default();
    let mut default: Option<Path> = None;
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        match key.as_str() {
            "name" => name = Some(meta.value()?.parse()?),
            "desc" | "description" => desc = Some(meta.value()?.parse()?),
            "subcommands" => {
                let content;
                syn::parenthesized!(content in meta.input);
                let list = Punctuated::<Path, Token![,]>::parse_terminated(&content)?;
                subcommands.extend(list);
            }
            "crate" => krate = meta.value()?.parse()?,
            "prefix" => prefix = true,
            "default" => {
                if default.is_some() {
                    return Err(
                        meta.error("`default` is given twice; a group has one default subcommand")
                    );
                }
                default = Some(meta.value()?.parse()?);
            }
            "prefix_only" => {
                prefix = true;
                prefix_only = true;
            }
            "aliases" => {
                let content;
                let value = meta.value()?;
                syn::bracketed!(content in value);
                let list = Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?;
                aliases.extend(list);
            }
            _ => {
                if !top.parse(&key, &meta)? {
                    return Err(meta.error(format!(
                        "unknown `#[group]` key; expected name, desc, subcommands, prefix, prefix_only, \
                         aliases, default, {KEYS} or crate"
                    )));
                }
            }
        }
        Ok(())
    });
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    let item = match syn::parse2::<ItemStruct>(item) {
        Ok(item) => item,
        Err(error) => return error.to_compile_error(),
    };
    if !matches!(item.fields, Fields::Unit) || !item.generics.params.is_empty() {
        errors.at(
            item.ident.span(),
            "`#[group]` goes on a unit struct: `pub struct tag;`",
        );
    }
    if subcommands.is_empty() {
        errors.at(item.ident.span(), "a group needs `subcommands(..)`");
    }
    if subcommands.len() > COMMAND_OPTIONS {
        errors.at(
            item.ident.span(),
            format!("a group has at most {COMMAND_OPTIONS} subcommands"),
        );
    }
    let ident = &item.ident;
    let (group_name, name_source) = match &name {
        Some(name) => (name.value(), TokenStream::new()),
        None => crate::naming::command_name(ident, &mut errors),
    };
    check_slash_name(
        &group_name,
        name.as_ref().map_or_else(|| ident.span(), LitStr::span),
        &mut errors,
    );
    let group_desc = desc
        .as_ref()
        .map(LitStr::value)
        .or_else(|| doc_description(&item.attrs));
    let group_desc = group_desc.unwrap_or_else(|| {
        errors.at(
            ident.span(),
            "a group needs a description: add a doc comment or `desc = \"..\"`",
        );
        String::new()
    });
    check_description(&group_desc, ident.span(), &mut errors);
    if !prefix && let Some(alias) = aliases.first() {
        errors.at(
            alias.span(),
            "`aliases` are names for prefix uses; add `prefix` too",
        );
    }
    if !prefix {
        top.check_without_prefix(&mut errors);
    }
    if let Some(default) = &default {
        if !prefix {
            errors.at(
                default.span(),
                "`default` names the subcommand of a prefix use without one; add `prefix` too \
                 (a slash command always names its subcommand)",
            );
        } else if !subcommands.iter().any(|path| is_same(path, default)) {
            errors.at(
                default.span(),
                "the `default` subcommand must be one of the group's `subcommands(..)`, \
                 written the same way",
            );
        }
    }
    for alias in &aliases {
        let value = alias.value();
        if value.is_empty() || value.contains(char::is_whitespace) {
            errors.at(alias.span(), "an alias is one word without whitespace");
        }
    }
    let private = quote!(#krate::__private);
    if let Some(error) = errors.0 {
        return stub(&error, &item.vis, ident, &command_stub(&private, ident));
    }

    let top_level = top.tokens(&private);
    let run_checks = top.run_checks(&private);
    let held = top.held_permit();
    // The group's checks run before the subcommand's own.
    let checked = top.has_guards().then(|| {
        quote! {
            // Each group on the path is reached once, so its checks run once.
            // The concurrency permit is held until the subcommand returns.
            let (interaction, __held) = {
                let __ctx = #private::Ctx::new(interaction)?;
                #run_checks
                (#private::take_interaction(__ctx)?, #held)
            };
        }
    });
    let attrs = &item.attrs;
    let vis = &item.vis;
    // Picks the child named at `depth` of the path and continues there.
    // A name none of them has is a subcommand a plugin added to the group, or
    // unknown.
    let dispatch = |method: TokenStream, added: TokenStream, checked: Option<TokenStream>| {
        quote! {
            ::std::boxed::Box::pin(async move {
                #checked
                let name = #private::subcommand_at(&interaction, depth)?;
                #(
                    if #private::Command::spec(&#subcommands).name() == name {
                        return #private::Command::#method(&#subcommands, interaction, depth + 1).await;
                    }
                )*
                #private::#added(interaction, depth, &name).await
            })
        }
    };
    let response_settings = top.response_settings(&private);
    let own_permissions = top
        .required_permissions(&private)
        .unwrap_or_else(|| quote!(#private::RequiredPermissions::new()));
    let scope = top.scope(&private);
    let category = top.category();
    let help = top.help();
    // A hidden group hides every subcommand; otherwise the subcommand
    // named first on the path decides.
    let is_hidden = if top.hidden {
        quote! {
            fn is_hidden(&self) -> bool {
                true
            }

            fn is_hidden_at(&self, _path: &[&str]) -> bool {
                true
            }
        }
    } else {
        quote! {
            fn is_hidden_at(&self, path: &[&str]) -> bool {
                let ::core::option::Option::Some((name, rest)) = path.split_first() else {
                    return false;
                };
                #(
                    if #private::Command::spec(&#subcommands).name() == *name {
                        return #private::Command::is_hidden_at(&#subcommands, rest);
                    }
                )*
                false
            }
        }
    };
    // An owners-only group limits every subcommand; otherwise the
    // subcommand named first on the path decides.
    let is_owners_only = quote! {
        fn is_owners_only_at(&self, path: &[&str]) -> bool {
            if #private::Command::permissions(self).owners_only {
                return true;
            }
            let ::core::option::Option::Some((name, rest)) = path.split_first() else {
                return false;
            };
            #(
                if #private::Command::spec(&#subcommands).name() == *name {
                    return #private::Command::is_owners_only_at(&#subcommands, rest);
                }
            )*
            false
        }
    };
    let user_permissions = quote! {
        fn user_permissions_at(&self, path: &[&str]) -> #private::Permissions {
            let own = #private::Command::permissions(self).user;
            if let ::core::option::Option::Some((name, rest)) = path.split_first() {
                #(
                    if #private::Command::spec(&#subcommands).name() == *name {
                        return own | #private::Command::user_permissions_at(&#subcommands, rest);
                    }
                )*
            }
            own
        }
    };
    let call = dispatch(quote!(call_at), quote!(call_added), checked);
    // The group's `check` functions run on autocomplete too, unless the
    // focused option opted out; cooldowns and concurrency limits do not.
    let autocomplete_checks = top.autocomplete_checks(&private).map(|checks| {
        quote! {
            let interaction = if __checked {
                let __ctx = #private::Ctx::new(interaction)?;
                #checks
                #private::take_interaction(__ctx)?
            } else {
                interaction
            };
        }
    });
    let checked = autocomplete_checks.as_ref().map(|_| {
        quote!(let __checked = #private::Command::autocomplete_checks_at(self, &interaction, depth);)
    });
    let complete = dispatch(
        quote!(autocomplete_at),
        quote!(autocomplete_added),
        autocomplete_checks,
    );
    let prefix_methods = prefix.then(|| {
        let rules = top.prefix_rules(&private);
        let run_checks = top.run_checks(&private);
        let default = default.as_ref().map(|default| {
            quote!(.default_subcommand(#private::Command::spec(&#default).name()))
        });
        let only = prefix_only.then(|| {
            quote! {
                fn is_prefix_only(&self) -> bool {
                    true
                }
            }
        });
        quote! {
            #only

            fn prefix(&self) -> ::core::option::Option<#private::PrefixSpec> {
                ::core::option::Option::Some(
                    #private::PrefixSpec::new(#group_name)
                        .aliases::<&str>([#(#aliases),*])
                        #default
                        #rules
                )
            }

            fn prefix_subcommands(&self) -> ::std::vec::Vec<::std::sync::Arc<dyn #private::Command>> {
                ::std::vec![
                    #( ::std::sync::Arc::new(#subcommands) as ::std::sync::Arc<dyn #private::Command> ),*
                ]
            }

            fn call_prefix(
                &self,
                ctx: #private::Ctx,
            ) -> #private::BoxFuture<'static, #private::Result> {
                self.call_prefix_at(ctx, 0)
            }

            fn call_prefix_at(
                &self,
                __ctx: #private::Ctx,
                depth: usize,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::std::boxed::Box::pin(async move {
                    // The group's checks run before the subcommand's own;
                    // a concurrency permit is held until it returns.
                    #run_checks
                    let name = #private::prefix_subcommand_at(&__ctx, depth)?;
                    #(
                        if #private::Command::spec(&#subcommands).name() == name {
                            return #private::Command::call_prefix_at(&#subcommands, __ctx, depth + 1)
                                .await;
                        }
                    )*
                    #private::call_prefix_added(__ctx, depth, &name).await
                })
            }
        }
    });
    let settings_const = top.spec_settings_const();
    // A listed subcommand (or nested group) with keys Discord applies only
    // to a whole command fails to compile: they cannot be registered on a
    // subcommand, and dropping them would, for example, show a
    // `default_permissions = BAN_MEMBERS` subcommand to everyone. Commands
    // made by the macros say so in an inherent constant, which takes
    // precedence over the blanket trait's `false` for other commands.
    let settings_checks = subcommands.iter().map(|subcommand| {
        let shown = quote!(#subcommand).to_string().replace(' ', "");
        let message = format!(
            "subcommand `{shown}` of group `{group_name}` sets guild_only, nsfw, \
             permissions, default_permissions, contexts or install; Discord applies these to \
             a whole command, so move them to the top-level group (or use user_permissions \
             and bot_permissions on the subcommand)"
        );
        quote! {
            const _: () = {
                #[allow(unused_imports)]
                use #private::TopLevelSettings as _;
                ::core::assert!(!<#subcommand>::__RDA_TOP_LEVEL_SETTINGS, #message);
            };
        }
    });

    quote! {
        #(#attrs)*
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug)]
        #vis struct #ident;

        #name_source

        impl #ident {
            #settings_const
        }

        #( #settings_checks )*

        impl #private::Command for #ident {
            fn spec(&self) -> #private::CommandSpec {
                #private::CommandSpec::slash(#group_name, #group_desc)
                    #( .option(#private::Command::spec(&#subcommands).into_option()) )*
                    #top_level
            }

            fn call(
                &self,
                interaction: #private::IncomingInteraction,
            ) -> #private::BoxFuture<'static, #private::Result> {
                self.call_at(interaction, 0)
            }

            fn autocomplete(
                &self,
                interaction: #private::IncomingInteraction,
            ) -> #private::BoxFuture<'static, #private::Result> {
                self.autocomplete_at(interaction, 0)
            }

            fn call_at(
                &self,
                interaction: #private::IncomingInteraction,
                depth: usize,
            ) -> #private::BoxFuture<'static, #private::Result> {
                #call
            }

            fn autocomplete_at(
                &self,
                interaction: #private::IncomingInteraction,
                depth: usize,
            ) -> #private::BoxFuture<'static, #private::Result> {
                #checked
                #complete
            }

            fn autocomplete_checks_at(
                &self,
                interaction: &#private::IncomingInteraction,
                depth: usize,
            ) -> bool {
                let ::core::result::Result::Ok(name) = #private::subcommand_at(interaction, depth)
                else {
                    return true;
                };
                #(
                    if #private::Command::spec(&#subcommands).name() == name {
                        return #private::Command::autocomplete_checks_at(
                            &#subcommands,
                            interaction,
                            depth + 1,
                        );
                    }
                )*
                #private::autocomplete_checks_added(interaction, depth, &name)
            }

            fn takes_extensions(&self) -> bool {
                true
            }

            fn needs_states(&self, needs: &mut #private::StateNeeds) {
                #(needs.subcommand(&#subcommands);)*
            }

            fn settings(&self) -> #private::ResponseSettings {
                #response_settings
            }

            fn settings_at(
                &self,
                interaction: &#private::IncomingInteraction,
                depth: usize,
            ) -> #private::ResponseSettings {
                let own = #private::Command::settings(self);
                let ::core::result::Result::Ok(name) = #private::subcommand_at(interaction, depth)
                else {
                    return own;
                };
                #(
                    if #private::Command::spec(&#subcommands).name() == name {
                        return #private::Command::settings_at(&#subcommands, interaction, depth + 1)
                            .or(own);
                    }
                )*
                own
            }

            fn permissions(&self) -> #private::RequiredPermissions {
                #own_permissions
            }

            fn permissions_at(
                &self,
                interaction: &#private::IncomingInteraction,
                depth: usize,
            ) -> #private::RequiredPermissions {
                let own = #private::Command::permissions(self);
                let ::core::result::Result::Ok(name) = #private::subcommand_at(interaction, depth)
                else {
                    return own;
                };
                #(
                    if #private::Command::spec(&#subcommands).name() == name {
                        return own.union(
                            #private::Command::permissions_at(&#subcommands, interaction, depth + 1),
                        );
                    }
                )*
                own
            }

            #scope

            fn scopes_at(
                &self,
                interaction: &#private::IncomingInteraction,
                depth: usize,
            ) -> ::std::vec::Vec<#private::Scope> {
                let mut scopes = ::std::vec![#private::Command::scope(self)];
                if let ::core::result::Result::Ok(name) = #private::subcommand_at(interaction, depth) {
                    #(
                        if #private::Command::spec(&#subcommands).name() == name {
                            scopes.extend(
                                #private::Command::scopes_at(&#subcommands, interaction, depth + 1),
                            );
                            return scopes;
                        }
                    )*
                }
                scopes
            }

            fn all_bot_permissions(&self) -> #private::Permissions {
                #private::Command::permissions(self).bot
                    #( | #private::Command::all_bot_permissions(&#subcommands) )*
            }

            #is_hidden

            #category
            #help

            fn help_at(
                &self,
                path: &[&str],
            ) -> ::core::option::Option<::std::string::String> {
                let ::core::option::Option::Some((name, rest)) = path.split_first() else {
                    return #private::Command::help(self);
                };
                #(
                    if #private::Command::spec(&#subcommands).name() == *name {
                        return #private::Command::help_at(&#subcommands, rest);
                    }
                )*
                ::core::option::Option::None
            }

            #is_owners_only
            #user_permissions
            #prefix_methods
        }
    }
}

/// Whether two paths are written the same way. `syn` compares them itself
/// only with a feature that this crate does not ask for.
fn is_same(one: &Path, other: &Path) -> bool {
    quote!(#one).to_string() == quote!(#other).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_given_twice_is_refused_and_leaves_a_stub() {
        let output = expand(
            quote!(
                desc = "Moderation",
                user_permissions = BAN_MEMBERS,
                subcommands(ban),
                user_permissions = KICK_MEMBERS
            ),
            quote!(
                pub struct moderation;
            ),
        )
        .to_string();
        assert!(
            output.contains("`user_permissions` is given twice"),
            "{output}"
        );
        assert!(output.contains("pub struct moderation ;"), "{output}");
        assert!(output.contains("Command for moderation"), "{output}");
        let output = expand(
            quote!(desc = "Tags", subcommands(add), subcommands(list)),
            quote!(
                struct tag;
            ),
        )
        .to_string();
        assert!(!output.contains("compile_error"), "lists add up: {output}");
    }

    #[test]
    fn the_default_subcommand_is_one_of_the_groups_own() {
        let expand_with = |attr: TokenStream| {
            let item = quote! {
                /// Reads the tags
                pub struct tag;
            };
            expand(attr, item).to_string()
        };
        let output = expand_with(quote!(prefix, subcommands(show, tags::add), default = show));
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains("default_subcommand"), "{output}");
        for (attr, message) in [
            (
                quote!(subcommands(show), default = show),
                "add `prefix` too",
            ),
            (
                quote!(prefix, subcommands(show), default = add),
                "must be one of",
            ),
            (
                quote!(prefix, subcommands(show), default = show, default = show),
                "given twice",
            ),
            (
                quote!(subcommands(show), rerun_on_edit = false),
                "add `prefix` too",
            ),
        ] {
            let output = expand_with(attr);
            assert!(output.contains(message), "{output}");
        }
    }
}
