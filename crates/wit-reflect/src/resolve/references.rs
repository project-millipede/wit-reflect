//! The named types that declarations and definitions refer to.

use crate::function::Function;
use crate::schema::InterfaceDeclaration;
use crate::types::{Case, Field, Payload, Type, TypeDef, TypeDefKind, TypeKey};

/// Returns the named types an interface refers to directly: its declared types
/// and everything in the signatures of its functions and resource functions.
pub(super) fn interface_roots(declaration: &InterfaceDeclaration) -> Vec<TypeKey> {
    let mut roots = Vec::new();
    for declared in &declaration.declared {
        if let Some(key) = declared.ty.definition_key() {
            roots.push(key);
        }
        for method in &declared.methods {
            collect_function_references(&method.function, &mut roots);
        }
    }
    for declared in &declaration.functions {
        collect_function_references(&declared.function, &mut roots);
    }
    roots
}

/// Queues every named type in the parameters and the result of `function`.
fn collect_function_references(function: &Function, pending: &mut Vec<TypeKey>) {
    for param in &function.params {
        collect_type_references(&param.ty, pending);
    }
    collect_type_references(&function.result, pending);
}

/// Queues every named type that `definition` refers to directly.
pub(super) fn collect_references(definition: &TypeDef, pending: &mut Vec<TypeKey>) {
    match definition.kind() {
        TypeDefKind::Record(fields) => collect_field_references(fields, pending),
        TypeDefKind::Variant(cases) => collect_case_references(cases, pending),
        TypeDefKind::RecordOfCases { fields, cases, .. } => {
            collect_field_references(fields, pending);
            collect_case_references(cases, pending);
        }
        TypeDefKind::Enum(_) | TypeDefKind::Resource => {}
    }
}

/// Queues every named type in the payloads of `cases`.
fn collect_case_references(cases: &[Case], pending: &mut Vec<TypeKey>) {
    for case in cases {
        match &case.payload {
            Payload::None => {}
            Payload::Type(ty) => collect_type_references(ty, pending),
            Payload::Record { fields, .. } => collect_field_references(fields, pending),
        }
    }
}

/// Queues every named type in the types of `fields`.
fn collect_field_references(fields: &[Field], pending: &mut Vec<TypeKey>) {
    for field in fields {
        collect_type_references(&field.ty, pending);
    }
}

/// Queues every named type that `ty` contains, at any depth.
fn collect_type_references(ty: &Type, pending: &mut Vec<TypeKey>) {
    match ty {
        Type::Named(key) | Type::Own(key) | Type::Borrow(key) => pending.push(*key),
        Type::List(inner) | Type::Option(inner) => collect_type_references(inner, pending),
        Type::Result { ok, err } => {
            collect_type_references(ok, pending);
            collect_type_references(err, pending);
        }
        Type::Tuple(elements) => {
            for element in elements {
                collect_type_references(element, pending);
            }
        }
        Type::Bool
        | Type::U8
        | Type::U16
        | Type::U32
        | Type::U64
        | Type::S8
        | Type::S16
        | Type::S32
        | Type::S64
        | Type::F32
        | Type::F64
        | Type::Char
        | Type::String => {}
    }
}
