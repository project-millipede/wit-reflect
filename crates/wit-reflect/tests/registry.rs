//! A contract declared by marks on the items instead of a schema program.
//!
//! Every registering mark in this file is part of one contract: all of them
//! are linked into this test program, and `Schema::from_registry` applies
//! them together.

#![expect(dead_code, reason = "fixture items are reflected, never called")]

// Registered functions are named from the crate root, as a component crate
// names them. The same paths have to resolve in this file.
extern crate self as registry;

use std::error::Error;

use wit_reflect::{
    Function, Operation, Param, Schema, SchemaError, Type, TypeGraph, WitResource, WitType, export,
    exports, named, operation,
};

// No mark states the interface of `Session`. It belongs to `native`, whose
// function `create_session` returns it.
#[exports]
impl Session {
    /// Inspect the selected resource.
    #[export]
    fn inspect(&mut self, resource: &str) -> ReportOutcome {
        self.selection = Some(resource.to_owned());
        Outcome { steps: Vec::new() }
    }

    // Marked the way a crate that gates its marks behind a feature writes it.
    #[cfg_attr(all(), export)]
    fn reset(&mut self) {
        self.selection = None;
    }

    // The mark's condition never holds, so nothing is exported.
    #[cfg_attr(any(), export)]
    fn selection(&self) -> Option<String> {
        self.selection.clone()
    }

    // Not marked.
    fn is_idle(&self) -> bool {
        self.selection.is_none()
    }
}

#[derive(WitResource)]
struct Session {
    selection: Option<String>,
}

#[derive(WitType)]
#[wit(interface = "binary")]
struct Report {
    byte_length: u64,
}

#[derive(WitType)]
struct Outcome<Step> {
    steps: Vec<Step>,
}

// The name is registered after the operation that uses the type.
#[named]
type ReportOutcome = Outcome<Report>;

/// Create a session without a selection.
#[export(interface = "native")]
fn create_session() -> Session {
    Session { selection: None }
}

// A function only a component can implement: the component implements the
// trait for the `Component` type of its generated forwarding.
#[exports(interface = "native", restore_session)]
trait SessionSource {
    /// Restore the session stored under `name`.
    fn restore_session(name: &str) -> Session;

    // Not listed.
    fn forget_session(name: &str);
}

/// What the mark on `SessionSource` reflects, written out by hand.
fn restore_session_signature(graph: &mut TypeGraph) -> Function {
    let text_type = <str as WitType>::wit_type(graph);
    let name_type = Type::borrowed(text_type);
    let name_param = Param::by_reference("name", name_type);
    let params = vec![name_param];
    let session_type = <Session as WitType>::wit_type(graph);
    Function::new("restore-session", params, session_type)
        .with_docs("Restore the session stored under `name`.")
}

// Neither is part of the registered contract: they carry no registering mark.
#[derive(WitResource)]
struct Orphan {
    is_open: bool,
}

impl Orphan {
    #[export]
    fn close(&mut self) {
        self.is_open = false;
    }
}

/// The registry is how a contract is declared without a schema program. It
/// must yield exactly the package the same declarations give when a schema
/// lists them: an operation it dropped would silently leave the contract.
/// That includes a resource placed by the function that returns it, and a
/// trait's function with the path through which the forwarding calls it.
#[test]
fn marked_items_declare_the_package_a_schema_program_would() -> Result<(), Box<dyn Error>> {
    let listed_package = "example:session@0.1.0".parse()?;
    let mut listed = Schema::new(listed_package);
    listed.interface("binary").define::<Report>();
    listed
        .interface("native")
        .resource::<Session>()
        .method(operation!(registry::Session::inspect))
        .method(operation!(registry::Session::reset));
    let restore_session = Operation::new(
        restore_session_signature,
        "<Component as registry::SessionSource>::restore_session",
    );
    listed
        .interface("native")
        .define_as::<ReportOutcome>("report-outcome")
        .function(operation!(registry::create_session))
        .function(restore_session);

    let registered_package = "example:session@0.1.0".parse()?;
    let registered = Schema::from_registry(registered_package)?;

    let registered_contract = registered.resolve()?;
    let listed_contract = listed.resolve()?;
    assert_eq!(registered_contract, listed_contract);
    Ok(())
}

/// Declarations that arrive apart from their interface must not disappear
/// when they cannot be attached: a resource function without a declared
/// resource, and one type under two names.
#[test]
fn declarations_that_fit_nowhere_are_reported() -> Result<(), Box<dyn Error>> {
    let package = "example:session@0.1.0".parse()?;
    let mut schema = Schema::new(package);
    schema.interface("binary").define::<Report>();
    schema.resource_method(operation!(Orphan::close));
    schema
        .name_instantiation::<Report>("report")
        .name_instantiation::<Report>("summary");

    let errors: Vec<SchemaError> = schema
        .resolve()
        .expect_err("the declarations are invalid")
        .into_iter()
        .collect();

    let expected_errors = [
        SchemaError::UndeclaredResource {
            resource: "registry::Orphan",
        },
        SchemaError::ConflictingNames {
            rust_type: "registry::Report",
            names: vec!["`report`".to_owned(), "`summary`".to_owned()],
        },
    ];
    assert_eq!(errors, expected_errors);
    Ok(())
}
