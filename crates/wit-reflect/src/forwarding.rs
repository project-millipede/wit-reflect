//! Rendering of the forwarding file.
//!
//! The forwarding file implements the traits that wit-bindgen generates for a
//! world's exported interfaces. Each implementation calls the Rust operation
//! the schema lists and assembles the binding value from its result.
//!
//! A trait implementation must spell out its signatures, so this module
//! reproduces wit-bindgen's naming of modules, traits, types, functions and
//! parameters. All of that knowledge lives here. It follows wit-bindgen 0.63;
//! a difference in another version is a compile error in the component crate.
//!
//! A type that crosses unchanged is named by its owner path, because the
//! bindings file maps its WIT type to the owner type itself.

use std::collections::HashMap;

use heck::{ToSnakeCase, ToUpperCamelCase};

use crate::error::error_list;
use crate::function::MethodKind;
use crate::resolve::{
    Body, Definition, FunctionKind, Interface, ResolvedFunction, ResolvedPackage, ResolvedParam,
    ResolvedWorldItem,
};
use crate::schema::Direction;
use crate::types::{Type, TypeKey};

const RESOURCE_CELL: &str = "::wit_reflect::component::ResourceCell";
const ASSEMBLE: &str = "::wit_reflect::lower::assemble";
const INDENT: &str = "    ";

/// Rust keywords that wit-bindgen escapes with a trailing underscore.
const RUST_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if", "impl", "in",
    "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// One reason the component's Rust files cannot be generated: the bindings
/// file or the forwarding file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum GenerationError {
    /// The schema declares no world of that name.
    #[error("the schema declares no world named `{world}`")]
    UnknownWorld {
        /// The requested world.
        world: String,
    },

    /// A parameter is a record, variant, enum or owned handle.
    ///
    /// Generated forwarding passes numbers, booleans, strings, lists, options
    /// and tuples of those, and borrowed resources.
    #[error("{function} takes `{parameter}`, whose type cannot be passed to Rust yet")]
    UnsupportedParameter {
        /// The function, described with its interface or resource.
        function: String,
        /// The parameter's WIT name.
        parameter: &'static str,
    },

    /// A resource handle is nested inside the result.
    ///
    /// A function may return a resource directly, but not inside a list,
    /// option, tuple or `result`.
    #[error("{function} returns a resource handle inside another type")]
    NestedHandle {
        /// The function, described with its interface or resource.
        function: String,
    },

    /// An operation's path would not resolve in the component crate.
    #[error(
        "{function} is declared as `{path}`; write a path that starts with a crate name or \
         `crate`, because the forwarding file is compiled in another crate"
    )]
    RelativePath {
        /// The function, described with its interface or resource.
        function: String,
        /// The path given to `operation!`.
        path: &'static str,
    },

    /// A resource exports no function, so its Rust type is not known.
    #[error("resource `{resource}` exports no function, so its Rust type cannot be named")]
    UnknownResourceType {
        /// The resource's WIT name.
        resource: String,
    },

    /// The functions of one resource belong to different Rust types.
    #[error("the functions of resource `{resource}` belong to different Rust types: {}", .types.join(", "))]
    MixedResourceTypes {
        /// The resource's WIT name.
        resource: String,
        /// The Rust types named by the function paths.
        types: Vec<String>,
    },
}

/// Every problem found while generating a component's Rust files. Never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationErrors {
    errors: Vec<GenerationError>,
}

impl GenerationErrors {
    /// Returns the single problem that the schema declares no world named
    /// `world`.
    pub(crate) fn unknown_world(world: &str) -> Self {
        let unknown_world = GenerationError::UnknownWorld {
            world: world.to_owned(),
        };
        Self {
            errors: vec![unknown_world],
        }
    }
}

error_list!(
    GenerationErrors,
    GenerationError,
    "the component's Rust files cannot be generated:"
);

impl ResolvedPackage {
    /// Renders the Rust source that implements the interfaces `world` exports.
    ///
    /// The component crate includes the result as a module next to the
    /// bindings that [`bindings`](Self::bindings) sets up:
    ///
    /// ```text
    /// include!("bindings.rs");
    /// generate_bindings! { path: "wit" }
    ///
    /// #[rustfmt::skip]
    /// mod forwarding;
    /// use forwarding::Component;
    ///
    /// export!(Component);
    /// ```
    ///
    /// The file defines `Component`, implements `Guest` and `Guest<Resource>`
    /// for every exported interface of this package that has functions, and
    /// registers each resource as a
    /// [`ResourceCell`](crate::component::ResourceCell) of its Rust type. It
    /// expects the bindings at the crate root and follows wit-bindgen 0.63.
    ///
    /// # Steps
    ///
    /// 1. Find the world.
    /// 2. Determine each resource's Rust type from the paths of its functions.
    /// 3. Write the header and the `Component` type.
    /// 4. Implement the traits of every exported interface of this package.
    /// 5. Return the text, or every problem found on the way.
    ///
    /// # Errors
    ///
    /// Returns every [`GenerationError`] found: an unknown world, a parameter
    /// or result that generated forwarding cannot pass, an operation path
    /// that is not absolute, and a resource whose Rust type cannot be
    /// determined.
    pub fn forwarding(&self, world: &str) -> Result<String, GenerationErrors> {
        // 1. The world.
        let Some(exported_world) = self.world(world) else {
            return Err(GenerationErrors::unknown_world(world));
        };

        // 2. The Rust type of each resource.
        let mut errors = Vec::new();
        let resource_types = resource_types(&self.interfaces, &mut errors);
        let mut renderer = Renderer {
            type_names: &self.type_names,
            owner_paths: self.owner_paths(),
            resource_types,
            errors,
            text: String::new(),
        };
        // 3. The header and `Component`.
        let header = self.generated_header(world);
        for header_line in header {
            renderer.line(0, &header_line);
        }
        renderer.blank();
        renderer.line(
            0,
            "/// Implements the exported interfaces by calling the Rust operations.",
        );
        renderer.line(0, "pub struct Component;");

        // 4. One implementation per exported interface of this package.
        for item in &exported_world.items {
            if item.direction != Direction::Export {
                continue;
            }
            // An external interface is implemented by its own package.
            let Some(position) = item.interface else {
                continue;
            };
            let interface = &self.interfaces[position];
            let module = self.binding_module(item, interface);
            renderer.interface(&module, interface);
        }

        // 5. The text, or every problem.
        GenerationErrors::into_result(renderer.errors)?;
        Ok(renderer.text)
    }

    /// Returns the module wit-bindgen generates for an exported interface.
    ///
    /// A named export is `exports::<label>`. Otherwise the module follows the
    /// interface's identity: `exports::<namespace>::<package>::<interface>`.
    fn binding_module(&self, item: &ResolvedWorldItem, interface: &Interface) -> String {
        match &item.label {
            Some(label) => {
                let label_module = rust_ident(label);
                format!("crate::exports::{label_module}")
            }
            None => {
                let namespace_module = rust_ident(self.name.namespace());
                let package_module = rust_ident(self.name.name());
                let interface_module = rust_ident(&interface.name);
                format!("crate::exports::{namespace_module}::{package_module}::{interface_module}")
            }
        }
    }
}

/// Returns the Rust type of every resource, taken from the paths of its
/// functions.
///
/// `owner::Session::inspect` names a function of `owner::Session`.
fn resource_types(
    interfaces: &[Interface],
    errors: &mut Vec<GenerationError>,
) -> HashMap<TypeKey, String> {
    let mut resource_types = HashMap::new();
    for interface in interfaces {
        for definition in &interface.definitions {
            let (Some(key), Body::Resource(functions)) = (definition.key, &definition.body) else {
                continue;
            };
            let mut owning_types: Vec<&str> = Vec::new();
            for function in functions {
                let Some((owning_type, _)) = function.rust_path.rsplit_once("::") else {
                    // Reported as a relative path where the function is rendered.
                    continue;
                };
                if !owning_types.contains(&owning_type) {
                    owning_types.push(owning_type);
                }
            }
            match owning_types.as_slice() {
                // Reported where the type is needed: an unused resource needs none.
                [] => {}
                [owning_type] => {
                    resource_types.insert(key, (*owning_type).to_owned());
                }
                _ => {
                    let mut types = Vec::with_capacity(owning_types.len());
                    for owning_type in owning_types {
                        types.push(owning_type.to_owned());
                    }
                    errors.push(GenerationError::MixedResourceTypes {
                        resource: definition.name.clone(),
                        types,
                    });
                }
            }
        }
    }
    resource_types
}

/// Converts a WIT name into the Rust function, parameter or module name
/// wit-bindgen uses.
///
/// # Examples
///
/// ```text
/// inspect-file -> inspect_file
/// type         -> type_
/// ```
fn rust_ident(name: &str) -> String {
    if RUST_KEYWORDS.contains(&name) {
        format!("{name}_")
    } else {
        name.to_snake_case()
    }
}

/// Converts a WIT name into the Rust type name wit-bindgen uses.
///
/// # Examples
///
/// ```text
/// file-range -> FileRange
/// guest      -> Guest_
/// ```
fn rust_type_name(name: &str) -> String {
    // `Guest` is the name of the trait wit-bindgen generates.
    if name == "guest" {
        "Guest_".to_owned()
    } else {
        name.to_upper_camel_case()
    }
}

/// The forwarding file while it is written, with the problems found so far.
struct Renderer<'package> {
    type_names: &'package HashMap<TypeKey, String>,
    /// The owner path of every type the bindings use unchanged.
    owner_paths: HashMap<TypeKey, &'static str>,
    resource_types: HashMap<TypeKey, String>,
    errors: Vec<GenerationError>,
    text: String,
}

impl<'package> Renderer<'package> {
    /// Appends `text` as one line, indented `depth` levels.
    fn line(&mut self, depth: usize, text: &str) {
        for _ in 0..depth {
            self.text.push_str(INDENT);
        }
        self.text.push_str(text);
        self.text.push('\n');
    }

    /// Appends an empty line.
    fn blank(&mut self) {
        self.text.push('\n');
    }

    /// Writes `impl Guest` for the interface and `impl Guest<Resource>` for
    /// each of its resources. An interface of types only needs no
    /// implementation.
    fn interface(&mut self, module: &str, interface: &Interface) {
        let mut resources: Vec<(&Definition, &[ResolvedFunction])> = Vec::new();
        for definition in &interface.definitions {
            if let Body::Resource(functions) = &definition.body {
                let resource = (definition, functions.as_slice());
                resources.push(resource);
            }
        }
        if resources.is_empty() && interface.functions.is_empty() {
            return;
        }

        self.blank();
        let guest_impl = format!("impl {module}::Guest for Component {{");
        self.line(0, &guest_impl);
        let mut needs_separator = false;
        for (resource, _) in &resources {
            let Some(cell) = self.resource_cell(resource) else {
                continue;
            };
            let type_name = rust_type_name(&resource.name);
            let associated_type = format!("type {type_name} = {cell};");
            self.line(1, &associated_type);
            needs_separator = true;
        }
        for function in &interface.functions {
            if needs_separator {
                self.blank();
            }
            let label = format!(
                "function `{}` of interface `{}`",
                function.name, interface.name
            );
            self.function(module, &label, function);
            needs_separator = true;
        }
        self.line(0, "}");

        for (resource, functions) in resources {
            let Some(cell) = self.resource_cell(resource) else {
                continue;
            };
            let type_name = rust_type_name(&resource.name);
            let resource_impl = format!("impl {module}::Guest{type_name} for {cell} {{");
            self.blank();
            self.line(0, &resource_impl);
            let numbered_functions = functions.iter().enumerate();
            for (position, function) in numbered_functions {
                if position > 0 {
                    self.blank();
                }
                let label = format!(
                    "function `{}` of resource `{}`",
                    function.name, resource.name
                );
                self.function(module, &label, function);
            }
            self.line(0, "}");
        }
    }

    /// Returns the cell type registered for a resource, or `None` after
    /// reporting that its Rust type is unknown.
    fn resource_cell(&mut self, resource: &Definition) -> Option<String> {
        let rust_type = match resource.key {
            Some(key) => self.resource_types.get(&key),
            None => None,
        };
        match rust_type {
            Some(rust_type) => Some(format!("{RESOURCE_CELL}<{rust_type}>")),
            None => {
                self.report_unknown_resource(&resource.name);
                None
            }
        }
    }

    /// Reports once per resource that its Rust type cannot be named.
    fn report_unknown_resource(&mut self, resource: &str) {
        // A resource with functions of several types was reported as such.
        let is_reported = self.errors.iter().any(|error| match error {
            GenerationError::UnknownResourceType { resource: reported }
            | GenerationError::MixedResourceTypes {
                resource: reported, ..
            } => reported == resource,
            _ => false,
        });
        if !is_reported {
            self.errors.push(GenerationError::UnknownResourceType {
                resource: resource.to_owned(),
            });
        }
    }

    /// Writes one trait function: its binding signature, the call and the
    /// result.
    ///
    /// # Steps
    ///
    /// 1. Check that the operation's path resolves from another crate.
    /// 2. Write the signature, in the binding's names and types.
    /// 3. Write the call to the Rust operation, after any statements its
    ///    arguments need.
    /// 4. Write the result, in the binding's representation.
    fn function(&mut self, module: &str, label: &str, function: &ResolvedFunction) {
        // 1. The path.
        let is_absolute = function.rust_path.contains("::")
            && !function.rust_path.starts_with("self::")
            && !function.rust_path.starts_with("super::");
        if !is_absolute {
            self.errors.push(GenerationError::RelativePath {
                function: label.to_owned(),
                path: function.rust_path,
            });
        }

        // 2. The signature, in the binding's names and types.
        let mut parameters = Vec::with_capacity(function.params.len() + 1);
        let mut arguments = Vec::with_capacity(function.params.len() + 1);
        match function.kind {
            FunctionKind::Resource(MethodKind::Borrowing { exclusive }) => {
                parameters.push("&self".to_owned());
                // The guard dereferences to the resource at the call.
                let receiver = if exclusive {
                    "&mut self.borrow_mut()"
                } else {
                    "&self.borrow()"
                };
                arguments.push(receiver.to_owned());
            }
            FunctionKind::Free
            | FunctionKind::Resource(MethodKind::Static | MethodKind::Constructor) => {}
        }
        let mut preparations = Vec::new();
        for param in &function.params {
            if !is_supported_parameter(&param.reflected) {
                self.errors.push(GenerationError::UnsupportedParameter {
                    function: label.to_owned(),
                    parameter: param.name,
                });
            }
            let name = rust_ident(param.name);
            let binding_type = self.binding_type(&param.reflected, module);
            let parameter = format!("{name}: {binding_type}");
            parameters.push(parameter);
            let argument = self.argument(param, &name, &mut preparations);
            arguments.push(argument);
        }
        let parameter_list = parameters.join(", ");

        let returns_handle = matches!(function.result_type, Type::Own(_));
        if !returns_handle && contains_handle(&function.result_type) {
            self.errors.push(GenerationError::NestedHandle {
                function: label.to_owned(),
            });
        }
        let name = rust_ident(function.name);
        let signature = match function.kind {
            // wit-bindgen names the constructor `new`; it returns the cell.
            FunctionKind::Resource(MethodKind::Constructor) => {
                format!("fn new({parameter_list}) -> Self {{")
            }
            _ if function.result_type.is_unit() => format!("fn {name}({parameter_list}) {{"),
            _ => {
                let result_type = self.binding_type(&function.result_type, module);
                format!("fn {name}({parameter_list}) -> {result_type} {{")
            }
        };
        self.line(1, &signature);

        // 3. The call to the Rust operation.
        for preparation in preparations {
            self.line(2, &preparation);
        }
        let argument_list = arguments.join(", ");
        let call = format!("{}({argument_list})", function.rust_path);

        // 4. The result, in the binding's representation.
        match (&function.kind, &function.result_type) {
            (FunctionKind::Resource(MethodKind::Constructor), _) => {
                let construction = format!("let constructed = {call};");
                let new_cell = format!("{RESOURCE_CELL}::new(constructed)");
                self.line(2, &construction);
                self.line(2, &new_cell);
            }
            (_, result_type) if result_type.is_unit() => {
                let statement = format!("{call};");
                self.line(2, &statement);
            }
            (_, Type::Own(key)) => {
                let handle = self.binding_type(&Type::Own(*key), module);
                let creation = format!("let created = {call};");
                let handle_of_cell = format!("{handle}::new({RESOURCE_CELL}::new(created))");
                self.line(2, &creation);
                self.line(2, &handle_of_cell);
            }
            (_, _) => {
                let returned_value = format!("let returned = {call};");
                let assembled_value = format!("{ASSEMBLE}(returned)");
                self.line(2, &returned_value);
                self.line(2, &assembled_value);
            }
        }
        self.line(1, "}");
    }

    /// Returns the expression passed for a parameter, with any statements it
    /// needs.
    fn argument(
        &mut self,
        param: &ResolvedParam,
        name: &str,
        preparations: &mut Vec<String>,
    ) -> String {
        if let Type::Borrow(key) = &param.reflected {
            // The binding passes a borrowed handle; the operation takes a
            // reference to the resource inside its cell.
            let cell = match self.resource_types.get(key) {
                Some(rust_type) => format!("{RESOURCE_CELL}<{rust_type}>"),
                None => {
                    let resource = self.type_name(*key);
                    self.report_unknown_resource(resource);
                    String::new()
                }
            };
            let cell_of_handle = format!("let {name} = {name}.get::<{cell}>();");
            let borrowed_resource = format!("let {name} = {name}.borrow();");
            preparations.push(cell_of_handle);
            preparations.push(borrowed_resource);
            return format!("&{name}");
        }
        if param.by_reference {
            format!("&{name}")
        } else {
            name.to_owned()
        }
    }

    /// Returns the resolved WIT name of `key`, or its Rust name if no
    /// interface of this package owns it.
    fn type_name(&self, key: TypeKey) -> &'package str {
        let resolved_name = self.type_names.get(&key);
        match resolved_name {
            Some(name) => name,
            // Not owned by any interface of this package.
            None => key.rust_name(),
        }
    }

    /// Returns the Rust type wit-bindgen uses for `ty` inside `module`.
    ///
    /// Every named type an interface refers to is nameable in the interface's
    /// own module, either defined there or aliased by its `use`.
    ///
    /// # Examples
    ///
    /// ```text
    /// list<string>        -> ::std::vec::Vec<::std::string::String>
    /// borrow<session>     -> <module>::SessionBorrow<'_>
    /// an unchanged type   -> its owner path, such as owner::Progress
    /// ```
    fn binding_type(&self, ty: &Type, module: &str) -> String {
        match ty {
            Type::Bool => "bool".to_owned(),
            Type::U8 => "u8".to_owned(),
            Type::U16 => "u16".to_owned(),
            Type::U32 => "u32".to_owned(),
            Type::U64 => "u64".to_owned(),
            Type::S8 => "i8".to_owned(),
            Type::S16 => "i16".to_owned(),
            Type::S32 => "i32".to_owned(),
            Type::S64 => "i64".to_owned(),
            Type::F32 => "f32".to_owned(),
            Type::F64 => "f64".to_owned(),
            Type::Char => "char".to_owned(),
            Type::String => "::std::string::String".to_owned(),
            Type::List(element) => {
                let element_type = self.binding_type(element, module);
                format!("::std::vec::Vec<{element_type}>")
            }
            Type::Option(value) => {
                let value_type = self.binding_type(value, module);
                format!("::core::option::Option<{value_type}>")
            }
            Type::Result { ok, err } => {
                let ok_type = self.binding_type(ok, module);
                let err_type = self.binding_type(err, module);
                format!("::core::result::Result<{ok_type}, {err_type}>")
            }
            Type::Tuple(elements) => {
                let mut element_types = Vec::with_capacity(elements.len());
                for element in elements {
                    let element_type = self.binding_type(element, module);
                    element_types.push(element_type);
                }
                match element_types.as_slice() {
                    [only_type] => format!("({only_type},)"),
                    _ => {
                        let type_list = element_types.join(", ");
                        format!("({type_list})")
                    }
                }
            }
            // The bindings use an unchanged type itself, under its own path.
            Type::Named(key) => {
                let owner_path = self.owner_paths.get(key);
                match owner_path {
                    Some(owner_path) => (*owner_path).to_owned(),
                    None => self.module_type(*key, module),
                }
            }
            Type::Own(key) => self.module_type(*key, module),
            Type::Borrow(key) => {
                let module_type = self.module_type(*key, module);
                format!("{module_type}Borrow<'_>")
            }
        }
    }

    /// Returns the Rust type wit-bindgen defines for the named type `key`
    /// inside `module`.
    fn module_type(&self, key: TypeKey, module: &str) -> String {
        let wit_name = self.type_name(key);
        let rust_name = rust_type_name(wit_name);
        format!("{module}::{rust_name}")
    }
}

/// Returns whether generated forwarding can pass a parameter of this type.
fn is_supported_parameter(ty: &Type) -> bool {
    match ty {
        // A borrowed resource is supported as the parameter itself.
        Type::Borrow(_) => true,
        other => is_plain_value(other),
    }
}

/// Returns whether `ty` is a plain value: a number, a boolean, text, or a list,
/// option or tuple of those, whose binding type is also the type the Rust
/// operation takes.
fn is_plain_value(ty: &Type) -> bool {
    match ty {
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
        | Type::String => true,
        Type::List(inner) | Type::Option(inner) => is_plain_value(inner),
        Type::Tuple(elements) => elements.iter().all(is_plain_value),
        Type::Result { .. } | Type::Named(_) | Type::Own(_) | Type::Borrow(_) => false,
    }
}

/// Returns whether `ty` contains a resource handle at any depth.
fn contains_handle(ty: &Type) -> bool {
    match ty {
        Type::Own(_) | Type::Borrow(_) => true,
        Type::List(inner) | Type::Option(inner) => contains_handle(inner),
        Type::Result { ok, err } => contains_handle(ok) || contains_handle(err),
        Type::Tuple(elements) => elements.iter().any(contains_handle),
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
        | Type::Named(_) => false,
    }
}
