//! `#[view]` on an inherent impl block: its `#[action]` methods become the
//! View's typed actions, and the block's `render` its render.
//!
//! The macro keeps the action methods where they are and generates:
//!
//! - an enum `{Type}Action` with one variant per action (the method name
//!   in PascalCase), whose custom ID text is the method name;
//! - `impl View`, with `render` moved into it, a dispatch that extracts
//!   each action's extra parameters and calls the method, and the table
//!   that maps a method item (`Self::inc`) to its variant by `TypeId`;
//! - with `timeout = ..`, `disable_on_timeout` or an `#[on_timeout]` method,
//!   the matching functions of `impl View`;
//! - with `persistent`, `impl PersistentView`, with `ttl` moved into it.
//!
//! `#[derive(ViewAction)]` makes the same custom ID text for an enum written
//! by hand.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{
    Attribute, Data, DeriveInput, Expr, Fields, FnArg, Ident, ImplItem, ImplItemFn, ItemImpl,
    LitInt, LitStr, Path, ReceiverKind, Type,
};

use crate::choice::snake_case;
use crate::command::{Errors, Seen};

/// The arguments of `#[view(..)]`.
struct Args {
    persistent: bool,
    name: Option<LitStr>,
    version: Option<LitInt>,
    state_in_kv: bool,
    remove_on_expiry: bool,
    /// `timeout = <Duration>`: how long the View stays open without clicks.
    timeout: Option<Expr>,
    /// `disable_on_timeout`: gray out the components when it closes.
    disable_on_timeout: Option<Span>,
    krate: Path,
}

fn parse_args(attr: TokenStream, errors: &mut Errors) -> Args {
    let mut args = Args {
        persistent: false,
        name: None,
        version: None,
        state_in_kv: false,
        remove_on_expiry: false,
        timeout: None,
        disable_on_timeout: None,
        krate: syn::parse_quote!(::rda),
    };
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        if meta.path.is_ident("persistent") {
            args.persistent = true;
        } else if meta.path.is_ident("name") {
            args.name = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("version") {
            args.version = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("state_in_kv") {
            args.state_in_kv = true;
        } else if meta.path.is_ident("remove_on_expiry") {
            args.remove_on_expiry = true;
        } else if meta.path.is_ident("timeout") {
            args.timeout = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("disable_on_timeout") {
            args.disable_on_timeout = Some(meta.path.span());
        } else if meta.path.is_ident("crate") {
            args.krate = meta.value()?.parse()?;
        } else {
            return Err(meta.error(
                "unknown `#[view]` key; expected timeout, disable_on_timeout, persistent, name, \
                 version, state_in_kv, remove_on_expiry or crate",
            ));
        }
        Ok(())
    });
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    if args.persistent {
        let span = args.timeout.as_ref().map(Spanned::span);
        if let Some(span) = span.or(args.disable_on_timeout) {
            errors.at(
                span,
                "a persistent View has no timeout; give it a `fn ttl(&self) -> Duration` and \
                 `remove_on_expiry`",
            );
        }
    } else {
        let only_persistent = [
            (args.name.as_ref().map(Spanned::span), "name"),
            (args.version.as_ref().map(Spanned::span), "version"),
        ];
        for (span, key) in only_persistent {
            if let Some(span) = span {
                errors.at(span, format!("`{key}` needs `#[view(persistent)]`"));
            }
        }
        if args.state_in_kv || args.remove_on_expiry {
            errors.at(
                Span::call_site(),
                "`state_in_kv` and `remove_on_expiry` need `#[view(persistent)]`",
            );
        }
    }
    args
}

/// One `#[action]` method.
struct Action {
    method: Ident,
    variant: Ident,
    text: String,
    /// The types of the parameters the button's custom ID carries.
    data: Vec<Type>,
    /// The types of the parameters after them, extracted per click.
    extractors: Vec<Type>,
    docs: Vec<Attribute>,
}

/// `inc_by_two` → `IncByTwo`.
fn pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect()
}

fn is_action_attr(attr: &Attribute) -> bool {
    attr.path().is_ident("action")
}

/// Reads an `#[action]` method and removes the attribute.
fn read_action(method: &mut ImplItemFn, errors: &mut Errors) -> Option<Action> {
    let attr = method.attrs.iter().find(|attr| is_action_attr(attr))?;
    let carried = match &attr.meta {
        syn::Meta::Path(_) => Vec::new(),
        _ => {
            let names = syn::punctuated::Punctuated::<Ident, syn::Token![,]>::parse_terminated;
            match attr.parse_args_with(names) {
                Ok(names) => names.into_iter().collect(),
                Err(error) => {
                    errors.push(syn::Error::new(
                        error.span(),
                        "`#[action(..)]` names the parameters the button carries: `#[action(row, \
                         column)]`",
                    ));
                    Vec::new()
                }
            }
        }
    };
    method.attrs.retain(|attr| !is_action_attr(attr));
    let sig = &method.sig;
    if sig.asyncness.is_none() {
        errors.at(sig.fn_token.span, "an action must be an `async fn`");
    }
    if !sig.generics.params.is_empty() {
        errors.at(sig.generics.span(), "an action cannot be generic");
    }
    crate::command::check_returns_result(sig, "an action", errors);
    crate::command::check_context(sig.inputs.iter().nth(1), errors);
    let mut inputs = sig.inputs.iter();
    match inputs.next() {
        Some(FnArg::Receiver(receiver))
            if matches!(receiver.kind, ReceiverKind::Reference(_, _, Some(_))) => {}
        _ => errors.at(
            sig.paren_token.span.join(),
            "an action takes `&mut self` first, then `ctx: ComponentCtx`",
        ),
    }
    if !matches!(inputs.next(), Some(FnArg::Typed(_))) {
        errors.at(
            sig.paren_token.span.join(),
            "an action takes `ctx: ComponentCtx` after `&mut self`",
        );
    }
    let mut data = Vec::new();
    for name in &carried {
        match inputs.next() {
            Some(FnArg::Typed(param)) if matches!(&*param.pat, syn::Pat::Ident(pat) if pat.ident == *name) =>
            {
                data.push((*param.ty).clone());
            }
            _ => {
                errors.at(
                    name.span(),
                    format!(
                        "`{name}` must be a parameter right after `ctx: ComponentCtx`, in the \
                         order of `#[action(..)]`"
                    ),
                );
                break;
            }
        }
    }
    let extractors = inputs
        .filter_map(|input| match input {
            FnArg::Typed(param) => Some((*param.ty).clone()),
            FnArg::Receiver(_) => None,
        })
        .collect();
    let name = sig.ident.to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name);
    let docs = method
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .cloned()
        .collect();
    Some(Action {
        method: sig.ident.clone(),
        variant: format_ident!("{}", pascal_case(name), span = sig.ident.span()),
        text: name.to_owned(),
        data,
        extractors,
        docs,
    })
}

/// Whether `method` is the `#[on_timeout]` one; removes the attribute.
fn take_on_timeout(method: &mut ImplItemFn, errors: &mut Errors) -> bool {
    let is_attr = |attr: &Attribute| attr.path().is_ident("on_timeout");
    let Some(attr) = method.attrs.iter().find(|attr| is_attr(attr)) else {
        return false;
    };
    let sig = &method.sig;
    if !matches!(attr.meta, syn::Meta::Path(_)) {
        errors.at(attr.span(), "`#[on_timeout]` takes no arguments");
    }
    let takes_self = matches!(sig.inputs.first(), Some(FnArg::Receiver(_)));
    if sig.asyncness.is_none() || !takes_self || sig.inputs.len() != 2 {
        errors.at(
            sig.span(),
            "`#[on_timeout]` goes on an `async fn(&mut self, ctx: ViewTimeout) -> Result`",
        );
    }
    crate::command::check_returns_result(sig, "an `#[on_timeout]` method", errors);
    method.attrs.retain(|attr| !is_attr(attr));
    true
}

/// Whether `method` is the `#[check]` one; removes the attribute.
fn take_check(method: &mut ImplItemFn, errors: &mut Errors) -> bool {
    let is_attr = |attr: &Attribute| attr.path().is_ident("check");
    let Some(attr) = method.attrs.iter().find(|attr| is_attr(attr)) else {
        return false;
    };
    let sig = &method.sig;
    if !matches!(attr.meta, syn::Meta::Path(_)) {
        errors.at(attr.span(), "`#[check]` takes no arguments");
    }
    let takes_self = matches!(
        sig.inputs.first(),
        Some(FnArg::Receiver(receiver))
            if matches!(receiver.kind, ReceiverKind::Reference(..))
    );
    if !takes_self || sig.inputs.len() != 2 {
        errors.at(
            sig.span(),
            "`#[check]` goes on a `fn(&self, ctx: &ComponentCtx) -> Result`, `async` or not",
        );
    }
    crate::command::check_returns_result(sig, "a check", errors);
    method.attrs.retain(|attr| !is_attr(attr));
    true
}

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let args = parse_args(attr, &mut errors);
    let mut block = match syn::parse2::<ItemImpl>(item) {
        Ok(block) => block,
        Err(error) => {
            return syn::Error::new(
                error.span(),
                "`#[view]` goes on an inherent impl block: `#[view] impl Counter { .. }`",
            )
            .to_compile_error();
        }
    };
    if let Some((path, _)) = &block.trait_ {
        errors.at(
            path.span(),
            "`#[view]` goes on an inherent impl block, not a trait impl",
        );
    }
    if !block.generics.params.is_empty() {
        errors.at(block.generics.span(), "a `#[view]` type cannot be generic");
    }
    let self_ty = (*block.self_ty).clone();
    let type_name = match &self_ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.clone()),
        _ => None,
    };
    let Some(type_name) = type_name else {
        errors.at(
            self_ty.span(),
            "`#[view]` needs a named type: `impl Counter`",
        );
        return errors
            .0
            .map(|error| error.to_compile_error())
            .unwrap_or_default();
    };

    let mut actions = Vec::new();
    let mut render = None;
    let mut ttl = None;
    let mut on_timeout: Option<Ident> = None;
    let mut check: Option<TokenStream> = None;
    let mut kept = Vec::new();
    for item in std::mem::take(&mut block.items) {
        let ImplItem::Fn(mut method) = item else {
            kept.push(item);
            continue;
        };
        if method.sig.ident == "render" {
            render = Some(method);
        } else if method.sig.ident == "ttl" && args.persistent {
            ttl = Some(method);
        } else if take_on_timeout(&mut method, &mut errors) {
            if args.persistent {
                errors.at(
                    method.sig.ident.span(),
                    "a persistent View has no timeout; use `fn ttl(&self)` and `remove_on_expiry`",
                );
            }
            if on_timeout.is_some() || args.disable_on_timeout.is_some() {
                errors.at(
                    method.sig.ident.span(),
                    "a View has one `#[on_timeout]` method; without `disable_on_timeout`, call \
                     `ctx.disable(self).await` in it",
                );
            }
            on_timeout = Some(method.sig.ident.clone());
            kept.push(ImplItem::Fn(method));
        } else if take_check(&mut method, &mut errors) {
            let name = &method.sig.ident;
            if check.is_some() {
                errors.at(name.span(), "a View has one `#[check]` method");
            }
            let wait = method.sig.asyncness.map(|_| quote!(.await));
            check = Some(quote!(<#self_ty>::#name(self, __ctx) #wait));
            kept.push(ImplItem::Fn(method));
        } else {
            if let Some(action) = read_action(&mut method, &mut errors) {
                actions.push(action);
            }
            kept.push(ImplItem::Fn(method));
        }
    }
    block.items = kept;
    let Some(mut render) = render else {
        errors.at(
            self_ty.span(),
            "a `#[view]` block needs `fn render(&self, ui: &mut Ui<Self>)`",
        );
        return errors
            .0
            .map(|error| broken(&error, &args, &block, &type_name, &actions))
            .unwrap_or_default();
    };
    if actions.is_empty() {
        errors.at(
            self_ty.span(),
            "a `#[view]` block needs at least one `#[action] async fn`",
        );
    }
    for (index, action) in actions.iter().enumerate() {
        if actions[..index]
            .iter()
            .any(|other| other.variant == action.variant)
        {
            errors.at(
                action.method.span(),
                format!(
                    "two actions are both named `{}` in the generated enum; rename one",
                    action.variant
                ),
            );
        }
    }
    if let Some(error) = errors.0 {
        return broken(&error, &args, &block, &type_name, &actions);
    }

    let krate = &args.krate;
    let private = quote!(#krate::__private);
    let enum_name = format_ident!("{}Action", type_name);
    let enum_doc = format!("The actions of the View [`{type_name}`], one per `#[action]` method.");
    let variants = actions.iter().map(|action| {
        let variant = &action.variant;
        let docs = &action.docs;
        let fallback = format!("Runs [`{type_name}::{}`].", action.method);
        let data = fields(&action.data);
        if docs.is_empty() {
            quote!(#[doc = #fallback] #variant #data)
        } else {
            quote!(#(#docs)* #variant #data)
        }
    });
    // An action's data need not be `Copy`, `Eq` or `Hash`.
    let derives = if actions.iter().all(|action| action.data.is_empty()) {
        quote!(Clone, Copy, Debug, PartialEq, Eq, Hash)
    } else {
        quote!(Clone, Debug, PartialEq)
    };
    let action_impl = view_action_impl(
        &enum_name,
        &actions
            .iter()
            .map(|action| ActionText {
                variant: action.variant.clone(),
                text: action.text.clone(),
                data: action.data.clone(),
            })
            .collect::<Vec<_>>(),
        &private,
    );
    let arms = actions.iter().map(|action| {
        let variant = &action.variant;
        let method = &action.method;
        let names: Vec<Ident> = (0..action.extractors.len())
            .map(|index| format_ident!("__extracted{}", index))
            .collect();
        let types = &action.extractors;
        let data = data_names(action.data.len());
        let pattern = (!data.is_empty()).then(|| quote!((#(#data),*)));
        quote! {
            #enum_name::#variant #pattern => {
                #(
                    let #names: #types =
                        <#types as #private::Extract>::extract(&__ctx).await?;
                )*
                let __result = <#self_ty>::#method(self, __ctx, #(#data,)* #(#names),*).await;
                ::core::result::Result::map_err(
                    __result,
                    ::core::convert::Into::<#private::Error>::into,
                )
            }
        }
    });
    // A method that takes data names no action by itself.
    let named = actions.iter().filter(|action| action.data.is_empty());
    let table = named.map(|action| {
        let variant = &action.variant;
        let method = &action.method;
        quote! {
            if __method == #private::type_id_of(&<#self_ty>::#method) {
                return ::core::option::Option::Some(#enum_name::#variant);
            }
        }
    });
    // `render` keeps its signature and body; only its visibility goes, as
    // trait items have none.
    render.vis = syn::Visibility::Inherited;
    let persistent = args.persistent.then(|| {
        let name = args
            .name
            .clone()
            .unwrap_or_else(|| LitStr::new(&type_name.to_string(), type_name.span()));
        let version = args
            .version
            .as_ref()
            .map(|version| quote!(const VERSION: u32 = #version;));
        let state_in_kv = args.state_in_kv.then(|| {
            quote!(
                const STATE_IN_KV: bool = true;
            )
        });
        let remove = args.remove_on_expiry.then(|| {
            quote!(
                const REMOVE_ON_EXPIRY: bool = true;
            )
        });
        let ttl = ttl.map(|mut ttl| {
            ttl.vis = syn::Visibility::Inherited;
            ttl
        });
        quote! {
            impl #private::PersistentView for #self_ty {
                const NAME: &'static str = #name;
                #version
                #state_in_kv
                #remove
                #ttl
            }
        }
    });

    let timeout = args.timeout.as_ref().map(|timeout| {
        quote! {
            fn timeout(&self) -> ::core::option::Option<::core::time::Duration> {
                #[allow(unused_imports)]
                use #private::{days, hours, mins, ms, secs};
                ::core::option::Option::Some(#timeout)
            }
        }
    });
    let closed = match &on_timeout {
        Some(method) => Some(quote! {
            ::core::result::Result::map_err(
                <#self_ty>::#method(self, __ctx).await,
                ::core::convert::Into::<#private::Error>::into,
            )
        }),
        None => args
            .disable_on_timeout
            .map(|_| quote!(__ctx.disable(self).await)),
    };
    let on_timeout = closed.map(|closed| {
        quote! {
            async fn on_timeout(&mut self, __ctx: #private::ViewTimeout) -> #private::Result {
                #closed
            }
        }
    });

    let check = check.map(|check| {
        quote! {
            async fn check(&mut self, __ctx: &#private::ComponentCtx) -> #private::Result {
                ::core::result::Result::map_err(
                    #check,
                    ::core::convert::Into::<#private::Error>::into,
                )
            }
        }
    });

    quote! {
        #[doc = #enum_doc]
        #[derive(#derives)]
        pub enum #enum_name {
            #(#variants,)*
        }

        #action_impl

        #block

        impl #private::View for #self_ty {
            type Action = #enum_name;

            #render

            async fn on_action(
                &mut self,
                __ctx: #private::ComponentCtx,
                __action: #enum_name,
            ) -> #private::Result {
                match __action {
                    #(#arms)*
                }
            }

            fn action_of(
                __method: ::core::any::TypeId,
            ) -> ::core::option::Option<#enum_name> {
                #(#table)*
                ::core::option::Option::None
            }

            #check

            #timeout

            #on_timeout
        }

        #persistent
    }
}

/// What the macro makes of a `block` with an `error`: the error, and beside it
/// the methods of the block, the enum of the actions and impls that never run,
/// so that the uses of the View elsewhere are not errors too.
fn broken(
    error: &syn::Error,
    args: &Args,
    block: &ItemImpl,
    type_name: &Ident,
    actions: &[Action],
) -> TokenStream {
    let error = error.to_compile_error();
    if block.trait_.is_some() || !block.generics.params.is_empty() {
        return error;
    }
    let krate = &args.krate;
    let private = quote!(#krate::__private);
    let self_ty = &block.self_ty;
    let enum_name = format_ident!("{}Action", type_name);
    // Two actions with one name are an error of their own.
    let mut variants: Vec<&Action> = Vec::new();
    for action in actions {
        if variants.iter().all(|other| other.variant != action.variant) {
            variants.push(action);
        }
    }
    let variants = variants.iter().map(|action| {
        let variant = &action.variant;
        let data = fields(&action.data);
        quote!(#variant #data)
    });
    let persistent = args.persistent.then(|| {
        quote! {
            impl #private::PersistentView for #self_ty {
                const NAME: &'static str = "";
            }
        }
    });
    quote! {
        #error

        #[allow(dead_code, missing_docs)]
        #[derive(Clone, Debug, PartialEq)]
        pub enum #enum_name {
            #(#variants,)*
        }

        impl #private::ViewAction for #enum_name {
            fn write(&self, _: &mut ::std::string::String) {
                ::core::unimplemented!()
            }

            fn parse(_: &str) -> ::core::option::Option<Self> {
                ::core::unimplemented!()
            }
        }

        #[allow(dead_code)]
        #block

        impl #private::View for #self_ty {
            type Action = #enum_name;

            fn render(&self, _: &mut #krate::interaction::view::Ui<Self>) {
                ::core::unimplemented!()
            }

            async fn on_action(
                &mut self,
                _: #private::ComponentCtx,
                _: #enum_name,
            ) -> #private::Result {
                ::core::unimplemented!()
            }
        }

        #persistent
    }
}

/// A variant of an action enum: its custom ID text and what it carries.
struct ActionText {
    variant: Ident,
    text: String,
    data: Vec<Type>,
}

/// The fields of a variant that carries `data`.
fn fields(data: &[Type]) -> Option<TokenStream> {
    (!data.is_empty()).then(|| quote!((#(#data),*)))
}

/// Names for `count` pieces of an action's data.
fn data_names(count: usize) -> Vec<Ident> {
    (0..count)
        .map(|index| format_ident!("__data{}", index))
        .collect()
}

/// `impl ViewAction` for the enum `name` with `variants`: the variant's text,
/// then its data after dots.
fn view_action_impl(name: &Ident, variants: &[ActionText], private: &TokenStream) -> TokenStream {
    let writes = variants.iter().map(|action| {
        let ActionText {
            variant,
            text,
            data,
        } = action;
        let names = data_names(data.len());
        let pattern = (!names.is_empty()).then(|| quote!((#(#names),*)));
        quote! {
            Self::#variant #pattern => {
                out.push_str(#text);
                #(
                    out.push('.');
                    #private::IdSegment::write(#names, out);
                )*
            }
        }
    });
    let reads = variants.iter().filter(|action| action.data.is_empty());
    let reads = reads.map(|ActionText { variant, text, .. }| {
        quote! {
            if __text == #text {
                return ::core::option::Option::Some(Self::#variant);
            }
        }
    });
    let data_reads = variants.iter().filter(|action| !action.data.is_empty());
    let data_reads = data_reads.map(|action| {
        let ActionText {
            variant,
            text,
            data,
        } = action;
        let start = format!("{text}.");
        let count = data.len();
        quote! {
            if let ::core::option::Option::Some(__rest) = __text.strip_prefix(#start) {
                // The last piece takes what is left, dots included.
                let mut __parts = __rest.splitn(#count, '.');
                return ::core::option::Option::Some(Self::#variant(
                    #(<#data as #private::IdSegment>::parse(__parts.next()?)?),*
                ));
            }
        }
    });
    quote! {
        impl #private::ViewAction for #name {
            fn write(&self, out: &mut ::std::string::String) {
                match self {
                    #(#writes)*
                }
            }

            fn parse(__text: &str) -> ::core::option::Option<Self> {
                #(#reads)*
                #(#data_reads)*
                ::core::option::Option::None
            }
        }
    }
}

/// `#[derive(ViewAction)]` on an enum.
pub(crate) fn expand_derive(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<DeriveInput>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let mut errors = Errors::default();
    let mut krate: Path = syn::parse_quote!(::rda);
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("view_action"))
    {
        let parsed = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("unknown `#[view_action]` key; expected crate"))
            }
        });
        if let Err(error) = parsed {
            errors.push(error);
        }
    }
    let Data::Enum(data) = &input.data else {
        return syn::Error::new(
            input.ident.span(),
            "`ViewAction` can be derived for enums only",
        )
        .to_compile_error();
    };
    if !input.generics.params.is_empty() {
        errors.at(
            input.generics.span(),
            "a `ViewAction` enum cannot be generic",
        );
    }
    if data.variants.is_empty() {
        errors.at(input.ident.span(), "a `ViewAction` enum needs a variant");
    }
    let mut variants = Vec::new();
    for variant in &data.variants {
        if matches!(variant.fields, Fields::Named(_)) {
            errors.at(
                variant.fields.span(),
                "a `ViewAction` variant carries its data without names: `Cell(u8, u8)`",
            );
        }
        variants.push(ActionText {
            variant: variant.ident.clone(),
            text: snake_case(&variant.ident.to_string()),
            data: variant
                .fields
                .iter()
                .map(|field| field.ty.clone())
                .collect(),
        });
    }
    if let Some(error) = errors.0 {
        return error.to_compile_error();
    }
    view_action_impl(&input.ident, &variants, &quote!(#krate::__private))
}

/// `#[action]` outside a `#[view]` block: the attribute is only read there.
pub(crate) fn expand_stray_action(item: TokenStream) -> TokenStream {
    let error = syn::Error::new(
        Span::call_site(),
        "`#[action]` marks a method of a `#[view]` impl block; put `#[view]` on the block",
    )
    .to_compile_error();
    quote!(#error #item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_names_become_variants() {
        assert_eq!(pascal_case("inc"), "Inc");
        assert_eq!(pascal_case("inc_by_two"), "IncByTwo");
        assert_eq!(pascal_case("_private"), "Private");
    }

    #[test]
    fn a_key_given_twice_is_refused() {
        let output = expand(
            quote!(timeout = mins(1), timeout = mins(5)),
            quote!(
                impl Counter {}
            ),
        )
        .to_string();
        assert!(output.contains("`timeout` is given twice"), "{output}");
    }

    #[test]
    fn a_view_expands_to_an_enum_and_impls() {
        let output = expand(
            quote!(persistent, name = "counter"),
            quote! {
                impl Counter {
                    fn render(&self, ui: &mut Ui<Self>) {}
                    /// Adds one.
                    #[action]
                    async fn inc(&mut self, ctx: ComponentCtx) -> Result { Ok(()) }
                    #[action]
                    async fn reset_all(&mut self, ctx: ComponentCtx, State(db): State<Db>) -> Result { Ok(()) }
                    fn ttl(&self) -> Duration { todo!() }
                }
            },
        )
        .to_string();
        assert!(output.contains("pub enum CounterAction"), "{output}");
        assert!(output.contains("ResetAll"), "{output}");
        assert!(output.contains("\"reset_all\""), "{output}");
        assert!(
            output.contains("impl :: rda :: __private :: PersistentView"),
            "{output}"
        );
        assert!(
            output.contains("const NAME : & 'static str = \"counter\""),
            "{output}"
        );
        assert!(!output.contains("# [action]"), "{output}");
    }

    #[test]
    fn broken_blocks_are_reported() {
        let output = expand(
            TokenStream::new(),
            quote! {
                impl Counter {
                    #[action]
                    fn inc(&self) {}
                }
            },
        )
        .to_string();
        assert!(output.contains("fn render"), "{output}");

        let output = expand(
            quote!(version = 2),
            quote! {
                impl Counter {
                    fn render(&self, ui: &mut Ui<Self>) {}
                    #[action]
                    fn inc(&self) {}
                }
            },
        )
        .to_string();
        assert!(output.contains("needs `#[view(persistent)]`"), "{output}");
        assert!(output.contains("must be an `async fn`"), "{output}");
        assert!(output.contains("`&mut self` first"), "{output}");
    }

    #[test]
    fn a_broken_block_keeps_its_methods_and_is_still_a_view() {
        let output = expand(
            quote!(persistent),
            quote! {
                impl Counter {
                    fn render(&self, ui: &mut Ui<Self>) { ui.button("+1", Self::inc); }
                    #[action]
                    async fn inc(&self, ctx: ComponentCtx) -> Result { Ok(()) }
                    #[action(by)]
                    async fn add(&mut self, ctx: ComponentCtx, by: u8) -> Result { Ok(()) }
                    pub fn new() -> Self { Self { count: 0 } }
                }
            },
        )
        .to_string();
        assert!(output.contains("`&mut self` first"), "{output}");
        assert!(output.contains("pub fn new ()"), "{output}");
        assert!(!output.contains("# [action"), "{output}");
        // What the other code of the bot uses.
        for part in [
            "enum CounterAction { Inc , Add (u8) , }",
            "__private :: ViewAction for CounterAction",
            "__private :: View for Counter",
            "__private :: PersistentView for Counter",
        ] {
            assert!(output.contains(part), "{part}: {output}");
        }
        // The body of `render` could name the broken method.
        assert!(!output.contains("ui . button"), "{output}");
    }

    #[test]
    fn timeouts_go_into_the_view_impl() {
        let view = |attr: TokenStream, hook: TokenStream| {
            let output = expand(
                attr,
                quote! {
                    impl Counter {
                        fn render(&self, ui: &mut Ui<Self>) {}
                        #[action]
                        async fn inc(&mut self, ctx: ComponentCtx) -> Result { Ok(()) }
                        #hook
                    }
                },
            );
            output.to_string()
        };
        let hook = quote! {
            #[on_timeout]
            async fn closed(&mut self, ctx: ViewTimeout) -> Result { Ok(()) }
        };
        let output = view(quote!(timeout = mins(2), disable_on_timeout), quote!());
        assert!(output.contains("Some (mins (2))"), "{output}");
        assert!(output.contains("__ctx . disable (self)"), "{output}");
        let output = view(quote!(), hook.clone());
        assert!(output.contains(":: closed (self , __ctx)"), "{output}");
        assert!(!output.contains("# [on_timeout]"), "{output}");
        let output = view(quote!(disable_on_timeout), hook.clone());
        assert!(output.contains("one `#[on_timeout]` method"), "{output}");
        let output = view(quote!(persistent, timeout = mins(2)), hook);
        assert!(output.contains("has no timeout"), "{output}");
        let output = view(
            quote!(),
            quote! {
                #[on_timeout]
                async fn closed(&mut self, ctx: ViewTimeout) {}
            },
        );
        assert!(output.contains("must return `Result`"), "{output}");
    }

    #[test]
    fn derived_actions_use_snake_case_names() {
        let output = expand_derive(quote!(
            enum Step {
                Next,
                GoBack,
            }
        ))
        .to_string();
        assert!(output.contains("\"go_back\""), "{output}");
        let output = expand_derive(quote!(
            enum Step {
                Page(u32),
            }
        ))
        .to_string();
        assert!(output.contains("push_str (\"page\")"), "{output}");
        assert!(output.contains("IdSegment :: write (__data0"), "{output}");
    }
}
