//! The imports and exports of worlds.

use std::collections::HashSet;

use crate::error::SchemaError;
use crate::identifier::Escaped;
use crate::schema::{InterfaceDeclaration, WorldDeclaration};

use super::check::{check_interface_path, check_name};
use super::model::{ResolvedWorldItem, World};

/// Resolves and checks each world item; worlds refer to interfaces by name or
/// path.
pub(super) fn resolve_worlds(
    worlds: &[WorldDeclaration],
    declarations: &[InterfaceDeclaration],
    errors: &mut Vec<SchemaError>,
) -> Vec<World> {
    let mut resolved_worlds = Vec::with_capacity(worlds.len());
    for world in worlds {
        let mut seen_items = HashSet::new();
        let mut items = Vec::with_capacity(world.items.len());
        for item in &world.items {
            // The interface of this package that the item names, if any.
            let interface = declarations
                .iter()
                .position(|declaration| declaration.name == item.target);
            // An external interface is named by a path, which contains `:`.
            let target = if item.target.contains(':') {
                check_interface_path(&item.target, errors);
                item.target.clone()
            } else {
                if interface.is_none() {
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
