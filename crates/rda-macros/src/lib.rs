//! Procedural macros for RDA (`#[command]`, `#[component]`, `#[derive(Modal)]` and others). Use them through the `rda` crate.
//!
//! The macros are documented where the `rda` crate re-exports them; the
//! code they generate refers to `rda`, so depend on `rda`, not on this
//! crate.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod args;
mod choice;
mod command;
mod component;
mod flow;
mod group;
mod i18n;
mod inline_choices;
mod job;
mod main_fn;
mod modal;
mod naming;
mod own_name;
mod role_metadata;
mod settings;
mod skus;
mod task;
mod test;
mod view;

/// Discord limits the macros check at expansion time, generated from the same
/// source as `rda_model::limits` (a proc-macro cannot depend on the model
/// without compiling it twice).
#[allow(dead_code, reason = "some limits are for macros that come later")]
#[path = "generated/limits.rs"]
mod limits;

/// Turns an async function into a command; see `rda::command` for the
/// documentation.
#[proc_macro_attribute]
pub fn command(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    command::expand(attr.into(), item.into()).into()
}

/// Makes a fieldless enum a slash command option with predefined choices;
/// see `rda::Choice` for the documentation.
#[proc_macro_derive(Choice, attributes(choice))]
pub fn derive_choice(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    choice::expand(input.into()).into()
}

/// Makes a struct the values of an application's linked roles; see
/// `rda::RoleConnectionMetadata` for the documentation.
#[proc_macro_derive(RoleConnectionMetadata, attributes(meta))]
pub fn derive_role_connection_metadata(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    role_metadata::expand(input.into()).into()
}

/// Makes a struct a group of options; see `rda::Args` for the
/// documentation.
#[proc_macro_derive(Args, attributes(option, args))]
pub fn derive_args(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    args::expand(input.into()).into()
}

/// Makes a unit struct a slash command made of subcommands; see
/// `rda::group` for the documentation.
#[proc_macro_attribute]
pub fn group(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    group::expand(attr.into(), item.into()).into()
}

/// Makes an `async fn` a component routed by its custom ID template; see
/// `rda::component` for the documentation.
#[proc_macro_attribute]
pub fn component(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    component::expand(attr.into(), item.into(), component::Routed::Component).into()
}

/// Makes an `async fn` a modal submission handler routed by its custom ID
/// template; see `rda::modal` for the documentation.
#[proc_macro_attribute]
pub fn modal(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    component::expand(attr.into(), item.into(), component::Routed::Modal).into()
}

/// Makes an inherent impl block a View with typed actions; see
/// `rda::view` for the documentation.
#[proc_macro_attribute]
pub fn view(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    view::expand(attr.into(), item.into()).into()
}

/// Marks a method of a `#[view]` block as an action; see `rda::action`
/// for the documentation. Outside such a block it is an error.
#[proc_macro_attribute]
pub fn action(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let _ = attr;
    view::expand_stray_action(item.into()).into()
}

/// Implements `ViewAction` for an enum; see `rda::ViewAction`
/// for the documentation.
#[proc_macro_derive(ViewAction, attributes(view_action))]
pub fn derive_view_action(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    view::expand_derive(input.into()).into()
}

/// Makes a struct a typed modal form; see `rda::Modal` for the
/// documentation.
#[proc_macro_derive(Modal, attributes(modal, input))]
pub fn derive_modal(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    modal::expand(input.into()).into()
}

/// Turns an async function into a background job; see `rda::job` for the
/// documentation.
#[proc_macro_attribute]
pub fn job(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    job::expand(attr.into(), item.into()).into()
}

/// Turns an async function into a recurring task; see `rda::task` for the
/// documentation.
#[proc_macro_attribute]
pub fn task(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    task::expand(attr.into(), item.into()).into()
}

/// Turns an async function into a flow; see `rda::flow` for the
/// documentation.
#[proc_macro_attribute]
pub fn flow(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    flow::expand(attr.into(), item.into()).into()
}

/// Runs an `async fn main` on a multi-threaded runtime; see `rda::main`
/// for the documentation.
#[proc_macro_attribute]
pub fn main(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    main_fn::expand(attr.into(), item.into()).into()
}

/// Runs an `async fn` test on a runtime with a paused clock; see
/// `rda::test` for the documentation.
#[proc_macro_attribute]
pub fn test(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    test::expand(attr.into(), item.into()).into()
}

/// Generates typed translation keys from a folder of Fluent files; see
/// `rda::i18n!` for the documentation.
#[proc_macro]
pub fn i18n(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    i18n::expand(input.into()).into()
}

/// Makes a constant of each SKU in a `skus.lock` file; see
/// `rda::include_skus!` for the documentation.
#[proc_macro]
pub fn include_skus(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    skus::expand(input.into()).into()
}
