//! Helpers that the `WitType` and `WitResource` derives share.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{DeriveInput, Generics, Path, WherePredicate, parse_quote};

use crate::attributes::{ContainerAttributes, Errors};
use crate::names::registration;

/// Returns the registration that declares the type in the interface it names,
/// if it names one. `declare` is the builder function that takes the type.
pub(crate) fn interface_registration(
    input: &DeriveInput,
    container: &ContainerAttributes,
    runtime: &Path,
    declare: &TokenStream,
    errors: &mut Errors,
) -> TokenStream {
    let Some(interface) = &container.interface else {
        return TokenStream::new();
    };
    if !input.generics.params.is_empty() {
        errors.report(
            interface,
            "a generic type has one definition for each instantiation, so it cannot \
             name an interface; each instantiation is defined where it is used",
        );
        return TokenStream::new();
    }
    let ident = &input.ident;
    let item_name = ident.to_string();
    let declaration = quote! { schema.interface(#interface).#declare::<#ident>(); };
    registration(runtime, &item_name, &declaration)
}

/// Reports every lifetime parameter: a boundary value owns its data, so its
/// type has none.
pub(crate) fn reject_lifetimes(generics: &Generics, errors: &mut Errors) {
    for lifetime in generics.lifetimes() {
        errors.report(
            lifetime,
            "a WIT boundary value must own its data; remove the lifetime parameter",
        );
    }
}

/// Returns `generics` with `bound` required of every type parameter.
///
/// # Examples
///
/// ```text
/// <K, V: Clone> where K: Ord   + bound `WitType`
///   -> <K, V: Clone> where K: Ord, K: WitType, V: WitType
/// ```
pub(crate) fn with_bounds(generics: &Generics, bound: &TokenStream) -> Generics {
    let mut bounded = generics.clone();
    let where_clause = bounded.make_where_clause();
    for type_parameter in generics.type_params() {
        let ident = &type_parameter.ident;
        let predicate: WherePredicate = parse_quote!(#ident: #bound);
        where_clause.predicates.push(predicate);
    }
    bounded
}
