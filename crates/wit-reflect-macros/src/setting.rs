//! The representation map a crate names in its manifest.
//!
//! ```toml
//! [package.metadata.wit-reflect]
//! representations = "crate::wit::Representations"
//! ```
//!
//! With this setting every `#[derive(WitType)]` of the package's library looks
//! its fields up in that map, without naming it on each item. Reading the
//! manifest needs a TOML parser, so it is compiled only with the
//! `representations` feature; without it no crate has a map setting.

use proc_macro2::TokenStream;
use syn::Path;

/// Returns the map the expanding crate's manifest names, if this crate is the
/// package's library.
///
/// Other targets of the package (binaries, examples, integration tests) are
/// crates of their own, in which `crate::…` names something else.
///
/// The manifest is read again for every derive; nothing is cached for the
/// process. rust-analyzer expands the macros of every crate in a workspace in
/// one long-lived process, so a cached answer would reach other crates and
/// would miss an edited setting. Reading one small manifest costs far less
/// than parsing the item.
///
/// # Errors
///
/// Returns a message if the manifest cannot be read or the setting is not a
/// path.
#[cfg(feature = "representations")]
pub(crate) fn crate_map() -> Result<Option<Path>, String> {
    let setting = read_setting()?;
    let Some(written_path) = setting else {
        return Ok(None);
    };
    let parsed_path = syn::parse_str::<Path>(&written_path);
    match parsed_path {
        Ok(map) => Ok(Some(map)),
        Err(error) => Err(format!(
            "`representations = \"{written_path}\"` in `Cargo.toml` is not a path to the \
             crate's map: {error}"
        )),
    }
}

/// Returns no map: without the `representations` feature no crate has a map
/// setting.
///
/// # Errors
///
/// Never fails; the signature matches the one with the feature.
#[cfg(not(feature = "representations"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the signature is the same with and without the feature"
)]
pub(crate) fn crate_map() -> Result<Option<Path>, String> {
    Ok(None)
}

/// Returns the name that `[lib] name = "…"` gives the library, if the manifest
/// states one.
#[cfg(feature = "representations")]
fn declared_library_name(manifest: &toml::Table) -> Option<String> {
    let library = manifest.get("lib")?;
    let name = library.get("name")?;
    let name = name.as_str()?;
    Some(name.to_owned())
}

/// Returns the library name Cargo derives from the package's name, in which
/// `-` becomes `_`.
#[cfg(feature = "representations")]
fn default_library_name(package: &toml::Value) -> Option<String> {
    let name = package.get("name")?;
    let name = name.as_str()?;
    Some(name.replace('-', "_"))
}

/// Returns an item that makes the compiler record the manifest as an input.
///
/// Cargo does not rebuild a crate when only the metadata in its manifest
/// changes. With this item a changed setting is expanded again.
#[cfg(feature = "representations")]
pub(crate) fn tracked_manifest() -> TokenStream {
    quote::quote! {
        const _: &[u8] = ::core::include_bytes!(
            ::core::concat!(::core::env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")
        );
    }
}

/// Returns nothing: without the `representations` feature the manifest is not
/// an input of the expansion.
#[cfg(not(feature = "representations"))]
pub(crate) fn tracked_manifest() -> TokenStream {
    TokenStream::new()
}

/// Returns the setting as written, or `None` if the manifest has none or this
/// crate is not the package's library.
///
/// # Steps
///
/// 1. Find the manifest through `CARGO_MANIFEST_DIR`; without it the crate was
///    not built by Cargo and has no setting.
/// 2. Read and parse the manifest.
/// 3. Look up `package.metadata.wit-reflect.representations`, which must be a
///    string.
/// 4. Return it only while the package's library is being compiled, because
///    `crate::…` names something else in its other targets.
///
/// # Errors
///
/// Returns a message if the manifest cannot be read or parsed, or the setting
/// is not a string.
#[cfg(feature = "representations")]
fn read_setting() -> Result<Option<String>, String> {
    use std::env;

    use toml::{Table, Value};

    // 1. The manifest.
    let Ok(directory) = env::var("CARGO_MANIFEST_DIR") else {
        // Not built by Cargo: there is no manifest to read.
        return Ok(None);
    };
    // 2. Its contents.
    let manifest_path = format!("{directory}/Cargo.toml");
    let read_result = std::fs::read_to_string(&manifest_path);
    let manifest_text = match read_result {
        Ok(manifest_text) => manifest_text,
        Err(error) => {
            let message = format!("cannot read {manifest_path}: {error}");
            return Err(message);
        }
    };
    let parse_result = manifest_text.parse::<Table>();
    let manifest = match parse_result {
        Ok(manifest) => manifest,
        Err(error) => {
            let message = format!("{manifest_path} is not valid TOML: {error}");
            return Err(message);
        }
    };

    // 3. The setting.
    let Some(package) = manifest.get("package") else {
        return Ok(None);
    };
    let Some(metadata) = package.get("metadata") else {
        return Ok(None);
    };
    let Some(settings) = metadata.get("wit-reflect") else {
        return Ok(None);
    };
    let Some(setting) = settings.get("representations") else {
        return Ok(None);
    };
    let Value::String(written_path) = setting else {
        return Err(format!(
            "`representations` in the `[package.metadata.wit-reflect]` table of \
             {manifest_path} must be a string naming the crate's map"
        ));
    };

    // 4. Only the library sees it. A binary is compiled with
    // `CARGO_BIN_NAME`, also when it shares the library's name.
    let is_binary = env::var_os("CARGO_BIN_NAME").is_some();
    let declared_name = declared_library_name(&manifest);
    let library_name = match declared_name {
        Some(declared_name) => Some(declared_name),
        None => default_library_name(package),
    };
    // A documentation test passes for the library here: Cargo builds it with
    // the library's `CARGO_CRATE_NAME`, and a test that rustdoc compiles
    // together with others carries no variable of its own. The path does not
    // resolve there, so an item in a documentation test names its map with
    // `#[wit(map = …)]`.
    let crate_name = env::var("CARGO_CRATE_NAME").ok();
    let is_library = !is_binary && crate_name == library_name;
    if is_library {
        Ok(Some(written_path.clone()))
    } else {
        Ok(None)
    }
}
