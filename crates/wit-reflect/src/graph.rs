//! The graph of named definitions reached while reflecting declared types.

use std::collections::HashMap;

use crate::types::{Type, TypeDef, TypeDefKind, TypeKey};

/// Returns how a type refers to the definition of `key`: an owned handle for
/// a resource, a name for everything else.
fn reference_to(key: TypeKey, definition: &TypeDef) -> Type {
    match definition.kind() {
        TypeDefKind::Resource => Type::Own(key),
        TypeDefKind::Record(_)
        | TypeDefKind::Variant(_)
        | TypeDefKind::Enum(_)
        | TypeDefKind::RecordOfCases { .. } => Type::Named(key),
    }
}

/// Named definitions collected while reflecting types.
///
/// A definition is identified by its Rust type, not by its WIT name. Each
/// instantiation of a generic type is therefore recorded separately, and a
/// type reached through an alias, a re-export or several fields is recorded
/// once.
///
/// Definitions are kept in completion order: a definition is stored after the
/// definitions its fields refer to. That order depends only on the order of
/// declarations and fields, so generated output is reproducible.
#[derive(Debug, Default)]
pub struct TypeGraph {
    definitions: Vec<(TypeKey, TypeDef)>,
    /// Position in `definitions`. Used for lookup only, never iterated.
    positions: HashMap<TypeKey, usize>,
    /// Definitions whose `describe` closure is currently running.
    in_progress: Vec<TypeKey>,
    cycles: Vec<Vec<&'static str>>,
}

impl TypeGraph {
    /// Records the named definition of `T` and returns a reference to it.
    ///
    /// `describe` runs only the first time `T` is reached. It reflects the
    /// field types through the graph it receives, which is how dependencies
    /// are discovered.
    ///
    /// The reference to a resource is an owned handle, [`Type::Own`]. Every
    /// other definition is referred to by [`Type::Named`].
    ///
    /// A type that reaches itself has no WIT representation. The cycle is
    /// recorded and reported by [`Schema::resolve`](crate::Schema::resolve);
    /// reflection still terminates.
    ///
    /// # Steps
    ///
    /// 1. A type that is already recorded returns its reference.
    /// 2. A type whose `describe` is still running is a cycle: it is recorded,
    ///    and the inner occurrence returns a reference without recursing.
    /// 3. Otherwise `describe` runs, and reflects the field types through the
    ///    graph.
    /// 4. The definition is stored after the definitions its fields reached.
    ///
    /// # Examples
    ///
    /// A manual implementation of [`WitType`](crate::WitType) for a record:
    ///
    /// ```
    /// use wit_reflect::{Field, Type, TypeDef, TypeGraph, WitType};
    ///
    /// struct Point {
    ///     x: f64,
    ///     y: f64,
    /// }
    ///
    /// impl WitType for Point {
    ///     fn wit_type(graph: &mut TypeGraph) -> Type {
    ///         graph.define::<Self>(|graph| {
    ///             TypeDef::record(
    ///                 "point",
    ///                 vec![
    ///                     Field::new("x", f64::wit_type(graph)),
    ///                     Field::new("y", f64::wit_type(graph)),
    ///                 ],
    ///             )
    ///         })
    ///     }
    /// }
    ///
    /// let mut graph = TypeGraph::default();
    /// let first = Point::wit_type(&mut graph);
    /// // A second reflection returns the recorded definition's reference.
    /// assert_eq!(Point::wit_type(&mut graph), first);
    /// ```
    pub fn define<T: ?Sized + 'static>(
        &mut self,
        describe: impl FnOnce(&mut Self) -> TypeDef,
    ) -> Type {
        let key = TypeKey::of::<T>();

        // 1. Already recorded.
        if let Some(position) = self.positions.get(&key) {
            let (_, definition) = &self.definitions[*position];
            return reference_to(key, definition);
        }
        // 2. Reached from inside its own definition.
        let enclosing_position = self
            .in_progress
            .iter()
            .position(|in_progress| *in_progress == key);
        if let Some(enclosing_position) = enclosing_position {
            // Only a definition with members can contain itself, and those
            // are referred to by name.
            let cycle = self.cycle_from(enclosing_position, key);
            self.cycles.push(cycle);
            return Type::Named(key);
        }

        // 3. Described, with its field types reflected through the graph.
        self.in_progress.push(key);
        let definition = describe(self);
        self.in_progress.pop();

        // 4. Stored after everything it reached.
        let reference = reference_to(key, &definition);
        let position = self.definitions.len();
        self.definitions.push((key, definition));
        self.positions.insert(key, position);
        reference
    }

    /// Returns the Rust type names from the enclosing definition back to
    /// itself.
    fn cycle_from(&self, enclosing_position: usize, repeated: TypeKey) -> Vec<&'static str> {
        let mut cycle: Vec<&'static str> = self.in_progress[enclosing_position..]
            .iter()
            .map(TypeKey::rust_name)
            .collect();
        cycle.push(repeated.rust_name());
        cycle
    }

    /// Returns all definitions in completion order.
    pub(crate) fn definitions(&self) -> &[(TypeKey, TypeDef)] {
        &self.definitions
    }

    /// Returns the definition a [`Type::Named`] reference points to.
    ///
    /// # Panics
    ///
    /// Panics if `key` was created by another graph.
    pub(crate) fn definition(&self, key: TypeKey) -> &TypeDef {
        let position = *self
            .positions
            .get(&key)
            .expect("keys are created only by `define`, which records their definition");
        let (_, definition) = &self.definitions[position];
        definition
    }

    /// Returns the reference to the definition of `key`, as
    /// [`TypeGraph::define`] returns it.
    #[cfg(all(feature = "tasks", not(target_family = "wasm")))]
    pub(crate) fn reference(&self, key: TypeKey) -> Type {
        let definition = self.definition(key);
        reference_to(key, definition)
    }

    /// Returns every cycle found, as Rust type names from the outer occurrence
    /// back to itself.
    pub(crate) fn cycles(&self) -> &[Vec<&'static str>] {
        &self.cycles
    }
}
