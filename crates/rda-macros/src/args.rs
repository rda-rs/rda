//! `#[derive(Args)]`: a struct whose named fields are options, read as a
//! group and flattened into the commands that take it as a parameter.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Path};

use crate::command::{
    Errors, OptionParam, check_description, check_option_type, check_slash_name, completer_arms,
    doc_description, duration_bounds, file_type_check, option_spec, parse_option_attr, prefix_arg,
    prefix_bounds,
};
use crate::limits::COMMAND_OPTIONS;

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<DeriveInput>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let mut errors = Errors::default();
    let mut krate: Path = syn::parse_quote!(::rda);
    let mut prefix = false;
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("args"))
    {
        let result = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
                Ok(())
            } else if meta.path.is_ident("prefix") {
                prefix = true;
                Ok(())
            } else {
                Err(meta.error("unknown `#[args]` key; expected prefix or crate"))
            }
        });
        if let Err(error) = result {
            errors.push(error);
        }
    }
    let output = generate(&input, &krate, prefix, &mut errors);
    match errors.0 {
        Some(error) => broken(&error, &input, &krate, prefix),
        None => output,
    }
}

/// What the derive makes of a struct with an `error`: the error, and beside
/// it impls that never run, so that the commands taking the struct are not
/// errors too.
fn broken(error: &syn::Error, input: &DeriveInput, krate: &Path, prefix: bool) -> TokenStream {
    let error = error.to_compile_error();
    if !input.generics.params.is_empty() {
        return error;
    }
    let ident = &input.ident;
    let private = quote!(#krate::__private);
    let prefix = prefix.then(|| {
        quote! {
            impl #private::PrefixGroup for #ident {
                fn group_usage() -> ::std::vec::Vec<#private::PrefixArg> {
                    ::core::unimplemented!()
                }

                fn group_read<'a>(
                    _: &'a #private::Ctx,
                    _: &'a mut #private::PrefixText<'_>,
                ) -> #private::BoxFuture<'a, #private::Result<Self>> {
                    ::core::unimplemented!()
                }
            }
        }
    });
    quote! {
        #error

        impl #private::Args for #ident {
            fn options() -> ::std::vec::Vec<#private::CommandOption> {
                ::core::unimplemented!()
            }

            fn read(_: &#private::Options<'_>) -> #private::Result<Self> {
                ::core::unimplemented!()
            }
        }

        #prefix
    }
}

fn generate(input: &DeriveInput, krate: &Path, prefix: bool, errors: &mut Errors) -> TokenStream {
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => {
                errors.at(
                    input.ident.span(),
                    "`Args` needs a struct with named fields",
                );
                return TokenStream::new();
            }
        },
        _ => {
            errors.at(
                input.ident.span(),
                "`Args` can only be derived for a struct",
            );
            return TokenStream::new();
        }
    };
    if !input.generics.params.is_empty() {
        errors.at(input.generics.span(), "an `Args` struct cannot be generic");
    }

    let mut options = Vec::new();
    for field in fields {
        let Some(ident) = field.ident.clone() else {
            continue;
        };
        let mut option = OptionParam::new(ident, field.ty.clone(), field.span());
        if let Some(desc) = doc_description(&field.attrs) {
            option.desc = desc;
        }
        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("option"))
        {
            if let Err(error) = parse_option_attr(attr, &mut option) {
                errors.push(error);
            }
        }
        if let Some(key) = option.prefix_key() {
            errors.at(
                option.span,
                format!("`{key}` is for parameters of prefix commands, not `Args` fields"),
            );
        }
        check_slash_name(&option.name, option.span, errors);
        check_description(&option.desc, option.span, errors);
        check_option_type(&option, errors);
        options.push(option);
    }
    if options.len() > COMMAND_OPTIONS {
        errors.at(
            input.ident.span(),
            format!("a command has at most {COMMAND_OPTIONS} options"),
        );
    }

    let ident = &input.ident;
    let private = quote!(#krate::__private);
    let prefix = prefix.then(|| prefix_group(input, &options, krate));
    let specs = options.iter().map(|option| option_spec(option, krate));
    let reads = options.iter().map(|option| {
        let OptionParam { binding, name, .. } = option;
        let ty = option.read_ty();
        let check = file_type_check(option, krate);
        let bounds = duration_bounds(option, &private);
        let known = option
            .choices()
            .map(|choices| choices.known(option, &private));
        let fill = option.fill_default();
        if check.is_none() && bounds.is_none() && known.is_none() && fill.is_none() {
            return quote!(#binding: options.get::<#ty>(#name)?);
        }
        quote!(#binding: {
            let #binding = options.get::<#ty>(#name)?;
            #check
            #bounds
            #known
            #fill
            #binding
        })
    });
    let arms = completer_arms(&options, krate);
    let names: Vec<_> = options
        .iter()
        .filter(|option| option.autocomplete.is_some())
        .map(|option| &option.name)
        .collect();
    let unchecked: Vec<_> = options
        .iter()
        .filter(|option| option.unchecked())
        .map(|option| &option.name)
        .collect();
    let unchecked = (!unchecked.is_empty()).then(|| {
        quote! {
            fn autocomplete_unchecked(option: &str) -> bool {
                [#(#unchecked),*].contains(&option)
            }
        }
    });
    let complete = (!arms.is_empty()).then(|| {
        quote! {
            fn complete<'a>(
                interaction: &'a #krate::__private::AutocompleteCtx,
                focused: &'a #krate::__private::Focused,
            ) -> ::core::option::Option<
                #krate::__private::BoxFuture<
                    'a,
                    #krate::__private::Result<::std::vec::Vec<#krate::__private::Suggestion>>,
                >,
            > {
                if ![#(#names),*].contains(&focused.name.as_str()) {
                    return ::core::option::Option::None;
                }
                let focused = ::core::option::Option::Some(focused);
                ::core::option::Option::Some(::std::boxed::Box::pin(async move {
                    let found: ::core::option::Option<::std::vec::Vec<#krate::__private::Suggestion>> =
                        match focused {
                            #(#arms)*
                            _ => ::core::option::Option::None,
                        };
                    ::core::result::Result::Ok(found.unwrap_or_default())
                }))
            }
        }
    });

    quote! {
        impl #krate::__private::Args for #ident {
            fn options() -> ::std::vec::Vec<#krate::__private::CommandOption> {
                ::std::vec![#(#specs),*]
            }

            fn read(
                options: &#krate::__private::Options<'_>,
            ) -> #krate::__private::Result<Self> {
                ::core::result::Result::Ok(Self { #(#reads),* })
            }

            #complete

            #unchecked
        }

        #prefix
    }
}

/// The impl that reads the fields from a message (`#[args(prefix)]`).
fn prefix_group(input: &DeriveInput, options: &[OptionParam], krate: &Path) -> TokenStream {
    let ident = &input.ident;
    let private = quote!(#krate::__private);
    let usage = options.iter().map(|option| prefix_arg(option, &private));
    let fields = options.iter().map(|option| &option.binding);
    let reads = options.iter().map(|option| {
        let binding = &option.binding;
        let ty = option.read_ty();
        if let Some(choices) = option.choices() {
            // The command may have parameters after the group.
            let read = choices.read(option, &quote!(__args), false, &private);
            let fill = option.fill_default();
            return quote!(let #binding: #ty = #read; #fill);
        }
        let files = file_type_check(option, krate);
        let bounds = prefix_bounds(option, &private);
        let fill = option.fill_default();
        quote! {
            let #binding: #ty =
                <#ty as #private::PrefixParam<_>>::prefix_read(__ctx, __args).await?;
            #files #bounds #fill
        }
    });
    quote! {
        impl #private::PrefixGroup for #ident {
            fn group_usage() -> ::std::vec::Vec<#private::PrefixArg> {
                ::std::vec::Vec::<::std::vec::Vec<#private::PrefixArg>>::from([#(#usage),*])
                    .concat()
            }

            fn group_read<'a>(
                __ctx: &'a #private::Ctx,
                __args: &'a mut #private::PrefixText<'_>,
            ) -> #private::BoxFuture<'a, #private::Result<Self>> {
                ::std::boxed::Box::pin(async move {
                    #(#reads)*
                    ::core::result::Result::Ok(Self { #(#fields),* })
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_struct_is_still_a_group() {
        let output = expand(quote! {
            #[args(prefix)]
            struct Target {
                /// Who it is about
                #[option(rest)]
                user: &'static str,
            }
        })
        .to_string();
        assert!(output.contains("`rest` is for parameters"), "{output}");
        assert!(
            output.contains("write `String` instead of `&str`"),
            "{output}"
        );
        for part in [
            "__private :: Args for Target",
            "__private :: PrefixGroup for Target",
        ] {
            assert!(output.contains(part), "{part}: {output}");
        }
    }

    #[test]
    fn a_doc_comment_describes_a_field() {
        let output = expand(quote! {
            struct Target {
                /// Who it
                /// is about
                user: UserId,
            }
        })
        .to_string();
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains("\"Who it is about\""), "{output}");
        assert!(!output.contains("PrefixGroup"), "{output}");
    }
}
