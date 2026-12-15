//! `#[derive(Modal)]`: a struct with named fields becomes a typed modal
//! form. Each field is a text input inside a label; the field name is the
//! input's custom ID.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, Fields, LitStr, Path, Type};

use crate::command::Errors;
use crate::limits::{
    LABEL, LABEL_DESCRIPTION, MODAL_COMPONENTS, MODAL_TITLE, TEXT_INPUT_PLACEHOLDER,
    TEXT_INPUT_VALUE,
};

/// One text input field.
struct Input {
    ident: syn::Ident,
    optional: bool,
    label: Option<LitStr>,
    description: Option<LitStr>,
    placeholder: Option<LitStr>,
    paragraph: bool,
    min_length: Option<Expr>,
    max_length: Option<Expr>,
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
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("modal"))
    {
        let result = attr.parse_nested_meta(|meta| {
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
        let Some(optional) = text_kind(&field.ty) else {
            errors.at(
                field.ty.span(),
                "modal fields are `String` (required) or `Option<String>` (optional) for now",
            );
            continue;
        };
        let mut item = Input {
            ident: field_ident,
            optional,
            label: None,
            description: None,
            placeholder: None,
            paragraph: false,
            min_length: None,
            max_length: None,
        };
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
                match key.as_str() {
                    "label" => item.label = Some(meta.value()?.parse()?),
                    "description" => item.description = Some(meta.value()?.parse()?),
                    "placeholder" => item.placeholder = Some(meta.value()?.parse()?),
                    "paragraph" => item.paragraph = true,
                    "min_length" => item.min_length = Some(meta.value()?.parse()?),
                    "max_length" => item.max_length = Some(meta.value()?.parse()?),
                    _ => {
                        return Err(meta.error(
                            "unknown `#[input]` key; expected label, description, placeholder, \
                             paragraph, min_length or max_length",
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
        inputs.push(item);
    }
    if let Some(error) = errors.0 {
        return error.to_compile_error();
    }

    let private = quote!(#krate::__private);
    // `prefill`: whether the input starts with the field's value in `self`.
    let field_tokens = |item: &Input, prefill: bool| {
        let id = item.ident.to_string();
        let constructor = if item.paragraph {
            quote!(paragraph)
        } else {
            quote!(short)
        };
        let mut input = quote!(#private::TextInput::#constructor(#id));
        if item.min_length.is_some() || item.max_length.is_some() {
            let min = item
                .min_length
                .as_ref()
                .map_or_else(|| quote!(0), |min| quote!(#min));
            let max = item
                .max_length
                .as_ref()
                .map_or_else(|| quote!(#TEXT_INPUT_VALUE as u16), |max| quote!(#max));
            input = quote!(#input.length(#min, #max));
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
        let label = &item.label;
        let mut field = quote!(#private::Label::new(#label, #input));
        if let Some(description) = &item.description {
            field = quote!(#field.description(#description));
        }
        quote!(.field(#field))
    };
    let fields = inputs.iter().map(|item| field_tokens(item, false));
    let prefilled = inputs.iter().map(|item| field_tokens(item, true));
    let reads = inputs.iter().map(|item| {
        let field = &item.ident;
        let id = field.to_string();
        if item.optional {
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
