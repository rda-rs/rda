//! `#[component("prefix:{a}:{b}")]`: an `async fn` becomes a routed
//! component, and a typed `id(a, b)` builds its custom IDs.
//!
//! The template is split here into static literals and placeholders. Each
//! placeholder names a parameter of the function; the other parameters
//! after the first are extractors. The worst-case custom ID length is the
//! literals plus each placeholder type's `IdSegment::MAX_LEN`, checked
//! against Discord's limit with a `const` assert (the macro cannot see the
//! types' widths).

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Attribute, FnArg, Ident, ItemFn, LitStr, Pat, Path, Type};

use crate::command::{Errors, Seen, needs_states, private, stub};
use crate::limits::CUSTOM_ID;
use crate::settings::{ROUTED_KEYS, TopLevel};

/// A template split into literals (one more than the placeholders).
struct Template {
    literals: Vec<String>,
    placeholders: Vec<String>,
}

fn parse_template(text: &str) -> Result<Template, String> {
    let mut literals = vec![String::new()];
    let mut placeholders = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) if c == '_' || c.is_ascii_alphanumeric() => name.push(c),
                        _ => {
                            return Err("a placeholder is `{name}`, with a parameter's name".into());
                        }
                    }
                }
                if name.is_empty() {
                    return Err("a placeholder needs a name: `{name}`".into());
                }
                if literals.last().is_some_and(String::is_empty) && !placeholders.is_empty() {
                    return Err("placeholders need a separator between them, such as `:`".into());
                }
                if placeholders.contains(&name) {
                    return Err(format!("placeholder `{name}` appears twice"));
                }
                placeholders.push(name);
                literals.push(String::new());
            }
            '}' => return Err("unmatched `}` in the template".into()),
            c => literals.last_mut().map_or((), |literal| literal.push(c)),
        }
    }
    if literals[0].is_empty() {
        return Err("the template must start with a fixed prefix, such as `vote:`".into());
    }
    Ok(Template {
        literals,
        placeholders,
    })
}

fn last_segment_is(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name),
        _ => false,
    }
}

/// What a template routes: component clicks or modal submissions.
#[derive(Clone, Copy)]
pub(crate) enum Routed {
    Component,
    Modal,
}

impl Routed {
    fn name(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Modal => "modal",
        }
    }

    fn context(self) -> &'static str {
        match self {
            Self::Component => "ComponentCtx",
            Self::Modal => "ModalCtx",
        }
    }

    /// The trait its handlers implement.
    fn handler(self) -> Ident {
        format_ident!(
            "{}",
            match self {
                Self::Component => "Component",
                Self::Modal => "ModalHandler",
            }
        )
    }

    /// What makes middleware of a `middleware = function`.
    fn middleware(self) -> Ident {
        format_ident!("{}_middleware", self.name())
    }
}

pub(crate) fn expand(attr: TokenStream, item: TokenStream, routed: Routed) -> TokenStream {
    let what = routed.name();
    let handler = routed.handler();
    let mut errors = Errors::default();
    let mut template: Option<LitStr> = None;
    let mut unbounded = false;
    let mut defer: Option<syn::Ident> = None;
    let mut krate: Path = syn::parse_quote!(::rda);
    let mut top = TopLevel::default();
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        if meta.path.is_ident("unbounded") {
            unbounded = true;
        } else if meta.path.is_ident("crate") {
            krate = meta.value()?.parse()?;
        } else if meta.path.is_ident("defer") {
            let mode: syn::Ident = meta.value()?.parse()?;
            if !["update", "reply", "off"].contains(&mode.to_string().as_str()) {
                return Err(syn::Error::new(
                    mode.span(),
                    if mode == "ephemeral" {
                        "write `defer = reply, ephemeral`: a new message that only the user sees"
                    } else {
                        "expected `defer = update`, `defer = reply` or `defer = off`"
                    },
                ));
            }
            defer = Some(mode);
        } else if !top.parse_routed(&key, &meta)? {
            return Err(meta.error(format!(
                "unknown `#[{what}]` key; expected unbounded, defer, {ROUTED_KEYS} or crate"
            )));
        }
        Ok(())
    });
    // The template comes first: `#[component("vote:{poll}", unbounded)]`.
    let attr = {
        let mut tokens = attr.into_iter().peekable();
        let first: TokenStream = tokens.next().into_iter().collect();
        match syn::parse2::<LitStr>(first) {
            Ok(literal) => template = Some(literal),
            Err(_) => errors.at(
                Span::call_site(),
                format!("`#[{what}]` needs a custom ID template: `#[{what}(\"vote:{{poll}}\")]`"),
            ),
        }
        // Skip the comma after the template.
        if tokens.peek().is_some_and(|token| token.to_string() == ",") {
            tokens.next();
        }
        tokens.collect::<TokenStream>()
    };
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    let mut function = match syn::parse2::<ItemFn>(item) {
        Ok(function) => function,
        Err(error) => return error.to_compile_error(),
    };
    let private = private(&krate);
    let (vis, ident) = (function.vis.clone(), function.sig.ident.clone());
    let own_name_taken = crate::own_name::is_taken(&function.sig);
    // `id` is known only once the parameters are read.
    let broken = |error: &syn::Error, id: &TokenStream| {
        let imp = quote! {
            #id

            impl #private::#handler for #ident {
                fn prefix(&self) -> &'static str {
                    ::core::unimplemented!()
                }

                fn call(
                    &self,
                    _: #private::IncomingInteraction,
                ) -> #private::BoxFuture<'static, #private::Result> {
                    ::core::unimplemented!()
                }
            }
        };
        let imp = crate::own_name::free(&ident, own_name_taken, imp);
        stub(error, &vis, &ident, &imp)
    };
    let Some(template_literal) = template else {
        return errors
            .0
            .map(|error| broken(&error, &TokenStream::new()))
            .unwrap_or_default();
    };
    let template_text = template_literal.value();
    let template = match parse_template(&template_text) {
        Ok(template) => template,
        Err(message) => {
            errors.at(template_literal.span(), message);
            return errors
                .0
                .map(|error| broken(&error, &TokenStream::new()))
                .unwrap_or_default();
        }
    };
    if function.sig.asyncness.is_none() {
        errors.at(
            function.sig.fn_token.span,
            format!("a {what} handler must be an `async fn`"),
        );
    }
    if !function.sig.generics.params.is_empty() {
        errors.at(
            function.sig.generics.span(),
            format!("a {what} handler cannot be generic"),
        );
    }
    crate::command::check_returns_result(&function.sig, &format!("a {what} handler"), &mut errors);
    crate::command::check_context(function.sig.inputs.first(), &mut errors);

    // Parameters: the context first; then placeholders and extractors.
    let mut inputs = function.sig.inputs.iter();
    let entry_ty: Type = match inputs.next() {
        Some(FnArg::Typed(first)) => (*first.ty).clone(),
        _ => {
            errors.at(
                function.sig.paren_token.span.join(),
                format!(
                    "a {what} handler takes `{}`, `Ctx` or `IncomingInteraction` as its first parameter",
                    routed.context()
                ),
            );
            syn::parse_quote!(())
        }
    };
    // (binding, type, whether it is a destructuring pattern)
    let mut params: Vec<(Ident, Type, bool)> = Vec::new();
    for (index, input) in inputs.enumerate() {
        let FnArg::Typed(param) = input else { continue };
        match &*param.pat {
            Pat::Ident(pat) => params.push((pat.ident.clone(), (*param.ty).clone(), false)),
            // A pattern such as `Selected(roles): Selected<RoleId>` is an
            // extractor.
            _ => params.push((format_ident!("__param{}", index), (*param.ty).clone(), true)),
        }
    }
    let find = |name: &str| {
        params
            .iter()
            .find(|(ident, _, pattern)| !pattern && ident == name)
            .map(|(ident, ty, _)| (ident, ty))
    };
    let mut slots = Vec::new();
    for (index, name) in template.placeholders.iter().enumerate() {
        let Some((ident, ty)) = find(name) else {
            errors.at(
                template_literal.span(),
                format!("placeholder `{name}` has no parameter of that name"),
            );
            continue;
        };
        if last_segment_is(ty, "String") {
            if !unbounded {
                errors.at(
                    ty.span(),
                    format!(
                        "`{name}` is a String, which has no length bound; use a bounded type \
                         or add `unbounded` (Discord then rejects IDs over {CUSTOM_ID} characters)"
                    ),
                );
            }
            if index + 1 != template.placeholders.len() {
                errors.at(
                    ty.span(),
                    "a String placeholder must be the template's last one",
                );
            }
        }
        slots.push((index, ident.clone(), ty.clone()));
    }
    let literal_len: usize = template
        .literals
        .iter()
        .map(|literal| literal.chars().count())
        .sum();
    if literal_len > CUSTOM_ID {
        errors.at(
            template_literal.span(),
            format!("the template's fixed text is over Discord's {CUSTOM_ID}-character limit"),
        );
    }
    if let Some(error) = errors.0 {
        let id_params = slots.iter().map(|(_, ident, ty)| quote!(#ident: #ty));
        let id = quote! {
            impl #ident {
                #[allow(dead_code, unused_variables, missing_docs)]
                pub fn id(#(#id_params),*) -> #private::ComponentId {
                    ::core::unimplemented!()
                }
            }
        };
        return broken(&error, &id);
    }

    let literals = &template.literals;
    let prefix = &template.literals[0];
    let defer = defer.as_ref().map(|mode| {
        let variant = match mode.to_string().as_str() {
            "reply" => quote!(Reply),
            "off" => quote!(Off),
            // On a component, `Auto` acknowledges the click (`defer_update`).
            _ => quote!(Auto),
        };
        quote!(.defer(#private::Defer::#variant))
    });
    let ephemeral = top.is_ephemeral().then(|| quote!(.ephemeral(true)));
    let settings_fn = (defer.is_some() || ephemeral.is_some()).then(|| {
        quote! {
            fn settings(&self) -> #private::ResponseSettings {
                #private::ResponseSettings::new() #defer #ephemeral
            }
        }
    });
    let scope_fn = top.scope_of(&private, &routed.middleware());
    // id(): the placeholders in template order.
    let id_params = slots.iter().map(|(_, ident, ty)| quote!(#ident: #ty));
    let id_body = template
        .literals
        .iter()
        .enumerate()
        .map(|(index, literal)| {
            let push = quote!(__id.push_str(#literal););
            match slots.get(index) {
                Some((_, ident, ty)) => {
                    quote!(#push <#ty as #private::IdSegment>::write(&#ident, &mut __id);)
                }
                None => push,
            }
        });
    let widths = slots
        .iter()
        .map(|(_, _, ty)| quote!(+ <#ty as #private::IdSegment>::MAX_LEN));
    let message = format!(
        "custom_id template \"{template_text}\" can exceed Discord's limit of {CUSTOM_ID} \
         characters; shorten the prefix or drop a placeholder"
    )
    .replace('{', "{{")
    .replace('}', "}}");
    // Reads in parameter order: placeholders from the ID, others extracted.
    let reads =
        params.iter().map(
            |(name, ty, _)| match slots.iter().find(|(_, slot, _)| slot == name) {
                Some((index, _, _)) => {
                    let text = name.to_string();
                    quote! {
                        let #name: #ty = #private::parse_segment(__segments[#index], #text)?;
                    }
                }
                None => {
                    let text = name.to_string();
                    quote! {
                        let #name: #ty =
                            <#ty as #private::Param<_>>::param_read(&__ctx, #text).await?;
                    }
                }
            },
        );
    let bindings: Vec<_> = params.iter().map(|(name, _, _)| name).collect();

    let needs = needs_states(
        &private,
        std::iter::empty(),
        params
            .iter()
            .filter(|(name, _, _)| slots.iter().all(|(_, slot, _)| slot != name))
            .map(|(_, ty, _)| ty),
    );

    let check_permissions = top.check_permissions(&private);
    let check_guild = top.check_guild();
    let prepare = top.checks_around(
        &private,
        &quote! {
            let __custom_id = #private::require_interaction(&__ctx)?
                .core
                .custom_id
                .clone()
                .unwrap_or_default();
            let __segments = #private::split_custom_id(&__custom_id, &[#(#literals),*])?;
            let _ = &__segments;
            #(#reads)*
        },
        &bindings,
    );

    let docs: Vec<&Attribute> = function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .collect();
    let docs: Vec<Attribute> = docs.into_iter().cloned().collect();
    function.sig.ident = format_ident!("run", span = ident.span());
    function.vis = syn::parse_quote!(pub);
    // Every value it takes is a parameter.
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));

    let imp = quote! {
        impl #ident {
            /// The custom ID for a component that this handler answers.
            pub fn id(#(#id_params),*) -> #private::ComponentId {
                let mut __id = ::std::string::String::new();
                #(#id_body)*
                #private::ComponentId::new(__id)
            }

            #function
        }

        const _: () = {
            let width: usize = #literal_len #(#widths)*;
            if width > #CUSTOM_ID {
                ::core::panic!(#message);
            }
        };

        impl #private::#handler for #ident {
            fn prefix(&self) -> &'static str {
                #prefix
            }

            #settings_fn

            #scope_fn

            #needs

            fn call(
                &self,
                interaction: #private::IncomingInteraction,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::std::boxed::Box::pin(async move {
                    #check_permissions
                    let __ctx = #private::Ctx::new(interaction)?;
                    #check_guild
                    #prepare
                    let __entry = <#entry_ty as #private::EntryImpl>::from_ctx(__ctx)?;
                    let __result = #ident::run(__entry, #(#bindings),*).await;
                    __result.map_err(::core::convert::Into::<#private::Error>::into)
                })
            }
        }
    };
    let imp = crate::own_name::free(&ident, own_name_taken, imp);

    quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug)]
        #vis struct #ident;

        #imp
    }
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::{Routed, expand, parse_template};

    #[test]
    fn a_handler_says_who_may_use_it() {
        let item = quote!(
            async fn panel(ctx: ComponentCtx) -> Result {
                Ok(())
            }
        );
        let expand = |attr| expand(attr, item.clone(), Routed::Component).to_string();
        let plain = expand(quote!("panel"));
        assert!(!plain.contains("check"), "{plain}");
        let staff = expand(quote!(
            "panel",
            guild_only,
            user_permissions = MANAGE_GUILD,
            check = is_open,
            concurrency = per_user(1).queue()
        ));
        for part in ["MANAGE_GUILD", "guild_id", "is_open", "command_concurrency"] {
            assert!(staff.contains(part), "{part}: {staff}");
        }
        for (attr, message) in [
            (
                quote!("panel", nsfw),
                "expected unbounded, defer, guild_only",
            ),
            (
                quote!("panel", user_permissions = admins_only),
                "default_permissions",
            ),
            (quote!("panel", guild_only, guild_only), "given twice"),
        ] {
            let output = expand(attr);
            assert!(output.contains(message), "{output}");
        }
    }

    #[test]
    fn a_borrowed_context_is_refused() {
        let output = expand(
            quote!("panel"),
            quote!(
                async fn panel(ctx: &ComponentCtx) -> Result {
                    Ok(())
                }
            ),
            Routed::Component,
        )
        .to_string();
        assert!(
            output.contains("write `ComponentCtx` instead of `&ComponentCtx`"),
            "{output}"
        );
    }

    #[test]
    fn splits_templates() {
        let template = parse_template("vote:{poll}:{choice}").unwrap();
        assert_eq!(template.literals, ["vote:", ":", ""]);
        assert_eq!(template.placeholders, ["poll", "choice"]);
        assert_eq!(parse_template("ping").unwrap().literals, ["ping"]);
        assert!(parse_template("{poll}").is_err(), "needs a prefix");
        assert!(parse_template("a:{x}{y}").is_err(), "needs a separator");
        assert!(parse_template("a:{x}:{x}").is_err(), "duplicate");
        assert!(parse_template("a:{x").is_err());
        assert!(parse_template("a:}").is_err());
    }
}
