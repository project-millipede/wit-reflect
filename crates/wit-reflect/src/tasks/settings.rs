//! The contract settings in a component crate's `Cargo.toml`.
//!
//! They hold what no Rust item of a linked crate can state: the package and
//! world, the interfaces the world imports and exports, and functions the
//! component crate implements itself. Every problem in the table is reported
//! together.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

use crate::error::Bullets;
use crate::package_name::PackageName;

/// Why the contract settings of a manifest cannot be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsError {
    /// The manifest cannot be read.
    ///
    /// The message names the manifest; the filesystem's failure is the
    /// error's [`source`](std::error::Error::source).
    #[error("cannot read {}", .manifest.display())]
    Read {
        /// The manifest's path.
        manifest: PathBuf,
        /// The failure reported by the filesystem.
        source: io::Error,
    },

    /// The manifest is not valid TOML.
    #[error("{} is not valid TOML: {message}", .manifest.display())]
    Syntax {
        /// The manifest's path.
        manifest: PathBuf,
        /// The parser's report, as text. The parser's error type stays out of
        /// this crate's public API.
        message: String,
    },

    /// The manifest has no `[package.metadata.wit-reflect]` table.
    #[error("{} has no `[package.metadata.wit-reflect]` table", .manifest.display())]
    Missing {
        /// The manifest's path.
        manifest: PathBuf,
    },

    /// The settings name something the contract cannot use.
    #[error(
        "the contract settings in {} are invalid:{}",
        .manifest.display(),
        Bullets(.problems)
    )]
    Invalid {
        /// The manifest's path.
        manifest: PathBuf,
        /// Every problem found, one sentence each.
        problems: Vec<String>,
    },
}

/// The `[package.metadata.wit-reflect]` table of one manifest.
#[derive(Debug)]
pub(super) struct Settings {
    pub(super) package: PackageName,
    pub(super) world: String,
    /// Interfaces of other packages, as `namespace:package/interface@version`.
    pub(super) imports: Vec<String>,
    pub(super) exports: Vec<Export>,
    pub(super) functions: Vec<FunctionSetting>,
    pub(super) wit: PathBuf,
    pub(super) bindings: PathBuf,
    pub(super) forwarding: PathBuf,
}

/// One exported interface of the world.
#[derive(Debug)]
pub(super) struct Export {
    pub(super) interface: String,
    /// The name the world gives the export, when it is not the interface's.
    pub(super) name: Option<String>,
}

/// A function the component crate implements itself.
///
/// Its crate compiles only once the contract's files exist, so the function
/// cannot register itself.
#[derive(Debug)]
pub(super) struct FunctionSetting {
    pub(super) interface: String,
    pub(super) name: String,
    /// The WIT name of the type it returns. `None` if it returns nothing.
    pub(super) returns: Option<String>,
    /// The path generated forwarding code calls it by.
    pub(super) path: String,
    pub(super) docs: Option<String>,
}

impl Settings {
    /// Reads the settings of the manifest at `manifest`.
    ///
    /// Output paths are resolved against the manifest's directory.
    pub(super) fn read(manifest: &Path) -> Result<Self, SettingsError> {
        let read_result = fs::read_to_string(manifest);
        let manifest_text = match read_result {
            Ok(manifest_text) => manifest_text,
            Err(source) => {
                return Err(SettingsError::Read {
                    manifest: manifest.to_owned(),
                    source,
                });
            }
        };
        let parse_result = manifest_text.parse::<Table>();
        let manifest_table = match parse_result {
            Ok(manifest_table) => manifest_table,
            Err(error) => {
                let message = error.to_string();
                return Err(SettingsError::Syntax {
                    manifest: manifest.to_owned(),
                    message,
                });
            }
        };
        let settings_table = take_settings_table(manifest_table);
        let Some(settings_table) = settings_table else {
            return Err(SettingsError::Missing {
                manifest: manifest.to_owned(),
            });
        };

        let parent = manifest.parent();
        let no_directory = Path::new("");
        let directory = parent.unwrap_or(no_directory);
        let parse_result = Self::parse(settings_table, directory);
        match parse_result {
            Ok(settings) => Ok(settings),
            Err(problems) => Err(SettingsError::Invalid {
                manifest: manifest.to_owned(),
                problems,
            }),
        }
    }

    /// Parses the settings table; output paths are resolved against
    /// `directory`.
    ///
    /// # Steps
    ///
    /// 1. Read the top-level keys. A wrong or missing key is a problem, and an
    ///    unknown key is one too. So is an output path that leaves `directory`.
    /// 2. Parse the `exports` and `function` entries.
    /// 3. Give each output file its default and report two that are one file.
    /// 4. Return the settings, or every problem found.
    fn parse(table: Table, directory: &Path) -> Result<Self, Vec<String>> {
        let mut problems = Vec::new();
        // 1. The top-level keys.
        let mut entries = Entries::of(table, "the settings", &mut problems);

        let package_text = entries.required_string("package");
        let package = match package_text {
            Some(package_text) => {
                let parse_result = package_text.parse::<PackageName>();
                match parse_result {
                    Ok(package) => Some(package),
                    Err(error) => {
                        let problem = format!("`package` is not a package name: {error}");
                        entries.report(problem);
                        None
                    }
                }
            }
            None => None,
        };
        let world = entries.required_string("world");
        let imports = entries.strings("imports");
        let export_values = entries.array("exports");
        let function_values = entries.array("function");
        let wit = entries.string("wit");
        let bindings = entries.string("bindings");
        let forwarding = entries.string("forwarding");
        let given_paths = [
            ("wit", &wit),
            ("bindings", &bindings),
            ("forwarding", &forwarding),
        ];
        for (key, given_path) in given_paths {
            if let Some(path) = given_path {
                let problem = output_path_problem(key, path);
                if let Some(problem) = problem {
                    entries.report(problem);
                }
            }
        }
        // Read by the derive, not by the tasks: the crate's representation map.
        entries.string("representations");
        entries.finish();

        // 2. The entries.
        let exports = parse_exports(export_values, &mut problems);
        let functions = parse_functions(function_values, &mut problems);

        // 3. The output files, each with its default. The WIT file's default
        //    needs the world's name.
        let wit = match wit {
            Some(wit) => Some(wit),
            None => default_wit_path(world.as_deref()),
        };
        let bindings = match bindings {
            Some(bindings) => bindings,
            None => "src/bindings.rs".to_owned(),
        };
        let forwarding = match forwarding {
            Some(forwarding) => forwarding,
            None => "src/forwarding.rs".to_owned(),
        };
        let outputs = [
            ("wit", wit.as_deref()),
            ("bindings", Some(bindings.as_str())),
            ("forwarding", Some(forwarding.as_str())),
        ];
        report_shared_outputs(&outputs, &mut problems);

        // 4. The settings, or every problem.
        if !problems.is_empty() {
            return Err(problems);
        }
        // A required key that is missing is one of the problems above.
        let Some(package) = package else {
            return Err(problems);
        };
        let Some(world) = world else {
            return Err(problems);
        };
        let Some(wit) = wit else {
            return Err(problems);
        };
        let wit_path = directory.join(wit);
        let bindings_path = directory.join(bindings);
        let forwarding_path = directory.join(forwarding);
        Ok(Self {
            package,
            world,
            imports,
            exports,
            functions,
            wit: wit_path,
            bindings: bindings_path,
            forwarding: forwarding_path,
        })
    }
}

/// Returns the default path of the WIT file, `wit/<world>.wit`, when the
/// world is known.
fn default_wit_path(world: Option<&str>) -> Option<String> {
    let world = world?;
    Some(format!("wit/{world}.wit"))
}

/// Returns what is wrong with the output path that `key` gives, if anything.
///
/// Generated files belong to the component crate, so a path stays below the
/// manifest's directory: it is relative, names a file and has no `..`.
fn output_path_problem(key: &str, path: &str) -> Option<String> {
    let mut names_a_file = false;
    let mut stays_below = true;
    let components = Path::new(path).components();
    for component in components {
        names_a_file = true;
        let is_plain = matches!(component, Component::Normal(_) | Component::CurDir);
        if !is_plain {
            stays_below = false;
        }
    }
    if names_a_file && stays_below {
        return None;
    }
    let problem = format!(
        "`{key}` must be the path of a file below the manifest's directory, but it is `{path}`"
    );
    Some(problem)
}

/// Reports each pair of output settings that names one file.
///
/// Every generated file would be written to it in turn. `generate` would
/// report success each time and a check would never pass.
fn report_shared_outputs(outputs: &[(&str, Option<&str>)], problems: &mut Vec<String>) {
    let numbered_outputs = outputs.iter().enumerate();
    for (position, (first_key, first_path)) in numbered_outputs {
        let later_outputs = &outputs[position + 1..];
        for (second_key, second_path) in later_outputs {
            let Some(first_path) = first_path else {
                continue;
            };
            let Some(second_path) = second_path else {
                continue;
            };
            // Paths compare by their components, so `src/./a.rs` is `src/a.rs`.
            let first_file = Path::new(first_path);
            let second_file = Path::new(second_path);
            if first_file == second_file {
                let problem =
                    format!("`{first_key}` and `{second_key}` name the same file, `{first_path}`");
                problems.push(problem);
            }
        }
    }
}

/// Parses the `exports` entries: each is an interface name, or a table that
/// also gives the export's own name.
fn parse_exports(values: Vec<Value>, problems: &mut Vec<String>) -> Vec<Export> {
    let mut exports = Vec::with_capacity(values.len());
    let numbered_values = values.into_iter().enumerate();
    for (position, value) in numbered_values {
        match value {
            Value::String(interface) => exports.push(Export {
                interface,
                name: None,
            }),
            Value::Table(table) => {
                let subject = format!("entry {} of `exports`", position + 1);
                let mut entries = Entries::of(table, &subject, problems);
                let interface = entries.required_string("interface");
                let name = entries.string("name");
                entries.finish();
                if let Some(interface) = interface {
                    exports.push(Export { interface, name });
                }
            }
            _ => {
                let problem = format!(
                    "entry {} of `exports` must be an interface name or a table \
                     with `interface` and `name`",
                    position + 1
                );
                problems.push(problem);
            }
        }
    }
    exports
}

/// Parses the `[[function]]` entries: tables with `interface`, `name` and
/// `path`, and optionally `returns` and `docs`.
fn parse_functions(values: Vec<Value>, problems: &mut Vec<String>) -> Vec<FunctionSetting> {
    let mut functions = Vec::with_capacity(values.len());
    let numbered_values = values.into_iter().enumerate();
    for (position, value) in numbered_values {
        let subject = format!("`[[function]]` entry {}", position + 1);
        let Value::Table(table) = value else {
            let problem = format!("{subject} must be a table");
            problems.push(problem);
            continue;
        };
        let mut entries = Entries::of(table, &subject, problems);
        let interface = entries.required_string("interface");
        let name = entries.required_string("name");
        let path = entries.required_string("path");
        let returns = entries.string("returns");
        let docs = entries.string("docs");
        entries.finish();
        // An entry without one of its required keys is left out; the missing
        // key is already among the problems.
        let Some(interface) = interface else {
            continue;
        };
        let Some(name) = name else {
            continue;
        };
        let Some(path) = path else {
            continue;
        };
        functions.push(FunctionSetting {
            interface,
            name,
            returns,
            path,
            docs,
        });
    }
    functions
}

/// Returns the `[package.metadata.wit-reflect]` table of a manifest, if it has
/// one.
///
/// Each table is taken out of the one that holds it, so nothing is copied.
fn take_settings_table(mut manifest_table: Table) -> Option<Table> {
    let package = manifest_table.remove("package")?;
    let mut package_table = into_table(package)?;
    let metadata = package_table.remove("metadata")?;
    let mut metadata_table = into_table(metadata)?;
    let settings = metadata_table.remove("wit-reflect")?;
    into_table(settings)
}

/// Returns the table `value` holds, if it is one.
fn into_table(value: Value) -> Option<Table> {
    match value {
        Value::Table(table) => Some(table),
        _ => None,
    }
}

/// One table while its keys are read.
///
/// Each key is taken out of the table when it is read, so its value is moved
/// rather than copied, and the keys that remain for [`Entries::finish`] are
/// the ones nothing understands, such as a misspelled key.
struct Entries<'problems> {
    table: Table,
    /// How a message names the table.
    subject: &'problems str,
    problems: &'problems mut Vec<String>,
}

impl<'problems> Entries<'problems> {
    /// Creates the reader of `table`, which messages call `subject`.
    fn of(table: Table, subject: &'problems str, problems: &'problems mut Vec<String>) -> Self {
        Self {
            table,
            subject,
            problems,
        }
    }

    /// Adds `problem` to the problems of the settings.
    fn report(&mut self, problem: String) {
        self.problems.push(problem);
    }

    /// Returns the string at `key`, if the key is present.
    fn string(&mut self, key: &str) -> Option<String> {
        let value = self.table.remove(key)?;
        match value {
            Value::String(text) => Some(text),
            _ => {
                let problem = format!("`{key}` in {} must be a string", self.subject);
                self.report(problem);
                None
            }
        }
    }

    /// Returns the string at `key`; a missing key is a problem.
    fn required_string(&mut self, key: &str) -> Option<String> {
        if !self.table.contains_key(key) {
            let problem = format!("`{key}` is missing in {}", self.subject);
            self.report(problem);
            return None;
        }
        self.string(key)
    }

    /// Returns the array at `key`. A missing key is an empty array.
    fn array(&mut self, key: &str) -> Vec<Value> {
        let value = self.table.remove(key);
        match value {
            None => Vec::new(),
            Some(Value::Array(values)) => values,
            Some(_) => {
                let problem = format!("`{key}` in {} must be an array", self.subject);
                self.report(problem);
                Vec::new()
            }
        }
    }

    /// Returns the strings of the array at `key`.
    fn strings(&mut self, key: &str) -> Vec<String> {
        let mut strings = Vec::new();
        let values = self.array(key);
        let numbered_values = values.into_iter().enumerate();
        for (position, value) in numbered_values {
            match value {
                Value::String(text) => strings.push(text),
                _ => {
                    let problem = format!(
                        "entry {} of `{key}` in {} must be a string",
                        position + 1,
                        self.subject
                    );
                    self.report(problem);
                }
            }
        }
        strings
    }

    /// Reports every key of the table that was never asked for.
    fn finish(self) {
        for key in self.table.keys() {
            let problem = format!("`{key}` in {} is not a known key", self.subject);
            self.problems.push(problem);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use toml::Table;

    use super::Settings;

    /// A generated file belongs to the component crate, and each of the three
    /// is a file of its own. A path that leaves the crate would be written
    /// wherever it points, and two settings for one file would overwrite each
    /// other without a message.
    #[test]
    fn output_paths_that_leave_the_crate_or_share_a_file_are_reported()
    -> Result<(), toml::de::Error> {
        let settings_text = r#"
            package = "example:paths@0.1.0"
            world = "paths"
            wit = "../shared/paths.wit"
            bindings = "src/generated.rs"
            forwarding = "src/./generated.rs"
        "#;
        let settings_table: Table = settings_text.parse()?;
        let directory = Path::new("component");

        let parse_result = Settings::parse(settings_table, directory);

        let problems = parse_result.expect_err("the output paths are not usable");
        assert_eq!(
            problems,
            [
                "`wit` must be the path of a file below the manifest's directory, but it is \
                 `../shared/paths.wit`",
                "`bindings` and `forwarding` name the same file, `src/generated.rs`",
            ]
        );
        Ok(())
    }
}
