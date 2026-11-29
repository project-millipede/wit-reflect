//! Declarations that marked items register themselves.
//!
//! An item states its own part of a contract where it is declared:
//!
//! | Mark | Registers |
//! | --- | --- |
//! | `#[wit(interface = "…")]` on a derived type or resource | the type in that interface |
//! | `#[export(interface = "…")]` on a free function | the function in that interface |
//! | `#[exports(a, b)]` on an `impl` block | the named functions of the block, and those marked `#[export]` |
//! | `#[exports(interface = "…", a)]` on a trait | the named functions of the trait in that interface |
//! | `#[named]` on a type alias | the name of the aliased instantiation |
//!
//! Each mark submits a [`Registration`]. The registrations of every crate
//! linked into a program are collected when it is linked, and
//! [`Schema::from_registry`] applies them. A generator program therefore
//! declares nothing itself.
//!
//! # Linking the declaring crates
//!
//! Rust links a dependency only if the program names it. A generator that
//! calls nothing from a crate with marked items writes
//!
//! ```text
//! use owner_crate as _;
//! ```
//!
//! once. The crates that crate depends on are linked with it.
//! [`Schema::from_registry`] fails when nothing at all is registered, so a
//! missing line cannot produce an empty contract.
//!
//! # Order
//!
//! The order in which a linker collects registrations is not defined. They are
//! applied in the order of [`Position`]: by package name, then by file, line
//! and column, then by the item's name. Generated files are therefore
//! reproducible, and moving an item can move its definition.
//!
//! Items that one `macro_rules!` call produces share the file, line and
//! column of that call. Among them the name decides, so they are applied in
//! the order of their names and not in the order the macro writes them.
//!
//! # Wasm
//!
//! This module does not exist on Wasm targets and the marks register nothing
//! there. A component is built from generated files and carries no registry.

use crate::package_name::PackageName;
use crate::schema::Schema;

// The marks expand to `inventory::submit!`, which must resolve in crates that
// depend only on this one.
#[doc(hidden)]
pub use inventory;

/// Where a registered item is declared. Registrations are applied in this
/// order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    package: &'static str,
    file: &'static str,
    line: u32,
    column: u32,
    /// What the mark is written on. It orders marks that share a place.
    item: &'static str,
}

impl Position {
    /// Creates the position of a mark: its package, `file!()`, `line!()` and
    /// `column!()` where it is written, and the name of the item it is
    /// written on.
    ///
    /// The place alone does not tell marks apart when a `macro_rules!` call
    /// produces several of them: they all report the place of that call.
    /// `item` then decides the order, which would otherwise be the linker's.
    #[must_use]
    pub const fn new(
        package: &'static str,
        file: &'static str,
        line: u32,
        column: u32,
        item: &'static str,
    ) -> Self {
        Self {
            package,
            file,
            line,
            column,
            item,
        }
    }
}

/// One marked item's part of a contract.
///
/// The marks create registrations; they are not written by hand.
#[derive(Debug)]
pub struct Registration {
    position: Position,
    declare: fn(&mut Schema),
}

impl Registration {
    /// Creates a registration that adds an item to a schema with `declare`.
    #[must_use]
    pub const fn new(position: Position, declare: fn(&mut Schema)) -> Self {
        Self { position, declare }
    }
}

inventory::collect!(Registration);

/// The program links no crate with marked items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "no declaration is registered: the program links no crate with marked items; \
     name each such crate once, for example with `use owner_crate as _;`"
)]
pub struct NothingRegistered;

impl Schema {
    /// Declares everything the linked crates registered, as the package
    /// `package`.
    ///
    /// The result is an ordinary schema. Worlds, and anything no Rust item
    /// can state, are added to it as usual.
    ///
    /// # Steps
    ///
    /// 1. Collect every registration the linker gathered.
    /// 2. Sort them by [`Position`], so the result does not depend on the
    ///    linker's order.
    /// 3. Apply each one to a new schema.
    ///
    /// # Errors
    ///
    /// Returns [`NothingRegistered`] if the program links no registration. A
    /// crate's registrations are linked only if the program names the crate;
    /// see the [module documentation](crate::registry).
    pub fn from_registry(package: PackageName) -> Result<Self, NothingRegistered> {
        // 1. Every registration the linker collected.
        let mut registrations: Vec<&Registration> =
            inventory::iter::<Registration>.into_iter().collect();
        if registrations.is_empty() {
            return Err(NothingRegistered);
        }
        // 2. Source order, which does not depend on the linker.
        registrations.sort_by_key(|registration| registration.position);

        // 3. Each registration declares its item.
        let mut schema = Self::new(package);
        for registration in registrations {
            (registration.declare)(&mut schema);
        }
        Ok(schema)
    }
}
