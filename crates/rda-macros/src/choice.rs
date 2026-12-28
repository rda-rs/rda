//! `#[derive(Choice)]`: a fieldless enum becomes a string option with one
//! predefined choice per variant.
//!
//! Each choice's value is a stable string (the variant name in snake_case,
//! or `#[choice(value = "..")]`), not its position, so adding or reordering
//! variants does not change what a registered choice means.
//!
//! `#[choice(integer)]` or `#[choice(number)]` on the enum makes an integer
//! or number option instead; each variant then needs its value, written as
//! a discriminant (`Small = 1`, integers only) or `#[choice(value = 1.5)]`.
//!
//! Besides being an option, every enum can be typed in a prefix command, fill
//! a select menu and stand in a custom ID.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr, Path};

use crate::command::Seen;
use crate::limits::{CHOICE_NAME, COMMAND_CHOICES};

// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Choice Structure" (string values are at most 100
// characters).
pub(crate) const CHOICE_VALUE_MAX: usize = 100;

struct Variant {
    ident: syn::Ident,
    name: String,
    value: String,
    /// The value of an integer or number choice, as written.
    number: Option<syn::Lit>,
    span: Span,
}

/// The option type a `Choice` enum becomes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    String,
    Integer,
    Number,
}

// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Type" (INTEGER: "Any integer between -2^53+1 and
// 2^53-1").
pub(crate) const INTEGER_LIMIT: i128 = (1 << 53) - 1;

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
    let mut kind = Kind::String;
    let mut seen = Seen::default();
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("choice"))
    {
        attr.parse_nested_meta(|meta| {
            seen.check(&meta)?;
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
                Ok(())
            } else if kind != Kind::String
                && (meta.path.is_ident("integer") || meta.path.is_ident("number"))
            {
                Err(meta.error("a choice's values are `integer` or `number`, not both"))
            } else if meta.path.is_ident("integer") {
                kind = Kind::Integer;
                Ok(())
            } else if meta.path.is_ident("number") {
                kind = Kind::Number;
                Ok(())
            } else {
                Err(meta.error(
                    "unknown `#[choice]` key on the enum; expected integer, number or crate",
                ))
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
            // `syn::Lit` reads `-1` as well, which is an expression with a
            // minus sign otherwise.
            number: variant
                .discriminant
                .as_ref()
                .and_then(|(_, expr)| syn::parse2(quote!(#expr)).ok()),
            ident: variant.ident.clone(),
            span: variant.ident.span(),
        };
        let mut seen = Seen::default();
        for attr in variant
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("choice"))
        {
            let result = attr.parse_nested_meta(|meta| {
                seen.check(&meta)?;
                if meta.path.is_ident("name") {
                    parsed.name = meta.value()?.parse::<LitStr>()?.value();
                } else if meta.path.is_ident("value") {
                    match meta.value()?.parse::<syn::Lit>()? {
                        syn::Lit::Str(text) => parsed.value = text.value(),
                        other => parsed.number = Some(other),
                    }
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
        if kind != Kind::String {
            match number_value(kind, parsed.number.as_ref()) {
                Ok(value) => parsed.value = value,
                Err(message) => push(syn::Error::new(parsed.span, message)),
            }
        } else if parsed.number.is_some() && variant.discriminant.is_none() {
            push(syn::Error::new(
                parsed.span,
                "a string choice's value is a string; add `#[choice(integer)]` or \
                 `#[choice(number)]` to the enum for numbers",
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
        if variants
            .iter()
            .any(|other: &Variant| other.name == parsed.name)
        {
            push(syn::Error::new(
                parsed.span,
                format!("two choices have the name `{}`", parsed.name),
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
    let extras = extra_impls(kind, ident, &idents, &names, &values, &private);
    if kind != Kind::String {
        let numeric = numeric(kind, ident, &idents, &names, &variants, &private);
        return Ok(quote!(#numeric #extras));
    }
    Ok(quote! {
        #extras

        impl #private::SlashOption for #ident {
            const KIND: #private::OptionKind = #private::OptionKind::String;

            fn from_value(
                value: ::core::option::Option<&#private::RawValue>,
            ) -> ::core::result::Result<Self, #private::OptionError> {
                let text = <::std::string::String as #private::SlashOption>::from_value(value)?;
                match text.as_str() {
                    #( #values => ::core::result::Result::Ok(Self::#idents), )*
                    _ => ::core::result::Result::Err(#private::OptionError::new(
                        "is not one of the choices",
                    )),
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

        impl #private::StringChoice for #ident {
            const OPTIONS: &'static [(&'static str, &'static str)] =
                &[ #( (#names, #values) ),* ];

            fn value(&self) -> &'static str {
                self.choice_value()
            }

            fn from_value(value: &str) -> ::core::option::Option<Self> {
                match value {
                    #( #values => ::core::option::Option::Some(Self::#idents), )*
                    _ => ::core::option::Option::None,
                }
            }
        }

        impl #private::ModalField for #ident {
            fn input(
                custom_id: &str,
                current: ::core::option::Option<&Self>,
            ) -> #private::ModalInput {
                #private::choice_input(
                    custom_id,
                    &[ #( (#names, #values) ),* ],
                    current.map(|choice| choice.choice_value()),
                )
            }

            fn read(
                submission: &#private::ModalSubmitData,
                custom_id: &str,
                _: &str,
            ) -> #private::Result<::core::option::Option<Self>> {
                ::core::result::Result::Ok(
                    match #private::chosen(submission, custom_id) {
                        #( ::core::option::Option::Some(#values) => {
                            ::core::option::Option::Some(Self::#idents)
                        } )*
                        _ => ::core::option::Option::None,
                    },
                )
            }
        }

        impl ::core::str::FromStr for #ident {
            type Err = #private::OptionError;

            fn from_str(text: &str) -> ::core::result::Result<Self, Self::Err> {
                match text {
                    #( #values => ::core::result::Result::Ok(Self::#idents), )*
                    _ => ::core::result::Result::Err(#private::OptionError::new(
                        "is not one of the choices",
                    )),
                }
            }
        }
    })
}

/// The impls for prefix commands, select menus and custom IDs. A value with a
/// `:` cannot stand in a custom ID, whose parts it separates, so an enum with
/// one has no `IdSegment`.
fn extra_impls(
    kind: Kind,
    ident: &syn::Ident,
    idents: &[&syn::Ident],
    names: &[&String],
    values: &[&String],
    private: &TokenStream,
) -> TokenStream {
    let mut output = TokenStream::new();
    let expected = expected(if kind == Kind::String { values } else { names });
    output.extend(quote! {
        impl #private::FromArg for #ident {
            const EXPECTED: &'static str = #expected;

            fn from_arg(
                text: &str,
            ) -> ::core::result::Result<Self, #private::ArgErrorKind> {
                match #private::typed_choice(text, &[ #( (#names, #values) ),* ]) {
                    #( ::core::option::Option::Some(#values) => {
                        ::core::result::Result::Ok(Self::#idents)
                    } )*
                    _ => ::core::result::Result::Err(#private::ArgErrorKind::invalid(
                        <Self as #private::FromArg>::EXPECTED,
                    )),
                }
            }
        }
    });
    output.extend(quote! {
        impl #ident {
            /// Every choice, in the order of the enum.
            #[allow(dead_code)]
            pub const CHOICES: &'static [Self] = &[ #( Self::#idents ),* ];

            /// This choice as an option of a select menu, with its name
            /// and value.
            #[allow(dead_code)]
            pub fn select_option(&self) -> #private::SelectOption {
                match self {
                    #( Self::#idents => #private::SelectOption::new(#names, #values), )*
                }
            }

            /// Every choice as an option of a select menu.
            #[allow(dead_code)]
            pub fn select_options() -> ::std::vec::Vec<#private::SelectOption> {
                Self::CHOICES.iter().map(Self::select_option).collect()
            }
        }
    });
    // A string choice always has it.
    if kind != Kind::String {
        output.extend(quote! {
            impl ::core::str::FromStr for #ident {
                type Err = #private::OptionError;

                fn from_str(text: &str) -> ::core::result::Result<Self, Self::Err> {
                    match text {
                        #( #values => ::core::result::Result::Ok(Self::#idents), )*
                        _ => ::core::result::Result::Err(#private::OptionError::new(
                            "is not one of the choices",
                        )),
                    }
                }
            }
        });
    }
    if !values.iter().any(|value| value.contains(':')) {
        let longest = values.iter().map(|value| value.chars().count()).max();
        let longest = longest.unwrap_or_default();
        output.extend(quote! {
            impl #private::IdSegment for #ident {
                const MAX_LEN: usize = #longest;

                fn write(&self, out: &mut ::std::string::String) {
                    out.push_str(match self {
                        #( Self::#idents => #values, )*
                    });
                }

                fn parse(text: &str) -> ::core::option::Option<Self> {
                    match text {
                        #( #values => ::core::option::Option::Some(Self::#idents), )*
                        _ => ::core::option::Option::None,
                    }
                }
            }
        });
    }
    output
}

/// What a user should have typed: completes "expected ..". Long lists are
/// cut, since the text stands in a chat message.
fn expected(choices: &[&String]) -> String {
    const LISTED: usize = 200;

    let mut text = String::from("one of ");
    for (index, choice) in choices.iter().enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        if index > 0 && text.chars().count() + choice.chars().count() > LISTED {
            text.push('…');
            break;
        }
        text.push('`');
        text.push_str(choice);
        text.push('`');
    }
    text
}

/// The checked value of an integer or number choice, as Rust source text.
fn number_value(kind: Kind, value: Option<&syn::Lit>) -> Result<String, String> {
    let Some(value) = value else {
        return Err(if kind == Kind::Integer {
            "an integer choice needs a value written as a number: `Small = 1` or \
             `#[choice(value = 1)]`"
                .to_owned()
        } else {
            "a number choice needs a value: `#[choice(value = 1.5)]`".to_owned()
        });
    };
    match (kind, value) {
        (Kind::Integer, syn::Lit::Int(int)) => {
            let number: i128 = int.base10_parse().map_err(|error| error.to_string())?;
            if number.abs() > INTEGER_LIMIT {
                return Err(
                    "integer choices are between -(2^53 - 1) and 2^53 - 1 (9007199254740991)"
                        .to_owned(),
                );
            }
            Ok(number.to_string())
        }
        (Kind::Number, syn::Lit::Float(float)) => {
            let number: f64 = float.base10_parse().map_err(|error| error.to_string())?;
            Ok(format!("{number:?}"))
        }
        (Kind::Number, syn::Lit::Int(int)) => {
            let number: f64 = int.base10_parse().map_err(|error| error.to_string())?;
            Ok(format!("{number:?}"))
        }
        (Kind::Integer, _) => Err("an integer choice's value is an integer".to_owned()),
        _ => Err("a number choice's value is a number".to_owned()),
    }
}

/// The impls of an integer or number `Choice` enum.
fn numeric(
    kind: Kind,
    ident: &syn::Ident,
    idents: &[&syn::Ident],
    names: &[&String],
    variants: &[Variant],
    private: &TokenStream,
) -> TokenStream {
    let (option_kind, ty, choice) = match kind {
        Kind::Integer => (quote!(Integer), quote!(i64), quote!(Integer)),
        _ => (quote!(Number), quote!(f64), quote!(Number)),
    };
    let values: Vec<TokenStream> = variants
        .iter()
        .map(|variant| variant.value.parse().unwrap_or_default())
        .collect();
    let read = match kind {
        Kind::Integer => quote! {
            #( if number == #values { return ::core::result::Result::Ok(Self::#idents); } )*
        },
        _ => quote! {
            #( if (number - #values).abs() < f64::EPSILON {
                return ::core::result::Result::Ok(Self::#idents);
            } )*
        },
    };
    quote! {
        impl #private::SlashOption for #ident {
            const KIND: #private::OptionKind = #private::OptionKind::#option_kind;

            fn from_value(
                value: ::core::option::Option<&#private::RawValue>,
            ) -> ::core::result::Result<Self, #private::OptionError> {
                let number = <#ty as #private::SlashOption>::from_value(value)?;
                #read
                ::core::result::Result::Err(#private::OptionError::new("is not one of the choices"))
            }

            fn option(name: &str, description: &str) -> #private::CommandOption {
                #private::CommandOption::new(#private::OptionKind::#option_kind, name, description)
                    .required()
                    #( .choice(#names, #private::ChoiceValue::#choice(#values)) )*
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

            /// The value sent to Discord for this choice.
            #[allow(dead_code)]
            pub fn choice_value(&self) -> #ty {
                match self {
                    #( Self::#idents => #values, )*
                }
            }
        }
    }
}

/// `DarkRed` → `dark_red`.
pub(crate) fn snake_case(name: &str) -> String {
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
    fn integer_choices_stay_within_discords_range() {
        let int = |text: &str| syn::Lit::Int(syn::LitInt::new(text, Span::call_site()));
        assert_eq!(
            number_value(Kind::Integer, Some(&int("9007199254740991"))),
            Ok("9007199254740991".to_owned())
        );
        assert!(number_value(Kind::Integer, Some(&int("9007199254740992"))).is_err());
        assert!(number_value(Kind::Integer, Some(&int("-9007199254740992"))).is_err());
    }

    #[test]
    fn a_discriminant_can_be_negative() {
        let output = expand(quote! {
            #[choice(integer)]
            enum Step { Down = -1, Up = 1 }
        })
        .to_string();
        assert!(!output.contains("compile_error"), "{output}");
    }

    #[test]
    fn a_long_list_of_choices_is_cut() {
        let choices: Vec<String> = (0..25).map(|n| format!("choice_number_{n}")).collect();
        let text = expected(&choices.iter().collect::<Vec<_>>());
        assert!(text.starts_with("one of `choice_number_0`, `choice_number_1`"));
        assert!(text.ends_with(", …"), "{text}");
        assert!(text.chars().count() < 210, "{text}");
        let short = ["a".to_owned(), "b c".to_owned()];
        assert_eq!(expected(&[&short[0], &short[1]]), "one of `a`, `b c`");
    }

    #[test]
    fn a_value_with_the_separator_is_no_part_of_a_custom_id() {
        let segment = |input| expand(input).to_string().contains("IdSegment");
        assert!(segment(quote!(
            enum Fine {
                A,
            }
        )));
        assert!(!segment(quote!(
            enum Split {
                #[choice(value = "a:b")]
                A,
            }
        )));
    }

    #[test]
    fn broken_enums_are_reported_together() {
        let output = expand(quote! {
            enum Bad { A(u8), #[choice(value = "x")] B, #[choice(value = "x")] C }
        })
        .to_string();
        assert!(output.contains("cannot have fields"), "{output}");
        assert!(output.contains("two choices have the value"), "{output}");
        let output = expand(quote! {
            enum Bad { #[choice(name = "Same")] A, #[choice(name = "Same")] B }
        })
        .to_string();
        assert!(output.contains("two choices have the name"), "{output}");
    }
}
