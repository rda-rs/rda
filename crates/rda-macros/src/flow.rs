//! `#[flow]`: an `async fn(Flow, ..) -> Result` becomes a unit struct
//! implementing `IntoFlow`, which `ClientBuilder::flows` and
//! `Ctx::start_flow` take.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Expr, FnArg, ItemFn, LitInt, LitStr, Path};

use crate::command::{Errors, Seen, private, stub};

/// The parsed `#[flow(..)]` keys.
struct Args {
    name: Option<LitStr>,
    version: Option<LitInt>,
    idle: Option<Expr>,
    ttl: Option<Expr>,
    shared: bool,
    krate: Path,
}

const KEYS: &str = "name, version, idle, ttl, shared or crate";

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let mut args = Args {
        name: None,
        version: None,
        idle: None,
        ttl: None,
        shared: false,
        krate: syn::parse_quote!(::rda),
    };
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let key = meta.path.get_ident().map(ToString::to_string);
        match key.as_deref() {
            Some("name") => args.name = Some(meta.value()?.parse()?),
            Some("version") => args.version = Some(meta.value()?.parse()?),
            Some("idle") => args.idle = Some(meta.value()?.parse()?),
            Some("ttl") => args.ttl = Some(meta.value()?.parse()?),
            Some("shared") => args.shared = true,
            Some("crate") => args.krate = meta.value()?.parse()?,
            _ => return Err(meta.error(format!("unknown `#[flow]` key; expected {KEYS}"))),
        }
        Ok(())
    });
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    let function = match syn::parse2::<ItemFn>(item) {
        Ok(function) => function,
        Err(error) => return error.to_compile_error(),
    };
    let (vis, ident) = (function.vis.clone(), function.sig.ident.clone());
    let output = generate(&args, function, &mut errors);
    match errors.0 {
        Some(error) => {
            let private = private(&args.krate);
            let imp = quote! {
                impl #private::IntoFlow for #ident {
                    fn into_flow(self) -> #private::FlowDef {
                        ::core::unimplemented!()
                    }
                }
            };
            stub(&error, &vis, &ident, &imp)
        }
        None => output,
    }
}

fn generate(args: &Args, mut function: ItemFn, errors: &mut Errors) -> TokenStream {
    let ident = function.sig.ident.clone();
    let own_name_taken = crate::own_name::is_taken(&function.sig);
    if function.sig.asyncness.is_none() {
        errors.at(function.sig.span(), "a `#[flow]` must be an `async fn`");
    }
    crate::command::check_returns_result(&function.sig, "a `#[flow]`", errors);
    crate::command::check_context(function.sig.inputs.first(), errors);
    if !function.sig.generics.params.is_empty() {
        errors.at(
            function.sig.generics.span(),
            "a `#[flow]` cannot be generic",
        );
    }
    let mut extracted = Vec::new();
    for (index, input) in function.sig.inputs.iter().enumerate() {
        match input {
            FnArg::Typed(_) if index == 0 => {}
            FnArg::Typed(typed) => {
                extracted.push((format_ident!("__arg{index}"), typed.ty.clone()))
            }
            FnArg::Receiver(receiver) => {
                errors.at(receiver.span(), "a `#[flow]` cannot take `self`");
            }
        }
    }
    if function.sig.inputs.is_empty() {
        errors.at(
            function.sig.span(),
            "a `#[flow]` takes the `Flow` first: `flow: Flow`, then `State<T>` parameters",
        );
    }
    let name = match &args.name {
        Some(name) => {
            let text = name.value();
            let valid = (1..=32).contains(&text.len())
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if !valid {
                errors.at(
                    name.span(),
                    "a flow name is 1 to 32 ASCII letters, digits, `_` or `-`",
                );
            }
            name.clone()
        }
        None => LitStr::new(
            ident.to_string().trim_start_matches("r#"),
            Span::call_site(),
        ),
    };
    let version = match &args.version {
        Some(version) => match version.base10_parse::<u32>() {
            Ok(value) if value >= 1 => value,
            _ => {
                errors.at(version.span(), "a flow version is a whole number from 1");
                1
            }
        },
        None => 1,
    };

    let krate = &args.krate;
    let private = private(krate);
    let mut builder = quote!(#private::FlowBuilder::new(#name, #version));
    if let Some(idle) = &args.idle {
        builder = quote!(#builder.idle(#idle));
    }
    if let Some(ttl) = &args.ttl {
        builder = quote!(#builder.ttl(#ttl));
    }
    if args.shared {
        builder = quote!(#builder.shared());
    }
    let (names, types): (Vec<_>, Vec<_>) = extracted.into_iter().unzip();

    let vis = function.vis.clone();
    let docs: Vec<_> = function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .cloned()
        .collect();
    function.sig.ident = format_ident!("run", span = ident.span());
    function.vis = syn::parse_quote!(pub);
    // Every value it takes is a parameter.
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));

    let imp = quote! {
        impl #ident {
            #function
        }

        impl #private::IntoFlow for #ident {
            fn into_flow(self) -> #private::FlowDef {
                #[allow(unused_imports)]
                use #private::{days, hours, mins, ms, secs};
                #builder.run(|flow: #private::Flow| async move {
                    #(let #names = <#types as #private::ContextParam>::context_param(&flow)?;)*
                    #ident::run(flow, #(#names),*)
                        .await
                        .map_err(::core::convert::Into::<#private::Error>::into)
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
    use super::*;

    #[test]
    fn keys_and_parameters_are_read() {
        let item = quote!(
            async fn ticket(flow: Flow, State(db): State<Db>) -> Result {
                Ok(())
            }
        );
        let output = expand(
            quote!(version = 2, idle = mins(5), ttl = hours(1), shared),
            item.clone(),
        )
        .to_string();
        assert!(
            output.contains("FlowBuilder :: new (\"ticket\" , 2u32)"),
            "{output}"
        );
        assert!(output.contains(". idle (mins (5))"), "{output}");
        assert!(output.contains(". ttl (hours (1))"), "{output}");
        assert!(output.contains(". shared ()"), "{output}");
        assert!(output.contains("< State < Db > as"), "{output}");
        let output = expand(quote!(name = "support-ticket"), item.clone()).to_string();
        assert!(output.contains("\"support-ticket\" , 1u32"), "{output}");
        for (attr, message) in [
            (quote!(version = 0), "from 1"),
            (quote!(name = "a b"), "flow name"),
            (quote!(timeout = secs(1)), "unknown `#[flow]` key"),
            (
                quote!(shared, idle = mins(1), idle = mins(2)),
                "`idle` is given twice",
            ),
        ] {
            let output = expand(attr, item.clone()).to_string();
            assert!(output.contains(message), "{output}");
        }
        let output = expand(
            quote!(),
            quote!(
                fn plain(flow: Flow) -> Result {
                    Ok(())
                }
            ),
        )
        .to_string();
        assert!(output.contains("must be an `async fn`"), "{output}");
        // Its uses elsewhere are no errors of their own.
        assert!(output.contains("struct plain ;"), "{output}");
        assert!(output.contains("IntoFlow for plain"), "{output}");
    }
}
