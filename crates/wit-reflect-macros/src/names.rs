//! Naming shared by the derives and the `export` attribute.

use heck::ToKebabCase;
use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::ext::IdentExt;
use syn::{Attribute, Ident, LitStr, Path, parse_quote};

use crate::attributes;

/// Returns the declared WIT name, or the Rust identifier in kebab case.
///
/// A raw identifier such as `r#type` names `type`; rendering escapes keywords.
///
/// # Examples
///
/// ```text
/// byte_length, None           -> "byte-length"
/// r#type, None                -> "type"
/// Session, Some("client")     -> "client"
/// ```
pub(crate) fn kebab_name(ident: &Ident, declared_name: Option<&LitStr>) -> LitStr {
    match declared_name {
        Some(declared_name) => declared_name.clone(),
        None => {
            let rust_name = ident.unraw().to_string();
            let kebab_name = rust_name.to_kebab_case();
            LitStr::new(&kebab_name, ident.span())
        }
    }
}

/// Returns the path of the runtime crate: the `crate = path` attribute or the
/// default.
pub(crate) fn runtime_path(declared_path: Option<&Path>) -> Path {
    match declared_path {
        Some(declared_path) => declared_path.clone(),
        None => parse_quote!(::wit_reflect),
    }
}

/// Returns the name of the hidden function that reflects the signature of
/// `ident`.
///
/// `#[export]` defines it and `operation!` refers to it; both use this rule.
pub(crate) fn companion_ident(ident: &Ident) -> Ident {
    format_ident!("__wit_{}", ident.unraw(), span = ident.span())
}

/// Returns the path by which a component crate names an item, as a string
/// expression.
///
/// `declared_path` is used as written. The default names the item at the root
/// of the crate that declares it. `member` is a function of the item.
///
/// # Examples
///
/// ```text
/// None, Session, Some(inspect)         -> concat!(env!("CARGO_CRATE_NAME"), "::Session::inspect")
/// Some(owner::wit::Session), Session,
///     Some(inspect)                    -> "owner::wit::Session::inspect"
/// ```
pub(crate) fn public_path(
    declared_path: Option<&Path>,
    item: &Ident,
    member: Option<&Ident>,
) -> TokenStream {
    let member_suffix = match member {
        Some(member) => format!("::{member}"),
        None => String::new(),
    };
    match declared_path {
        Some(declared_path) => {
            let written_path = path_text(declared_path);
            let public_path = format!("{written_path}{member_suffix}");
            quote! { #public_path }
        }
        None => {
            let path_in_crate = format!("::{item}{member_suffix}");
            quote! { ::core::concat!(::core::env!("CARGO_CRATE_NAME"), #path_in_crate) }
        }
    }
}

/// Returns the source text of `path`, such as `owner::module::Type`.
///
/// Token text separates tokens with spaces; a path has none.
pub(crate) fn path_text(path: &impl ToTokens) -> String {
    let tokens = path.to_token_stream();
    let spaced_text = tokens.to_string();
    let words = spaced_text.split_whitespace();
    words.collect()
}

/// Returns an item that registers `declaration` for schemas built from the
/// registry.
///
/// `declaration` is statements that add to a `&mut Schema` named `schema`.
/// The position is the place of the mark, so registrations are applied in
/// source order. `item` names what the mark is written on; it orders marks
/// that share a place because one `macro_rules!` call produced them. Nothing
/// is registered on Wasm targets.
pub(crate) fn registration(runtime: &Path, item: &str, declaration: &TokenStream) -> TokenStream {
    quote! {
        #[cfg(not(target_family = "wasm"))]
        #runtime::registry::inventory::submit! {
            #runtime::registry::Registration::new(
                #runtime::registry::Position::new(
                    ::core::env!("CARGO_PKG_NAME"),
                    ::core::file!(),
                    ::core::line!(),
                    ::core::column!(),
                    #item,
                ),
                |schema: &mut #runtime::Schema| {
                    #declaration
                },
            )
        }
    }
}

/// Returns `.with_docs("…")` when the item is documented, otherwise nothing.
pub(crate) fn with_docs(item_attributes: &[Attribute]) -> TokenStream {
    match attributes::docs(item_attributes) {
        Some(documentation) => quote! { .with_docs(#documentation) },
        None => TokenStream::new(),
    }
}
