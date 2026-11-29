//! Resolved names: type expressions, interface namespaces and definitions.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use crate::error::SchemaError;
use crate::function::Function;
use crate::graph::TypeGraph;
use crate::identifier::Escaped;
use crate::schema::{DeclaredMethod, ExternalInterfaceDeclaration, InterfaceDeclaration};
use crate::types::{Case, Field, Payload, Type, TypeDef, TypeDefKind, TypeKey};

use super::check::check_name;
use super::model::{
    Body, Definition, FunctionKind, Interface, ResolvedCase, ResolvedField, ResolvedFunction,
    ResolvedParam, Use,
};
use super::placement::{Location, Placement};

/// Resolved type names, available once placement has succeeded.
pub(super) struct Names<'schema> {
    pub(super) graph: &'schema TypeGraph,
    pub(super) placement: Placement<'schema>,
}

impl<'schema> Names<'schema> {
    /// Returns the declared name, or the default from the type's own
    /// definition.
    pub(super) fn name_of(&self, key: TypeKey) -> &'schema str {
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
    pub(super) fn type_names(&self) -> HashMap<TypeKey, String> {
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
            Type::List(element) => {
                let element_type = self.nested(element);
                write!(formatter, "list<{element_type}>")
            }
            Type::Option(value) => {
                let value_type = self.nested(value);
                write!(formatter, "option<{value_type}>")
            }
            Type::Result { ok, err } => {
                let has_ok = !ok.is_unit();
                let has_err = !err.is_unit();
                if has_ok && has_err {
                    let ok_type = self.nested(ok);
                    let err_type = self.nested(err);
                    write!(formatter, "result<{ok_type}, {err_type}>")
                } else if has_ok {
                    let ok_type = self.nested(ok);
                    write!(formatter, "result<{ok_type}>")
                } else if has_err {
                    let err_type = self.nested(err);
                    write!(formatter, "result<_, {err_type}>")
                } else {
                    formatter.write_str("result")
                }
            }
            Type::Tuple(elements) => {
                formatter.write_str("tuple<")?;
                let numbered_elements = elements.iter().enumerate();
                for (position, element) in numbered_elements {
                    if position > 0 {
                        formatter.write_str(", ")?;
                    }
                    let element_type = self.nested(element);
                    write!(formatter, "{element_type}")?;
                }
                formatter.write_str(">")
            }
            Type::Named(key) => {
                let name = self.name(*key);
                write!(formatter, "{name}")
            }
            Type::Own(key) => {
                let name = self.name(*key);
                write!(formatter, "own<{name}>")
            }
            Type::Borrow(key) => {
                let name = self.name(*key);
                write!(formatter, "borrow<{name}>")
            }
        }
    }
}

/// One interface while its definitions, imports and functions are collected.
///
/// They all claim names in the same namespace, so one owner gathers them.
pub(super) struct InterfaceScope<'run, 'schema> {
    pub(super) names: &'run Names<'schema>,
    pub(super) namespace: Namespace,
    pub(super) definitions: Vec<Definition>,
    pub(super) errors: &'run mut Vec<SchemaError>,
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
    pub(super) fn resolve(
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
            let origin = format!("the function `{}`", function.name);
            self.namespace.claim(function.name, origin);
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
        let origin = format!("`{}`", key.rust_name());
        self.namespace.claim(name, origin);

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
        let origin = format!("the cases of `{}`", key.rust_name());
        self.namespace.claim(&cases_name, origin);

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
                let origin = format!("the payload of `{case_owner}`");
                self.namespace.claim(&payload_name, origin);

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
pub(super) struct Namespace {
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
