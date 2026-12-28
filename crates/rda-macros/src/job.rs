//! `#[job]`: an `async fn(JobCtx, Job<T>) -> Result` becomes a unit
//! struct implementing `JobHandler`, which `Jobs::register` and
//! `Jobs::enqueue` take.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::parse::Parse;
use syn::spanned::Spanned;
use syn::{Expr, FnArg, GenericArgument, ItemFn, LitInt, LitStr, Path, PathArguments, Type};

use crate::command::{Errors, Seen, private, stub};

/// The parsed `#[job(..)]` keys.
struct Args {
    name: Option<LitStr>,
    /// The names the job had before.
    former_names: Vec<LitStr>,
    max_attempts: Option<LitInt>,
    timeout: Option<Expr>,
    outage_limit: Option<Expr>,
    backoff: Option<Expr>,
    misfire: Option<Expr>,
    priority: Option<syn::Ident>,
    queue: Option<LitStr>,
    version: Option<LitInt>,
    /// The payload types of the versions before `version`, oldest first.
    migrate_from: Vec<Type>,
    unique_args: bool,
    krate: Path,
}

const KEYS: &str = "name, former_names, max_attempts, timeout, outage_limit, backoff, misfire, \
                    priority, queue, \
                    version, migrate_from, unique or crate";

const PRIORITIES: [&str; 4] = ["High", "Normal", "Low", "Bulk"];

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let mut args = Args {
        name: None,
        former_names: Vec::new(),
        max_attempts: None,
        timeout: None,
        outage_limit: None,
        backoff: None,
        misfire: None,
        priority: None,
        queue: None,
        version: None,
        migrate_from: Vec::new(),
        unique_args: false,
        krate: syn::parse_quote!(::rda),
    };
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let key = meta.path.get_ident().map(ToString::to_string);
        match key.as_deref() {
            Some("name") => args.name = Some(meta.value()?.parse()?),
            Some("former_names") => {
                let content;
                let input = meta.value()?;
                syn::bracketed!(content in input);
                args.former_names = content
                    .parse_terminated(<LitStr as Parse>::parse, syn::Token![,])?
                    .into_iter()
                    .collect();
            }
            Some("max_attempts") => args.max_attempts = Some(meta.value()?.parse()?),
            Some("timeout") => args.timeout = Some(meta.value()?.parse()?),
            Some("outage_limit") => args.outage_limit = Some(meta.value()?.parse()?),
            Some("backoff") => args.backoff = Some(meta.value()?.parse()?),
            Some("misfire") => args.misfire = Some(meta.value()?.parse()?),
            Some("priority") => {
                let priority: syn::Ident = meta.value()?.parse()?;
                if !PRIORITIES.contains(&priority.to_string().as_str()) {
                    return Err(syn::Error::new(
                        priority.span(),
                        "a job priority is `High`, `Normal`, `Low` or `Bulk`",
                    ));
                }
                args.priority = Some(priority);
            }
            Some("queue") => args.queue = Some(meta.value()?.parse()?),
            Some("version") => args.version = Some(meta.value()?.parse()?),
            Some("migrate_from") => {
                let input = meta.value()?;
                args.migrate_from = if input.peek(syn::token::Bracket) {
                    let content;
                    syn::bracketed!(content in input);
                    content
                        .parse_terminated(Type::parse, syn::Token![,])?
                        .into_iter()
                        .collect()
                } else {
                    vec![input.parse()?]
                };
            }
            Some("unique") => {
                let value: syn::Ident = meta.value()?.parse()?;
                if value != "args" {
                    return Err(syn::Error::new(
                        value.span(),
                        "`unique` takes `args`: jobs with equal payloads are not enqueued twice",
                    ));
                }
                args.unique_args = true;
            }
            Some("crate") => args.krate = meta.value()?.parse()?,
            _ => return Err(meta.error(format!("unknown `#[job]` key; expected {KEYS}"))),
        }
        Ok(())
    });
    if let Err(error) = syn::parse::Parser::parse2(parser, attr) {
        errors.push(error);
    }
    let function = match syn::parse2::<ItemFn>(item) {
        Ok(function) => function,
        Err(error) => return error.to_compile_error(),
    };
    let (vis, ident) = (function.vis.clone(), function.sig.ident.clone());
    let payload = match function.sig.inputs.iter().nth(1) {
        Some(FnArg::Typed(payload)) => payload_type(&payload.ty),
        _ => None,
    };
    let output = generate(&args, function, &mut errors);
    let Some(error) = errors.0 else {
        return output;
    };
    let private = private(&args.krate);
    // Without its payload type the stub would only add errors of its own.
    let imp = payload.map(|payload| {
        quote! {
            impl #private::JobHandler for #ident {
                type Payload = #payload;
                const NAME: &'static str = "";

                fn run(
                    &self,
                    _: #private::JobCtx,
                    _: Self::Payload,
                ) -> #private::BoxFuture<'static, #private::Result> {
                    ::core::unimplemented!()
                }
            }
        }
    });
    stub(&error, &vis, &ident, &imp.unwrap_or_default())
}

fn generate(args: &Args, mut function: ItemFn, errors: &mut Errors) -> TokenStream {
    let ident = function.sig.ident.clone();
    let own_name_taken = crate::own_name::is_taken(&function.sig);
    if function.sig.asyncness.is_none() {
        errors.at(function.sig.span(), "a `#[job]` must be an `async fn`");
    }
    crate::command::check_returns_result(&function.sig, "a `#[job]`", errors);
    crate::command::check_context(function.sig.inputs.first(), errors);
    if !function.sig.generics.params.is_empty() {
        errors.at(function.sig.generics.span(), "a `#[job]` cannot be generic");
    }
    let inputs: Vec<&FnArg> = function.sig.inputs.iter().collect();
    let states = crate::task::states(inputs.iter().skip(2).copied(), "payload", errors);
    let payload = match inputs.as_slice() {
        [_, FnArg::Typed(payload), ..] => payload_type(&payload.ty).unwrap_or_else(|| {
            errors.at(
                payload.ty.span(),
                "the second parameter must be the payload: `Job(value): Job<T>`",
            );
            syn::parse_quote!(())
        }),
        _ => {
            errors.at(
                function.sig.inputs.span(),
                "a `#[job]` takes the context and the payload first: `ctx: JobCtx, Job(value): Job<T>`",
            );
            syn::parse_quote!(())
        }
    };
    let name = match &args.name {
        Some(name) => {
            let text = name.value();
            let valid = (1..=64).contains(&text.len())
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
            if !valid {
                errors.at(
                    name.span(),
                    "a job name is 1 to 64 ASCII letters, digits, `_`, `-`, `.` or `:`",
                );
            }
            name.clone()
        }
        None => LitStr::new(
            ident.to_string().trim_start_matches("r#"),
            Span::call_site(),
        ),
    };

    let krate = &args.krate;
    let private = quote!(#krate::__private);
    let mut options = quote!(#private::JobOptions::new());
    if let Some(attempts) = &args.max_attempts {
        options = quote!(#options.max_attempts(#attempts));
    }
    if let Some(timeout) = &args.timeout {
        options = quote!(#options.timeout(#timeout));
    }
    if let Some(limit) = &args.outage_limit {
        options = quote!(#options.outage_limit(#limit));
    }
    if let Some(backoff) = &args.backoff {
        options = quote!(#options.backoff(#private::Backoff::#backoff));
    }
    if let Some(misfire) = &args.misfire {
        options = quote!(#options.misfire(#private::Misfire::#misfire));
    }
    if let Some(priority) = &args.priority {
        options = quote!(#options.priority(#private::JobPriority::#priority));
    }
    if args.unique_args {
        options = quote!(#options.unique_args());
    }
    if let Some(queue) = &args.queue {
        options = quote!(#options.queue(#queue));
    }
    let versions = versions(args, &payload, &private, errors);
    let former_names = (!args.former_names.is_empty()).then(|| {
        let names = &args.former_names;
        quote!(const FORMER_NAMES: &'static [&'static str] = &[#(#names),*];)
    });

    let vis = function.vis.clone();
    let docs: Vec<_> = function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .cloned()
        .collect();
    function.sig.ident = format_ident!("run", span = ident.span());
    function.vis = syn::parse_quote!(pub);
    // Every value it takes is a parameter.
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::too_many_arguments)]));

    let state_values = crate::task::state_values(&states);
    let state_bindings = crate::task::state_bindings(&states, &private);

    let imp = quote! {
        impl #ident {
            #function
        }

        impl #private::JobHandler for #ident {
            type Payload = #payload;
            const NAME: &'static str = #name;

            #former_names

            #versions

            fn options(&self) -> #private::JobOptions {
                #[allow(unused_imports)]
                use #private::{days, hours, mins, ms, secs};
                #options
            }

            fn run(
                &self,
                ctx: #private::JobCtx,
                payload: Self::Payload,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::std::boxed::Box::pin(async move {
                    #(#state_bindings)*
                    #ident::run(ctx, #private::Job(payload), #(#state_values),*)
                        .await
                        .map_err(::core::convert::Into::<#private::Error>::into)
                })
            }
        }
    };
    let imp = crate::own_name::free(&ident, own_name_taken, imp);

    quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug)]
        #vis struct #ident;

        #imp
    }
}

/// `VERSION` and `migrate` of the `JobHandler` impl: each type of
/// `migrate_from` is the payload of one version before `version`, oldest
/// first, and converts with `From`/`Into` to the next one, the last to the
/// payload.
fn versions(
    args: &Args,
    payload: &Type,
    private: &TokenStream,
    errors: &mut Errors,
) -> TokenStream {
    let Some(version) = &args.version else {
        if let Some(first) = args.migrate_from.first() {
            errors.at(first.span(), "`migrate_from` needs the current `version`");
        }
        return TokenStream::new();
    };
    let current = match version.base10_parse::<u32>() {
        Ok(current) if current >= 1 => current,
        _ => {
            errors.at(version.span(), "a payload version is a whole number from 1");
            return TokenStream::new();
        }
    };
    let older = &args.migrate_from;
    let Some(oldest) = u32::try_from(older.len())
        .ok()
        .filter(|&count| count < current)
        .map(|count| current - count)
    else {
        errors.at(
            version.span(),
            format!(
                "`migrate_from` lists more versions than the {} before {current}",
                current - 1
            ),
        );
        return TokenStream::new();
    };
    let arms = older.iter().enumerate().map(|(index, ty)| {
        let saved = oldest + u32::try_from(index).unwrap_or(0);
        let steps = older[index + 1..].iter();
        quote! {
            #saved => {
                let value: #ty = #private::json_from_slice(&mut payload)?;
                #(let value: #steps = ::core::convert::Into::into(value);)*
                ::core::result::Result::Ok(::core::convert::Into::<#payload>::into(value))
            }
        }
    });
    let migrate = (!older.is_empty()).then(|| {
        quote! {
            fn migrate(
                &self,
                version: u32,
                mut payload: ::std::vec::Vec<u8>,
            ) -> #private::Result<Self::Payload> {
                match version {
                    #(#arms)*
                    _ => ::core::result::Result::Err(
                        #private::unsupported_version(<Self as #private::JobHandler>::NAME, version),
                    ),
                }
            }
        }
    });
    quote! {
        const VERSION: u32 = #current;
        #migrate
    }
}

/// `T` of a `Job<T>` parameter type.
fn payload_type(ty: &Type) -> Option<Type> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last()?;
    if last.ident != "Job" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &last.arguments else {
        return None;
    };
    match arguments.args.first()? {
        GenericArgument::Type(ty) if arguments.args.len() == 1 => Some(ty.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{expand, payload_type};
    use quote::quote;

    #[test]
    fn payload_types_come_from_job_parameters() {
        let ty = payload_type(&syn::parse_quote!(rda::jobs::Job<Vec<u8>>)).unwrap();
        assert_eq!(quote!(#ty).to_string(), quote!(Vec<u8>).to_string());
        assert!(payload_type(&syn::parse_quote!(Vec<u8>)).is_none());
        assert!(payload_type(&syn::parse_quote!(Job)).is_none());
    }

    #[test]
    fn bad_jobs_are_reported() {
        let item = quote!(
            fn sync_job(ctx: JobCtx, Job(x): Job<u8>) -> Result {
                Ok(())
            }
        );
        assert!(expand(quote!(), item).to_string().contains("async fn"));
        let item = quote!(
            async fn one(ctx: JobCtx) -> Result {
                Ok(())
            }
        );
        assert!(
            expand(quote!(), item)
                .to_string()
                .contains("the payload first")
        );
        let item = quote!(
            async fn named(ctx: JobCtx, Job(x): Job<u8>) -> Result {
                Ok(())
            }
        );
        let output = expand(quote!(name = "has space"), item.clone()).to_string();
        assert!(output.contains("job name"), "{output}");
        assert!(
            expand(quote!(retries = 3), item.clone())
                .to_string()
                .contains("unknown")
        );
        let output = expand(quote!(former_names = ["old", "older"]), item.clone()).to_string();
        assert!(
            output.contains(r#"FORMER_NAMES : & 'static [& 'static str] = & ["old" , "older"]"#),
            "{output}"
        );
        let output = expand(quote!(priority = Urgent), item.clone()).to_string();
        assert!(output.contains("job priority"), "{output}");
        let output = expand(
            quote!(priority = Low, misfire = skip(), queue = "mail"),
            item,
        )
        .to_string();
        assert!(output.contains(r#"queue ("mail")"#), "{output}");
        assert!(output.contains("JobPriority :: Low"), "{output}");
        assert!(output.contains("Misfire :: skip ()"), "{output}");
    }

    #[test]
    fn a_job_with_an_error_leaves_a_stub() {
        let output = expand(
            quote!(queue = "a", queue = "b"),
            quote!(
                pub async fn mail(ctx: JobCtx, Job(x): Job<Letter>) -> Result {
                    Ok(())
                }
            ),
        )
        .to_string();
        assert!(output.contains("`queue` is given twice"), "{output}");
        assert!(output.contains("pub struct mail ;"), "{output}");
        assert!(output.contains("type Payload = Letter ;"), "{output}");
        let output = expand(
            quote!(),
            quote!(
                async fn mail(ctx: JobCtx) {}
            ),
        )
        .to_string();
        assert!(output.contains("struct mail ;"), "{output}");
        assert!(!output.contains("JobHandler for mail"), "{output}");
    }

    #[test]
    fn payload_versions_and_unique_args_are_checked() {
        let item = quote!(
            async fn versioned(ctx: JobCtx, Job(x): Job<Current>) -> Result {
                Ok(())
            }
        );
        let expand_with = |attr| expand(attr, item.clone()).to_string();
        let output = expand_with(quote!(version = 3, migrate_from = [V1, V2], unique = args));
        assert!(output.contains("const VERSION : u32 = 3u32"), "{output}");
        assert!(output.contains("1u32 =>"), "{output}");
        assert!(output.contains("let value : V2 ="), "{output}");
        assert!(output.contains("unique_args ()"), "{output}");
        let output = expand_with(quote!(version = 2, migrate_from = OnlyOne));
        assert!(
            output.contains("1u32 =>") && !output.contains("2u32 =>"),
            "{output}"
        );
        for (attr, message) in [
            (quote!(version = 0), "from 1"),
            (quote!(migrate_from = V1), "needs the current `version`"),
            (
                quote!(version = 2, migrate_from = [V0, V1]),
                "more versions",
            ),
            (quote!(unique = all), "takes `args`"),
        ] {
            let output = expand_with(attr);
            assert!(output.contains(message), "{output}");
        }
    }
}
