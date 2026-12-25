//! Handlers with a parameter of their own name, such as
//! `async fn color(ctx: Ctx, color: String)`.
//!
//! The macros make a unit struct of a handler, and Rust reads a plain name in
//! a pattern as the unit struct of that name when there is one: `color:
//! String` would then not be a new variable but a comparison with the struct.
//! A variable may hide a function, though. So the code of such a handler goes
//! into a block with a function of the handler's name, which hides the value
//! of the struct there. Its type lives in another namespace and is still
//! found.
//!
//! The body of the handler stays as it is written, also where it uses the
//! name in a string (`format!("{color}")`).

use proc_macro2::{Ident, TokenStream};
use quote::quote;
use syn::ext::IdentExt;
use syn::{FnArg, Pat, Signature};

/// Whether a parameter of `sig`, or a name in the pattern of one
/// (`State(pages): State<Pages>`), is called like the function.
pub(crate) fn is_taken(sig: &Signature) -> bool {
    let own = sig.ident.unraw();
    sig.inputs
        .iter()
        .any(|input| matches!(input, FnArg::Typed(param) if binds(&param.pat, &own)))
}

/// Whether `pat` makes a variable called `name`.
fn binds(pat: &Pat, name: &Ident) -> bool {
    match pat {
        Pat::Ident(pat) => {
            pat.ident.unraw() == *name
                || pat
                    .subpat
                    .as_ref()
                    .is_some_and(|(_, inner)| binds(inner, name))
        }
        Pat::Or(pat) => pat.cases.iter().any(|case| binds(case, name)),
        Pat::Paren(pat) => binds(&pat.pat, name),
        Pat::Reference(pat) => binds(&pat.pat, name),
        Pat::Slice(pat) => pat.elems.iter().any(|element| binds(element, name)),
        Pat::Struct(pat) => pat.fields.iter().any(|field| binds(&field.pat, name)),
        Pat::Tuple(pat) => pat.elems.iter().any(|element| binds(element, name)),
        Pat::TupleStruct(pat) => pat.elems.iter().any(|element| binds(element, name)),
        Pat::Type(pat) => binds(&pat.pat, name),
        _ => false,
    }
}

/// `code`, the impls of the handler struct `ident`, where the handler's name
/// is free for a variable if `taken`; as it is otherwise.
pub(crate) fn free(ident: &Ident, taken: bool, code: TokenStream) -> TokenStream {
    if !taken {
        return code;
    }
    quote! {
        #[allow(non_local_definitions)]
        const _: () = {
            #[allow(dead_code)]
            fn #ident() {}

            #code
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::expand as command;
    use crate::component::{Routed, expand as routed};

    #[test]
    fn the_own_name_is_found_in_every_pattern() {
        let taken = |sig: TokenStream| is_taken(&syn::parse2(sig).unwrap());
        for sig in [
            quote!(async fn color(ctx: Ctx, color: String)),
            quote!(async fn color(ctx: Ctx, mut color: String)),
            quote!(async fn color(color: Ctx)),
            quote!(async fn pages(ctx: Ctx, State(pages): State<Pages>)),
            quote!(async fn pages(ctx: Ctx, State(Pages { pages, .. }): State<Pages>)),
            quote!(async fn pages(ctx: Ctx, State(Pages { list: pages }): State<Pages>)),
            quote!(async fn pages(ctx: Ctx, (first, pages): (A, B))),
            quote!(async fn r#type(ctx: Ctx, r#type: String)),
            quote!(async fn color(ctx: Ctx, r#color: String)),
        ] {
            assert!(taken(sig.clone()), "{sig}");
        }
        for sig in [
            quote!(async fn color(ctx: Ctx, colors: String)),
            quote!(async fn color(ctx: Ctx, State(paint): State<color>)),
            quote!(async fn pages(ctx: Ctx, State(Pages { pages: list }): State<Pages>)),
        ] {
            assert!(!taken(sig.clone()), "{sig}");
        }
    }

    /// Whether `output` hides the value of the struct `name` from the code of
    /// the handler, but not from the code around it.
    fn is_free(output: &TokenStream, name: &str) -> bool {
        let text = output.to_string();
        let Some((before, inside)) = text.split_once("const _ : () = {") else {
            return false;
        };
        before.contains(&format!("struct {name} ;"))
            && inside.contains(&format!("fn {name} () {{ }}"))
            && inside.contains(&format!("impl {name} "))
            && inside.contains(&format!("for {name} "))
    }

    #[test]
    fn every_handler_macro_frees_the_name() {
        let outputs = [
            command(
                quote!(desc = "Colors"),
                quote!(
                    async fn color(ctx: Ctx, color: String) -> Result {
                        Ok(())
                    }
                ),
            ),
            command(
                quote!(desc = "Colors", prefix),
                quote!(
                    async fn color(ctx: Ctx, color: String) -> Result {
                        Ok(())
                    }
                ),
            ),
            command(
                quote!(user_menu = "Color"),
                quote!(
                    async fn color(ctx: Ctx, Target(color): Target<User>) -> Result {
                        Ok(())
                    }
                ),
            ),
            routed(
                quote!("color:{color}"),
                quote!(
                    async fn color(ctx: ComponentCtx, color: u8) -> Result {
                        Ok(())
                    }
                ),
                Routed::Component,
            ),
            routed(
                quote!("color"),
                quote!(
                    async fn color(ctx: ModalCtx, color: Color) -> Result {
                        Ok(())
                    }
                ),
                Routed::Modal,
            ),
            crate::job::expand(
                quote!(),
                quote!(
                    async fn color(ctx: JobCtx, Job(color): Job<String>) -> Result {
                        Ok(())
                    }
                ),
            ),
            crate::task::expand(
                quote!(every = mins(5)),
                quote!(
                    async fn color(ctx: TaskCtx, State(color): State<Color>) -> Result {
                        Ok(())
                    }
                ),
            ),
            crate::flow::expand(
                quote!(),
                quote!(
                    async fn color(flow: Flow, State(color): State<Color>) -> Result {
                        Ok(())
                    }
                ),
            ),
        ];
        for output in outputs {
            assert!(!output.to_string().contains("compile_error"), "{output}");
            assert!(is_free(&output, "color"), "{output}");
        }
    }

    #[test]
    fn other_handlers_stay_as_they_were() {
        let output = command(
            quote!(desc = "Colors"),
            quote!(
                async fn paint(ctx: Ctx, color: String) -> Result {
                    Ok(())
                }
            ),
        )
        .to_string();
        assert!(!output.contains("fn paint ()"), "{output}");
    }
}
