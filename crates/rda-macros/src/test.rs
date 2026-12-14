//! `#[rda::test]`: an async test on a runtime whose clock starts paused.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned as _;

/// Expands `#[rda::test]` on `item`.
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
            "#[rda::test] takes no arguments",
        ));
    }
    let function: syn::ItemFn = syn::parse2(item)?;
    let signature = &function.sig;
    if signature.asyncness.is_none() {
        return Err(syn::Error::new(
            signature.fn_token.span(),
            "#[rda::test] goes on an `async fn`",
        ));
    }
    if !signature.inputs.is_empty() {
        return Err(syn::Error::new(
            signature.inputs.span(),
            "a test function takes no parameters",
        ));
    }
    if !signature.generics.params.is_empty() {
        return Err(syn::Error::new(
            signature.generics.span(),
            "a test function cannot be generic",
        ));
    }
    let attributes = &function.attrs;
    let visibility = &function.vis;
    let name = &signature.ident;
    let output = &signature.output;
    let body = &function.block;
    Ok(quote! {
        #(#attributes)*
        #[::core::prelude::v1::test]
        #visibility fn #name() #output {
            ::rda::__test_runtime!().block_on(async move #body)
        }
    })
}
