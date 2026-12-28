//! `#[task]`: an `async fn(TaskCtx, State<A>, ..) -> Result`, whose later
//! parameters are made from the context (`FromContext`), becomes a
//! unit struct implementing `TaskHandler`, which `Tasks::register` takes.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Expr, FnArg, ItemFn, LitStr, Path, Type};

use crate::command::{Errors, Seen, private, stub};

/// The parsed `#[task(..)]` keys.
struct Args {
    name: Option<LitStr>,
    /// The trigger key (`every`, `fixed_delay`, `cron`) and its value.
    trigger: Option<(syn::Ident, Expr)>,
    /// The time zone of a `cron` schedule.
    tz: Option<LitStr>,
    start_after: Option<Expr>,
    jitter: Option<Expr>,
    overlap: Option<syn::Ident>,
    /// `scope = singleton`.
    singleton: bool,
    lease_ttl: Option<Expr>,
    /// `scope = cluster`.
    cluster: Option<syn::Ident>,
    misfire: Option<TokenStream>,
    /// `count = n`: the task stops after `n` runs.
    count: Option<Expr>,
    /// `retry(n, delay)`: how often a failed run is repeated.
    retry: Option<(Expr, Expr)>,
    /// `timeout = limit`: how long one run may take.
    timeout: Option<Expr>,
    /// `before = path` and `after = path`: the hooks.
    before: Option<Path>,
    after: Option<Path>,
    krate: Path,
}

const KEYS: &str = "every, fixed_delay, cron, tz, start_after, jitter, overlap, scope, lease_ttl, \
                    misfire, count, retry, timeout, before, after, name or crate";

const OVERLAPS: [&str; 3] = ["Skip", "Queue1", "Allow"];

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut errors = Errors::default();
    let mut args = Args {
        name: None,
        trigger: None,
        tz: None,
        start_after: None,
        jitter: None,
        overlap: None,
        singleton: false,
        lease_ttl: None,
        cluster: None,
        misfire: None,
        count: None,
        retry: None,
        timeout: None,
        before: None,
        after: None,
        krate: syn::parse_quote!(::rda),
    };
    let mut seen = Seen::default();
    let parser = syn::meta::parser(|meta| {
        seen.check(&meta)?;
        let Some(key) = meta.path.get_ident().cloned() else {
            return Err(meta.error(format!("unknown `#[task]` key; expected {KEYS}")));
        };
        match key.to_string().as_str() {
            "every" | "fixed_delay" | "cron" => {
                if let Some((first, _)) = &args.trigger {
                    return Err(meta.error(format!(
                        "a task has one schedule; `{first}` is already given"
                    )));
                }
                args.trigger = Some((key, meta.value()?.parse()?));
            }
            "tz" => args.tz = Some(meta.value()?.parse()?),
            "name" => args.name = Some(meta.value()?.parse()?),
            "start_after" => args.start_after = Some(meta.value()?.parse()?),
            "jitter" => args.jitter = Some(meta.value()?.parse()?),
            "overlap" => {
                let overlap: syn::Ident = meta.value()?.parse()?;
                if !OVERLAPS.contains(&overlap.to_string().as_str()) {
                    return Err(syn::Error::new(
                        overlap.span(),
                        "an overlap policy is `Skip`, `Queue1` or `Allow`",
                    ));
                }
                args.overlap = Some(overlap);
            }
            "singleton" => {
                return Err(meta.error("a singleton is a scope: write `scope = singleton`"));
            }
            "lease_ttl" => args.lease_ttl = Some(meta.value()?.parse()?),
            "scope" => {
                let scope: syn::Ident = meta.value()?.parse()?;
                match scope.to_string().as_str() {
                    "cluster" => args.cluster = Some(scope),
                    "singleton" => args.singleton = true,
                    "process" => {}
                    _ => {
                        return Err(syn::Error::new(
                            scope.span(),
                            "a task scope is `process` (the default), `singleton` or `cluster`",
                        ));
                    }
                }
            }
            "misfire" => args.misfire = Some(misfire(&meta.value()?.parse()?)?),
            "count" => args.count = Some(meta.value()?.parse()?),
            "retry" => {
                let content;
                syn::parenthesized!(content in meta.input);
                let retries = content.parse()?;
                content.parse::<syn::Token![,]>()?;
                let delay = content.parse()?;
                content.parse::<Option<syn::Token![,]>>()?;
                if !content.is_empty() {
                    return Err(content.error("expected `retry(times, delay)`"));
                }
                args.retry = Some((retries, delay));
            }
            "timeout" => args.timeout = Some(meta.value()?.parse()?),
            "before" => args.before = Some(meta.value()?.parse()?),
            "after" => args.after = Some(meta.value()?.parse()?),
            "crate" => args.krate = meta.value()?.parse()?,
            _ => return Err(meta.error(format!("unknown `#[task]` key; expected {KEYS}"))),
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
    let output = generate(&args, function, &mut errors);
    let Some(error) = errors.0 else {
        return output;
    };
    let private = private(&args.krate);
    let imp = quote! {
        impl #private::TaskHandler for #ident {
            const NAME: &'static str = "";

            fn options(&self) -> #private::TaskOptions {
                ::core::unimplemented!()
            }

            fn run(
                &self,
                _: #private::TaskCtx,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::core::unimplemented!()
            }
        }
    };
    stub(&error, &vis, &ident, &imp)
}

fn generate(args: &Args, mut function: ItemFn, errors: &mut Errors) -> TokenStream {
    let ident = function.sig.ident.clone();
    let own_name_taken = crate::own_name::is_taken(&function.sig);
    if function.sig.asyncness.is_none() {
        errors.at(function.sig.span(), "a `#[task]` must be an `async fn`");
    }
    crate::command::check_returns_result(&function.sig, "a `#[task]`", errors);
    crate::command::check_context(function.sig.inputs.first(), errors);
    if !function.sig.generics.params.is_empty() {
        errors.at(
            function.sig.generics.span(),
            "a `#[task]` cannot be generic",
        );
    }
    let mut inputs = function.sig.inputs.iter();
    if inputs.next().is_none() {
        errors.at(
            function.sig.inputs.span(),
            "a `#[task]` takes the context first: `ctx: TaskCtx`",
        );
    }
    let states = states(inputs, "context", errors);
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
                    "a task name is 1 to 64 ASCII letters, digits, `_`, `-`, `.` or `:`",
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
    let mut options = match (&args.trigger, &args.tz) {
        (Some((key, pattern)), Some(tz)) if key == "cron" => {
            quote!(#private::cron_task(#pattern, #tz, #name))
        }
        (Some((key, _)), None) if key == "cron" => {
            errors.at(
                key.span(),
                "a cron schedule needs its time zone: `tz = \"Europe/Berlin\"` (or `\"UTC\"`)",
            );
            TokenStream::new()
        }
        (Some((key, value)), tz) => {
            if let Some(tz) = tz {
                errors.at(tz.span(), "`tz` belongs to a `cron` schedule");
            }
            quote!(#private::TaskOptions::#key(#value))
        }
        (None, _) => {
            errors.at(
                Span::call_site(),
                "a `#[task]` needs a schedule: `every = ..`, `fixed_delay = ..` or \
                 `cron = \"..\", tz = \"..\"`",
            );
            TokenStream::new()
        }
    };
    if let Some(delay) = &args.start_after {
        options = quote!(#options.start_after(#delay));
    }
    if let Some(jitter) = &args.jitter {
        options = quote!(#options.jitter(#jitter));
    }
    if let Some(overlap) = &args.overlap {
        let fixed_delay = args
            .trigger
            .as_ref()
            .is_some_and(|(key, _)| key == "fixed_delay");
        if fixed_delay && overlap != "Skip" {
            errors.at(
                overlap.span(),
                "a `fixed_delay` task never overlaps: each run starts after the last one ends",
            );
        }
        options = quote!(#options.overlap(#private::Overlap::#overlap));
    }
    if args.singleton {
        options = quote!(#options.scope(#private::TaskScope::Singleton));
    }
    if let Some(ttl) = &args.lease_ttl {
        if !args.singleton {
            errors.at(ttl.span(), "`lease_ttl` needs `scope = singleton`");
        }
        options = quote!(#options.lease_ttl(#ttl));
    }
    if let Some(cluster) = &args.cluster {
        let fixed_delay = args
            .trigger
            .as_ref()
            .is_some_and(|(key, _)| key == "fixed_delay");
        if fixed_delay {
            errors.at(
                cluster.span(),
                "a cluster task needs a fixed schedule: `every`, not `fixed_delay` \
                 (each process would compute other times)",
            );
        }
        if args.overlap.is_some() || args.start_after.is_some() {
            errors.at(
                cluster.span(),
                "a cluster task follows the clock: `overlap` and `start_after` do not apply",
            );
        }
        options = quote!(#options.scope(#private::TaskScope::Cluster));
    }
    if let Some(misfire) = &args.misfire {
        if args.cluster.is_none() {
            errors.at(
                Span::call_site(),
                "`misfire` applies to `scope = cluster` tasks only",
            );
        }
        options = quote!(#options.misfire(#private::TaskMisfire::#misfire));
    }
    if let Some(count) = &args.count {
        if let Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(int),
            ..
        }) = count
            && int.base10_parse::<u64>().is_ok_and(|count| count == 0)
        {
            errors.at(count.span(), "a task's `count` is at least 1");
        }
        options = quote!(#options.count(#count));
    }
    if let Some((retries, delay)) = &args.retry {
        options = quote!(#options.retry(#retries, #delay));
    }
    if let Some(limit) = &args.timeout {
        options = quote!(#options.timeout(#limit));
    }
    for (key, hook) in [("before", &args.before), ("after", &args.after)] {
        let Some(hook) = hook else { continue };
        let method = format_ident!("{key}");
        options = quote!(#options.#method(#hook));
    }
    if let Some(cluster) = &args.cluster
        && (args.count.is_some()
            || args.retry.is_some()
            || args.before.is_some()
            || args.after.is_some())
    {
        errors.at(
            cluster.span(),
            "a cluster task runs as separate jobs across processes: `count`, `retry`, \
             `before` and `after` do not apply",
        );
    }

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
    let state_values = state_values(&states);
    let state_bindings = state_bindings(&states, &private);

    let imp = quote! {
        impl #ident {
            #function
        }

        impl #private::TaskHandler for #ident {
            const NAME: &'static str = #name;

            fn options(&self) -> #private::TaskOptions {
                #[allow(unused_imports)]
                use #private::{days, hours, mins, ms, secs};
                #options
            }

            fn run(
                &self,
                ctx: #private::TaskCtx,
            ) -> #private::BoxFuture<'static, #private::Result> {
                ::std::boxed::Box::pin(async move {
                    #(#state_bindings)*
                    #ident::run(ctx, #(#state_values),*)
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

/// The types of the shared values `inputs` takes, which `FromContext`
/// checks; an error for a `self`.
pub(crate) fn states<'a>(
    inputs: impl Iterator<Item = &'a FnArg>,
    first: &str,
    errors: &mut Errors,
) -> Vec<Type> {
    let mut states = Vec::new();
    for input in inputs {
        match input {
            FnArg::Typed(typed) => states.push((*typed.ty).clone()),
            FnArg::Receiver(_) => errors.at(
                input.span(),
                format!(
                    "the parameters after the {first} are shared values: `State(value): State<T>`"
                ),
            ),
        }
    }
    states
}

/// The names of the variables that hold the shared values.
pub(crate) fn state_values(states: &[Type]) -> Vec<syn::Ident> {
    (0..states.len())
        .map(|index| format_ident!("__state{index}"))
        .collect()
}

/// Reads the shared values from `ctx`.
pub(crate) fn state_bindings(states: &[Type], private: &TokenStream) -> Vec<TokenStream> {
    let values = state_values(states);
    let bindings = states.iter().zip(values);
    bindings
        .map(|(ty, value)| {
            // Spanned, so that a type that cannot be one is marked itself.
            let span = ty.span().resolved_at(Span::call_site());
            quote_spanned! {span=>
                let #value = <#ty as #private::ContextParam>::context_param(&ctx)?;
            }
        })
        .collect()
}

/// The `Misfire` variant of a `misfire = ..` value: `coalesce`, `skip`
/// or `fire_all(max)`.
fn misfire(value: &Expr) -> syn::Result<TokenStream> {
    let message = "a task misfire policy is `coalesce`, `skip` or `fire_all(max)`";
    match value {
        Expr::Path(path) if path.path.is_ident("coalesce") => Ok(quote!(Coalesce)),
        Expr::Path(path) if path.path.is_ident("skip") => Ok(quote!(Skip)),
        Expr::Call(call) if call.args.len() == 1 => match &*call.func {
            Expr::Path(path) if path.path.is_ident("fire_all") => {
                let max = &call.args[0];
                Ok(quote!(FireAll { max: #max }))
            }
            _ => Err(syn::Error::new(value.span(), message)),
        },
        _ => Err(syn::Error::new(value.span(), message)),
    }
}

#[cfg(test)]
mod tests {
    use super::expand;
    use quote::quote;

    #[test]
    fn tasks_expand_to_handlers() {
        let item = quote!(
            async fn cleanup(ctx: TaskCtx, State(db): State<Db>) -> Result {
                Ok(())
            }
        );
        let output = expand(
            quote!(
                every = hours(1),
                jitter = secs(5),
                overlap = Queue1,
                timeout = mins(9)
            ),
            item,
        )
        .to_string();
        assert!(
            output.contains("TaskOptions :: every (hours (1))"),
            "{output}"
        );
        assert!(output.contains(". jitter (secs (5))"), "{output}");
        assert!(output.contains("Overlap :: Queue1"), "{output}");
        assert!(output.contains(". timeout (mins (9))"), "{output}");
        assert!(
            output.contains(
                "< State < Db > as :: rda :: __private :: ContextParam > :: context_param"
            ),
            "{output}"
        );
        assert!(
            output.contains("const NAME : & 'static str = \"cleanup\""),
            "{output}"
        );
        let item = quote!(
            async fn poll(ctx: TaskCtx) -> Result {
                Ok(())
            }
        );
        let output = expand(
            quote!(every = secs(30), scope = singleton, lease_ttl = secs(20)),
            item.clone(),
        )
        .to_string();
        assert!(
            output.contains("TaskScope :: Singleton) . lease_ttl (secs (20))"),
            "{output}"
        );
        let output = expand(
            quote!(every = hours(1), scope = cluster, misfire = fire_all(3)),
            item.clone(),
        )
        .to_string();
        assert!(output.contains("TaskScope :: Cluster"), "{output}");
        let cron = expand(
            quote!(cron = "0 9 * * MON", tz = "Europe/Berlin", scope = cluster),
            item.clone(),
        )
        .to_string();
        assert!(
            cron.contains("cron_task (\"0 9 * * MON\" , \"Europe/Berlin\" , \"poll\")"),
            "{cron}"
        );
        assert!(
            output.contains("TaskMisfire :: FireAll { max : 3 }"),
            "{output}"
        );
        let hooked = expand(
            quote!(
                every = secs(30),
                count = 3,
                before = warm_up,
                after = report::done
            ),
            item.clone(),
        )
        .to_string();
        assert!(
            hooked.contains(". count (3) . before (warm_up) . after (report :: done)"),
            "{hooked}"
        );
    }

    #[test]
    fn a_process_task_can_be_retried() {
        let item = quote!(
            async fn import(ctx: TaskCtx) -> Result {
                Ok(())
            }
        );
        let output = expand(
            quote!(every = days(1), scope = process, retry(3, secs(5))),
            item.clone(),
        )
        .to_string();
        assert!(!output.contains("compile_error"), "{output}");
        assert!(output.contains(". retry (3 , secs (5))"), "{output}");
        // `process` is the default, so there is nothing to set.
        assert!(!output.contains("TaskScope"), "{output}");
        // The helpers a key may use.
        assert!(
            output.contains("{ days , hours , mins , ms , secs }"),
            "{output}"
        );

        let output = expand(quote!(every = days(1), retry(3, secs(5), 2)), item).to_string();
        assert!(output.contains("retry(times, delay)"), "{output}");
    }

    #[test]
    fn a_task_with_an_error_leaves_a_stub() {
        let output = expand(
            quote!(every = secs(1), jitter = secs(1), jitter = secs(2)),
            quote!(
                pub async fn poll(ctx: TaskCtx) -> Result {
                    Ok(())
                }
            ),
        )
        .to_string();
        assert!(output.contains("`jitter` is given twice"), "{output}");
        assert!(output.contains("pub struct poll ;"), "{output}");
        assert!(output.contains("TaskHandler for poll"), "{output}");
    }

    #[test]
    fn bad_tasks_are_reported() {
        let item = quote!(
            async fn poll(ctx: TaskCtx) -> Result {
                Ok(())
            }
        );
        for (attr, message) in [
            (quote!(), "needs a schedule"),
            (
                quote!(every = secs(1), fixed_delay = secs(1)),
                "one schedule",
            ),
            (quote!(every = secs(1), overlap = Never), "overlap policy"),
            (
                quote!(fixed_delay = secs(1), overlap = Allow),
                "never overlaps",
            ),
            (quote!(every = secs(1), name = "no spaces"), "task name"),
            (quote!(every = secs(1), retries = 3), "unknown"),
            (
                quote!(every = secs(1), lease_ttl = secs(30)),
                "needs `scope = singleton`",
            ),
            (quote!(every = secs(1), scope = galaxy), "task scope"),
            (quote!(cron = "0 9 * * *"), "needs its time zone"),
            (quote!(every = secs(1), tz = "UTC"), "belongs to a `cron`"),
            (
                quote!(fixed_delay = secs(1), scope = cluster),
                "fixed schedule",
            ),
            (
                quote!(every = secs(1), singleton),
                "write `scope = singleton`",
            ),
            (
                quote!(every = secs(1), misfire = skip),
                "cluster` tasks only",
            ),
            (
                quote!(every = secs(1), scope = cluster, misfire = later),
                "misfire policy",
            ),
            (quote!(every = secs(1), count = 0), "at least 1"),
            (
                quote!(every = secs(1), scope = cluster, after = done),
                "do not apply",
            ),
            (quote!(every = secs(1), before = "warm_up"), "expected"),
        ] {
            let output = expand(attr, item.clone()).to_string();
            assert!(output.contains(message), "{output}");
        }
        let sync = quote!(
            fn poll(ctx: TaskCtx) -> Result {
                Ok(())
            }
        );
        assert!(
            expand(quote!(every = secs(1)), sync)
                .to_string()
                .contains("async fn")
        );
        let extra = quote!(
            async fn poll(ctx: TaskCtx, count: u32) -> Result {
                Ok(())
            }
        );
        let output = expand(quote!(every = secs(1)), extra).to_string();
        assert!(
            output.contains("< u32 as :: rda :: __private :: ContextParam >"),
            "the compiler says what is wrong with the type: {output}"
        );
    }
}
