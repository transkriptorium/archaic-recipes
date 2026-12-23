//! `#[archaic_glue::function]`; see that crate.
use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{
    Error, FnArg, GenericArgument, ItemFn, LitStr, Pat, PathArguments, Result, ReturnType, Type,
};

#[proc_macro_attribute]
pub fn function(attr: TokenStream, item: TokenStream) -> TokenStream {
    let f = syn::parse_macro_input!(item as ItemFn);
    let out = expand(attr.into(), &f).unwrap_or_else(|e| {
        // the function stays, so that its imports are not called unused beside the one thing that is wrong
        let e = e.into_compile_error();
        quote!(#e #[allow(dead_code)] #f)
    });
    out.into()
}

struct Attr {
    name: LitStr,
    output: LitStr,
    schema: LitStr,
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

fn attr(tokens: Tokens) -> Result<Attr> {
    let (mut name, mut version, mut output, mut schema) = (None, None, None, None);
    syn::meta::parser(|m| {
        let of = |s: &str| m.path.is_ident(s);
        let slot = match () {
            _ if of("name") => &mut name,
            _ if of("version") => &mut version,
            _ if of("output") => &mut output,
            _ if of("schema") => &mut schema,
            _ => return Err(m.error("expected name, version, output or schema")),
        };
        *slot = Some(m.value()?.parse::<LitStr>()?);
        Ok(())
    })
    .parse2(tokens)?;
    let name = name.ok_or_else(|| Error::new(Span::call_site(), "name = \"...\" is missing"))?;
    let n = name.value();
    let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    if !(n.starts_with(|c: char| c.is_ascii_lowercase()) && n.chars().all(good) && n.len() <= 48) {
        let why = "a name is a small letter and then small letters, digits and _, 48 in all";
        return Err(Error::new(name.span(), why));
    }
    let own = env("CARGO_PKG_VERSION");
    if let Some(v) = version.filter(|v| v.value() != own) {
        let why = format!(
            "version {} is not the crate version, {own}: a function has the version of its crate",
            v.value()
        );
        return Err(Error::new(v.span(), why));
    }
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if own.split('.').count() != 3 || !own.split('.').all(digits) {
        let why = format!("the crate version {own} is not MAJOR.MINOR.PATCH in digits");
        return Err(Error::new(Span::call_site(), why));
    }
    let or = |v: Option<LitStr>, d: &str| v.unwrap_or_else(|| LitStr::new(d, Span::call_site()));
    Ok(Attr {
        name,
        output: or(output, "out"),
        schema: or(schema, "params.schema.json"),
    })
}

/// `T` of `Result<T, ...>`.
fn ok_type(out: &ReturnType) -> Option<&Type> {
    let ReturnType::Type(_, t) = out else {
        return None;
    };
    let Type::Path(p) = &**t else { return None };
    let last = p.path.segments.last().filter(|s| s.ident == "Result")?;
    let PathArguments::AngleBracketed(a) = &last.arguments else {
        return None;
    };
    match a.args.first()? {
        GenericArgument::Type(t) => Some(t),
        _ => None,
    }
}

fn expand(tokens: Tokens, f: &ItemFn) -> Result<Tokens> {
    let Attr {
        name,
        output,
        schema,
    } = attr(tokens)?;
    let sig = &f.sig;
    if sig.asyncness.is_some() || sig.unsafety.is_some() || !sig.generics.params.is_empty() {
        let why = "a glue function is a plain function: not async, not unsafe, not generic";
        return Err(Error::new(sig.span(), why));
    }
    let (mut ports, mut types) = (vec![], vec![]);
    let mut args: Vec<_> = sig.inputs.iter().collect();
    let params = match args.pop() {
        Some(FnArg::Typed(a)) => match &*a.ty {
            Type::Reference(r) if r.mutability.is_none() => Some(&r.elem),
            _ => None,
        },
        _ => None,
    };
    let params = params.ok_or_else(|| {
        let why = "the last argument must be the params, by reference: `params: &Params`";
        Error::new(sig.inputs.span(), why)
    })?;
    for a in args {
        let port = match a {
            FnArg::Typed(a) => match &*a.pat {
                Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none() => {
                    Some((&p.ident, &a.ty))
                }
                _ => None,
            },
            FnArg::Receiver(_) => None,
        };
        let why = "an input is `name: Type`; the name is the port's";
        let (ident, ty) = port.ok_or_else(|| Error::new(a.span(), why))?;
        ports.push(ident);
        types.push(ty);
    }
    let out = ok_type(&sig.output).ok_or_else(|| {
        let why =
            "a glue function gives `Result<T, GlueError>`, T being the type of its output port";
        Error::new(sig.output.span(), why)
    })?;
    let why = "the name of an output is a word that Rust does not use itself";
    let out_ident = output.parse::<syn::Ident>();
    let out_ident = out_ident.map_err(|_| Error::new(output.span(), why))?;

    let pascal: String = name
        .value()
        .split('_')
        .flat_map(|w| {
            let (first, rest) = w.split_at(w.len().min(1));
            [first.to_ascii_uppercase(), rest.to_owned()]
        })
        .collect();
    let entry = format_ident!("{pascal}", span = name.span());
    let (ins, outs) = (
        format_ident!("{pascal}Inputs"),
        format_ident!("{pascal}Output"),
    );
    let func = &sig.ident;
    let names = ports.iter().map(|p| p.unraw().to_string());
    let derive = quote! {
        #[serde(crate = "::archaic_glue::__private::serde", deny_unknown_fields)]
        #[schemars(crate = "::archaic_glue::__private::schemars")]
    };
    Ok(quote! {
        #f

        #[derive(::archaic_glue::__private::serde::Deserialize, ::archaic_glue::__private::schemars::JsonSchema)]
        #derive
        pub struct #ins { #(pub #ports: #types,)* }

        #[derive(::archaic_glue::__private::serde::Serialize, ::archaic_glue::__private::schemars::JsonSchema)]
        #derive
        pub struct #outs { pub #out_ident: #out }

        /// This function for the program that serves it.
        pub struct #entry;

        const _: () = {
            use ::archaic_glue::__private as p;

            const PARAMS: &str = ::core::include_str!(::core::concat!(::core::env!("CARGO_MANIFEST_DIR"), "/", #schema));
            static CHECK: p::ParamsCheck = p::ParamsCheck::new(PARAMS);

            fn call(inputs: &[u8], params: &[u8]) -> ::core::result::Result<p::Vec<u8>, ::archaic_glue::GlueError> {
                p::call(&CHECK, inputs, params, |i: #ins, params: &#params| {
                    ::core::result::Result::Ok(#outs { #out_ident: #func(#(i.#ports,)* params)? })
                })
            }

            #[p::linkme::distributed_slice(::archaic_glue::REGISTRY)]
            #[linkme(crate = ::archaic_glue::__private::linkme)]
            static ENTRY: ::archaic_glue::GlueFn = ::archaic_glue::GlueFn {
                name: #name,
                version: ::core::env!("CARGO_PKG_VERSION"),
                krate: ::core::env!("CARGO_PKG_NAME"),
                inputs: &[#((#names, <#types as p::Port>::KIND),)*],
                output: (#output, <#out as p::Port>::KIND),
                params_schema: PARAMS,
                call_json: call,
                openapi: || p::openapi::<#ins, #outs>(&ENTRY),
            };

            impl ::archaic_glue::Function for #entry {
                const ENTRY: &'static ::archaic_glue::GlueFn = &ENTRY;
            }
        };
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    fn refused(attr: Tokens, f: ItemFn) -> String {
        expand(attr, &f).unwrap_err().to_string()
    }

    fn good() -> ItemFn {
        parse_quote!(
            fn f(page: Lines, params: &Params) -> Result<Lines, GlueError> {}
        )
    }

    #[test]
    fn what_is_no_glue_function_is_refused_in_words() {
        let own = env("CARGO_PKG_VERSION");
        assert!(expand(quote!(name = "f"), &good()).is_ok());
        assert!(expand(quote!(name = "f", version = #own), &good()).is_ok());
        let e = refused(quote!(name = "f", version = "9.9.9"), good());
        assert!(e.contains("version 9.9.9 is not the crate version"), "{e}");
        assert!(refused(quote!(), good()).contains("name"));
        assert!(refused(quote!(name = "f", nmae = "g"), good()).contains("expected name"));
        assert!(refused(quote!(name = "f", output = "a b"), good()).contains("output"));
        for name in ["", "Read-It", "1a", "_a", "año", &"a".repeat(49)] {
            let e = refused(quote!(name = #name), good());
            assert!(e.contains("small letter"), "{name}: {e}");
        }
        let cases: [(ItemFn, &str); 7] = [
            (
                parse_quote!(
                    fn f(page: Lines) -> Result<Lines, GlueError> {}
                ),
                "the last argument must be the params",
            ),
            (
                parse_quote!(
                    fn f(p: &mut Params) -> Result<Lines, GlueError> {}
                ),
                "the last argument must be the params",
            ),
            (
                parse_quote!(
                    fn f((a, b): Lines, p: &Params) -> Result<Lines, GlueError> {}
                ),
                "an input is",
            ),
            (
                parse_quote!(
                    fn f(page: Lines, p: &Params) -> Lines {}
                ),
                "gives `Result<T, GlueError>`",
            ),
            (
                parse_quote!(
                    fn f(page: Lines, p: &Params) {}
                ),
                "gives `Result<T, GlueError>`",
            ),
            (
                parse_quote!(
                    async fn f(p: &Params) -> Result<Lines, GlueError> {}
                ),
                "not async",
            ),
            (
                parse_quote!(
                    fn f<T>(p: &Params) -> Result<T, GlueError> {}
                ),
                "not generic",
            ),
        ];
        for (f, why) in cases {
            let e = refused(quote!(name = "f"), f);
            assert!(e.contains(why), "{e}");
        }
    }
}
