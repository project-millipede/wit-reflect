//! The validation rules of resolution.

use std::collections::HashSet;

use crate::error::SchemaError;
use crate::function::{Function, MethodKind};
use crate::graph::TypeGraph;
use crate::identifier;
use crate::package_name;
use crate::schema::{
    DeclaredType, ExternalInterfaceDeclaration, InterfaceDeclaration, WorldDeclaration,
};
use crate::types::{Case, EnumCase, Field, Payload, Type, TypeDefKind};

use super::naming::Names;
use super::placement::Placement;

/// Reports each cycle the graph recorded while reflecting.
pub(super) fn report_cycles(graph: &TypeGraph, errors: &mut Vec<SchemaError>) {
    for cycle in graph.cycles() {
        errors.push(SchemaError::RecursiveType {
            cycle: cycle.clone(),
        });
    }
}

/// Checks the names of the package's interfaces and worlds, which share one
/// namespace.
pub(super) fn check_package_items(
    declarations: &[InterfaceDeclaration],
    worlds: &[WorldDeclaration],
    errors: &mut Vec<SchemaError>,
) {
    for declaration in declarations {
        check_name(&declaration.name, || "an interface".to_owned(), errors);
    }
    for world in worlds {
        check_name(&world.name, || "a world".to_owned(), errors);
        let names_an_interface = declarations
            .iter()
            .any(|declaration| declaration.name == world.name);
        if names_an_interface {
            errors.push(SchemaError::DuplicatePackageItem {
                name: world.name.clone(),
            });
        }
    }
}

/// Checks that every external interface is named by a valid interface path.
pub(super) fn check_external_paths(
    externals: &[ExternalInterfaceDeclaration],
    errors: &mut Vec<SchemaError>,
) {
    for external in externals {
        check_interface_path(&external.path, errors);
    }
}

/// Checks `path` against `namespace:package/interface@version`.
pub(super) fn check_interface_path(path: &str, errors: &mut Vec<SchemaError>) {
    if let Err(reason) = package_name::validate_interface_path(path) {
        errors.push(SchemaError::InvalidInterfacePath {
            path: path.to_owned(),
            reason,
        });
    }
}

/// Checks `name` against the WIT identifier grammar.
///
/// `subject` describes what the name is for. It is called only when the name
/// is invalid, so a valid name costs no formatting.
pub(super) fn check_name(
    name: &str,
    subject: impl FnOnce() -> String,
    errors: &mut Vec<SchemaError>,
) {
    if let Err(reason) = identifier::validate(name) {
        errors.push(SchemaError::InvalidIdentifier {
            name: name.to_owned(),
            subject: subject(),
            reason,
        });
    }
}

/// Checks the functions of every interface and the functions of its resources.
pub(super) fn check_operations(
    graph: &TypeGraph,
    declarations: &[InterfaceDeclaration],
    errors: &mut Vec<SchemaError>,
) {
    for declaration in declarations {
        for declared in &declaration.functions {
            let function = &declared.function;
            let function_label = format!(
                "function `{}` of interface `{}`",
                function.name, declaration.name
            );
            check_function(&function_label, function, errors);
        }
        for declared in &declaration.declared {
            check_methods(graph, declared, errors);
        }
    }
}

/// Checks the functions attached to `declared`: it must be a resource, its
/// functions must have distinct names, and it has at most one constructor,
/// which returns the resource.
fn check_methods(graph: &TypeGraph, declared: &DeclaredType, errors: &mut Vec<SchemaError>) {
    if declared.methods.is_empty() {
        return;
    }
    let declared_key = declared.ty.definition_key();
    let is_resource = match declared_key {
        Some(key) => {
            let definition = graph.definition(key);
            matches!(definition.kind(), TypeDefKind::Resource)
        }
        None => false,
    };
    if !is_resource {
        errors.push(SchemaError::MethodsOnNonResource {
            rust_type: declared.rust_name,
        });
        return;
    }

    let mut seen_names = HashSet::new();
    let mut constructor_count = 0_usize;
    for method in &declared.methods {
        let function = &method.function;
        let function_label = format!("function `{}` of `{}`", function.name, declared.rust_name);
        check_function(&function_label, function, errors);

        if method.kind == MethodKind::Constructor {
            // A constructor is written without a name, so it claims none.
            constructor_count += 1;
            if function.result != declared.ty {
                errors.push(SchemaError::ConstructorResult {
                    resource: declared.rust_name,
                });
            }
            continue;
        }
        let is_first_use = seen_names.insert(function.name);
        if !is_first_use {
            errors.push(SchemaError::DuplicateMember {
                rust_type: declared.rust_name.to_owned(),
                name: function.name,
            });
        }
    }
    if constructor_count > 1 {
        errors.push(SchemaError::MultipleConstructors {
            resource: declared.rust_name,
        });
    }
}

/// Checks a function's own name, its parameter names and the values it
/// exchanges.
fn check_function(function_label: &str, function: &Function, errors: &mut Vec<SchemaError>) {
    check_name(function.name, || function_label.to_owned(), errors);

    let mut seen_parameters = HashSet::new();
    let mut exchanges_misplaced_unit = false;
    for param in &function.params {
        check_name(
            param.name,
            || format!("a parameter of {function_label}"),
            errors,
        );
        let is_first_use = seen_parameters.insert(param.name);
        if !is_first_use {
            errors.push(SchemaError::DuplicateParameter {
                function: function_label.to_owned(),
                name: param.name,
            });
        }
        exchanges_misplaced_unit |= has_misplaced_unit(&param.ty);
    }

    // A unit result means "returns nothing"; unit nested in the result does not.
    if !function.result.is_unit() {
        exchanges_misplaced_unit |= has_misplaced_unit(&function.result);
    }
    if exchanges_misplaced_unit {
        errors.push(SchemaError::UnitOutsideResult {
            subject: function_label.to_owned(),
        });
    }
}

/// Checks the shape of every definition this package would define.
pub(super) fn check_definitions(
    graph: &TypeGraph,
    placement: &Placement<'_>,
    errors: &mut Vec<SchemaError>,
) {
    for (key, definition) in graph.definitions() {
        if !placement.reached_locally.contains(key) {
            continue;
        }
        let rust_type = key.rust_name();
        match definition.kind() {
            TypeDefKind::Record(fields) => check_fields(rust_type, fields, errors),
            TypeDefKind::Variant(cases) => {
                let case_names = case_names(cases);
                check_members(rust_type, "case", &case_names, errors);
                for case in cases {
                    check_payload(rust_type, case, errors);
                }
            }
            TypeDefKind::Enum(cases) => {
                let case_names = enum_case_names(cases);
                check_members(rust_type, "case", &case_names, errors);
            }
            TypeDefKind::RecordOfCases {
                fields,
                cases_field,
                cases,
            } => {
                // The field holding the cases is a member of the record too.
                let mut field_names = field_names(fields);
                field_names.push(cases_field);
                check_members(rust_type, "field", &field_names, errors);
                for field in fields {
                    check_value_type(rust_type, &field.ty, errors);
                }
                let case_names = case_names(cases);
                check_members(rust_type, "case", &case_names, errors);
                for case in cases {
                    check_payload(rust_type, case, errors);
                }
            }
            // A resource has no members; its functions are checked with the
            // interface that declares them.
            TypeDefKind::Resource => {}
        }
    }
}

/// Checks a case's payload: its value type, or the fields of its payload
/// record.
fn check_payload(rust_type: &str, case: &Case, errors: &mut Vec<SchemaError>) {
    match &case.payload {
        Payload::None => {}
        Payload::Type(ty) => check_value_type(rust_type, ty, errors),
        Payload::Record { fields, .. } => {
            let case_owner = format!("{rust_type}::{}", case.name);
            check_fields(&case_owner, fields, errors);
        }
    }
}

/// Checks the names and value types of a record's fields.
fn check_fields(owner: &str, fields: &[Field], errors: &mut Vec<SchemaError>) {
    let field_names = field_names(fields);
    check_members(owner, "field", &field_names, errors);
    for field in fields {
        check_value_type(owner, &field.ty, errors);
    }
}

/// Returns the WIT name of every case, in declaration order.
fn case_names(cases: &[Case]) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(cases.len());
    for case in cases {
        names.push(case.name);
    }
    names
}

/// Returns the WIT name of every case of an `enum`, in declaration order.
fn enum_case_names(cases: &[EnumCase]) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(cases.len());
    for case in cases {
        names.push(case.name);
    }
    names
}

/// Returns the WIT name of every field, in declaration order.
fn field_names(fields: &[Field]) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(fields.len());
    for field in fields {
        names.push(field.name);
    }
    names
}

/// Checks that a definition has at least one member and that member names are
/// distinct WIT identifiers.
///
/// Distinct Rust identifiers can share one kebab-case name.
fn check_members(
    owner: &str,
    member_kind: &str,
    names: &[&'static str],
    errors: &mut Vec<SchemaError>,
) {
    let mut seen_names = HashSet::new();
    for name in names {
        let name = *name;
        check_name(name, || format!("a {member_kind} of `{owner}`"), errors);
        let is_first_use = seen_names.insert(name);
        if !is_first_use {
            errors.push(SchemaError::DuplicateMember {
                rust_type: owner.to_owned(),
                name,
            });
        }
    }
    if seen_names.is_empty() {
        errors.push(SchemaError::EmptyDefinition {
            rust_type: owner.to_owned(),
        });
    }
}

/// Reports a unit type in `ty` outside a `result` side.
fn check_value_type(owner: &str, ty: &Type, errors: &mut Vec<SchemaError>) {
    if has_misplaced_unit(ty) {
        let subject = format!("`{owner}`");
        errors.push(SchemaError::UnitOutsideResult { subject });
    }
}

/// Returns whether `ty` contains the unit type anywhere but directly as a
/// `result` side.
///
/// # Examples
///
/// ```text
/// Result<(), String>       -> false   (a unit side is written `_`)
/// Vec<()>                  -> true
/// Option<Result<(), ()>>   -> false
/// ```
fn has_misplaced_unit(ty: &Type) -> bool {
    match ty {
        Type::Tuple(elements) => elements.is_empty() || elements.iter().any(has_misplaced_unit),
        Type::List(inner) | Type::Option(inner) => has_misplaced_unit(inner),
        Type::Result { ok, err } => is_misplaced_in_side(ok) || is_misplaced_in_side(err),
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
        | Type::String
        | Type::Named(_)
        | Type::Own(_)
        | Type::Borrow(_) => false,
    }
}

/// Returns whether a side of a `result` has a misplaced unit. The side may
/// be the unit type itself, but may not contain it.
fn is_misplaced_in_side(side: &Type) -> bool {
    !side.is_unit() && has_misplaced_unit(side)
}

/// Checks that the names declared for types of external interfaces are WIT
/// identifiers too.
pub(super) fn check_external_type_names(
    externals: &[ExternalInterfaceDeclaration],
    names: &Names<'_>,
    errors: &mut Vec<SchemaError>,
) {
    for external in externals {
        for declared in &external.declared {
            let Some(key) = declared.ty.definition_key() else {
                continue;
            };
            let name = names.name_of(key);
            check_name(name, || format!("the type `{}`", key.rust_name()), errors);
        }
    }
}
