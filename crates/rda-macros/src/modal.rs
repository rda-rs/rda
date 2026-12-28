//! `#[derive(Modal)]`: a struct with named fields becomes a typed modal
//! form. Each field is an input inside a label; the field name is the
//! input's custom ID. Texts are handled here, every other type by its
//! `ModalField` impl.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, LitStr, Path, Type};

use crate::command::{Errors, Seen, innermost_segment, parse_channel_types, parse_file_types};
use crate::limits::{
    LABEL, LABEL_DESCRIPTION, MODAL_COMPONENTS, MODAL_TITLE, TEXT_INPUT_PLACEHOLDER,
};

/// One field of the form.
struct Input {
    ident: syn::Ident,
    /// The type, for a field that is not a text.
    other: Option<Type>,
    optional: bool,
    label: Option<LitStr>,
    description: Option<LitStr>,
    placeholder: Option<LitStr>,
    paragraph: bool,
    min_length: Option<Expr>,
    max_length: Option<Expr>,
    /// `min` and `max`: of a number or a duration, or of how many values a
    /// `Vec` takes.
    min: Option<Expr>,
    max: Option<Expr>,
    /// `channel_types = [..]`, as the names of the `ChannelType` variants.
    channel_types: Vec<&'static str>,
    /// `types = [..]` of a file.
    file_types: Option<Vec<String>>,
}

/// Whether `ty` is a `Vec<..>`.
fn is_list(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|last| last.ident == "Vec"))
}

/// The last path segment of `ty`, looking through `Option<..>` and `Vec<..>`.
fn listed_segment(ty: &Type) -> Option<String> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last()?;
    if last.ident == "Vec"
        && let syn::PathArguments::AngleBracketed(arguments) = &last.arguments
        && let Some(syn::GenericArgument::Type(inner)) = arguments.args.first()
    {
        return innermost_segment(inner);
    }
    innermost_segment(ty)
}

/// `String` → required, `Option<String>` → optional; `None` otherwise.
fn text_kind(ty: &Type) -> Option<bool> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last()?;
    if last.ident == "String" {
        return Some(false);
    }
    if last.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    match args.args.first()? {
        syn::GenericArgument::Type(inner) => (!text_kind(inner)?).then_some(true),
        _ => None,
    }
}

/// Whether a field of type `ty` shows an input that has no placeholder: a
/// checkbox or a file upload, also as an `Option` or `Vec`. A `Color` is left
/// out: an enum of the user may well have that name, and be a menu.
fn without_placeholder(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    let Some(last) = path.path.segments.last() else {
        return false;
    };
    if ["bool", "Attachment"].iter().any(|name| last.ident == name) {
        return true;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return false;
    };
    ["Option", "Vec"].iter().any(|name| last.ident == name)
        && matches!(
            args.args.first(),
            Some(syn::GenericArgument::Type(inner)) if without_placeholder(inner)
        )
}

/// The value of an integer literal; `None` for any other expression.
fn literal(expr: &Expr) -> Option<u64> {
    let Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Int(value),
        ..
    }) = expr
    else {
        return None;
    };
    value.base10_parse().ok()
}

fn check_length(text: &LitStr, max: usize, what: &str, errors: &mut Errors) {
    let length = text.value().chars().count();
    if !(1..=max).contains(&length) {
        errors.at(text.span(), format!("{what} is 1-{max} characters"));
    }
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<DeriveInput>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let mut errors = Errors::default();
    let mut title: Option<LitStr> = None;
    let mut krate: Path = syn::parse_quote!(::rda);
    let mut seen = Seen::default();
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("modal"))
    {
        let result = attr.parse_nested_meta(|meta| {
            seen.check(&meta)?;
            if meta.path.is_ident("title") {
                title = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
            } else {
                return Err(meta.error("unknown `#[modal]` key; expected title or crate"));
            }
            Ok(())
        });
        if let Err(error) = result {
            errors.push(error);
        }
    }
    let ident = &input.ident;
    let title = title.unwrap_or_else(|| {
        errors.at(
            ident.span(),
            "a modal needs a title: `#[modal(title = \"..\")]`",
        );
        LitStr::new("", Span::call_site())
    });
    check_length(&title, MODAL_TITLE, "a modal title", &mut errors);
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => fields.named.iter().collect::<Vec<_>>(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    if fields.is_empty() {
        errors.at(ident.span(), "`Modal` needs a struct with named fields");
    }
    if fields.len() > MODAL_COMPONENTS {
        errors.at(
            ident.span(),
            format!("a modal has at most {MODAL_COMPONENTS} fields"),
        );
    }
    if !input.generics.params.is_empty() {
        errors.at(input.generics.span(), "a modal struct cannot be generic");
    }

    let mut inputs = Vec::new();
    for field in fields {
        let Some(field_ident) = field.ident.clone() else {
            continue;
        };
        let text = text_kind(&field.ty);
        let mut item = Input {
            ident: field_ident,
            other: text.is_none().then(|| field.ty.clone()),
            optional: text.unwrap_or_default(),
            label: None,
            description: None,
            placeholder: None,
            paragraph: false,
            min_length: None,
            max_length: None,
            min: None,
            max: None,
            channel_types: Vec::new(),
            file_types: None,
        };
        let mut seen = Seen::default();
        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("input"))
        {
            let result = attr.parse_nested_meta(|meta| {
                let key = meta
                    .path
                    .get_ident()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                seen.check(&meta)?;
                let for_text = ["paragraph", "min_length", "max_length"];
                if item.other.is_some() && for_text.contains(&key.as_str()) {
                    return Err(meta.error(format!(
                        "`{key}` is for text fields (`String` or `Option<String>`)"
                    )));
                }
                if item.other.is_none() && ["min", "max"].contains(&key.as_str()) {
                    return Err(meta.error(format!(
                        "`{key}` is for numbers, durations and lists; a text has `{key}_length`"
                    )));
                }
                if key == "placeholder" && item.other.as_ref().is_some_and(without_placeholder) {
                    return Err(meta.error(
                        "`placeholder` is for text boxes and menus; this input shows none, so \
                         use `description`",
                    ));
                }
                match key.as_str() {
                    "min" => item.min = Some(meta.value()?.parse()?),
                    "max" => item.max = Some(meta.value()?.parse()?),
                    "label" => item.label = Some(meta.value()?.parse()?),
                    "desc" | "description" => item.description = Some(meta.value()?.parse()?),
                    "placeholder" => item.placeholder = Some(meta.value()?.parse()?),
                    "paragraph" => item.paragraph = true,
                    "min_length" => item.min_length = Some(meta.value()?.parse()?),
                    "max_length" => item.max_length = Some(meta.value()?.parse()?),
                    "channel_types" => {
                        let field = item.other.as_ref().and_then(listed_segment);
                        let field = field.unwrap_or_default();
                        if !["ChannelId", "ResolvedChannel"].contains(&field.as_str()) {
                            return Err(meta.error(
                                "`channel_types` is for `ChannelId` and `ResolvedChannel` fields; \
                                 `TextChannel` and its like bring their own",
                            ));
                        }
                        item.channel_types = parse_channel_types(meta.value()?)?;
                    }
                    "types" => {
                        let field = item.other.as_ref().and_then(listed_segment);
                        if field.as_deref() != Some("Attachment") {
                            return Err(meta.error(
                                "`types` is for files (`Attachment`, `Option<Attachment>` or \
                                 `Vec<Attachment>`)",
                            ));
                        }
                        item.file_types = Some(parse_file_types(meta.value()?)?);
                    }
                    _ => {
                        return Err(meta.error(
                            "unknown `#[input]` key; expected label, description, placeholder, \
                             paragraph, min_length, max_length, min, max, channel_types or types",
                        ));
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                errors.push(error);
            }
        }
        match &item.label {
            Some(label) => check_length(label, LABEL, "a label", &mut errors),
            None => errors.at(
                field.span(),
                "a modal field needs `#[input(label = \"..\")]`",
            ),
        }
        if let Some(description) = &item.description {
            check_length(
                description,
                LABEL_DESCRIPTION,
                "a label description",
                &mut errors,
            );
        }
        if let Some(placeholder) = &item.placeholder {
            check_length(
                placeholder,
                TEXT_INPUT_PLACEHOLDER,
                "a placeholder",
                &mut errors,
            );
        }
        if let (Some(min), Some(max)) = (&item.min_length, &item.max_length)
            && let (Some(low), Some(high)) = (literal(min), literal(max))
            && low > high
        {
            errors.at(
                min.span(),
                format!("`min_length` ({low}) is more than `max_length` ({high})"),
            );
        }
        inputs.push(item);
    }
    let private = quote!(#krate::__private);
    if let Some(error) = errors.0 {
        let error = error.to_compile_error();
        if !input.generics.params.is_empty() {
            return error;
        }
        // An impl that never runs, so that the uses of the form are not
        // errors too.
        return quote! {
            #error

            impl #private::Modal for #ident {
                fn form(_: #private::ComponentId) -> #private::ModalForm {
                    ::core::unimplemented!()
                }

                fn read(_: &#private::IncomingInteraction) -> #private::Result<Self> {
                    ::core::unimplemented!()
                }
            }
        };
    }

    let bound = |bound: &Option<Expr>| match bound {
        Some(bound) => quote!(::core::option::Option::Some(#bound)),
        None => quote!(::core::option::Option::None),
    };
    // `prefill`: whether the input starts with the field's value in `self`.
    let field_tokens = |item: &Input, prefill: bool| {
        let id = item.ident.to_string();
        let label = &item.label;
        let description = item
            .description
            .as_ref()
            .map(|description| quote!(.description(#description)));
        if let Some(ty) = &item.other {
            let name = &item.ident;
            let current = if prefill {
                quote!(::core::option::Option::Some(&self.#name))
            } else {
                quote!(::core::option::Option::None)
            };
            // The type's span, so a type without the trait is underlined.
            let input = quote_spanned!(ty.span()=> <#ty as #private::ModalField>::input);
            let mut input = quote!(#input(#id, #current));
            if !item.channel_types.is_empty() {
                let types = item
                    .channel_types
                    .iter()
                    .map(|name| format_ident!("{name}"));
                input = quote! {
                    #private::with_channel_types(#input, &[#(#private::ChannelType::#types),*])
                };
            }
            if let Some(types) = &item.file_types {
                input = quote!(#private::with_file_types(#input, &[#(#types),*]));
            }
            if is_list(ty) && (item.min.is_some() || item.max.is_some()) {
                let (min, max) = (bound(&item.min), bound(&item.max));
                input = quote!(#private::with_count(#input, #min, #max));
            }
            if let Some(placeholder) = &item.placeholder {
                input = quote!(#private::with_placeholder(#input, #placeholder));
            }
            return quote!(.field(#private::Label::new(#label, #input)#description));
        }
        let constructor = if item.paragraph {
            quote!(paragraph)
        } else {
            quote!(short)
        };
        let mut input = quote!(#private::TextInput::#constructor(#id));
        if let Some(min) = &item.min_length {
            input = quote!(#input.min_length(#min));
        }
        if let Some(max) = &item.max_length {
            input = quote!(#input.max_length(#max));
        }
        if let Some(placeholder) = &item.placeholder {
            input = quote!(#input.placeholder(#placeholder));
        }
        if item.optional {
            input = quote!(#input.optional());
        }
        if prefill {
            let name = &item.ident;
            let value = if item.optional {
                quote!(self.#name.as_deref())
            } else {
                quote!(::core::option::Option::Some(self.#name.as_str()))
            };
            input = quote! {{
                let input = #input;
                match #value.filter(|value| !value.is_empty()) {
                    ::core::option::Option::Some(value) => input.value(value.to_owned()),
                    ::core::option::Option::None => input,
                }
            }};
        }
        quote!(.field(#private::Label::new(#label, #input)#description))
    };
    let fields = inputs.iter().map(|item| field_tokens(item, false));
    let prefilled = inputs.iter().map(|item| field_tokens(item, true));
    let reads = inputs.iter().map(|item| {
        let field = &item.ident;
        let id = field.to_string();
        if let Some(ty) = &item.other {
            let label = &item.label;
            let value = quote!(#private::labelled_field(submission, #id, #label)?);
            if let Some(types) = &item.file_types {
                return quote!(#field: {
                    let files: #ty = #value;
                    #private::FileTypesImpl::check_file_types(&files, #label, &[#(#types),*])?;
                    files
                });
            }
            // Discord itself counts the values of a list.
            if is_list(ty) || (item.min.is_none() && item.max.is_none()) {
                return quote!(#field: #value);
            }
            let (min, max) = (bound(&item.min), bound(&item.max));
            let check = quote_spanned!(ty.span()=> #private::field_within::<#ty>);
            quote!(#field: {
                #[allow(unused_imports)]
                use #private::{days, hours, mins, ms, secs};
                #check(#value, #label, #min, #max)?
            })
        } else if item.optional {
            quote!(#field: #private::optional_text(submission, #id))
        } else {
            quote!(#field: #private::required_text(submission, #id)?)
        }
    });

    quote! {
        impl #private::Modal for #ident {
            fn form(custom_id: #private::ComponentId) -> #private::ModalForm {
                #private::ModalForm::new(custom_id, #title) #(#fields)*
            }

            fn prefilled(&self, custom_id: #private::ComponentId) -> #private::ModalForm {
                #private::ModalForm::new(custom_id, #title) #(#prefilled)*
            }

            fn read(
                submission: &#private::IncomingInteraction,
            ) -> #private::Result<Self> {
                ::core::result::Result::Ok(Self { #(#reads),* })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_inputs_are_reported() {
        let output = expand(quote! {
            #[modal(title = "Form")]
            struct Bad {
                #[input(label = "A", min_length = 5, max_length = 2)]
                a: String,
                #[input(label = "B", label = "C")]
                b: String,
                #[input(label = "D", paragraph)]
                d: bool,
                #[input(label = "E", max = 5)]
                e: String,
                #[input(label = "F", types = ["image"])]
                f: u8,
            }
        })
        .to_string();
        for message in [
            "is more than `max_length`",
            "`label` is given twice",
            "`paragraph` is for text fields",
            "a text has `max_length`",
            "`types` is for files",
        ] {
            assert!(output.contains(message), "{output}");
        }
        // The handlers of the form get no errors of their own.
        assert!(output.contains("__private :: Modal for Bad"), "{output}");
    }

    #[test]
    fn lists_are_counted_and_files_are_checked() {
        let output = expand(quote! {
            #[modal(title = "Form")]
            struct Form {
                #[input(label = "A", types = ["image", ".PDF"], min = 1, max = 3)]
                a: Vec<Attachment>,
                #[input(label = "B", max = 5)]
                b: u8,
            }
        })
        .to_string();
        assert!(output.contains("with_file_types"), "{output}");
        assert!(output.contains("\".pdf\""), "{output}");
        assert!(output.contains("check_file_types"), "{output}");
        // The form of `form()` and of `prefilled()`.
        assert_eq!(output.matches("with_count").count(), 2, "{output}");
        assert_eq!(output.matches("field_within").count(), 1, "{output}");
    }

    #[test]
    fn a_placeholder_needs_an_input_that_shows_one() {
        let expanded = |ty: TokenStream| {
            expand(quote! {
                #[modal(title = "Form")]
                struct Form {
                    #[input(label = "A", placeholder = "Here")]
                    a: #ty,
                }
            })
            .to_string()
        };
        for ty in [
            quote!(bool),
            quote!(Option<bool>),
            quote!(rda::model::message::Attachment),
            quote!(Vec<Attachment>),
        ] {
            let output = expanded(ty);
            assert!(output.contains("`placeholder` is for"), "{output}");
        }
        for ty in [
            quote!(String),
            quote!(u8),
            quote!(Vec<UserId>),
            quote!(Color),
        ] {
            let output = expanded(ty);
            assert!(!output.contains("compile_error"), "{output}");
        }
    }
}
