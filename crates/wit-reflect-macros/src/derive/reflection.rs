//! The reflection generated from a plan: the body of `WitType::wit_type`.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{LitStr, Path};

use crate::attributes::{ComputedField, ContainerAttributes, FieldRule};
use crate::names::with_docs;

use super::plan::{CasePayload, CasePlan, FieldPlan, Shape, exported_fields};

impl Shape<'_> {
    /// Returns the body of `wit_type`.
    pub(super) fn reflection(
        &self,
        name: &LitStr,
        docs: &TokenStream,
        container: &ContainerAttributes,
        runtime: &Path,
    ) -> TokenStream {
        match self {
            Self::Record(fields) => {
                let mut field_definitions = computed_field_definitions(container, runtime);
                let record_definitions = record_field_definitions(fields, runtime);
                field_definitions.extend(record_definitions);
                quote! {
                    graph.define::<Self>(|graph| {
                        #runtime::TypeDef::record(#name, ::std::vec![#(#field_definitions),*]) #docs
                    })
                }
            }
            Self::Transparent(field) => field.reflection(runtime),
            Self::Enum(cases) => enum_reflection(cases, name, docs, container, runtime),
        }
    }
}

/// Returns the body of `wit_type` for an enum: a record of its cases when it
/// has computed fields, an `enum` when no case carries data, a `variant`
/// otherwise.
///
/// # Steps
///
/// 1. With computed fields, define a record that holds the cases.
/// 2. With no case that carries data, define an `enum`.
/// 3. Otherwise define a `variant`.
fn enum_reflection(
    cases: &[CasePlan<'_>],
    name: &LitStr,
    docs: &TokenStream,
    container: &ContainerAttributes,
    runtime: &Path,
) -> TokenStream {
    // 1. An enum with computed fields is a record that holds its cases.
    if let Some(cases_field) = &container.cases {
        let leading_fields = computed_field_definitions(container, runtime);
        let case_definitions = variant_case_definitions(cases, runtime);
        return quote! {
            graph.define::<Self>(|graph| {
                #runtime::TypeDef::record_of_cases(
                    #name,
                    ::std::vec![#(#leading_fields),*],
                    #cases_field,
                    ::std::vec![#(#case_definitions),*],
                ) #docs
            })
        };
    }

    // 2. An enum whose cases carry no data is a WIT `enum`.
    let mut has_only_unit_cases = true;
    for case in cases {
        if !matches!(case.payload, CasePayload::Unit) {
            has_only_unit_cases = false;
        }
    }
    if has_only_unit_cases {
        let mut case_definitions = Vec::with_capacity(cases.len());
        for case in cases {
            let case_name = &case.name;
            let case_docs = with_docs(&case.variant.attrs);
            let case_definition = quote! { #runtime::EnumCase::new(#case_name) #case_docs };
            case_definitions.push(case_definition);
        }
        // No field type is reflected, so the closure's graph is unused.
        return quote! {
            graph.define::<Self>(|_| {
                #runtime::TypeDef::enumeration(
                    #name,
                    ::std::vec![#(#case_definitions),*],
                ) #docs
            })
        };
    }

    // 3. Every other enum is a WIT `variant`.
    let case_definitions = variant_case_definitions(cases, runtime);
    quote! {
        graph.define::<Self>(|graph| {
            #runtime::TypeDef::variant(
                #name,
                ::std::vec![#(#case_definitions),*],
            ) #docs
        })
    }
}

/// Returns the `Case::new(..)` expression of every case, in declaration order.
fn variant_case_definitions(cases: &[CasePlan<'_>], runtime: &Path) -> Vec<TokenStream> {
    let mut case_definitions = Vec::with_capacity(cases.len());
    for case in cases {
        let case_definition = case.definition(runtime);
        case_definitions.push(case_definition);
    }
    case_definitions
}

/// Returns `Field::new(..)` expressions for the exported fields, in order.
fn record_field_definitions(fields: &[FieldPlan<'_>], runtime: &Path) -> Vec<TokenStream> {
    let mut field_definitions = Vec::new();
    let exported = exported_fields(fields);
    for field in exported {
        let name = &field.name;
        let wire_type = field.reflection(runtime);
        let docs = with_docs(&field.field.attrs);
        let field_definition = quote! { #runtime::Field::new(#name, #wire_type) #docs };
        field_definitions.push(field_definition);
    }
    field_definitions
}

/// Returns `Field::new(..)` expressions for the container's computed fields.
fn computed_field_definitions(container: &ContainerAttributes, runtime: &Path) -> Vec<TokenStream> {
    let mut field_definitions = Vec::with_capacity(container.computed_fields.len());
    for computed_field in &container.computed_fields {
        let ComputedField {
            name,
            wire_type,
            function,
        } = computed_field;
        let field_definition = quote! {
            #runtime::Field::new(
                #name,
                #runtime::rule::computed::<Self, #wire_type>(#function, graph),
            )
        };
        field_definitions.push(field_definition);
    }
    field_definitions
}

impl FieldPlan<'_> {
    /// Returns the expression reflecting the field's wire type.
    ///
    /// Each rule calls the runtime function whose bounds state the rule's
    /// requirements, so an unsatisfiable rule fails at the field's type.
    fn reflection(&self, runtime: &Path) -> TokenStream {
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => quote_spanned! {field_type.span()=>
                    <#selection::Wire as #runtime::WitType>::wit_type(graph)
                },
                None => quote! { <#field_type as #runtime::WitType>::wit_type(graph) },
            },
            Some(FieldRule::Display) => quote! { #runtime::rule::display::<#field_type>(graph) },
            Some(FieldRule::Widen) => quote! { #runtime::rule::widened::<#field_type>(graph) },
            Some(FieldRule::Into {
                wire_type,
                function: None,
            }) => quote! { #runtime::rule::converted::<#field_type, #wire_type>(graph) },
            Some(FieldRule::Into {
                wire_type,
                function: Some(function),
            }) => quote! { #runtime::rule::computed::<Self, #wire_type>(#function, graph) },
        }
    }
}

impl CasePlan<'_> {
    /// Returns the `Case::new(..)` expression.
    fn definition(&self, runtime: &Path) -> TokenStream {
        let name = &self.name;
        let docs = with_docs(&self.variant.attrs);
        let payload = match &self.payload {
            CasePayload::Unit => quote! { #runtime::Payload::None },
            CasePayload::Tuple(fields) => {
                let mut element_types = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_type = field.reflection(runtime);
                    element_types.push(element_type);
                }
                match element_types.as_slice() {
                    [only_type] => quote! { #runtime::Payload::Type(#only_type) },
                    _ => quote! {
                        #runtime::Payload::Type(#runtime::Type::Tuple(
                            ::std::vec![#(#element_types),*]
                        ))
                    },
                }
            }
            CasePayload::Record {
                name: record_name,
                fields,
            } => {
                let record_name = match record_name {
                    Some(record_name) => quote! { ::core::option::Option::Some(#record_name) },
                    None => quote! { ::core::option::Option::None },
                };
                let field_definitions = record_field_definitions(fields, runtime);
                quote! {
                    #runtime::Payload::Record {
                        name: #record_name,
                        fields: ::std::vec![#(#field_definitions),*],
                    }
                }
            }
        };
        quote! { #runtime::Case::new(#name, #payload) #docs }
    }
}
