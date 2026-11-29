//! Expansion of `#[named]` on a type alias.
//!
//! The compiler resolves an alias away before any trait sees the type, so the
//! alias's name is available only here, on the item.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::Parser;
use syn::{ItemType, LitStr, Path};

use crate::attributes::parse_once;
use crate::names::{kebab_name, registration, runtime_path};

/// `#[named(...)]` arguments.
#[derive(Default)]
struct NamedOptions {
    name: Option<LitStr>,
    crate_path: Option<Path>,
}

impl NamedOptions {
    /// Parses the arguments of `#[named(...)]`.
    fn parse(arguments: TokenStream) -> syn::Result<Self> {
        let mut options = Self::default();
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                let name = parse_once(options.name.is_some(), &meta)?;
                options.name = Some(name);
                Ok(())
            } else if meta.path.is_ident("crate") {
                let crate_path = parse_once(options.crate_path.is_some(), &meta)?;
                options.crate_path = Some(crate_path);
                Ok(())
            } else {
                Err(meta.error("expected `name` or `crate`"))
            }
        });
        parser.parse2(arguments)?;
        Ok(options)
    }
}

/// Expands `#[named(...)]` on a type alias: the alias, followed by the
/// registration of its name.
///
/// # Errors
///
/// Returns an error for malformed arguments, an item that is not a type alias,
/// or an alias with parameters.
pub(crate) fn expand(arguments: TokenStream, item: &TokenStream) -> syn::Result<TokenStream> {
    let options = NamedOptions::parse(arguments)?;
    let alias: ItemType = syn::parse2(item.clone())?;
    if !alias.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &alias.generics,
            "an alias with parameters names no single type; \
             mark an alias of one instantiation",
        ));
    }

    let runtime = runtime_path(options.crate_path.as_ref());
    let ident = &alias.ident;
    let name = kebab_name(ident, options.name.as_ref());
    let item_name = ident.to_string();
    let declaration = quote! { schema.name_instantiation::<#ident>(#name); };
    let registration = registration(&runtime, &item_name, &declaration);
    Ok(quote! {
        #item

        #registration
    })
}
