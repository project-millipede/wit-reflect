//! Rendering of the bindings file.
//!
//! The bindings file holds the part of a component's `wit_bindgen::generate!`
//! call that follows from the schema: the world, the derive that lets
//! forwarding assemble binding values, and one `with` entry per type that
//! crosses unchanged. The component crate adds only what describes its own
//! layout, such as the WIT directory.
//!
//! A `with` entry makes the bindings use the owner type itself instead of
//! defining a type of their own. wit-bindgen rejects an entry for a type its
//! world does not contain, so entries are limited to the interfaces the world
//! reaches.

use std::collections::BTreeSet;

use crate::forwarding::GenerationErrors;
use crate::resolve::{ResolvedPackage, World};

const INDENT: &str = "    ";

impl ResolvedPackage {
    /// Renders the Rust source that sets up the bindings of `world`.
    ///
    /// The file defines the macro `generate_bindings!`. It expands to
    /// `wit_bindgen::generate!` with everything the schema determines:
    ///
    /// - the world;
    /// - [`FromParts`](crate::lower::FromParts) on the generated types, so
    ///   forwarding can assemble them;
    /// - a `with` entry for every type that crosses unchanged, which makes the
    ///   bindings use the owner type itself.
    ///
    /// The component crate includes the file and passes the remaining options:
    ///
    /// ```text
    /// include!("bindings.rs");
    /// generate_bindings! { path: "wit" }
    /// ```
    ///
    /// A type crosses unchanged when its derive found nothing that changes
    /// its shape, it is `Clone` and `Debug`, and every type inside it crosses
    /// unchanged too. Its entry names it at its owner crate's root unless the
    /// type declares `#[wit(path = …)]`; a path that does not resolve is a
    /// compile error in the component crate. `#[wit(convert)]` on a type
    /// keeps it converted.
    ///
    /// The file follows wit-bindgen 0.63.
    ///
    /// # Steps
    ///
    /// 1. Find the world.
    /// 2. Collect a `with` entry for every type that crosses unchanged, from
    ///    the interfaces the world reaches.
    /// 3. Write the header comment, which explains the entries when there are
    ///    any.
    /// 4. Write the macro around `wit_bindgen::generate!`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationError::UnknownWorld`](crate::GenerationError::UnknownWorld)
    /// if the schema declares no world of that name.
    pub fn bindings(&self, world: &str) -> Result<String, GenerationErrors> {
        // 1. The world.
        let Some(declared_world) = self.world(world) else {
            return Err(GenerationErrors::unknown_world(world));
        };

        // 2. The `with` entries.
        let mut mappings = Vec::new();
        let reached_positions = self.reached_interfaces(declared_world);
        for position in reached_positions {
            let interface = &self.interfaces[position];
            let interface_id = self.name.item_id(&interface.name);
            for definition in &interface.definitions {
                if let Some(owner_path) = definition.owner_path {
                    let type_name = &definition.name;
                    let mapping = format!("\"{interface_id}/{type_name}\": {owner_path},");
                    mappings.push(mapping);
                }
            }
        }

        // 3. The header.
        let header = self.generated_header(world);
        let mut lines = Vec::from(header);
        lines.push("//".to_owned());
        lines.push(
            "// `generate_bindings!` is `wit_bindgen::generate!` with everything the schema"
                .to_owned(),
        );
        lines.push(
            "// determines filled in. Pass it the remaining options, such as `path`.".to_owned(),
        );
        if !mappings.is_empty() {
            let with_explanation = [
                "//",
                "// Each `with` entry names an owner type that crosses the boundary unchanged:",
                "// the bindings use that type instead of defining their own. Its path is the",
                "// owner crate's root unless the type declares `#[wit(path = …)]`. To have a",
                "// type converted instead, mark it `#[wit(convert)]`.",
            ];
            for line in with_explanation {
                lines.push(line.to_owned());
            }
        }
        // 4. The macro.
        let call_depth = INDENT.repeat(2);
        let option_depth = INDENT.repeat(3);
        let world_id = self.name.item_id(world);
        let macro_arm = format!("{INDENT}($($options:tt)*) => {{");
        let generate_call = format!("{call_depth}::wit_bindgen::generate!({{");
        let world_option = format!("{option_depth}world: \"{world_id}\",");
        let derives_option =
            format!("{option_depth}additional_derives: [::wit_reflect::FromParts],");
        lines.push(String::new());
        lines.push("macro_rules! generate_bindings {".to_owned());
        lines.push(macro_arm);
        lines.push(generate_call);
        lines.push(world_option);
        lines.push(derives_option);
        if !mappings.is_empty() {
            let with_open = format!("{option_depth}with: {{");
            let with_close = format!("{option_depth}}},");
            let mapping_depth = INDENT.repeat(4);
            lines.push(with_open);
            for mapping in mappings {
                let mapping_line = format!("{mapping_depth}{mapping}");
                lines.push(mapping_line);
            }
            lines.push(with_close);
        }
        // The caller's options come last, so they may end with or without a comma.
        let caller_options = format!("{option_depth}$($options)*");
        let generate_close = format!("{call_depth}}});");
        let arm_close = format!("{INDENT}}};");
        lines.push(caller_options);
        lines.push(generate_close);
        lines.push(arm_close);
        lines.push("}".to_owned());

        let mut text = lines.join("\n");
        text.push('\n');
        Ok(text)
    }

    /// Returns the positions of this package's interfaces that `world`
    /// contains: those it imports or exports, and those they `use` types from,
    /// in declaration order.
    fn reached_interfaces(&self, world: &World) -> BTreeSet<usize> {
        let mut pending: Vec<usize> = Vec::new();
        for item in &world.items {
            if let Some(position) = item.interface {
                pending.push(position);
            }
        }
        let mut reached = BTreeSet::new();
        while let Some(position) = pending.pop() {
            if !reached.insert(position) {
                continue;
            }
            for used in &self.interfaces[position].uses {
                // An interface of another package has no position here.
                if let Some(used_position) = used.interface {
                    pending.push(used_position);
                }
            }
        }
        reached
    }
}
