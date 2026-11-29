//! Resolution: validate a declared schema and give every type one owner and name.
//!
//! This module owns the rules the reflected model cannot express on its own:
//! which interface defines a type, which name it gets, and which declarations
//! are not valid WIT. Rendering consumes its result without further checks.

mod check;
mod model;
mod naming;
mod placement;
mod references;
mod worlds;

use crate::error::SchemaErrors;
use crate::schema::Schema;

use check::{
    check_definitions, check_external_paths, check_external_type_names, check_operations,
    check_package_items, report_cycles,
};
pub use model::ResolvedPackage;
pub(crate) use model::{
    Body, Definition, FunctionKind, Interface, ResolvedCase, ResolvedFunction, ResolvedParam,
    ResolvedWorldItem, Use, World,
};
use naming::{InterfaceScope, Names, Namespace};
use placement::{Placement, attach_resource_methods};
use worlds::resolve_worlds;

/// Validates `schema` and resolves it into a package; see [`Schema::resolve`].
///
/// # Steps
///
/// 1. Check the declarations and place every type in one interface. These
///    checks are independent of each other, so all their problems are
///    reported together.
/// 2. Resolve the names of each interface. A namespace is meaningful only
///    once every type has exactly one owner, so this runs only after step 1
///    succeeded.
///
/// # Errors
///
/// Returns every problem of the first step that fails.
pub(crate) fn resolve(schema: &Schema) -> Result<ResolvedPackage, SchemaErrors> {
    let graph = schema.graph();
    let externals = schema.external_interfaces();

    // 1. Check declarations and place types. These problems are independent
    //    of each other, so they are reported together.
    let mut declaration_errors = Vec::new();
    let declarations = &attach_resource_methods(
        graph,
        schema.interfaces(),
        externals,
        schema.resource_methods(),
        &mut declaration_errors,
    );
    report_cycles(graph, &mut declaration_errors);
    check_package_items(declarations, schema.worlds(), &mut declaration_errors);
    check_external_paths(externals, &mut declaration_errors);
    check_operations(graph, declarations, &mut declaration_errors);
    let mut placement = Placement::assign(graph, declarations, externals, &mut declaration_errors);
    placement.apply_names(schema.names(), &mut declaration_errors);
    check_definitions(graph, &placement, &mut declaration_errors);
    let worlds = resolve_worlds(schema.worlds(), declarations, &mut declaration_errors);
    SchemaErrors::into_result(declaration_errors)?;

    // 2. Resolve names. A namespace is meaningful only once every type has
    //    exactly one owner, so this runs after placement succeeded.
    let names = Names { graph, placement };
    let mut naming_errors = Vec::new();
    check_external_type_names(externals, &names, &mut naming_errors);
    let mut interfaces = Vec::with_capacity(declarations.len());
    for position in 0..declarations.len() {
        let scope = InterfaceScope {
            names: &names,
            namespace: Namespace::default(),
            definitions: Vec::new(),
            errors: &mut naming_errors,
        };
        let interface = scope.resolve(position, declarations, externals);
        interfaces.push(interface);
    }
    SchemaErrors::into_result(naming_errors)?;

    Ok(ResolvedPackage {
        name: schema.package().clone(),
        interfaces,
        worlds,
        type_names: names.type_names(),
    })
}
