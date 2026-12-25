//! `#[rda::main]`: an `async fn main` on a multi-threaded runtime, with the
//! process exit code taken from its result.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::spanned::Spanned as _;

/// Expands `#[rda::main]` on `item`.
pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    match try_expand(attr, item) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

fn try_expand(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    if !attr.is_empty() {
        return Err(syn::Error::new(
            attr.span(),
            "#[rda::main] takes no arguments",
        ));
    }
    let function: syn::ItemFn = syn::parse2(item)?;
    let signature = &function.sig;
    if signature.asyncness.is_none() {
        return Err(syn::Error::new(
            signature.fn_token.span(),
            "#[rda::main] goes on an `async fn`, such as `async fn main() -> rda::Result`",
        ));
    }
    if !signature.inputs.is_empty() {
        return Err(syn::Error::new(
            signature.inputs.span(),
            "the main function takes no parameters",
        ));
    }
    if !signature.generics.params.is_empty() || signature.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            signature.generics.span(),
            "the main function cannot be generic",
        ));
    }
    let attributes = &function.attrs;
    let visibility = &function.vis;
    let name = &signature.ident;
    let output = &signature.output;
    let body = &function.block;
    // The body becomes a nested async fn with the declared return type,
    // so `?` and `return` type-check against it, as in the original.
    let inner = format_ident!("__rda_{}", name);
    Ok(quote! {
        #(#attributes)*
        #visibility fn #name() -> ::std::process::ExitCode {
            async fn #inner() #output #body
            ::rda::__private::run_main_fn(#inner)
        }
    })
}
