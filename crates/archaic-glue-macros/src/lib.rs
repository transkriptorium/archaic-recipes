//! `#[archaic_glue::function]` and `archaic_glue::params!`; see that crate.
mod schema;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use schema::{Kind, Param};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{
    Error, FnArg, GenericArgument, Ident, ItemFn, LitStr, Pat, PathArguments, Result, ReturnType,
    Type,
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

/// The type `Params`, from the `params.schema.json` of the crate.
#[proc_macro]
pub fn params(input: TokenStream) -> TokenStream {
    let input = Tokens::from(input);
    let made = if input.is_empty() {
        let path = std::path::Path::new(&env("CARGO_MANIFEST_DIR")).join("params.schema.json");
        std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| Ok(params_type(&schema::read(&t)?, &path.display().to_string())))
    } else {
        Err("it takes nothing: a function's schema is the params.schema.json of its crate".into())
    };
    let made = made.unwrap_or_else(|e| {
        let e = Error::new(Span::call_site(), format!("params.schema.json: {e}"));
        e.into_compile_error()
    });
    made.into()
}

/// `path`: where the schema is. A text and not `env!`, so that nothing of the environment counts as read (`brought_in`).
fn params_type(all: &[Param], path: &str) -> Tokens {
    let field = |p: &Param| {
        let name = field_name(&p.name);
        let ty = match p.kind {
            Kind::Number(..) => quote!(f64),
            Kind::Integer(..) => quote!(i64),
            Kind::Text(_) => quote!(::std::string::String),
            Kind::Flag => quote!(bool),
        };
        let ty = match p.required || p.default.is_some() {
            true => ty,
            false => quote!(::core::option::Option<#ty>),
        };
        let doc = &p.doc;
        quote!(#[doc = #doc] pub #name: #ty)
    };
    let value = |p: &Param| {
        let (name, key) = (field_name(&p.name), &p.name);
        quote!(#name: values.take(#key)?)
    };
    let rule = |p: &Param| {
        let name = &p.name;
        fn or<T: quote::ToTokens>(v: &Option<T>) -> Tokens {
            match v {
                Some(v) => quote!(::core::option::Option::Some(#v)),
                None => quote!(::core::option::Option::None),
            }
        }
        let kind = match &p.kind {
            Kind::Number(min, max) => {
                let (min, max) = (or(min), or(max));
                quote!(Number { min: #min, max: #max })
            }
            Kind::Integer(min, max) => {
                let (min, max) = (or(min), or(max));
                quote!(Integer { min: #min, max: #max })
            }
            Kind::Text(one_of) => quote!(Text(&[#(#one_of),*])),
            Kind::Flag => quote!(Flag),
        };
        let (default, required) = (or(&p.default), p.required);
        quote!(p::Rule { name: #name, kind: p::Kind::#kind, required: #required, default: #default })
    };
    let (fields, rules) = (all.iter().map(field), all.iter().map(rule));
    let values = all.iter().map(value);
    quote! {
        /// The params of this function, as `params.schema.json` declares them.
        #[derive(Debug, Clone, PartialEq)]
        pub struct Params { #(#fields,)* }

        const _: () = {
            use ::archaic_glue::__private as p;
            impl ::archaic_glue::Params for Params {
                const SCHEMA: &'static str = ::core::include_str!(#path);
                const RULES: &'static [p::Rule] = &[#(#rules),*];
                #[allow(unused_variables)]
                fn read(values: &mut p::Values) -> ::core::result::Result<Self, ::archaic_glue::GlueError> {
                    ::core::result::Result::Ok(Self { #(#values,)* })
                }
            }
        };
    }
}

/// A name as a field, also when Rust uses the word itself.
fn field_name(name: &str) -> Ident {
    syn::parse_str(name).unwrap_or_else(|_| match name {
        "self" | "super" | "crate" => format_ident!("{name}_"),
        _ => format_ident!("r#{name}"),
    })
}

struct Attr {
    name: LitStr,
    output: LitStr,
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

fn attr(tokens: Tokens) -> Result<Attr> {
    let (mut name, mut version, mut output) = (None, None, None);
    syn::meta::parser(|m| {
        let of = |s: &str| m.path.is_ident(s);
        let slot = match () {
            _ if of("name") => &mut name,
            _ if of("version") => &mut version,
            _ if of("output") => &mut output,
            _ => return Err(m.error("expected name, version or output")),
        };
        if slot.is_some() {
            return Err(m.error("it is given twice"));
        }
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
    let output = output.unwrap_or_else(|| LitStr::new("out", Span::call_site()));
    Ok(Attr { name, output })
}

/// `T` of `Result<T, ...>`.
fn ok_type(out: &ReturnType) -> Option<&Type> {
    let ReturnType::Type(_, t) = out else {
        return None;
    };
    match &**t {
        Type::Path(p) if last(p) == "Result" => match &p.path.segments.last()?.arguments {
            PathArguments::AngleBracketed(a) => match a.args.first()? {
                GenericArgument::Type(t) => Some(t),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

fn last(p: &syn::TypePath) -> String {
    let last = p.path.segments.last();
    last.map_or(String::new(), |s| s.ident.to_string())
}

fn expand(tokens: Tokens, f: &ItemFn) -> Result<Tokens> {
    let Attr { name, output } = attr(tokens)?;
    let sig = &f.sig;
    let plain = sig.asyncness.is_none() && sig.unsafety.is_none() && sig.abi.is_none();
    if !plain || !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        let why = "a glue function is a plain function: not async, not unsafe, no generics and no lifetimes";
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
        let FnArg::Typed(a) = a else {
            return Err(Error::new(
                a.span(),
                "a glue function is no method: it has no `self`",
            ));
        };
        let ident = match &*a.pat {
            Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none() => &p.ident,
            p => {
                return Err(Error::new(
                    p.span(),
                    "an input is `name: Type`; the name is the port's",
                ));
            }
        };
        let why = match &*a.ty {
            Type::Reference(_) => "an input is taken whole, not by reference: `page: Lines`",
            Type::ImplTrait(_) => "an input names its type: `page: Lines`, not `impl ...`",
            _ => {
                ports.push(ident);
                types.push(&a.ty);
                continue;
            }
        };
        return Err(Error::new(a.ty.span(), why));
    }
    let out = ok_type(&sig.output).ok_or_else(|| {
        let why =
            "a glue function gives `Result<T, GlueError>`, T being the type of its output port";
        Error::new(sig.output.span(), why)
    })?;
    if matches!(out, Type::Path(p) if last(p) == "Option") {
        let why = "an output is always there: give the type itself, or an error";
        return Err(Error::new(out.span(), why));
    }
    let good = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let word = output.value();
    if !word.starts_with(|c: char| c.is_ascii_alphabetic()) || !word.chars().all(good) {
        return Err(Error::new(output.span(), "the name of an output is a word"));
    }

    let pascal: String = name
        .value()
        .split('_')
        .flat_map(|w| {
            let (first, rest) = w.split_at(w.len().min(1));
            [first.to_ascii_uppercase(), rest.to_owned()]
        })
        .collect();
    // the only name this adds beside the function: with its ending it is not one the file imports, as `Lines` or `Result` would be
    let entry = format_ident!("{pascal}Function", span = name.span());
    let func = &sig.ident;
    let (version, krate) = (env("CARGO_PKG_VERSION"), env("CARGO_PKG_NAME"));
    let names: Vec<_> = ports.iter().map(|p| p.unraw().to_string()).collect();
    let at = (0..ports.len()).map(syn::Index::from);
    // Only calls of our own functions and nothing derived: a macro of another crate that a function could reach through `__private` would write code in its
    // name, and about such code the compiler's lints say nothing.
    Ok(quote! {
        #f

        /// This function for the program that serves it.
        pub struct #entry;

        const _: () = {
            use ::archaic_glue::__private as __glue;

            fn __glue_call(__glue_json: &[u8], __glue_given: &[u8]) -> ::core::result::Result<__glue::Vec<u8>, ::archaic_glue::GlueError> {
                __glue::call(
                    (__glue_json, __glue_given),
                    &__GLUE_ENTRY,
                    |__glue_in: &mut __glue::Values| ::core::result::Result::Ok((#(__glue_in.take::<#types>(#names)?,)*)),
                    |__glue_in, __glue_params: &#params| -> ::core::result::Result<#out, ::archaic_glue::GlueError> {
                        #func(#(__glue_in.#at,)* __glue_params)
                    },
                )
            }

            static __GLUE_ENTRY: ::archaic_glue::GlueFn = ::archaic_glue::GlueFn {
                name: #name,
                version: #version,
                krate: #krate,
                inputs: &[#(::archaic_glue::Input {
                    name: #names,
                    kind: <#types as __glue::Port>::KIND,
                    optional: <#types as __glue::Port>::OPTIONAL,
                },)*],
                output: (#output, <#out as __glue::Port>::KIND),
                params_schema: <#params as ::archaic_glue::Params>::SCHEMA,
                call_json: __glue_call,
                openapi: || __glue::openapi(
                    &__GLUE_ENTRY,
                    &[#((#names, __glue::shape::<#types>, <#types as __glue::Port>::OPTIONAL),)*],
                    __glue::shape::<#out>,
                ),
            };

            impl ::archaic_glue::Function for #entry {
                const ENTRY: &'static ::archaic_glue::GlueFn = &__GLUE_ENTRY;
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

    fn with(args: Tokens) -> ItemFn {
        parse_quote!(fn f(#args) -> Result<Lines, GlueError> {})
    }

    #[test]
    fn what_is_no_glue_function_is_refused_in_words() {
        let good = || with(quote!(page: Lines, params: &Params));
        let own = env("CARGO_PKG_VERSION");
        assert!(expand(quote!(name = "f"), &good()).is_ok());
        assert!(expand(quote!(name = "f", version = #own), &good()).is_ok());
        for (attr, why) in [
            (
                quote!(name = "f", version = "9.9.9"),
                "version 9.9.9 is not the crate version",
            ),
            (quote!(), "name = \"...\" is missing"),
            (quote!(name = "f", nmae = "g"), "expected name"),
            (quote!(name = "f", name = "g"), "given twice"),
            (quote!(name = "f", output = "a b"), "output is a word"),
            (quote!(name = "f", output = ""), "output is a word"),
        ] {
            let e = refused(attr, good());
            assert!(e.contains(why), "{e}");
        }
        for name in ["", "Read-It", "1a", "_a", "año", &"a".repeat(49)] {
            let e = refused(quote!(name = #name), good());
            assert!(e.contains("small letter"), "{name}: {e}");
        }
        let cases: Vec<(ItemFn, &str)> = vec![
            (
                with(quote!(page: Lines)),
                "the last argument must be the params",
            ),
            (
                with(quote!(p: &mut Params)),
                "the last argument must be the params",
            ),
            (with(quote!()), "the last argument must be the params"),
            (
                with(quote!((a, b): Lines, p: &Params)),
                "an input is `name: Type`",
            ),
            (with(quote!(page: &Lines, p: &Params)), "not by reference"),
            (with(quote!(page: impl Port, p: &Params)), "names its type"),
            (with(quote!(self, p: &Params)), "no `self`"),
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
                    fn f(p: &Params) -> Result<Option<Lines>, GlueError> {}
                ),
                "always there",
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
                "no generics",
            ),
            (
                parse_quote!(
                    fn f<'a>(p: &'a Params) -> Result<Lines, GlueError> {}
                ),
                "no lifetimes",
            ),
        ];
        for (f, why) in cases {
            let e = refused(quote!(name = "f"), f);
            assert!(e.contains(why), "{e}");
        }
    }
}
