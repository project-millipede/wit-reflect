//! Placement: which interface owns each named type.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use crate::error::SchemaError;
use crate::graph::TypeGraph;
use crate::schema::{
    DeclaredName, DeclaredResourceMethod, DeclaredType, ExternalInterfaceDeclaration,
    InterfaceDeclaration,
};
use crate::types::TypeKey;

use super::references::{collect_references, interface_roots};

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
pub(super) fn attach_resource_methods(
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
            None => {
                let methods = vec![recorded.method.clone()];
                undeclared.push(DeclaredType {
                    rust_name: recorded.rust_name,
                    ty: recorded.resource.clone(),
                    name: None,
                    methods,
                });
            }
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

/// Where a named type is defined. Local interfaces sort before external ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Location {
    /// Position of an interface of this package, in declaration order.
    Local(usize),
    /// Position of an external interface, in declaration order.
    External(usize),
}

/// The interface that owns a type, and the name that interface gives it.
#[derive(Clone, Copy)]
pub(super) struct Owner<'schema> {
    location: Location,
    pub(super) declared_name: Option<&'schema str>,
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
pub(super) struct Placement<'schema> {
    pub(super) owners: HashMap<TypeKey, Owner<'schema>>,
    /// Per local interface: referenced types that another interface owns.
    pub(super) imports: Vec<Vec<(TypeKey, Location)>>,
    /// Types that some local interface defines or would define. Types reached
    /// only through an external type are not part of this package.
    pub(super) reached_locally: HashSet<TypeKey>,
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
    pub(super) fn assign(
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
        let numbered_declarations = declarations.iter().enumerate();
        for (position, declaration) in numbered_declarations {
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
    pub(super) fn location(&self, key: TypeKey) -> Option<Location> {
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
    pub(super) fn apply_names(
        &mut self,
        names: &'schema [DeclaredName],
        errors: &mut Vec<SchemaError>,
    ) {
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
                None => {
                    let given_names = vec![name];
                    names_by_type.push((key, declared.rust_name, given_names));
                }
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
