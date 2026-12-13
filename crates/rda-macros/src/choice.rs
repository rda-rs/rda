//! `#[derive(Choice)]`: a fieldless enum becomes a string option with one
//! predefined choice per variant.
//!
//! Each choice's value is a stable string (the variant name in snake_case,
//! or `#[choice(value = "..")]`), not its position, so adding or reordering
//! variants does not change what a registered choice means.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr, Path};

use crate::limits::{CHOICE_NAME, COMMAND_CHOICES};

// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Choice Structure" (string values are at most 100
// characters).
const CHOICE_VALUE_MAX: usize = 100;

struct Variant {
    ident: syn::Ident,
    name: String,
    value: String,
    span: Span,
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<DeriveInput>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    match generate(&input) {
        Ok(output) => output,
        Err(error) => error.to_compile_error(),
    }
}

fn generate(input: &DeriveInput) -> syn::Result<TokenStream> {
    let mut krate: Path = syn::parse_quote!(::rda);
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("choice"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("unknown `#[choice]` key on the enum; expected crate"))
            }
        })?;
    }
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`Choice` can only be derived for an enum",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "a `Choice` enum cannot be generic",
        ));
    }

    let mut errors: Option<syn::Error> = None;
    let mut push = |error: syn::Error| match &mut errors {
        Some(errors) => errors.combine(error),
        None => errors = Some(error),
    };
    let mut variants = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            push(syn::Error::new_spanned(
                &variant.ident,
                "choice variants cannot have fields",
            ));
            continue;
        }
        let mut parsed = Variant {
            name: variant.ident.to_string(),
            value: snake_case(&variant.ident.to_string()),
            ident: variant.ident.clone(),
            span: variant.ident.span(),
        };
        for attr in variant
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("choice"))
        {
            let result = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    parsed.name = meta.value()?.parse::<LitStr>()?.value();
                } else if meta.path.is_ident("value") {
                    parsed.value = meta.value()?.parse::<LitStr>()?.value();
                } else {
                    return Err(meta.error("unknown `#[choice]` key; expected name or value"));
                }
                Ok(())
            });
            if let Err(error) = result {
                push(error);
            }
        }
        if !(1..=CHOICE_NAME).contains(&parsed.name.chars().count()) {
            push(syn::Error::new(
                parsed.span,
                format!("choice names are 1-{CHOICE_NAME} characters"),
            ));
        }
        if !(1..=CHOICE_VALUE_MAX).contains(&parsed.value.chars().count()) {
            push(syn::Error::new(
                parsed.span,
                format!("choice values are 1-{CHOICE_VALUE_MAX} characters"),
            ));
        }
        if variants
            .iter()
            .any(|other: &Variant| other.value == parsed.value)
        {
            push(syn::Error::new(
                parsed.span,
                format!("two choices have the value `{}`", parsed.value),
            ));
        }
        variants.push(parsed);
    }
    if data.variants.is_empty() {
        push(syn::Error::new_spanned(
            &input.ident,
            "a `Choice` enum needs at least one variant",
        ));
    }
    if data.variants.len() > COMMAND_CHOICES {
        push(syn::Error::new_spanned(
            &input.ident,
            format!("an option has at most {COMMAND_CHOICES} choices; use autocomplete for more"),
        ));
    }
    if let Some(errors) = errors {
        return Err(errors);
    }

    let ident = &input.ident;
    let idents: Vec<_> = variants.iter().map(|variant| &variant.ident).collect();
    let names: Vec<_> = variants.iter().map(|variant| &variant.name).collect();
    let values: Vec<_> = variants.iter().map(|variant| &variant.value).collect();
    let private = quote!(#krate::__private);
    Ok(quote! {
        impl #private::SlashOption for #ident {
            const KIND: #private::OptionKind = #private::OptionKind::String;

            fn from_value(
                value: ::core::option::Option<&#private::RawValue>,
            ) -> ::core::result::Result<Self, #private::OptionError> {
                let text = <::std::string::String as #private::SlashOption>::from_value(value)?;
                match text.as_str() {
                    #( #values => ::core::result::Result::Ok(Self::#idents), )*
                    _ => ::core::result::Result::Err(#private::OptionError {
                        name: ::std::string::String::new(),
                        what: "is not one of the choices",
                    }),
                }
            }

            fn option(name: &str, description: &str) -> #private::CommandOption {
                #private::CommandOption::new(#private::OptionKind::String, name, description)
                    .required()
                    #( .choice(#names, #private::ChoiceValue::String(::std::string::String::from(#values))) )*
            }
        }

        impl #ident {
            /// The name shown to users for this choice.
            #[allow(dead_code)]
            pub fn choice_name(&self) -> &'static str {
                match self {
                    #( Self::#idents => #names, )*
                }
            }

            /// The value sent to Discord for this choice (also usable as a
            /// select option value).
            #[allow(dead_code)]
            pub fn choice_value(&self) -> &'static str {
                match self {
                    #( Self::#idents => #values, )*
                }
            }
        }

        impl ::core::str::FromStr for #ident {
            type Err = #private::OptionError;

            fn from_str(text: &str) -> ::core::result::Result<Self, Self::Err> {
                match text {
                    #( #values => ::core::result::Result::Ok(Self::#idents), )*
                    _ => ::core::result::Result::Err(#private::OptionError {
                        name: ::std::string::String::new(),
                        what: "is not one of the choices",
                    }),
                }
            }
        }
    })
}

/// `DarkRed` → `dark_red`.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_default_to_snake_case() {
        assert_eq!(snake_case("DarkRed"), "dark_red");
        assert_eq!(snake_case("Celsius"), "celsius");
    }

    #[test]
    fn broken_enums_are_reported_together() {
        let output = expand(quote! {
            enum Bad { A(u8), #[choice(value = "x")] B, #[choice(value = "x")] C }
        })
        .to_string();
        assert!(output.contains("cannot have fields"), "{output}");
        assert!(output.contains("two choices have the value"), "{output}");
    }
}
