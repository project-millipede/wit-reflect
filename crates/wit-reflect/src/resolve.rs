//! Resolution: validate a declared schema and give every type one owner and name.
//!
//! This module owns the rules the reflected model cannot express on its own:
//! which interface defines a type, which name it gets, and which declarations
//! are not valid WIT. Rendering consumes its result without further checks.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::error::{SchemaError, SchemaErrors};
use crate::function::{Function, MethodKind};
use crate::graph::TypeGraph;
use crate::identifier::{self, Escaped};
use crate::package_name::{self, PackageName};
use crate::schema::{
    DeclaredMethod, DeclaredName, DeclaredResourceMethod, DeclaredType, Direction,
    ExternalInterfaceDeclaration, InterfaceDeclaration, Schema, WorldDeclaration,
};
use crate::types::{Case, EnumCase, Field, Payload, Type, TypeDef, TypeDefKind, TypeKey};

/// A validated WIT package.
///
/// Its [`Display`](fmt::Display) implementation writes the package as WIT
/// source text. Equal declarations always produce identical text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPackage {
    pub(crate) name: PackageName,
    pub(crate) interfaces: Vec<Interface>,
    pub(crate) worlds: Vec<World>,
    /// The resolved WIT name of every named type. Used for lookup only.
    pub(crate) type_names: HashMap<TypeKey, String>,
}

/// A resolved interface of this package, in rendering order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Interface {
    pub(crate) name: String,
    pub(crate) uses: Vec<Use>,
    pub(crate) definitions: Vec<Definition>,
    pub(crate) functions: Vec<ResolvedFunction>,
}

/// `use <source>.{<names>};`
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Use {
    /// The owning interface as WIT source text.
    pub(crate) source: String,
    /// Position of the owning interface when it belongs to this package.
    pub(crate) interface: Option<usize>,
    pub(crate) names: Vec<String>,
}

/// A type the interface defines: reflected from a Rust type, or derived by
/// resolution for a payload record or the cases of a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Definition {
    /// The Rust type this definition was reflected from. `None` for a payload
    /// record or the cases of a record, which resolution derives.
    pub(crate) key: Option<TypeKey>,
    pub(crate) name: String,
    pub(crate) docs: Option<&'static str>,
    /// Where a component crate names the owner type, when the binding uses
    /// that type itself instead of defining its own.
    pub(crate) owner_path: Option<&'static str>,
    pub(crate) body: Body,
}

/// What a definition declares, with every type written as WIT source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// `record`: its fields in declaration order.
    Record(Vec<ResolvedField>),
    /// `variant`: cases that may carry a payload.
    Variant(Vec<ResolvedCase>),
    /// Cases never carry a payload.
    Enum(Vec<ResolvedCase>),
    /// `resource`: its exported functions in declaration order.
    Resource(Vec<ResolvedFunction>),
}

/// A record field with its type as WIT source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedField {
    pub(crate) name: &'static str,
    pub(crate) docs: Option<&'static str>,
    /// The type as WIT source text.
    pub(crate) ty: String,
}

/// A case of a variant or enum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedCase {
    pub(crate) name: &'static str,
    pub(crate) docs: Option<&'static str>,
    /// The payload type as WIT source text.
    pub(crate) payload: Option<String>,
}

/// A function with its signature written as WIT source text and kept as
/// reflected types for generated forwarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedFunction {
    pub(crate) name: &'static str,
    pub(crate) docs: Option<&'static str>,
    pub(crate) kind: FunctionKind,
    pub(crate) params: Vec<ResolvedParam>,
    /// The result type as WIT source text. `None` when nothing is returned.
    pub(crate) result: Option<String>,
    /// The reflected result type, for generated forwarding code.
    pub(crate) result_type: Type,
    /// The path that names the Rust function in generated forwarding code.
    pub(crate) rust_path: &'static str,
}

/// Where a function belongs: to an interface or to a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FunctionKind {
    /// A function of an interface.
    Free,
    /// A function of a resource, and how it belongs to the resource.
    Resource(MethodKind),
}

/// A function parameter with its type as WIT source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedParam {
    pub(crate) name: &'static str,
    /// The type as WIT source text.
    pub(crate) ty: String,
    /// The reflected type, for generated forwarding code.
    pub(crate) reflected: Type,
    /// Whether the Rust function takes the argument behind a reference.
    pub(crate) by_reference: bool,
}

/// A resolved world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct World {
    pub(crate) name: String,
    pub(crate) items: Vec<ResolvedWorldItem>,
}

/// One import or export of a world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedWorldItem {
    pub(crate) direction: Direction,
    pub(crate) label: Option<String>,
    /// The imported or exported interface as WIT source text.
    pub(crate) target: String,
    /// Position of the interface when it belongs to this package.
    pub(crate) interface: Option<usize>,
}

impl ResolvedPackage {
    /// Returns the world named `name`, if the package declares one.
    pub(crate) fn world(&self, name: &str) -> Option<&World> {
        self.worlds.iter().find(|declared| declared.name == name)
    }

    /// Returns the owner path of every type that generated bindings use
    /// unchanged.
    pub(crate) fn owner_paths(&self) -> HashMap<TypeKey, &'static str> {
        let mut owner_paths = HashMap::new();
        for interface in &self.interfaces {
            for definition in &interface.definitions {
                let Some(key) = definition.key else {
                    continue;
                };
                let Some(owner_path) = definition.owner_path else {
                    continue;
                };
                owner_paths.insert(key, owner_path);
            }
        }
        owner_paths
    }

    /// Returns the two comment lines that open every generated Rust file: where
    /// it comes from, and that it must not be edited.
    pub(crate) fn generated_header(&self, world: &str) -> [String; 2] {
        let origin = format!(
            "// Generated by wit-reflect from the schema of `{}`, world `{world}`.",
            self.name
        );
        let warning =
            "// Do not edit. Change the Rust declarations or the schema and regenerate.".to_owned();
        [origin, warning]
    }
}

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
    SchemaErrors::check(declaration_errors)?;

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
    SchemaErrors::check(naming_errors)?;

    Ok(ResolvedPackage {
        name: schema.package().clone(),
        interfaces,
        worlds,
        type_names: names.type_names(),
    })
}

/// Returns the interfaces with every separately recorded resource function
/// added to the declaration of its resource.
///
/// A resource that no interface declares is placed as any other type is: it
/// belongs to the only interface that reaches it, usually through the
/// function that returns it.
///
/// # Steps
///
/// 1. Add each recorded function to its resource's declaration. Functions of
///    an undeclared resource are gathered per resource, in recorded order.
/// 2. Place each undeclared resource in the only interface that reaches it.
///    Placing one can make another reachable, so this repeats until a round
///    places nothing. A round decides every resource against the declarations
///    as they stand when it starts, so the result does not depend on the
///    order in which the functions were recorded.
/// 3. Report a resource that no interface reaches.
fn attach_resource_methods(
    graph: &TypeGraph,
    declarations: &[InterfaceDeclaration],
    externals: &[ExternalInterfaceDeclaration],
    resource_methods: &[DeclaredResourceMethod],
    errors: &mut Vec<SchemaError>,
) -> Vec<InterfaceDeclaration> {
    let mut declarations = declarations.to_vec();

    // 1. Functions of a declared resource join its declaration. The others
    //    are gathered per resource, in the order recorded.
    let mut undeclared: Vec<DeclaredType> = Vec::new();
    for recorded in resource_methods {
        let resource_key = recorded.resource.definition_key();
        let declaration = find_declaration(&mut declarations, &mut undeclared, resource_key);
        match declaration {
            Some(declaration) => declaration.methods.push(recorded.method.clone()),
            None => undeclared.push(DeclaredType {
                rust_name: recorded.rust_name,
                ty: recorded.resource.clone(),
                name: None,
                methods: vec![recorded.method.clone()],
            }),
        }
    }

    // 2. An undeclared resource joins the only interface that reaches it. Its
    //    own functions can reach another resource, so this repeats until
    //    nothing more is placed.
    loop {
        // Every resource is decided before any is placed. Placing one inside
        // the same pass would change what the next one is reached by, and the
        // outcome would follow the order of the recorded functions.
        let mut owners = Vec::with_capacity(undeclared.len());
        for resource in &undeclared {
            let reaching = reaching_interfaces(graph, &declarations, externals, resource);
            let owner = match reaching.as_slice() {
                [position] => Some(*position),
                _ => None,
            };
            owners.push(owner);
        }
        let places_no_resource = owners.iter().all(Option::is_none);
        if places_no_resource {
            break;
        }

        let mut unplaced = Vec::new();
        let decided_resources = undeclared.into_iter().zip(owners);
        for (resource, owner) in decided_resources {
            match owner {
                Some(position) => declarations[position].declared.push(resource),
                None => unplaced.push(resource),
            }
        }
        undeclared = unplaced;
    }

    // 3. A resource that nothing reaches is reported here. One that several
    //    interfaces reach is reported with the other types, by placement.
    for resource in &undeclared {
        if reaching_interfaces(graph, &declarations, externals, resource).is_empty() {
            errors.push(SchemaError::UndeclaredResource {
                resource: resource.rust_name,
            });
        }
    }
    declarations
}

/// Returns the declaration of the type with `key`: the one an interface makes,
/// or else the one among `undeclared`.
fn find_declaration<'declarations>(
    declarations: &'declarations mut [InterfaceDeclaration],
    undeclared: &'declarations mut [DeclaredType],
    key: Option<TypeKey>,
) -> Option<&'declarations mut DeclaredType> {
    for declaration in declarations {
        for declared in &mut declaration.declared {
            if declared.ty.definition_key() == key {
                return Some(declared);
            }
        }
    }
    undeclared
        .iter_mut()
        .find(|declared| declared.ty.definition_key() == key)
}

/// Returns the positions of the interfaces that reach `resource`: through the
/// signature of a function, or through a type such a signature refers to.
///
/// The walk is the one `Placement::assign` makes. It stops at a type another
/// interface declares, whose references belong to that interface.
///
/// # Steps
///
/// For each interface:
///
/// 1. Start from its roots: declared types and function signatures.
/// 2. Pop a type; the interface reaches `resource` if it is the type.
/// 3. Otherwise queue the type's references, unless it was visited or another
///    interface declares it.
fn reaching_interfaces(
    graph: &TypeGraph,
    declarations: &[InterfaceDeclaration],
    externals: &[ExternalInterfaceDeclaration],
    resource: &DeclaredType,
) -> Vec<usize> {
    let Some(target) = resource.ty.definition_key() else {
        return Vec::new();
    };

    let mut reaching = Vec::new();
    let numbered_declarations = declarations.iter().enumerate();
    for (position, declaration) in numbered_declarations {
        let mut visited = HashSet::new();
        let mut pending = interface_roots(declaration);
        while let Some(key) = pending.pop() {
            if key == target {
                reaching.push(position);
                break;
            }
            let is_first_visit = visited.insert(key);
            if !is_first_visit {
                continue;
            }
            let is_declared_elsewhere =
                is_declared_elsewhere(key, position, declarations, externals);
            if !is_declared_elsewhere {
                let definition = graph.definition(key);
                collect_references(definition, &mut pending);
            }
        }
    }
    reaching
}

/// Returns whether one of the `declared` types is the type with `key`.
fn declares(declared: &[DeclaredType], key: TypeKey) -> bool {
    declared
        .iter()
        .any(|declared| declared.ty.definition_key() == Some(key))
}

/// Returns whether the type with `key` is declared by an interface other than
/// the one at `position`, or by an external interface.
fn is_declared_elsewhere(
    key: TypeKey,
    position: usize,
    declarations: &[InterfaceDeclaration],
    externals: &[ExternalInterfaceDeclaration],
) -> bool {
    let numbered_declarations = declarations.iter().enumerate();
    for (other_position, declaration) in numbered_declarations {
        if other_position != position && declares(&declaration.declared, key) {
            return true;
        }
    }
    for external in externals {
        if declares(&external.declared, key) {
            return true;
        }
    }
    false
}

/// Reports each cycle the graph recorded while reflecting.
fn report_cycles(graph: &TypeGraph, errors: &mut Vec<SchemaError>) {
    for cycle in graph.cycles() {
        errors.push(SchemaError::RecursiveType {
            cycle: cycle.clone(),
        });
    }
}

/// Checks the names of the package's interfaces and worlds, which share one
/// namespace.
fn check_package_items(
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
fn check_external_paths(externals: &[ExternalInterfaceDeclaration], errors: &mut Vec<SchemaError>) {
    for external in externals {
        check_interface_path(&external.path, errors);
    }
}

/// Checks `path` against `namespace:package/interface@version`.
fn check_interface_path(path: &str, errors: &mut Vec<SchemaError>) {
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
fn check_name(name: &str, subject: impl FnOnce() -> String, errors: &mut Vec<SchemaError>) {
    if let Err(reason) = identifier::validate(name) {
        errors.push(SchemaError::InvalidIdentifier {
            name: name.to_owned(),
            subject: subject(),
            reason,
        });
    }
}

/// Checks the functions of every interface and the functions of its resources.
fn check_operations(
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
    let is_resource = declared.ty.definition_key().is_some_and(|key| {
        let definition = graph.definition(key);
        matches!(definition.kind(), TypeDefKind::Resource)
    });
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
fn check_definitions(graph: &TypeGraph, placement: &Placement<'_>, errors: &mut Vec<SchemaError>) {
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
        errors.push(SchemaError::UnitOutsideResult {
            subject: format!("`{owner}`"),
        });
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

/// Where a named type is defined. Local interfaces sort before external ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Location {
    /// Position of an interface of this package, in declaration order.
    Local(usize),
    /// Position of an external interface, in declaration order.
    External(usize),
}

/// The interface that owns a type, and the name that interface gives it.
#[derive(Clone, Copy)]
struct Owner<'schema> {
    location: Location,
    declared_name: Option<&'schema str>,
}

/// Returns how a message names the interface at `location`: a local one by
/// its name, an external one by its path.
fn described_location(
    location: Location,
    declarations: &[InterfaceDeclaration],
    externals: &[ExternalInterfaceDeclaration],
) -> String {
    match location {
        Location::Local(position) => declarations[position].name.clone(),
        Location::External(position) => externals[position].path.clone(),
    }
}

/// Returns the declared types of every interface with the interface's
/// location: the local interfaces first, then the external ones.
fn declared_by_location<'schema>(
    declarations: &'schema [InterfaceDeclaration],
    externals: &'schema [ExternalInterfaceDeclaration],
) -> Vec<(Location, &'schema [DeclaredType])> {
    let mut declared_by_location = Vec::with_capacity(declarations.len() + externals.len());
    let numbered_declarations = declarations.iter().enumerate();
    for (position, declaration) in numbered_declarations {
        let location = Location::Local(position);
        declared_by_location.push((location, declaration.declared.as_slice()));
    }
    let numbered_externals = externals.iter().enumerate();
    for (position, external) in numbered_externals {
        let location = Location::External(position);
        declared_by_location.push((location, external.declared.as_slice()));
    }
    declared_by_location
}

/// Which interface owns each named type, and what each interface imports.
struct Placement<'schema> {
    owners: HashMap<TypeKey, Owner<'schema>>,
    /// Per local interface: referenced types that another interface owns.
    imports: Vec<Vec<(TypeKey, Location)>>,
    /// Types that some local interface defines or would define. Types reached
    /// only through an external type are not part of this package.
    reached_locally: HashSet<TypeKey>,
}

impl<'schema> Placement<'schema> {
    /// Assigns every named type its owning interface.
    ///
    /// # Steps
    ///
    /// 1. A declared type belongs to the interface that declares it.
    /// 2. Walk the references of each local interface from its roots. The walk
    ///    stops at a type another interface owns, which becomes an import.
    /// 3. An undeclared type belongs to the only interface that reaches it;
    ///    one reached by several is reported as ambiguous.
    fn assign(
        graph: &TypeGraph,
        declarations: &'schema [InterfaceDeclaration],
        externals: &'schema [ExternalInterfaceDeclaration],
        errors: &mut Vec<SchemaError>,
    ) -> Self {
        // 1. A declared type belongs to the interface that declares it.
        let declared_by_location = declared_by_location(declarations, externals);
        let mut owners: HashMap<TypeKey, Owner<'schema>> = HashMap::new();
        for (location, declared_types) in declared_by_location {
            for declared in declared_types {
                let Some(key) = declared.ty.definition_key() else {
                    let interface = described_location(location, declarations, externals);
                    errors.push(SchemaError::NotNamedType {
                        interface,
                        rust_type: declared.rust_name,
                    });
                    continue;
                };
                match owners.entry(key) {
                    Entry::Occupied(first_declaration) => {
                        let first_location = first_declaration.get().location;
                        let first = described_location(first_location, declarations, externals);
                        let second = described_location(location, declarations, externals);
                        errors.push(SchemaError::DuplicateDeclaration {
                            rust_type: key.rust_name(),
                            first,
                            second,
                        });
                    }
                    Entry::Vacant(unclaimed) => {
                        unclaimed.insert(Owner {
                            location,
                            declared_name: declared.name.as_deref(),
                        });
                    }
                }
            }
        }

        // 2. Follow references from each local interface's declared types and
        //    operations. The walk stops at a type another interface declares:
        //    that is an import, and its own references belong to its owner.
        let mut imports = Vec::with_capacity(declarations.len());
        let mut reached_locally = HashSet::new();
        let mut reached_by: HashMap<TypeKey, Vec<usize>> = HashMap::new();
        for (position, declaration) in declarations.iter().enumerate() {
            let here = Location::Local(position);
            let mut interface_imports = Vec::new();
            let mut visited = HashSet::new();
            let mut pending = interface_roots(declaration);

            while let Some(key) = pending.pop() {
                let is_first_visit = visited.insert(key);
                if !is_first_visit {
                    continue;
                }
                match owners.get(&key) {
                    Some(owner) if owner.location != here => {
                        interface_imports.push((key, owner.location));
                        continue;
                    }
                    Some(_) => {}
                    None => reached_by.entry(key).or_default().push(position),
                }
                reached_locally.insert(key);
                let definition = graph.definition(key);
                collect_references(definition, &mut pending);
            }
            imports.push(interface_imports);
        }

        // 3. An undeclared type belongs to the only interface that reaches it.
        //    Iterating the graph keeps the report order reproducible.
        for (key, _) in graph.definitions() {
            if owners.contains_key(key) {
                continue;
            }
            match reached_by.get(key).map(Vec::as_slice) {
                Some([position]) => {
                    owners.insert(
                        *key,
                        Owner {
                            location: Location::Local(*position),
                            declared_name: None,
                        },
                    );
                }
                Some(positions) => {
                    let mut interface_names = Vec::with_capacity(positions.len());
                    for position in positions {
                        let interface_name = format!("`{}`", declarations[*position].name);
                        interface_names.push(interface_name);
                    }
                    errors.push(SchemaError::AmbiguousPlacement {
                        rust_type: key.rust_name(),
                        interfaces: interface_names,
                    });
                }
                // Reached only through an external type, or through a
                // declaration already reported as `NotNamedType`. Such a type
                // is not part of this package.
                None => {}
            }
        }

        Self {
            owners,
            imports,
            reached_locally,
        }
    }

    /// Returns where the type `key` is defined, if it has an owner.
    fn location(&self, key: TypeKey) -> Option<Location> {
        let owner = self.owners.get(&key)?;
        Some(owner.location)
    }

    /// Gives each placed type the name recorded for it apart from an interface.
    ///
    /// A name the owning interface declares itself is kept.
    ///
    /// # Steps
    ///
    /// 1. Collect the distinct names given to each type, in the order given.
    /// 2. A type given exactly one name takes it, unless its interface named
    ///    it; a type given several is reported.
    fn apply_names(&mut self, names: &'schema [DeclaredName], errors: &mut Vec<SchemaError>) {
        // 1. Collect the distinct names of each type, in the order given.
        let mut names_by_type: Vec<(TypeKey, &'static str, Vec<&'schema str>)> = Vec::new();
        for declared in names {
            let Some(key) = declared.ty.definition_key() else {
                errors.push(SchemaError::NamedUndefinedType {
                    rust_type: declared.rust_name,
                    name: declared.name.clone(),
                });
                continue;
            };
            let name = declared.name.as_str();
            let known_type = names_by_type
                .iter_mut()
                .find(|(known_key, _, _)| *known_key == key);
            match known_type {
                Some((_, _, given_names)) if given_names.contains(&name) => {}
                Some((_, _, given_names)) => given_names.push(name),
                None => names_by_type.push((key, declared.rust_name, vec![name])),
            }
        }

        // 2. A type takes its one name. A type the package never reaches has
        //    no owner and takes none.
        for (key, rust_type, given_names) in names_by_type {
            let [name] = given_names.as_slice() else {
                let mut quoted_names = Vec::with_capacity(given_names.len());
                for name in &given_names {
                    let quoted_name = format!("`{name}`");
                    quoted_names.push(quoted_name);
                }
                errors.push(SchemaError::ConflictingNames {
                    rust_type,
                    names: quoted_names,
                });
                continue;
            };
            if let Some(owner) = self.owners.get_mut(&key) {
                owner.declared_name.get_or_insert(name);
            }
        }
    }
}

/// Returns the named types an interface refers to directly: its declared types
/// and everything in the signatures of its functions and resource functions.
fn interface_roots(declaration: &InterfaceDeclaration) -> Vec<TypeKey> {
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
fn collect_references(definition: &TypeDef, pending: &mut Vec<TypeKey>) {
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

/// Resolves and checks each world item; worlds refer to interfaces by name or
/// path.
fn resolve_worlds(
    worlds: &[WorldDeclaration],
    declarations: &[InterfaceDeclaration],
    errors: &mut Vec<SchemaError>,
) -> Vec<World> {
    let mut resolved_worlds = Vec::with_capacity(worlds.len());
    for world in worlds {
        let mut seen_items = HashSet::new();
        let mut items = Vec::with_capacity(world.items.len());
        for item in &world.items {
            // An external interface is named by a path, which contains `:`.
            let target = if item.target.contains(':') {
                check_interface_path(&item.target, errors);
                item.target.clone()
            } else {
                let is_declared = declarations
                    .iter()
                    .any(|declaration| declaration.name == item.target);
                if !is_declared {
                    errors.push(SchemaError::UnknownInterface {
                        world: world.name.clone(),
                        interface: item.target.clone(),
                    });
                }
                Escaped(&item.target).to_string()
            };
            if let Some(label) = &item.label {
                check_name(
                    label,
                    || format!("an item of world `{}`", world.name),
                    errors,
                );
            }

            // Imports and exports are separate namespaces of a world.
            let item_name = item.label.as_ref().unwrap_or(&item.target);
            let is_first_use = seen_items.insert((item.direction, item_name));
            if !is_first_use {
                errors.push(SchemaError::DuplicateWorldItem {
                    world: world.name.clone(),
                    item: item_name.clone(),
                });
            }
            let interface = declarations
                .iter()
                .position(|declaration| declaration.name == item.target);
            items.push(ResolvedWorldItem {
                direction: item.direction,
                label: item.label.clone(),
                target,
                interface,
            });
        }
        resolved_worlds.push(World {
            name: world.name.clone(),
            items,
        });
    }
    resolved_worlds
}

/// Resolved type names, available once placement has succeeded.
struct Names<'schema> {
    graph: &'schema TypeGraph,
    placement: Placement<'schema>,
}

impl<'schema> Names<'schema> {
    /// Returns the declared name, or the default from the type's own
    /// definition.
    fn name_of(&self, key: TypeKey) -> &'schema str {
        let owner = self.placement.owners.get(&key);
        let declared_name = match owner {
            Some(owner) => owner.declared_name,
            None => None,
        };
        match declared_name {
            Some(declared_name) => declared_name,
            None => self.graph.definition(key).name(),
        }
    }

    /// Returns `ty` as WIT source text.
    fn expression(&self, ty: &Type) -> String {
        let expression = Expression { ty, names: self };
        expression.to_string()
    }

    /// Resolves `function` with its parameter and result types written as WIT
    /// source text.
    fn function(
        &self,
        function: &Function,
        kind: FunctionKind,
        rust_path: &'static str,
    ) -> ResolvedFunction {
        let mut params = Vec::with_capacity(function.params.len());
        for param in &function.params {
            let ty = self.expression(&param.ty);
            let resolved_param = ResolvedParam {
                name: param.name,
                ty,
                reflected: param.ty.clone(),
                by_reference: param.by_reference,
            };
            params.push(resolved_param);
        }
        let result = if function.result.is_unit() {
            None
        } else {
            Some(self.expression(&function.result))
        };
        ResolvedFunction {
            name: function.name,
            docs: function.docs,
            kind,
            params,
            result,
            result_type: function.result.clone(),
            rust_path,
        }
    }

    /// Returns the name of every type that has an owning interface.
    fn type_names(&self) -> HashMap<TypeKey, String> {
        let mut type_names = HashMap::with_capacity(self.placement.owners.len());
        for key in self.placement.owners.keys() {
            let name = self.name_of(*key);
            type_names.insert(*key, name.to_owned());
        }
        type_names
    }
}

/// Writes a type expression with resolved, keyword-escaped names.
///
/// # Examples
///
/// ```text
/// Result<(), ReadError>   ->  result<_, read-error>
/// Vec<Type>               ->  list<%type>   (`type` is a WIT keyword)
/// ```
struct Expression<'names, 'schema> {
    ty: &'names Type,
    names: &'names Names<'schema>,
}

impl<'names> Expression<'names, '_> {
    /// Returns the expression of `ty`, a type nested in this one.
    fn nested(&self, ty: &'names Type) -> Self {
        Self {
            ty,
            names: self.names,
        }
    }

    /// Returns the resolved name of `key`, escaped where it is a keyword.
    fn name(&self, key: TypeKey) -> Escaped<'names> {
        let name = self.names.name_of(key);
        Escaped(name)
    }
}

impl fmt::Display for Expression<'_, '_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ty {
            Type::Bool => formatter.write_str("bool"),
            Type::U8 => formatter.write_str("u8"),
            Type::U16 => formatter.write_str("u16"),
            Type::U32 => formatter.write_str("u32"),
            Type::U64 => formatter.write_str("u64"),
            Type::S8 => formatter.write_str("s8"),
            Type::S16 => formatter.write_str("s16"),
            Type::S32 => formatter.write_str("s32"),
            Type::S64 => formatter.write_str("s64"),
            Type::F32 => formatter.write_str("f32"),
            Type::F64 => formatter.write_str("f64"),
            Type::Char => formatter.write_str("char"),
            Type::String => formatter.write_str("string"),
            Type::List(element) => write!(formatter, "list<{}>", self.nested(element)),
            Type::Option(value) => write!(formatter, "option<{}>", self.nested(value)),
            Type::Result { ok, err } => match (ok.is_unit(), err.is_unit()) {
                (true, true) => formatter.write_str("result"),
                (false, true) => write!(formatter, "result<{}>", self.nested(ok)),
                (true, false) => write!(formatter, "result<_, {}>", self.nested(err)),
                (false, false) => write!(
                    formatter,
                    "result<{}, {}>",
                    self.nested(ok),
                    self.nested(err)
                ),
            },
            Type::Tuple(elements) => {
                formatter.write_str("tuple<")?;
                for (position, element) in elements.iter().enumerate() {
                    if position > 0 {
                        formatter.write_str(", ")?;
                    }
                    write!(formatter, "{}", self.nested(element))?;
                }
                formatter.write_str(">")
            }
            Type::Named(key) => write!(formatter, "{}", self.name(*key)),
            Type::Own(key) => write!(formatter, "own<{}>", self.name(*key)),
            Type::Borrow(key) => write!(formatter, "borrow<{}>", self.name(*key)),
        }
    }
}

/// Checks that the names declared for types of external interfaces are WIT
/// identifiers too.
fn check_external_type_names(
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

/// One interface while its definitions, imports and functions are collected.
///
/// They all claim names in the same namespace, so one owner gathers them.
struct InterfaceScope<'run, 'schema> {
    names: &'run Names<'schema>,
    namespace: Namespace,
    definitions: Vec<Definition>,
    errors: &'run mut Vec<SchemaError>,
}

impl InterfaceScope<'_, '_> {
    /// Builds the interface: definitions in graph order, imports, functions.
    ///
    /// # Steps
    ///
    /// 1. Define every type this interface owns, in graph order.
    /// 2. Claim the imported names and group them by owner.
    /// 3. Resolve the interface's free functions.
    /// 4. Report every name claimed more than once.
    fn resolve(
        mut self,
        position: usize,
        declarations: &[InterfaceDeclaration],
        externals: &[ExternalInterfaceDeclaration],
    ) -> Interface {
        let declaration = &declarations[position];
        let here = Location::Local(position);

        // 1. Definitions.
        for (key, definition) in self.names.graph.definitions() {
            if self.names.placement.location(*key) != Some(here) {
                continue;
            }
            let declared = declaration
                .declared
                .iter()
                .find(|declared| declared.ty.definition_key() == Some(*key));
            let declared_methods: &[DeclaredMethod] = match declared {
                Some(declared) => &declared.methods,
                None => &[],
            };
            self.define(*key, definition, declared_methods);
        }
        // 2. Imports.
        let uses = self.import(position, declarations, externals);

        // 3. Functions.
        let mut functions = Vec::with_capacity(declaration.functions.len());
        for declared in &declaration.functions {
            let function = &declared.function;
            self.namespace
                .claim(function.name, format!("the function `{}`", function.name));
            let resolved_function =
                self.names
                    .function(function, FunctionKind::Free, declared.rust_path);
            functions.push(resolved_function);
        }

        // 4. Clashes.
        self.namespace
            .report_clashes(&declaration.name, self.errors);
        Interface {
            name: declaration.name.clone(),
            uses,
            definitions: self.definitions,
            functions,
        }
    }

    /// Adds the definition of `key`, preceded by the payload records it needs.
    fn define(&mut self, key: TypeKey, definition: &TypeDef, methods: &[DeclaredMethod]) {
        let name = self.names.name_of(key);
        check_name(
            name,
            || format!("the type `{}`", key.rust_name()),
            self.errors,
        );
        self.namespace.claim(name, format!("`{}`", key.rust_name()));

        let body = match definition.kind() {
            TypeDefKind::Record(fields) => {
                let resolved_fields = resolve_fields(fields, self.names);
                Body::Record(resolved_fields)
            }
            TypeDefKind::Variant(cases) => {
                let resolved_cases = self.cases(key, name, cases);
                Body::Variant(resolved_cases)
            }
            TypeDefKind::RecordOfCases {
                fields,
                cases_field,
                cases,
            } => {
                let cases_type = self.define_cases(key, name, cases_field, cases);
                let mut resolved_fields = resolve_fields(fields, self.names);
                resolved_fields.push(ResolvedField {
                    name: cases_field,
                    docs: None,
                    ty: cases_type,
                });
                Body::Record(resolved_fields)
            }
            TypeDefKind::Enum(cases) => {
                let mut resolved_cases = Vec::with_capacity(cases.len());
                for case in cases {
                    let resolved_case = ResolvedCase {
                        name: case.name,
                        docs: case.docs,
                        payload: None,
                    };
                    resolved_cases.push(resolved_case);
                }
                Body::Enum(resolved_cases)
            }
            TypeDefKind::Resource => {
                let mut resolved_functions = Vec::with_capacity(methods.len());
                for method in methods {
                    let kind = FunctionKind::Resource(method.kind);
                    let resolved_function =
                        self.names
                            .function(&method.function, kind, method.rust_path);
                    resolved_functions.push(resolved_function);
                }
                Body::Resource(resolved_functions)
            }
        };
        self.definitions.push(Definition {
            key: Some(key),
            name: name.to_owned(),
            docs: definition.docs(),
            owner_path: definition.owner_path(),
            body,
        });
    }

    /// Resolves `cases`, defining a payload record for each struct-like case.
    fn cases(&mut self, key: TypeKey, variant_name: &str, cases: &[Case]) -> Vec<ResolvedCase> {
        let mut resolved_cases = Vec::with_capacity(cases.len());
        for case in cases {
            let payload = self.payload(key, variant_name, case);
            resolved_cases.push(ResolvedCase {
                name: case.name,
                docs: case.docs,
                payload,
            });
        }
        resolved_cases
    }

    /// Defines the cases of a record-of-cases and returns their type as WIT
    /// source text.
    ///
    /// The name is derived from the resolved record name, so instantiations of
    /// a generic enum keep distinct case definitions. Cases without data are
    /// defined as an `enum`, like any other Rust enum of unit variants.
    fn define_cases(
        &mut self,
        key: TypeKey,
        record_name: &str,
        cases_field: &str,
        cases: &[Case],
    ) -> String {
        let cases_name = format!("{record_name}-{cases_field}");
        check_name(
            &cases_name,
            || format!("the cases of `{}`", key.rust_name()),
            self.errors,
        );
        self.namespace
            .claim(&cases_name, format!("the cases of `{}`", key.rust_name()));

        let resolved_cases = self.cases(key, &cases_name, cases);
        let carries_data = resolved_cases.iter().any(|case| case.payload.is_some());
        let body = if carries_data {
            Body::Variant(resolved_cases)
        } else {
            Body::Enum(resolved_cases)
        };
        let cases_type = Escaped(&cases_name).to_string();
        self.definitions.push(Definition {
            key: None,
            name: cases_name,
            docs: None,
            owner_path: None,
            body,
        });
        cases_type
    }

    /// Returns the payload of `case` as WIT source text.
    ///
    /// A WIT case carries at most one value. The fields of a struct-like case
    /// therefore become a record, defined immediately before its variant.
    fn payload(&mut self, variant_key: TypeKey, variant_name: &str, case: &Case) -> Option<String> {
        match &case.payload {
            Payload::None => None,
            Payload::Type(ty) => Some(self.names.expression(ty)),
            Payload::Record {
                name: declared_name,
                fields,
            } => {
                let payload_name = match declared_name {
                    Some(declared_name) => (*declared_name).to_owned(),
                    None => format!("{variant_name}-{}", case.name),
                };
                let case_owner = format!("{}::{}", variant_key.rust_name(), case.name);
                check_name(
                    &payload_name,
                    || format!("the payload record of `{case_owner}`"),
                    self.errors,
                );
                self.namespace
                    .claim(&payload_name, format!("the payload of `{case_owner}`"));

                let payload_reference = Escaped(&payload_name).to_string();
                let resolved_fields = resolve_fields(fields, self.names);
                self.definitions.push(Definition {
                    key: None,
                    name: payload_name,
                    docs: None,
                    owner_path: None,
                    body: Body::Record(resolved_fields),
                });
                Some(payload_reference)
            }
        }
    }

    /// Claims the names this interface imports and groups them by owner.
    ///
    /// Local owners come first in declaration order, then external ones, and
    /// names are sorted. The `use` lines therefore do not depend on the order
    /// in which references were found.
    fn import(
        &mut self,
        position: usize,
        declarations: &[InterfaceDeclaration],
        externals: &[ExternalInterfaceDeclaration],
    ) -> Vec<Use> {
        let mut imported_names: BTreeMap<Location, BTreeSet<&str>> = BTreeMap::new();
        for (key, location) in &self.names.placement.imports[position] {
            let name = self.names.name_of(*key);
            let source = use_source(*location, declarations, externals);
            let origin = format!("`{}` imported from interface `{source}`", key.rust_name());
            self.namespace.claim(name, origin);
            imported_names.entry(*location).or_default().insert(name);
        }

        let mut uses = Vec::with_capacity(imported_names.len());
        for (location, sorted_names) in imported_names {
            let source = use_source(location, declarations, externals);
            let interface = match location {
                Location::Local(owner_position) => Some(owner_position),
                Location::External(_) => None,
            };
            let mut names = Vec::with_capacity(sorted_names.len());
            for name in sorted_names {
                let owned_name = name.to_owned();
                names.push(owned_name);
            }
            let import = Use {
                source,
                interface,
                names,
            };
            uses.push(import);
        }
        uses
    }
}

/// Returns the interface at `location` as a `use` line names it: a local
/// interface by its escaped name, an external one by its path.
fn use_source(
    location: Location,
    declarations: &[InterfaceDeclaration],
    externals: &[ExternalInterfaceDeclaration],
) -> String {
    match location {
        Location::Local(owner_position) => Escaped(&declarations[owner_position].name).to_string(),
        Location::External(owner_position) => externals[owner_position].path.clone(),
    }
}

/// Resolves `fields` with their types written as WIT source text.
fn resolve_fields(fields: &[Field], names: &Names<'_>) -> Vec<ResolvedField> {
    let mut resolved_fields = Vec::with_capacity(fields.len());
    for field in fields {
        let ty = names.expression(&field.ty);
        let resolved_field = ResolvedField {
            name: field.name,
            docs: field.docs,
            ty,
        };
        resolved_fields.push(resolved_field);
    }
    resolved_fields
}

/// The names of one interface and what claims each of them.
///
/// An ordered map keeps clash reports reproducible.
#[derive(Default)]
struct Namespace {
    claims: BTreeMap<String, Vec<String>>,
}

impl Namespace {
    /// Records that `origin` claims `name`.
    fn claim(&mut self, name: &str, origin: String) {
        self.claims.entry(name.to_owned()).or_default().push(origin);
    }

    /// Reports every name that more than one origin claims.
    fn report_clashes(self, interface: &str, errors: &mut Vec<SchemaError>) {
        for (name, origins) in self.claims {
            if origins.len() > 1 {
                errors.push(SchemaError::DuplicateName {
                    interface: interface.to_owned(),
                    name,
                    origins,
                });
            }
        }
    }
}
