//! The lowering generated from a plan: the `Parts` type and `Lower::lower`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Ident, Path};

use crate::attributes::{ComputedField, ContainerAttributes, FieldRule};

use super::plan::{CasePayload, CasePlan, FieldPlan, Shape, exported_fields};

/// The associated `Parts` type and the body of `lower`.
pub(super) struct Lowering {
    pub(super) parts: TokenStream,
    pub(super) body: TokenStream,
}

impl Shape<'_> {
    /// Returns the `Parts` type and the body of `lower` for the value named
    /// `whole`.
    ///
    /// Functions of the whole value, for computed fields and `with` rules,
    /// run first because they borrow the value that is then taken apart.
    pub(super) fn lowering(
        &self,
        container: &ContainerAttributes,
        runtime: &Path,
        whole: &TokenStream,
    ) -> Lowering {
        let lower = quote! { #runtime::lower };
        let computed = ComputedParts::plan(container, runtime, whole);

        match self {
            Self::Record(fields) => {
                // The computed parts are taken apart and moved, not copied.
                let ComputedParts {
                    computations,
                    types: mut part_types,
                    values: mut part_values,
                } = computed;
                let exported = exported_fields(fields);
                for field in exported {
                    let field_parts_type = field.parts_type(runtime);
                    part_types.push(field_parts_type);
                    let field_value = field.lowered(runtime);
                    part_values.push(field_value);
                }

                let mut field_computations = Vec::new();
                for field in fields {
                    let computation = field.computation(whole);
                    if let Some(computation) = computation {
                        field_computations.push(computation);
                    }
                }
                let patterns = fields.iter().map(FieldPlan::named_pattern);
                let part_list_type = nested_list(&part_types);
                let part_list = nested_list(&part_values);
                Lowering {
                    parts: quote! { #lower::Fields<#part_list_type> },
                    body: quote! {
                        #(#computations)*
                        #(#field_computations)*
                        let Self { #(#patterns),* } = #whole;
                        #lower::Fields(#part_list)
                    },
                }
            }
            Self::Transparent(field) => {
                let pattern = if field.field.ident.is_some() {
                    let named_pattern = field.named_pattern();
                    quote! { Self { #named_pattern } }
                } else {
                    let binding = &field.binding;
                    quote! { Self(#binding) }
                };
                let value = field.lowered(runtime);
                Lowering {
                    parts: field.parts_type(runtime),
                    body: quote! {
                        let #pattern = #whole;
                        #value
                    },
                }
            }
            Self::Enum(cases) => enum_lowering(cases, computed, container, runtime, whole),
        }
    }
}

/// Returns the `Parts` type and the body of `lower` for an enum: the selected
/// case, preceded by the computed fields when the enum has any.
///
/// # Steps
///
/// 1. Build the choice type: one `Either` per case, from the last case to the
///    first.
/// 2. Build one `match` arm per case and select the case with them.
/// 3. With computed fields, put them before the cases in a record.
fn enum_lowering(
    cases: &[CasePlan<'_>],
    computed: ComputedParts,
    container: &ContainerAttributes,
    runtime: &Path,
    whole: &TokenStream,
) -> Lowering {
    let lower = quote! { #runtime::lower };

    // 1. The choice type nests one `Either` per case, built from the last
    //    case to the first: `Either<First, Either<Second, Never>>`.
    let mut choice_type = quote! { #lower::Never };
    let cases_from_last = cases.iter().rev();
    for case in cases_from_last {
        let case_part = case.parts_type(runtime);
        choice_type = quote! { #lower::Either<#case_part, #choice_type> };
    }

    // 2. One `match` arm per case selects its position in that choice.
    let mut arms = Vec::with_capacity(cases.len());
    let numbered_cases = cases.iter().enumerate();
    for (position, case) in numbered_cases {
        let arm = case.arm(position, runtime);
        arms.push(arm);
    }
    let selected_case = quote! {
        #lower::Cases(match #whole {
            #(#arms,)*
        })
    };
    if container.cases.is_none() {
        return Lowering {
            parts: quote! { #lower::Cases<#choice_type> },
            body: selected_case,
        };
    }

    // 3. With computed fields: a record of those fields followed by the cases.
    let ComputedParts {
        computations,
        types: mut part_types,
        values: mut part_values,
    } = computed;
    let cases_type = quote! { #lower::Cases<#choice_type> };
    part_types.push(cases_type);
    let cases_value = quote! { __wit_cases };
    part_values.push(cases_value);
    let part_list_type = nested_list(&part_types);
    let part_list = nested_list(&part_values);
    Lowering {
        parts: quote! { #lower::Fields<#part_list_type> },
        body: quote! {
            #(#computations)*
            let __wit_cases = #selected_case;
            #lower::Fields(#part_list)
        },
    }
}

/// The parts of a container's computed fields, in declaration order.
struct ComputedParts {
    /// `let` statements evaluating each function on the whole value.
    computations: Vec<TokenStream>,
    types: Vec<TokenStream>,
    values: Vec<TokenStream>,
}

impl ComputedParts {
    /// Plans the parts of every computed field of `container`, evaluated on
    /// the value named `whole`.
    fn plan(container: &ContainerAttributes, runtime: &Path, whole: &TokenStream) -> Self {
        let mut computations = Vec::new();
        let mut types = Vec::new();
        let mut values = Vec::new();
        let numbered_fields = container.computed_fields.iter().enumerate();
        for (position, computed_field) in numbered_fields {
            let ComputedField {
                wire_type,
                function,
                ..
            } = computed_field;
            let variable = format_ident!("__wit_computed_{position}");
            let computation = quote! { let #variable: #wire_type = (#function)(&#whole); };
            let parts_type = quote! { <#wire_type as #runtime::lower::Lower>::Parts };
            let value = quote! { #runtime::lower::Lower::lower(#variable) };
            computations.push(computation);
            types.push(parts_type);
            values.push(value);
        }
        Self {
            computations,
            types,
            values,
        }
    }
}

/// Nests `items` as `(first, (second, ()))`, the same syntax for a list of
/// types and of values.
///
/// # Examples
///
/// ```text
/// [a, b, c] -> (a, (b, (c, ())))
/// []        -> ()
/// ```
fn nested_list(items: &[TokenStream]) -> TokenStream {
    let mut list = quote! { () };
    let items_from_last = items.iter().rev();
    for item in items_from_last {
        list = quote! { (#item, #list) };
    }
    list
}

impl FieldPlan<'_> {
    /// Returns the type of the field's wire parts.
    fn parts_type(&self, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower::Lower };
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => {
                    quote_spanned! {field_type.span()=> <#selection::Wire as #lower>::Parts }
                }
                None => quote! { <#field_type as #lower>::Parts },
            },
            Some(FieldRule::Display) => quote! { ::std::string::String },
            Some(FieldRule::Widen) => quote! {
                <<#field_type as #runtime::rule::Widen>::Wire as #lower>::Parts
            },
            Some(FieldRule::Into { wire_type, .. }) => quote! { <#wire_type as #lower>::Parts },
        }
    }

    /// Returns the variable holding a `with` rule's value, computed from the
    /// whole value.
    fn computed_variable(&self) -> Ident {
        format_ident!("__wit_with_{}", self.binding)
    }

    /// Returns the statement evaluating a `with` rule before the value is taken
    /// apart.
    fn computation(&self, whole: &TokenStream) -> Option<TokenStream> {
        let Some(FieldRule::Into {
            wire_type,
            function: Some(function),
        }) = &self.rule
        else {
            return None;
        };
        let variable = self.computed_variable();
        Some(quote! { let #variable: #wire_type = (#function)(&#whole); })
    }

    /// Returns whether the stored field is read when lowering.
    fn is_read(&self) -> bool {
        !matches!(
            self.rule,
            Some(
                FieldRule::Skip
                    | FieldRule::Into {
                        function: Some(_),
                        ..
                    }
            )
        )
    }

    /// Returns the field in a struct pattern: bound by name, or ignored when
    /// unused.
    fn named_pattern(&self) -> TokenStream {
        let binding = &self.binding;
        if self.is_read() {
            quote! { #binding }
        } else {
            quote! { #binding: _ }
        }
    }

    /// Returns the field in a tuple pattern.
    fn unnamed_pattern(&self) -> TokenStream {
        let binding = &self.binding;
        if self.is_read() {
            quote! { #binding }
        } else {
            quote! { _ }
        }
    }

    /// Returns the expression producing the field's wire parts from its
    /// binding.
    fn lowered(&self, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower::Lower };
        let binding = &self.binding;
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => quote_spanned! {field_type.span()=>
                    #lower::lower(#selection::choose(#binding))
                },
                None => quote! { #lower::lower(#binding) },
            },
            Some(FieldRule::Display) => quote! { ::std::string::ToString::to_string(&#binding) },
            Some(FieldRule::Widen) => quote! {
                #lower::lower(<#field_type as #runtime::rule::Widen>::widen(#binding))
            },
            Some(FieldRule::Into {
                wire_type,
                function: None,
            }) => quote! {
                #lower::lower(<#wire_type as ::core::convert::From<#field_type>>::from(#binding))
            },
            Some(FieldRule::Into {
                function: Some(_), ..
            }) => {
                let variable = self.computed_variable();
                quote! { #lower::lower(#variable) }
            }
        }
    }
}

impl CasePlan<'_> {
    /// Returns the type of the case's payload parts. A unit case has the part
    /// `()`.
    fn parts_type(&self, runtime: &Path) -> TokenStream {
        match &self.payload {
            CasePayload::Unit => quote! { () },
            CasePayload::Tuple(fields) => {
                let mut element_parts = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_part = field.parts_type(runtime);
                    element_parts.push(element_part);
                }
                match element_parts.as_slice() {
                    [only_part] => only_part.clone(),
                    _ => quote! { (#(#element_parts,)*) },
                }
            }
            CasePayload::Record { fields, .. } => {
                let mut field_parts = Vec::new();
                let exported = exported_fields(fields);
                for field in exported {
                    let field_part = field.parts_type(runtime);
                    field_parts.push(field_part);
                }
                let part_list_type = nested_list(&field_parts);
                quote! { #runtime::lower::Fields<#part_list_type> }
            }
        }
    }

    /// Returns the `match` arm lowering this case, the `position`-th of its
    /// enum.
    fn arm(&self, position: usize, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower };
        let case = &self.variant.ident;
        let (pattern, payload_parts) = match &self.payload {
            CasePayload::Unit => (quote! { Self::#case }, quote! { () }),
            CasePayload::Tuple(fields) => {
                let patterns = fields.iter().map(FieldPlan::unnamed_pattern);
                let mut element_values = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_value = field.lowered(runtime);
                    element_values.push(element_value);
                }
                let payload_parts = match element_values.as_slice() {
                    [only_value] => only_value.clone(),
                    _ => quote! { (#(#element_values,)*) },
                };
                (quote! { Self::#case(#(#patterns),*) }, payload_parts)
            }
            CasePayload::Record { fields, .. } => {
                let patterns = fields.iter().map(FieldPlan::named_pattern);
                let mut field_values = Vec::new();
                let exported = exported_fields(fields);
                for field in exported {
                    let field_value = field.lowered(runtime);
                    field_values.push(field_value);
                }
                let part_list = nested_list(&field_values);
                (
                    quote! { Self::#case { #(#patterns),* } },
                    quote! { #lower::Fields(#part_list) },
                )
            }
        };

        // `Next(Next(This(parts)))` selects the case at `position`.
        let mut choice = quote! { #lower::Either::This(#payload_parts) };
        for _ in 0..position {
            choice = quote! { #lower::Either::Next(#choice) };
        }
        quote! { #pattern => #choice }
    }
}
