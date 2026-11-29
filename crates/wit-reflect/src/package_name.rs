//! WIT package identity: `namespace:name@version`.

use std::fmt;
use std::str::FromStr;

use crate::identifier::{self, IdentifierError};

/// A validated WIT package name such as `apple-code:analysis@0.5.0`.
///
/// Parse it from text; the version is optional:
///
/// ```
/// use wit_reflect::PackageName;
///
/// let package_name: PackageName = "example:analysis@0.5.0".parse()?;
/// assert_eq!(package_name.to_string(), "example:analysis@0.5.0");
/// # Ok::<(), wit_reflect::PackageNameError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageName {
    namespace: String,
    name: String,
    version: Option<semver::Version>,
}

impl FromStr for PackageName {
    type Err = PackageNameError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let (path, version_text) = split_version(input);
        let Some((namespace, name)) = path.split_once(':') else {
            let error = PackageNameError::new(input, Reason::MissingNamespace);
            return Err(error);
        };
        let namespace_check = identifier::validate(namespace);
        if let Err(error) = namespace_check {
            let reason = Reason::Namespace(error);
            let error = PackageNameError::new(input, reason);
            return Err(error);
        }
        let name_check = identifier::validate(name);
        if let Err(error) = name_check {
            let reason = Reason::Name(error);
            let error = PackageNameError::new(input, reason);
            return Err(error);
        }

        let version = match version_text {
            Some(version_text) => {
                let parse_result = semver::Version::parse(version_text);
                match parse_result {
                    Ok(parsed_version) => Some(parsed_version),
                    Err(error) => {
                        let message = error.to_string();
                        let reason = Reason::Version(message);
                        let error = PackageNameError::new(input, reason);
                        return Err(error);
                    }
                }
            }
            None => None,
        };

        Ok(Self {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            version,
        })
    }
}

impl PackageName {
    /// Returns the namespace, the part before `:`.
    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Returns the package's own name, the part between `:` and `@`.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Returns the identity of one of the package's interfaces or worlds:
    /// `namespace:package/item`, followed by `@version` when versioned.
    ///
    /// # Examples
    ///
    /// ```text
    /// example:session@0.1.0, "native" -> "example:session/native@0.1.0"
    /// example:session,       "native" -> "example:session/native"
    /// ```
    pub(crate) fn item_id(&self, item: &str) -> String {
        match &self.version {
            Some(version) => format!("{}:{}/{item}@{version}", self.namespace, self.name),
            None => format!("{}:{}/{item}", self.namespace, self.name),
        }
    }
}

impl fmt::Display for PackageName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.namespace, self.name)?;
        if let Some(version) = &self.version {
            write!(formatter, "@{version}")?;
        }
        Ok(())
    }
}

/// Checks `path` against `namespace:package/interface` with an optional
/// `@version`.
///
/// On failure, returns the reason as the tail of a sentence.
///
/// # Examples
///
/// ```text
/// "wasi:io/streams@0.2.0"  -> Ok(())
/// "wasi:io"                -> Err("it does not follow `namespace:package/interface`")
/// ```
pub(crate) fn validate_interface_path(path: &str) -> Result<(), String> {
    let (unversioned_path, version_text) = split_version(path);
    let Some((package_text, interface)) = unversioned_path.split_once('/') else {
        return Err("it does not follow `namespace:package/interface`".to_owned());
    };
    let interface_check = identifier::validate(interface);
    if let Err(error) = interface_check {
        let message = format!("the interface is not a WIT identifier: {error}");
        return Err(message);
    }

    // The package part follows the package-name grammar, version included.
    let package_text = match version_text {
        Some(version_text) => format!("{package_text}@{version_text}"),
        None => package_text.to_owned(),
    };
    let package_parse = package_text.parse::<PackageName>();
    match package_parse {
        Ok(_) => Ok(()),
        Err(error) => Err(error.reason.to_string()),
    }
}

/// Splits `text` at its first `@` into the part before it and the version
/// after it, if there is one.
fn split_version(text: &str) -> (&str, Option<&str>) {
    let split_text = text.split_once('@');
    match split_text {
        Some((unversioned_text, version_text)) => (unversioned_text, Some(version_text)),
        None => (text, None),
    }
}

/// A package name that does not follow `namespace:name` or `namespace:name@version`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid WIT package name `{input}`: {reason}")]
pub struct PackageNameError {
    input: String,
    reason: Reason,
}

impl PackageNameError {
    /// Creates the error for the text `input`, which is no package name for
    /// `reason`.
    fn new(input: &str, reason: Reason) -> Self {
        Self {
            input: input.to_owned(),
            reason,
        }
    }
}

/// Which part of a package name is invalid, and why.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
enum Reason {
    #[error("expected `namespace:name`")]
    MissingNamespace,
    #[error("the namespace is not a WIT identifier because {0}")]
    Namespace(IdentifierError),
    #[error("the name is not a WIT identifier because {0}")]
    Name(IdentifierError),
    /// The semantic-version parser's message. Its error type stays out of this
    /// crate's public API.
    #[error("the version is not a semantic version: {0}")]
    Version(String),
}
