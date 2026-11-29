//! Expansion of `#[derive(FromParts)]` on generated binding types.
//!
//! wit-bindgen applies the derive named in `additional_derives` to every
//! record, variant and enum it generates, including those of imported
//! interfaces. The expansion therefore never reports an error: for a shape it
//! does not handle it emits nothing.
//!
//! Each implementation is generic over the parts of its fields, so it carries
//! no knowledge of owner types. A binding record is built from a field list
//! and a binding enum from a nested choice, both by position.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DataEnum, DataStruct, DeriveInput, Fields, Ident};

/// Expands `#[derive(FromParts)]` on a generated binding type, or emits nothing
/// for a shape wit-bindgen does not generate.
pub(crate) fn expand(input: &DeriveInput) -> TokenStream {
    // Generated bindings that own their data have no parameters.
    if !input.generics.params.is_empty() {
        return TokenStream::new();
    }
    let assembly = match &input.data {
        Data::Struct(data) => record_assembly(&input.ident, data),
        Data::Enum(data) => cases_assembly(&input.ident, data),
        Data::Union(_) => None,
    };
    assembly.unwrap_or_default()
}

/// Returns `impl<P0, P1> FromParts<Fields<(P0, (P1, ()))>> for Record`.
fn record_assembly(ident: &Ident, data: &DataStruct) -> Option<TokenStream> {
    let Fields::Named(fields) = &data.fields else {
        return None;
    };
    let lower = quote! { ::wit_reflect::lower };

    let field_count = fields.named.len();
    let mut field_names = Vec::with_capacity(field_count);
    let mut field_types = Vec::with_capacity(field_count);
    let mut part_parameters = Vec::with_capacity(field_count);
    let mut part_variables = Vec::with_capacity(field_count);
    let numbered_fields = fields.named.iter().enumerate();
    for (position, field) in numbered_fields {
        field_names.push(&field.ident);
        field_types.push(&field.ty);
        let part_parameter = format_ident!("Parts{position}");
        part_parameters.push(part_parameter);
        let part_variable = format_ident!("parts_{position}");
        part_variables.push(part_variable);
    }
    let mut part_list_type = quote! { () };
    let mut part_list_pattern = quote! { () };
    let positions_from_last = (0..field_count).rev();
    for position in positions_from_last {
        let parameter = &part_parameters[position];
        part_list_type = quote! { (#parameter, #part_list_type) };
        let variable = &part_variables[position];
        part_list_pattern = quote! { (#variable, #part_list_pattern) };
    }

    Some(quote! {
        #[automatically_derived]
        impl<#(#part_parameters),*> #lower::FromParts<#lower::Fields<#part_list_type>> for #ident
        where
            #(#field_types: #lower::FromParts<#part_parameters>,)*
        {
            fn from_parts(parts: #lower::Fields<#part_list_type>) -> Self {
                let #lower::Fields(#part_list_pattern) = parts;
                Self {
                    #(#field_names: #lower::FromParts::from_parts(#part_variables),)*
                }
            }
        }
    })
}

/// Returns
/// `impl<P0, P1> FromParts<Cases<Either<P0, Either<P1, Never>>>> for Enum`.
///
/// # Steps
///
/// 1. One type parameter per case, nested into the choice type.
/// 2. For each case, the bound on its payload and the arm that selects it.
/// 3. The last arm matches the uninhabited end of the choice, so the `match`
///    is exhaustive without a wildcard.
fn cases_assembly(ident: &Ident, data: &DataEnum) -> Option<TokenStream> {
    let lower = quote! { ::wit_reflect::lower };

    // 1. The choice type.
    let mut part_parameters: Vec<Ident> = Vec::with_capacity(data.variants.len());
    for position in 0..data.variants.len() {
        let part_parameter = format_ident!("Parts{position}");
        part_parameters.push(part_parameter);
    }
    let mut choice_type = quote! { #lower::Never };
    let parameters_from_last = part_parameters.iter().rev();
    for parameter in parameters_from_last {
        choice_type = quote! { #lower::Either<#parameter, #choice_type> };
    }

    // 2. A bound and an arm for each case.
    let mut bounds = Vec::with_capacity(data.variants.len());
    let mut arms = Vec::with_capacity(data.variants.len());
    let numbered_variants = data.variants.iter().enumerate();
    for (position, variant) in numbered_variants {
        let case = &variant.ident;
        let parameter = &part_parameters[position];
        // `Next(Next(This(parts)))` selects the case at `position`.
        let mut choice = quote! { #lower::Either::This(parts) };
        for _ in 0..position {
            choice = quote! { #lower::Either::Next(#choice) };
        }

        match &variant.fields {
            // A unit case has the part `()`.
            Fields::Unit => {
                let bound = quote! { (): #lower::FromParts<#parameter> };
                let arm = quote! {
                    #choice => {
                        let (): () = #lower::FromParts::from_parts(parts);
                        Self::#case
                    }
                };
                bounds.push(bound);
                arms.push(arm);
            }
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                let payload_type = &fields.unnamed[0].ty;
                let bound = quote! { #payload_type: #lower::FromParts<#parameter> };
                let arm = quote! {
                    #choice => Self::#case(#lower::FromParts::from_parts(parts))
                };
                bounds.push(bound);
                arms.push(arm);
            }
            // wit-bindgen generates no other case shape.
            _ => return None,
        }
    }

    // 3. After every case only the uninhabited end of the choice remains.
    let mut exhausted = quote! { never };
    for _ in 0..data.variants.len() {
        exhausted = quote! { #lower::Either::Next(#exhausted) };
    }

    Some(quote! {
        #[automatically_derived]
        impl<#(#part_parameters),*> #lower::FromParts<#lower::Cases<#choice_type>> for #ident
        where
            #(#bounds,)*
        {
            fn from_parts(parts: #lower::Cases<#choice_type>) -> Self {
                match parts.0 {
                    #(#arms,)*
                    #exhausted => match never {},
                }
            }
        }
    })
}
