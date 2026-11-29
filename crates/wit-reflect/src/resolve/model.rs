//! The resolved package: what rendering and generation read.

use std::collections::HashMap;

use crate::function::MethodKind;
use crate::package_name::PackageName;
use crate::schema::Direction;
use crate::types::{Type, TypeKey};

/// A validated WIT package.
///
/// Its [`Display`](std::fmt::Display) implementation writes the package as WIT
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
