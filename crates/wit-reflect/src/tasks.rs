//! Generate a component crate's contract files, or check that they are
//! current.
//!
//! With the contract declared by marks on the items (see
//! [`registry`](crate::registry)), a generator program is one call:
//!
//! ```text
//! // Link the crate whose items are marked; nothing else of it is used here.
//! use owner_crate as _;
//!
//! fn main() -> std::process::ExitCode {
//!     wit_reflect::tasks::run("crates/component/Cargo.toml")
//! }
//! ```
//!
//! The tasks read what no Rust item states from the component crate's
//! manifest:
//!
//! ```toml
//! [package.metadata.wit-reflect]
//! package = "example:session@0.1.0"
//! world = "session"
//! imports = ["example:sockets/connections@0.1.0"]
//! exports = [{ interface = "native", name = "native" }, "binary"]
//!
//! [[package.metadata.wit-reflect.function]]
//! interface = "native"
//! name = "create-session"
//! returns = "session"
//! path = "crate::create_session"
//! docs = "Create a session without a selection."
//! ```
//!
//! | Key | Meaning |
//! | --- | --- |
//! | `package` | The WIT package, `namespace:name@version`. Required. |
//! | `world` | The world's name. Required. |
//! | `imports` | Interfaces of other packages the world imports. |
//! | `exports` | Interfaces of this package the world exports. A table also gives the export its own name. |
//! | `wit`, `bindings`, `forwarding` | Output paths below the manifest's directory. They default to `wit/<world>.wit`, `src/bindings.rs` and `src/forwarding.rs`. |
//! | `function` | A function the component crate implements itself. |
//! | `representations` | Not read here: the crate's representation map, which the derive reads. |
//!
//! A `function` entry exists because the component crate cannot register
//! anything: it compiles only once its generated files exist. The entry gives
//! the function's interface, its WIT `name`, the `path` generated code calls
//! it by, optionally the WIT name of the type it `returns` and its `docs`.
//! It takes no parameters. If the Rust function's signature differs, the
//! component crate does not compile.
//!
//! The three generated files are meant to be committed. [`generate`] rewrites
//! them. [`check`] changes nothing and fails when one of them differs, so a
//! contract change is visible in review.
//!
//! The files are compared byte for byte, and their lines end with `\n` on
//! every platform. A checkout that converts line endings, as Git for Windows
//! does by default, makes every file differ. Keep them as generated with a
//! `.gitattributes` entry:
//!
//! ```text
//! wit/*.wit          text eol=lf
//! src/bindings.rs    text eol=lf
//! src/forwarding.rs  text eol=lf
//! ```

mod settings;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::error::SchemaErrors;
use crate::forwarding::GenerationErrors;
use crate::function::Function;
use crate::package_name::PackageName;
use crate::registry::NothingRegistered;
use crate::schema::Schema;
use crate::types::Type;

pub use settings::SettingsError;
use settings::{Export, FunctionSetting, Settings};

/// Why the contract files could not be generated or are not current.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TaskError {
    /// The manifest's contract settings cannot be used.
    #[error(transparent)]
    Settings(#[from] SettingsError),

    /// The program links no crate with marked items.
    #[error(transparent)]
    Registry(#[from] NothingRegistered),

    /// The declared contract is not valid.
    #[error(transparent)]
    Schema(#[from] SchemaErrors),

    /// The component's Rust files cannot be generated from the contract.
    #[error(transparent)]
    Generation(#[from] GenerationErrors),

    /// A generated file cannot be read or written.
    ///
    /// The message names the file; the filesystem's failure is the error's
    /// [`source`](std::error::Error::source).
    #[error("cannot {action} {}", .path.display())]
    File {
        /// What was being done to the file.
        action: FileAction,
        /// The generated file.
        path: PathBuf,
        /// The failure reported by the filesystem.
        source: io::Error,
    },

    /// Committed files differ from what the declarations generate.
    #[error(
        "generated contract files are stale: {}; review the change, then regenerate them",
        listed_paths(.paths)
    )]
    Stale {
        /// The files that differ or are missing.
        paths: Vec<PathBuf>,
    },
}

/// What was being done to a generated file when the filesystem failed.
///
/// Its `Display` form is the verb in [`TaskError::File`]'s message: `read` or
/// `write`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileAction {
    /// Reading the committed file, to compare it with the generated text.
    Read,
    /// Writing the generated text, or creating the directory that holds it.
    Write,
}

impl fmt::Display for FileAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = match self {
            Self::Read => "read",
            Self::Write => "write",
        };
        formatter.write_str(verb)
    }
}

/// Rewrites the contract files of the component crate whose manifest is at
/// `manifest`.
///
/// Returns the files whose contents changed. A file that is already current
/// is left untouched.
///
/// # Errors
///
/// Returns a [`TaskError`] if the settings or the declared contract are
/// invalid, if nothing is registered, or if a file cannot be read or written.
pub fn generate(manifest: impl AsRef<Path>) -> Result<Vec<PathBuf>, TaskError> {
    let mut written_paths = Vec::new();
    let files = generated_files(manifest.as_ref())?;
    for file in files {
        if file.is_current()? {
            continue;
        }
        if let Some(directory) = file.path.parent() {
            let created = fs::create_dir_all(directory);
            if let Err(source) = created {
                let error = file.error(FileAction::Write, source);
                return Err(error);
            }
        }
        let written = fs::write(&file.path, &file.contents);
        if let Err(source) = written {
            let error = file.error(FileAction::Write, source);
            return Err(error);
        }
        written_paths.push(file.path);
    }
    Ok(written_paths)
}

/// Checks that the contract files of the component crate whose manifest is at
/// `manifest` are what the declarations generate. Nothing is written.
///
/// A check never repairs: a stale file means a Rust declaration or a setting
/// changed, and that change belongs in review.
///
/// # Errors
///
/// Returns [`TaskError::Stale`] naming every file that differs or is missing,
/// or another [`TaskError`] under the conditions of [`generate`].
pub fn check(manifest: impl AsRef<Path>) -> Result<(), TaskError> {
    let mut stale_paths = Vec::new();
    let files = generated_files(manifest.as_ref())?;
    for file in files {
        if !file.is_current()? {
            stale_paths.push(file.path);
        }
    }
    if stale_paths.is_empty() {
        Ok(())
    } else {
        Err(TaskError::Stale { paths: stale_paths })
    }
}

/// Returns the message of `error`, followed by the message of each error that
/// caused it, separated by `: `.
///
/// An error states its own part and hands its cause to
/// [`source`](std::error::Error::source), so the complete line is assembled
/// where it is printed.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        message.push_str(": ");
        let cause_message = error.to_string();
        message.push_str(&cause_message);
        cause = error.source();
    }
    message
}

/// Runs [`generate`], or [`check`] if the program was started with `--check`,
/// and report the outcome on the standard streams.
///
/// This is the whole body of a generator program's `main`.
#[must_use]
pub fn run(manifest: impl AsRef<Path>) -> ExitCode {
    // `args_os`, because `args` panics on an argument that is not Unicode.
    let program_and_arguments = std::env::args_os();
    let arguments: Vec<_> = program_and_arguments.skip(1).collect();
    let outcome = match arguments.as_slice() {
        [] => {
            let generated = generate(manifest);
            match generated {
                Ok(written_paths) => {
                    for path in &written_paths {
                        println!("wrote {}", path.display());
                    }
                    if written_paths.is_empty() {
                        println!("generated contract files are current");
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
        [flag] if flag == "--check" => {
            let checked = check(manifest);
            if checked.is_ok() {
                println!("generated contract files are current");
            }
            checked
        }
        _ => {
            eprintln!("usage: [--check]");
            return ExitCode::from(2);
        }
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let report = with_causes(&error);
            eprintln!("{report}");
            ExitCode::FAILURE
        }
    }
}

/// Returns `paths` separated by `, `, as a message names them.
fn listed_paths(paths: &[PathBuf]) -> String {
    let mut names = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path.display().to_string();
        names.push(name);
    }
    names.join(", ")
}

/// One generated file: where it belongs and what it must contain.
struct GeneratedFile {
    path: PathBuf,
    contents: String,
}

impl GeneratedFile {
    /// Returns whether the file on disk already holds the generated contents. A
    /// missing file is not current.
    ///
    /// The file is compared as bytes. One that is not valid UTF-8 is therefore
    /// not current, instead of unreadable, and [`generate`] replaces it.
    fn is_current(&self) -> Result<bool, TaskError> {
        let read_result = fs::read(&self.path);
        match read_result {
            Ok(committed_contents) => Ok(committed_contents == self.contents.as_bytes()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => {
                let error = self.error(FileAction::Read, source);
                Err(error)
            }
        }
    }

    /// Returns the error for a failed `action` on this file.
    fn error(&self, action: FileAction, source: io::Error) -> TaskError {
        TaskError::File {
            action,
            path: self.path.clone(),
            source,
        }
    }
}

/// Returns the generated files: the WIT package, the bindings file and the
/// forwarding file, in that order.
///
/// # Steps
///
/// 1. Read the settings from the manifest.
/// 2. Declare the contract: the registered items, the stated functions and the
///    world.
/// 3. Resolve it, and render the three files from the one resolved package.
fn generated_files(manifest: &Path) -> Result<Vec<GeneratedFile>, TaskError> {
    // 1. The settings, taken apart so that each part is moved to where it is
    //    used.
    let settings = Settings::read(manifest)?;
    let Settings {
        package,
        world,
        imports,
        exports,
        functions,
        wit,
        bindings,
        forwarding,
    } = settings;
    // 2. The contract.
    let mut schema = registered_schema(package, functions, manifest)?;
    declare_world(&mut schema, &world, &imports, &exports);

    // 3. The files.
    let resolved = schema.resolve()?;
    let wit_text = resolved.to_string();
    let bindings_text = resolved.bindings(&world)?;
    let forwarding_text = resolved.forwarding(&world)?;
    Ok(vec![
        GeneratedFile {
            path: wit,
            contents: wit_text,
        },
        GeneratedFile {
            path: bindings,
            contents: bindings_text,
        },
        GeneratedFile {
            path: forwarding,
            contents: forwarding_text,
        },
    ])
}

/// Returns the schema of the registered declarations, completed with the
/// functions the settings state.
fn registered_schema(
    package: PackageName,
    functions: Vec<FunctionSetting>,
    manifest: &Path,
) -> Result<Schema, TaskError> {
    let mut schema = Schema::from_registry(package)?;

    let mut problems = Vec::new();
    for function in functions {
        let result_type = result_type(&function, &schema);
        match result_type {
            Ok(result_type) => declare_stated_function(&mut schema, function, result_type),
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Err(TaskError::Settings(SettingsError::Invalid {
            manifest: manifest.to_owned(),
            problems,
        }));
    }
    Ok(schema)
}

/// Returns the type a `function` entry `returns`, or what is wrong with the
/// entry.
fn result_type(function: &FunctionSetting, schema: &Schema) -> Result<Type, String> {
    let Some(type_name) = &function.returns else {
        // The unit type: the function returns nothing.
        return Ok(Type::Tuple(Vec::new()));
    };
    let named_types = schema.types_named(type_name);
    let type_count = named_types.len();
    let mut remaining_types = named_types.into_iter();
    let first_type = remaining_types.next();
    let Some(first_type) = first_type else {
        return Err(format!(
            "function `{}` returns `{type_name}`, but no registered type has that name",
            function.name
        ));
    };
    if type_count != 1 {
        return Err(format!(
            "function `{}` returns `{type_name}`, which names more than one registered type",
            function.name
        ));
    }
    Ok(first_type)
}

/// Exports the function a `function` entry states, with the result
/// `result_type`.
///
/// The model holds names and paths as `&'static str`, because every other one
/// is a literal of the declaring crate. Settings are read once by a generator
/// program, so the entry's strings are leaked, without a copy.
fn declare_stated_function(schema: &mut Schema, function: FunctionSetting, result_type: Type) {
    let FunctionSetting {
        interface,
        name,
        path,
        docs,
        ..
    } = function;
    let name: &'static str = String::leak(name);
    let mut signature = Function::new(name, Vec::new(), result_type);
    if let Some(docs) = docs {
        let docs: &'static str = String::leak(docs);
        signature = signature.with_docs(docs);
    }
    let rust_path: &'static str = String::leak(path);
    schema.declare_function(&interface, signature, rust_path);
}

/// Adds the world the settings describe, with its imports and exports.
fn declare_world(schema: &mut Schema, world_name: &str, imports: &[String], exports: &[Export]) {
    let mut world = schema.world(world_name);
    for import in imports {
        world.import(import);
    }
    for export in exports {
        match &export.name {
            Some(name) => world.export_as(name, &export.interface),
            None => world.export(&export.interface),
        };
    }
}
