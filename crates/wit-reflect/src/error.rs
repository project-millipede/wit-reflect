//! Schema diagnostics.
//!
//! Resolution reports every problem it can establish instead of stopping at the
//! first one, so a generator run shows the complete list. Checks that depend on
//! an earlier failed step are skipped rather than reported from invalid state.

use std::fmt;

use crate::identifier::IdentifierError;

/// One reason a schema cannot be rendered as WIT.
///
/// Rust type names come from [`std::any::type_name`] and include generic
/// arguments, which identifies the exact instantiation involved.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SchemaError {
    /// A derived or declared name is not a WIT identifier.
    #[error("`{name}` is not a valid WIT name for {subject} because {reason}")]
    InvalidIdentifier {
        /// The rejected name.
        name: String,
        /// What the name was meant for, such as a field of a Rust type.
        subject: String,
        /// The grammar rule it violates.
        reason: IdentifierError,
    },

    /// Several items of one interface resolve to the same name.
    ///
    /// Types, imported types and functions share an interface's namespace.
    /// Distinct instantiations of a generic type share a default name; give
    /// each one its own with
    /// [`InterfaceBuilder::define_as`](crate::InterfaceBuilder::define_as).
    #[error(
        "interface `{interface}` would define `{name}` more than once, for {}",
        .origins.join(" and ")
    )]
    DuplicateName {
        /// The interface whose namespace contains the clash.
        interface: String,
        /// The shared WIT name.
        name: String,
        /// The Rust types, payloads, imports or functions that resolve to it.
        origins: Vec<String>,
    },

    /// One Rust type is declared by more than one `define` call.
    #[error("`{rust_type}` is declared in interface `{first}` and again in interface `{second}`")]
    DuplicateDeclaration {
        /// The Rust type declared twice.
        rust_type: &'static str,
        /// The interface of the first declaration.
        first: String,
        /// The interface of the repeated declaration.
        second: String,
    },

    /// An undeclared type is reached from several interfaces.
    ///
    /// Declare it in the interface that should own it; the others `use` it.
    #[error(
        "`{rust_type}` is used by interfaces {} but declared in none of them",
        .interfaces.join(", ")
    )]
    AmbiguousPlacement {
        /// The Rust type without an owning interface.
        rust_type: &'static str,
        /// The interfaces that reach it, in declaration order.
        interfaces: Vec<String>,
    },

    /// A declared type has no named definition, such as `Vec<u8>` or `u32`.
    #[error("`{rust_type}` cannot be defined in interface `{interface}`: it is not a named type")]
    NotNamedType {
        /// The interface of the declaration.
        interface: String,
        /// The declared Rust type.
        rust_type: &'static str,
    },

    /// A type contains itself. WIT types cannot be recursive.
    #[error("recursive type: {}", .cycle.join(" -> "))]
    RecursiveType {
        /// The Rust types from the outer occurrence back to itself.
        cycle: Vec<&'static str>,
    },

    /// A record without fields, or an enum or variant without cases.
    #[error("`{rust_type}` has no fields or cases to define")]
    EmptyDefinition {
        /// The Rust type, with the case name for a struct-like case.
        rust_type: String,
    },

    /// Two fields or cases of one definition share a WIT name.
    #[error("`{rust_type}` has more than one member named `{name}`")]
    DuplicateMember {
        /// The Rust type, with the case name for a struct-like case.
        rust_type: String,
        /// The shared WIT name.
        name: &'static str,
    },

    /// The unit type appears where WIT needs a value.
    #[error("{subject} uses `()` outside of a `Result`; WIT has no unit value")]
    UnitOutsideResult {
        /// The Rust type or function whose member has the unit type.
        subject: String,
    },

    /// Two parameters of one function share a WIT name.
    #[error("{function} has more than one parameter named `{name}`")]
    DuplicateParameter {
        /// The function, described with its interface or resource.
        function: String,
        /// The shared WIT name.
        name: &'static str,
    },

    /// A resource exports more than one constructor.
    #[error("`{resource}` exports more than one constructor")]
    MultipleConstructors {
        /// The resource's Rust type.
        resource: &'static str,
    },

    /// A constructor returns something other than its resource.
    #[error("the constructor of `{resource}` must return `{resource}`")]
    ConstructorResult {
        /// The resource's Rust type.
        resource: &'static str,
    },

    /// Functions are attached to a type that is not a resource.
    #[error("`{rust_type}` exports functions but is not a resource")]
    MethodsOnNonResource {
        /// The Rust type the functions were attached to.
        rust_type: &'static str,
    },

    /// Functions are recorded for a resource that no interface declares or
    /// reaches.
    ///
    /// Export a function that returns the resource, or state its interface
    /// with `#[wit(interface = "…")]` on the type or with
    /// [`InterfaceBuilder::resource`](crate::InterfaceBuilder::resource).
    #[error(
        "`{resource}` exports functions, but no interface of this package declares it or \
         reaches it"
    )]
    UndeclaredResource {
        /// The resource's Rust type.
        resource: &'static str,
    },

    /// One type is given several names.
    #[error("`{rust_type}` is named {}; a type has one name", .names.join(" and "))]
    ConflictingNames {
        /// The Rust type named more than once.
        rust_type: &'static str,
        /// The names, quoted, in the order they were given.
        names: Vec<String>,
    },

    /// A name is given to a type without a definition, such as `Vec<u8>`.
    #[error("`{rust_type}` cannot be named `{name}`: it is not a named type")]
    NamedUndefinedType {
        /// The Rust type the name was given to.
        rust_type: &'static str,
        /// The name it cannot take.
        name: String,
    },

    /// A world item or external interface is not `namespace:package/interface`.
    #[error("`{path}` is not a valid interface path because {reason}")]
    InvalidInterfacePath {
        /// The rejected path.
        path: String,
        /// What is wrong with it.
        reason: String,
    },

    /// A world imports or exports an interface the schema does not declare.
    #[error("world `{world}` refers to the undeclared interface `{interface}`")]
    UnknownInterface {
        /// The world containing the item.
        world: String,
        /// The missing interface's name.
        interface: String,
    },

    /// A world imports or exports the same name twice.
    #[error("world `{world}` lists `{item}` more than once")]
    DuplicateWorldItem {
        /// The world containing the items.
        world: String,
        /// The repeated import or export name.
        item: String,
    },

    /// An interface and a world of the package share a name.
    #[error("`{name}` names both an interface and a world")]
    DuplicatePackageItem {
        /// The shared name.
        name: String,
    },
}

/// Implements what every list of reported problems offers, for `$list` with
/// the field `errors: Vec<$error>`: construction from the collected reports,
/// iteration, and a `Display` that writes `$heading` and one line per problem.
macro_rules! error_list {
    ($list:ident, $error:ty, $heading:literal) => {
        impl $list {
            /// Succeeds when nothing was reported; otherwise returns all reports.
            pub(crate) fn into_result(errors: Vec<$error>) -> Result<(), Self> {
                if errors.is_empty() {
                    Ok(())
                } else {
                    Err(Self { errors })
                }
            }

            /// Returns an iterator over the individual problems, in the order
            /// they were found.
            pub fn iter(&self) -> std::slice::Iter<'_, $error> {
                self.errors.iter()
            }
        }

        impl IntoIterator for $list {
            type Item = $error;
            type IntoIter = std::vec::IntoIter<$error>;

            fn into_iter(self) -> Self::IntoIter {
                self.errors.into_iter()
            }
        }

        impl<'errors> IntoIterator for &'errors $list {
            type Item = &'errors $error;
            type IntoIter = std::slice::Iter<'errors, $error>;

            fn into_iter(self) -> Self::IntoIter {
                self.iter()
            }
        }

        /// One line per problem, so a generator's output lists them all.
        impl std::fmt::Display for $list {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let problems = $crate::error::Bullets(&self.errors);
                write!(formatter, "{}{problems}", $heading)
            }
        }

        impl std::error::Error for $list {}
    };
}

pub(crate) use error_list;

/// Displays each item on a line of its own, as `\n- item`.
///
/// The error lists and the invalid-settings error use it, so a generator's
/// output lists every problem the same way.
pub(crate) struct Bullets<'items, T>(pub(crate) &'items [T]);

impl<T: fmt::Display> fmt::Display for Bullets<'_, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for item in self.0 {
            write!(formatter, "\n- {item}")?;
        }
        Ok(())
    }
}

/// Every problem found while resolving a schema. Never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaErrors {
    errors: Vec<SchemaError>,
}

error_list!(SchemaErrors, SchemaError, "the WIT schema is invalid:");
