//! `#[option(choices = ["red", "green"])]`: a few fixed values for a text or
//! number option, written where the option is. An enum with
//! `#[derive(Choice)]` is the form with names of its own.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Expr, Lit, Path, Type};

use crate::choice::{CHOICE_VALUE_MAX, INTEGER_LIMIT};
use crate::command::{OptionParam, innermost_segment, option_value};
use crate::limits::COMMAND_CHOICES;

// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Type": NUMBER is "Any double between -2^53 and 2^53".
const NUMBER_LIMIT: f64 = 9_007_199_254_740_992.0;

/// The values of one option.
#[derive(Debug)]
pub(crate) enum InlineChoices {
    Text(Vec<String>),
    Integer(Vec<i128>),
    Number(Vec<f64>),
}

/// The integer types an option can have, with the values they hold that
/// Discord takes too.
const INTEGERS: [(&str, i128, i128); 10] = [
    ("i8", i8::MIN as i128, i8::MAX as i128),
    ("i16", i16::MIN as i128, i16::MAX as i128),
    ("i32", i32::MIN as i128, i32::MAX as i128),
    ("i64", -INTEGER_LIMIT, INTEGER_LIMIT),
    ("isize", -INTEGER_LIMIT, INTEGER_LIMIT),
    ("u8", 0, u8::MAX as i128),
    ("u16", 0, u16::MAX as i128),
    ("u32", 0, u32::MAX as i128),
    ("u64", 0, INTEGER_LIMIT),
    ("usize", 0, INTEGER_LIMIT),
];

/// Reads the list after `choices =` for an option of type `ty`.
pub(crate) fn parse(input: syn::parse::ParseStream<'_>, ty: &Type) -> syn::Result<InlineChoices> {
    let list: syn::ExprArray = input.parse()?;
    if list.elems.is_empty() || list.elems.len() > COMMAND_CHOICES {
        return Err(syn::Error::new(
            list.span(),
            format!("list 1-{COMMAND_CHOICES} choices; use autocomplete for more"),
        ));
    }
    let name = innermost_segment(ty).unwrap_or_default();
    if name == "String" {
        return Ok(InlineChoices::Text(distinct(&list, text)?));
    }
    if name == "f64" {
        return Ok(InlineChoices::Number(distinct(&list, number)?));
    }
    if let Some((_, min, max)) = INTEGERS.iter().find(|(known, ..)| *known == name) {
        let integer = |literal: &Lit| integer(literal, &name, *min, *max);
        return Ok(InlineChoices::Integer(distinct(&list, integer)?));
    }
    Err(syn::Error::new(
        ty.span(),
        "`choices` are for a `String`, an integer or an `f64`; for a type of your own derive \
         `Choice` on an enum and leave `choices` out",
    ))
}

/// The values `read` makes of the elements of `list`, each of them once.
fn distinct<T: PartialEq>(
    list: &syn::ExprArray,
    read: impl Fn(&Lit) -> Result<T, String>,
) -> syn::Result<Vec<T>> {
    let mut values = Vec::with_capacity(list.elems.len());
    for element in &list.elems {
        let value =
            read(&literal(element)?).map_err(|message| syn::Error::new(element.span(), message))?;
        if values.contains(&value) {
            return Err(syn::Error::new(
                element.span(),
                "this choice is listed twice",
            ));
        }
        values.push(value);
    }
    Ok(values)
}

/// `element` as a literal. `syn::Lit` reads `-1` too, which is an expression
/// with a minus sign otherwise.
fn literal(element: &Expr) -> syn::Result<Lit> {
    syn::parse2(quote!(#element)).map_err(|_| {
        syn::Error::new(
            element.span(),
            "a choice is a text or a number, such as `\"red\"` or `5`; for the variants of an \
             enum derive `Choice` on it and leave `choices` out",
        )
    })
}

fn text(literal: &Lit) -> Result<String, String> {
    let Lit::Str(text) = literal else {
        return Err("the choices of a `String` are texts, such as `\"red\"`".to_owned());
    };
    let text = text.value();
    // Discord shows the value as the choice's name, with the same limit.
    if !(1..=CHOICE_VALUE_MAX).contains(&text.chars().count()) {
        return Err(format!("choices are 1-{CHOICE_VALUE_MAX} characters"));
    }
    Ok(text)
}

fn integer(literal: &Lit, ty: &str, min: i128, max: i128) -> Result<i128, String> {
    let Lit::Int(integer) = literal else {
        return Err(format!("the choices of an `{ty}` are whole numbers"));
    };
    let value: i128 = integer.base10_parse().map_err(|error| error.to_string())?;
    if !(min..=max).contains(&value) {
        return Err(format!(
            "the choices of an `{ty}` option are between {min} and {max}"
        ));
    }
    Ok(value)
}

fn number(literal: &Lit) -> Result<f64, String> {
    let value: f64 = match literal {
        Lit::Float(float) => float.base10_parse().map_err(|error| error.to_string())?,
        Lit::Int(int) => int.base10_parse().map_err(|error| error.to_string())?,
        _ => return Err("the choices of an `f64` are numbers".to_owned()),
    };
    if value.abs() > NUMBER_LIMIT {
        return Err("the choices of an `f64` option are between -(2^53) and 2^53".to_owned());
    }
    Ok(value)
}

impl InlineChoices {
    /// The values as Rust source, for a slice of the type's `Listed` values.
    fn values(&self) -> Vec<TokenStream> {
        // A number is parsed from its text: a negative one is two tokens.
        let source = |text: String| text.parse::<TokenStream>().unwrap_or_default();
        match self {
            Self::Text(values) => values.iter().map(|value| quote!(#value)).collect(),
            Self::Integer(values) => values.iter().map(|n| source(n.to_string())).collect(),
            Self::Number(values) => values.iter().map(|n| source(format!("{n:?}"))).collect(),
        }
    }

    /// The names Discord shows: the values as text.
    fn names(&self) -> Vec<String> {
        match self {
            Self::Text(values) => values.clone(),
            Self::Integer(values) => values.iter().map(ToString::to_string).collect(),
            Self::Number(values) => values.iter().map(ToString::to_string).collect(),
        }
    }

    /// The definition of `option` with these choices. The type's own bounds
    /// are left out: the choices are the only values there are.
    pub(crate) fn spec(&self, option: &OptionParam, krate: &Path) -> TokenStream {
        let private = quote!(#krate::__private);
        let OptionParam { name, desc, .. } = option;
        let required = !option.is_optional();
        let (names, values) = (self.names(), self.values());
        let (kind, values): (_, Vec<_>) = match self {
            Self::Text(_) => (
                quote!(String),
                values
                    .iter()
                    .map(|value| quote!(String(::std::string::String::from(#value))))
                    .collect(),
            ),
            Self::Integer(_) => (
                quote!(Integer),
                values.iter().map(|value| quote!(Integer(#value))).collect(),
            ),
            Self::Number(_) => (
                quote!(Number),
                values.iter().map(|value| quote!(Number(#value))).collect(),
            ),
        };
        quote! {
            #private::CommandOption::new(#private::OptionKind::#kind, #name, #desc)
                .required_if(#required)
                #(.choice(#names, #private::ChoiceValue::#values))*
        }
    }

    /// The statement that checks the value Discord sent for `option`, once
    /// it is read.
    pub(crate) fn known(&self, option: &OptionParam, private: &TokenStream) -> TokenStream {
        let OptionParam { binding, name, .. } = option;
        let (ty, values) = (option.read_ty(), self.values());
        quote!(let #binding = #private::known_choice::<#ty>(#binding, #name, &[#(#values),*])?;)
    }

    /// Checks `value`, an expression of the type `option` is read as, in a
    /// prefix use.
    pub(crate) fn check(
        &self,
        option: &OptionParam,
        value: &TokenStream,
        private: &TokenStream,
    ) -> TokenStream {
        let (name, ty, values) = (&option.name, option.read_ty(), self.values());
        quote!(#private::check_choice::<#ty>(#value, #name, &[#(#values),*])?)
    }

    /// Reads `option` as the next argument of the reader `args`. `last` is
    /// whether nothing after it takes text.
    pub(crate) fn read(
        &self,
        option: &OptionParam,
        args: &TokenStream,
        last: bool,
        private: &TokenStream,
    ) -> TokenStream {
        let (name, values) = (&option.name, self.values());
        let ty = option_value(&option.ty).unwrap_or(&option.ty);
        if option.is_optional() {
            quote! {
                #private::prefix_optional_choice::<#ty>(#args, #name, &[#(#values),*], #last)?
            }
        } else {
            quote!(#private::prefix_choice::<#ty>(#args, #name, &[#(#values),*])?)
        }
    }
}

#[cfg(test)]
mod tests {
    use proc_macro2::Span;

    use super::*;

    fn choices(ty: TokenStream, list: TokenStream) -> Result<InlineChoices, String> {
        let ty: Type = syn::parse2(ty).unwrap();
        syn::parse::Parser::parse2(|input: syn::parse::ParseStream<'_>| parse(input, &ty), list)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn values_become_names_and_source() {
        let texts = choices(quote!(Option<String>), quote!(["red", "dark blue"])).unwrap();
        assert_eq!(texts.names(), ["red", "dark blue"]);
        let integers = choices(quote!(i8), quote!([-1, 0, 0x10])).unwrap();
        assert_eq!(integers.names(), ["-1", "0", "16"]);
        assert_eq!(integers.values()[0].to_string().replace(' ', ""), "-1");
        let numbers = choices(quote!(f64), quote!([1, 0.5, -2.0])).unwrap();
        assert_eq!(numbers.names(), ["1", "0.5", "-2"]);
        assert_eq!(numbers.values()[0].to_string(), "1.0");
    }

    #[test]
    fn a_wrong_list_says_what_to_write() {
        for (ty, list, message) in [
            (quote!(String), quote!([]), "list 1-25 choices"),
            (quote!(String), quote!([1]), "are texts"),
            (quote!(String), quote!([""]), "1-100 characters"),
            (quote!(String), quote!([Red]), "derive `Choice`"),
            (quote!(String), quote!(["a", "a"]), "listed twice"),
            (quote!(u8), quote!([1, 300]), "between 0 and 255"),
            (quote!(u8), quote!([-1]), "between 0 and 255"),
            (quote!(i64), quote!([1.5]), "whole numbers"),
            (
                quote!(i64),
                quote!([9007199254740992]),
                "between -9007199254740991",
            ),
            (quote!(f64), quote!([1, 1.0]), "listed twice"),
            (quote!(f64), quote!([1e300]), "2^53"),
            (
                quote!(Color),
                quote!(["red"]),
                "`choices` are for a `String`",
            ),
        ] {
            let error = choices(ty, list).expect_err(message);
            assert!(error.contains(message), "{message}: {error}");
        }
        let many = (0..26).map(|n| quote!(#n));
        assert!(choices(quote!(i64), quote!([#(#many),*])).is_err());
    }

    #[test]
    fn the_keys_that_choices_replace_are_refused() {
        let refused = |keys: TokenStream| {
            let mut option = OptionParam::new(
                syn::Ident::new("color", Span::call_site()),
                syn::parse_quote!(String),
                Span::call_site(),
            );
            let attr = syn::parse_quote!(#[option(choices = ["red"], #keys)]);
            crate::command::parse_option_attr(&attr, &mut option)
                .err()
                .map(|error| error.to_string())
        };
        assert!(refused(quote!(autocomplete = colors)).is_some());
        assert!(refused(quote!(max_length = 5)).is_some());
        assert!(refused(quote!(greedy)).is_some());
        assert_eq!(refused(quote!(default = "red", rest)), None);
    }
}
