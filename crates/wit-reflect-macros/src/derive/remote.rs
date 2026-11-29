//! The conversion from the foreign type a `remote` declaration describes.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, Path};

use crate::attributes::Errors;

/// Returns `impl From<Foreign> for Local`, written so the compiler checks the
/// local declaration against the foreign type.
///
/// An enum is matched exhaustively and a struct is destructured completely. A
/// case or field that the foreign type adds, removes or retypes fails to
/// compile here.
pub(super) fn remote_conversion(
    input: &DeriveInput,
    remote: &Path,
    errors: &mut Errors,
) -> TokenStream {
    if !input.generics.params.is_empty() {
        errors.report(
            &input.generics,
            "a remote declaration describes one concrete foreign type; remove the parameters",
        );
    }

    let conversion = match &input.data {
        Data::Enum(data) => {
            let mut arms = Vec::with_capacity(data.variants.len());
            for variant in &data.variants {
                let case = &variant.ident;
                let shape = moved_fields(&variant.fields);
                let arm = quote! { #remote::#case #shape => Self::#case #shape };
                arms.push(arm);
            }
            quote! {
                match foreign {
                    #(#arms,)*
                }
            }
        }
        Data::Struct(data) => {
            let shape = moved_fields(&data.fields);
            quote! {
                let #remote #shape = foreign;
                Self #shape
            }
        }
        // Already reported: a union has no WIT representation.
        Data::Union(_) => TokenStream::new(),
    };

    let ident = &input.ident;
    quote! {
        #[automatically_derived]
        impl ::core::convert::From<#remote> for #ident {
            fn from(foreign: #remote) -> Self {
                #conversion
            }
        }
    }
}

/// Returns a pattern binding every field, which is also the expression moving
/// them.
fn moved_fields(fields: &Fields) -> TokenStream {
    match fields {
        Fields::Named(fields) => {
            let mut names = Vec::with_capacity(fields.named.len());
            for field in &fields.named {
                names.push(&field.ident);
            }
            quote! { { #(#names),* } }
        }
        Fields::Unnamed(fields) => {
            let mut bindings = Vec::with_capacity(fields.unnamed.len());
            for position in 0..fields.unnamed.len() {
                let binding = format_ident!("field_{position}");
                bindings.push(binding);
            }
            quote! { ( #(#bindings),* ) }
        }
        Fields::Unit => TokenStream::new(),
    }
}
