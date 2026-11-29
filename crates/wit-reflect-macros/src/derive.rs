//! Expansion of `#[derive(WitType)]`.
//!
//! The item is first turned into a plan: its exported fields and cases with
//! their representation rules. Two things are generated from that one plan,
//! the reflection (`WitType`) and the lowering (`Lower`), so the generated WIT
//! and the generated conversion cannot disagree about a field.
//!
//! Unsupported shapes are rejected while planning, at the declaration.

mod crossing;
mod lowering;
mod plan;
mod reflection;
mod remote;

use proc_macro2::TokenStream;
use quote::quote;
use syn::{DeriveInput, Path};

use crate::attributes::{ContainerAttributes, Errors};
use crate::names::{kebab_name, runtime_path, with_docs};
use crate::setting;
use crate::shared::{interface_registration, reject_lifetimes, with_bounds};

use crossing::{Crossing, CrossingCode};
use plan::{Shape, reject_self_reference};
use remote::remote_conversion;

/// Expands `#[derive(WitType)]` on `input`.
///
/// # Steps
///
/// 1. Parse the `#[wit(...)]` attributes and reject what no WIT type can
///    express: lifetime parameters and a field that contains the item.
/// 2. Plan the shape once, and route every field without a rule through the
///    item's representation map, if it has one.
/// 3. Generate the parts that do not depend on the plan: the conversion from
///    a `remote` type and the registration in a named interface.
/// 4. Stop with every error collected so far, so one compilation reports them
///    all.
/// 5. Generate the reflection and the lowering from the same plan, and decide
///    whether the type may cross unchanged.
/// 6. Emit the `WitType` and `Lower` implementations with the other parts.
///
/// # Errors
///
/// Returns the combined errors of every unsupported attribute, field or shape.
pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let mut errors = Errors::default();

    // 1. Attributes, and the shapes no WIT type can express.
    let container = ContainerAttributes::parse(&input.attrs, &mut errors);
    let runtime = runtime_path(container.crate_path.as_ref());
    reject_lifetimes(&input.generics, &mut errors);

    // 2. One plan for reflection and lowering.
    let mut shape = Shape::plan(input, &container, &mut errors);
    if let Some(planned_shape) = &shape {
        reject_self_reference(planned_shape, &input.ident, &mut errors);
    }
    let map = item_map(input, &container, &mut errors);
    if let Some(planned_shape) = &mut shape {
        if let Some(map) = &map {
            planned_shape.route_through_map(map);
        }
    }

    // 3. The parts that do not depend on the plan.
    let remote_conversion = match &container.remote {
        Some(remote) => remote_conversion(input, remote, &mut errors),
        None => TokenStream::new(),
    };
    let declare = quote! { define };
    let registration = interface_registration(input, &container, &runtime, &declare, &mut errors);

    // 4. Every error of the item at once.
    errors.finish()?;
    let Some(shape) = shape else {
        // Planning reports an error whenever it yields no shape.
        return Err(syn::Error::new_spanned(
            &input.ident,
            "this item has no WIT representation",
        ));
    };

    // 5. Reflection and lowering from the same plan.
    let name = kebab_name(&input.ident, container.name.as_ref());
    let docs = with_docs(&input.attrs);
    let ident = &input.ident;
    let lower = quote! { #runtime::lower };
    let crossing = Crossing::of(input, &container, &shape);
    let details = crossing.reflected_details(docs, ident, &container, &runtime);
    let reflection = shape.reflection(&name, &details, &container, &runtime);
    let CrossingCode {
        passage,
        parts,
        body,
        identity_assembly,
    } = crossing.code(&shape, ident, &container, &runtime, map.as_ref());

    // 6. The implementations and the other parts.
    let tracked_manifest = setting::tracked_manifest();
    let reflect_bound = quote! { #runtime::WitType };
    let reflected_generics = with_bounds(&input.generics, &reflect_bound);
    let (reflect_impl, type_generics, reflect_where) = reflected_generics.split_for_impl();
    let lower_bound = quote! { #lower::Lower };
    let lowered_generics = with_bounds(&input.generics, &lower_bound);
    let (lower_impl, _, lower_where) = lowered_generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #reflect_impl #runtime::WitType for #ident #type_generics #reflect_where {
            fn wit_type(graph: &mut #runtime::TypeGraph) -> #runtime::Type {
                #reflection
            }
        }

        #[automatically_derived]
        impl #lower_impl #lower::Lower for #ident #type_generics #lower_where {
            type Passage = #passage;
            type Parts = #parts;

            fn lower(self) -> Self::Parts {
                #body
            }
        }

        #identity_assembly

        #remote_conversion

        #registration

        #tracked_manifest
    })
}

/// Returns the representation map the item's fields are looked up in, if any:
/// the one the item names, or else the one the crate's manifest names.
///
/// The lookup is a constant expression, which cannot mention a type
/// parameter. A generic item therefore uses no map. Naming one on it is an
/// error, so that its fields are not silently left out; the crate's map just
/// does not reach it.
fn item_map(
    input: &DeriveInput,
    container: &ContainerAttributes,
    errors: &mut Errors,
) -> Option<Path> {
    let is_generic = !input.generics.params.is_empty();
    match (&container.map, is_generic) {
        (Some(map), true) => {
            errors.report(
                map,
                "a generic item cannot use a map: its field types may be type parameters; \
                 put a rule on the fields that need one",
            );
            None
        }
        (Some(map), false) => Some(map.clone()),
        (None, true) => None,
        (None, false) => match setting::crate_map() {
            Ok(crate_map) => crate_map,
            Err(message) => {
                errors.report(&input.ident, message);
                None
            }
        },
    }
}
