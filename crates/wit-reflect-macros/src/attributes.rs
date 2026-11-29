//! Parsing of `#[wit(...)]` attributes and doc comments.

use std::fmt::Display;

use quote::ToTokens;
use syn::meta::ParseNestedMeta;
use syn::parse::Parse;
use syn::{Attribute, Expr, ExprLit, ExprPath, Ident, Lit, LitStr, Meta, Path, Type, parse_quote};

/// Collects every problem in an item so one compilation reports them all.
#[derive(Default)]
pub(crate) struct Errors {
    combined: Option<syn::Error>,
}

impl Errors {
    /// Adds `error` to the errors reported together.
    pub(crate) fn push(&mut self, error: syn::Error) {
        match &mut self.combined {
            Some(combined) => combined.combine(error),
            None => self.combined = Some(error),
        }
    }

    /// Reports `message` at the source location of `tokens`.
    pub(crate) fn report(&mut self, tokens: impl ToTokens, message: impl Display) {
        let error = syn::Error::new_spanned(tokens, message);
        self.push(error);
    }

    /// Returns every collected error as one, or `Ok` when there is none.
    ///
    /// # Errors
    ///
    /// Returns the combined error when anything was pushed or reported.
    pub(crate) fn finish(self) -> syn::Result<()> {
        match self.combined {
            Some(combined) => Err(combined),
            None => Ok(()),
        }
    }
}

/// `#[wit(...)]` on a struct or enum.
#[derive(Default)]
pub(crate) struct ContainerAttributes {
    pub(crate) name: Option<LitStr>,
    /// `interface = "…"`: the interface that defines the type.
    pub(crate) interface: Option<LitStr>,
    pub(crate) transparent: Option<Path>,
    pub(crate) crate_path: Option<Path>,
    /// `field(name = "…", into = W, with = function)`, in declaration order.
    pub(crate) computed_fields: Vec<ComputedField>,
    /// The record field that holds an enum's cases when it has computed fields.
    pub(crate) cases: Option<LitStr>,
    /// The foreign type this declaration describes.
    pub(crate) remote: Option<Path>,
    /// `convert`: never let the type cross unchanged.
    pub(crate) convert: Option<Path>,
    /// `path = …`: where the component crate can name the type.
    pub(crate) public_path: Option<Path>,
    /// `skip(a, b)`: fields that are not exported, named on the item.
    pub(crate) skipped_fields: Vec<Ident>,
    /// `map = path`: the representation map this item's fields are looked up in.
    pub(crate) map: Option<Path>,
}

/// A field of the wire record computed from the whole value.
pub(crate) struct ComputedField {
    pub(crate) name: LitStr,
    pub(crate) wire_type: Type,
    pub(crate) function: ExprPath,
}

impl ComputedField {
    /// Creates the computed field of `display = "name"`: the value's `Display`
    /// text as the field `name`.
    fn display(name: LitStr) -> Self {
        Self {
            name,
            wire_type: parse_quote!(::std::string::String),
            function: parse_quote!(::std::string::ToString::to_string),
        }
    }

    /// Parses `field(name = "…", into = W, with = function)`; all three keys
    /// are required.
    fn parse(meta: &ParseNestedMeta<'_>) -> syn::Result<Self> {
        let mut name = None;
        let mut wire_type = None;
        let mut function = None;
        meta.parse_nested_meta(|entry| {
            if entry.path.is_ident("name") {
                let parsed_name = parse_once(name.is_some(), &entry)?;
                name = Some(parsed_name);
                Ok(())
            } else if entry.path.is_ident("into") {
                let parsed_type = parse_value(&entry)?;
                wire_type = Some(parsed_type);
                Ok(())
            } else if entry.path.is_ident("with") {
                let parsed_function = parse_value(&entry)?;
                function = Some(parsed_function);
                Ok(())
            } else {
                Err(entry.error("expected `name`, `into` or `with`"))
            }
        })?;
        let incomplete =
            "a computed field needs `name = \"…\"`, `into = WireType` and `with = function`";
        let Some(name) = name else {
            return Err(meta.error(incomplete));
        };
        let Some(wire_type) = wire_type else {
            return Err(meta.error(incomplete));
        };
        let Some(function) = function else {
            return Err(meta.error(incomplete));
        };
        Ok(Self {
            name,
            wire_type,
            function,
        })
    }
}

impl ContainerAttributes {
    /// Parses every `#[wit(...)]` attribute of a struct or enum.
    ///
    /// A malformed entry is reported to `errors` and the others are still
    /// read, so one compilation shows every problem of the item.
    pub(crate) fn parse(attributes: &[Attribute], errors: &mut Errors) -> Self {
        let mut parsed = Self::default();
        parse_wit_attributes(attributes, errors, |meta| {
            if meta.path.is_ident("name") {
                let name = parse_once(parsed.name.is_some(), &meta)?;
                parsed.name = Some(name);
                Ok(())
            } else if meta.path.is_ident("interface") {
                let interface = parse_once(parsed.interface.is_some(), &meta)?;
                parsed.interface = Some(interface);
                Ok(())
            } else if meta.path.is_ident("transparent") {
                let transparent = flag_once(parsed.transparent.is_some(), meta)?;
                parsed.transparent = Some(transparent);
                Ok(())
            } else if meta.path.is_ident("crate") {
                let crate_path = parse_once(parsed.crate_path.is_some(), &meta)?;
                parsed.crate_path = Some(crate_path);
                Ok(())
            } else if meta.path.is_ident("field") {
                let computed_field = ComputedField::parse(&meta)?;
                parsed.computed_fields.push(computed_field);
                Ok(())
            } else if meta.path.is_ident("display") {
                let name = parse_value(&meta)?;
                let computed_field = ComputedField::display(name);
                parsed.computed_fields.push(computed_field);
                Ok(())
            } else if meta.path.is_ident("skip") {
                meta.parse_nested_meta(|entry| {
                    let field = entry.path.require_ident()?.clone();
                    parsed.skipped_fields.push(field);
                    Ok(())
                })
            } else if meta.path.is_ident("map") {
                let map = parse_once(parsed.map.is_some(), &meta)?;
                parsed.map = Some(map);
                Ok(())
            } else if meta.path.is_ident("cases") {
                let cases = parse_once(parsed.cases.is_some(), &meta)?;
                parsed.cases = Some(cases);
                Ok(())
            } else if meta.path.is_ident("remote") {
                let remote = parse_once(parsed.remote.is_some(), &meta)?;
                parsed.remote = Some(remote);
                Ok(())
            } else if meta.path.is_ident("convert") {
                let convert = flag_once(parsed.convert.is_some(), meta)?;
                parsed.convert = Some(convert);
                Ok(())
            } else if meta.path.is_ident("path") {
                let public_path = parse_once(parsed.public_path.is_some(), &meta)?;
                parsed.public_path = Some(public_path);
                Ok(())
            } else {
                Err(meta.error(
                    "expected `name`, `interface`, `transparent`, `field`, `display`, `skip`, \
                     `map`, `cases`, `remote`, `convert`, `path` or `crate`",
                ))
            }
        });
        parsed
    }
}

/// `#[wit(...)]` on a field.
#[derive(Default)]
pub(crate) struct FieldAttributes {
    pub(crate) name: Option<LitStr>,
    pub(crate) rule: Option<DeclaredRule>,
}

/// A representation rule and the attribute tokens that declared it.
pub(crate) struct DeclaredRule {
    pub(crate) rule: FieldRule,
    pub(crate) declared_by: Path,
}

/// How a field's wire value is obtained instead of using the field as stored.
pub(crate) enum FieldRule {
    /// `display`: its `Display` text.
    Display,
    /// `widen`: `usize` or `isize` at a fixed, lossless width.
    Widen,
    /// `into = W`: the wire type `W`.
    Into {
        wire_type: Box<Type>,
        /// `with = function`: computed by `function(&parent)` instead of
        /// `W::from(field)`.
        function: Option<ExprPath>,
    },
    /// `skip`: not exported.
    Skip,
}

impl FieldAttributes {
    /// Parses every `#[wit(...)]` attribute of a field.
    ///
    /// # Steps
    ///
    /// 1. Read each entry; `name` and `with` are stored as they come, every
    ///    other key is the field's one representation rule.
    /// 2. Attach `with` to the `into` rule it modifies. Both orders are
    ///    accepted, so this runs after every entry was read.
    pub(crate) fn parse(attributes: &[Attribute], errors: &mut Errors) -> Self {
        let mut parsed = Self::default();
        // `with` modifies `into`, in either order, so it is combined afterwards.
        let mut with_function: Option<(ExprPath, Path)> = None;

        // 1. The entries.
        parse_wit_attributes(attributes, errors, |meta| {
            if meta.path.is_ident("name") {
                let name = parse_once(parsed.name.is_some(), &meta)?;
                parsed.name = Some(name);
                return Ok(());
            }
            if meta.path.is_ident("with") {
                if with_function.is_some() {
                    let error = repeated_key(&meta);
                    return Err(error);
                }
                let function = parse_value(&meta)?;
                with_function = Some((function, meta.path));
                return Ok(());
            }

            let rule = if meta.path.is_ident("display") {
                FieldRule::Display
            } else if meta.path.is_ident("widen") {
                FieldRule::Widen
            } else if meta.path.is_ident("skip") {
                FieldRule::Skip
            } else if meta.path.is_ident("into") {
                let wire_type = parse_value(&meta)?;
                FieldRule::Into {
                    wire_type,
                    function: None,
                }
            } else {
                return Err(
                    meta.error("expected `name`, `display`, `widen`, `into`, `with` or `skip`")
                );
            };
            if parsed.rule.is_some() {
                return Err(meta.error("a field takes one representation rule"));
            }
            parsed.rule = Some(DeclaredRule {
                rule,
                declared_by: meta.path,
            });
            Ok(())
        });

        // 2. `with` joins its `into` rule.
        if let Some((with, declared_by)) = with_function {
            // The rule is taken out and stored again: with its function when it
            // is an `into` rule, unchanged otherwise.
            let declared_rule = parsed.rule.take();
            match declared_rule {
                Some(DeclaredRule {
                    rule: FieldRule::Into { wire_type, .. },
                    declared_by: into_declared_by,
                }) => {
                    let rule = FieldRule::Into {
                        wire_type,
                        function: Some(with),
                    };
                    parsed.rule = Some(DeclaredRule {
                        rule,
                        declared_by: into_declared_by,
                    });
                }
                other_rule => {
                    parsed.rule = other_rule;
                    errors.report(
                        declared_by,
                        "`with` supplies the value of an `into` rule; \
                         write `into = WireType, with = function`",
                    );
                }
            }
        }
        parsed
    }
}

/// `#[wit(...)]` on an enum variant.
#[derive(Default)]
pub(crate) struct VariantAttributes {
    pub(crate) name: Option<LitStr>,
    pub(crate) payload: Option<LitStr>,
}

impl VariantAttributes {
    /// Parses every `#[wit(...)]` attribute of an enum variant.
    pub(crate) fn parse(attributes: &[Attribute], errors: &mut Errors) -> Self {
        let mut parsed = Self::default();
        parse_wit_attributes(attributes, errors, |meta| {
            if meta.path.is_ident("name") {
                let name = parse_once(parsed.name.is_some(), &meta)?;
                parsed.name = Some(name);
                Ok(())
            } else if meta.path.is_ident("payload") {
                let payload = parse_once(parsed.payload.is_some(), &meta)?;
                parsed.payload = Some(payload);
                Ok(())
            } else {
                Err(meta.error("expected `name` or `payload`"))
            }
        });
        parsed
    }
}

/// Calls `parse_entry` for each entry of every `#[wit(...)]` attribute.
///
/// Other attributes are skipped. An attribute that fails to parse is reported
/// to `errors`, and the remaining attributes are still read.
fn parse_wit_attributes(
    attributes: &[Attribute],
    errors: &mut Errors,
    mut parse_entry: impl FnMut(ParseNestedMeta<'_>) -> syn::Result<()>,
) {
    for attribute in attributes {
        if !attribute.path().is_ident("wit") {
            continue;
        }
        let parse_result = attribute.parse_nested_meta(&mut parse_entry);
        if let Err(error) = parse_result {
            errors.push(error);
        }
    }
}

/// Parses the value of `meta`, rejecting a key that was `already_given`.
///
/// The caller says whether it holds a value for the key, and stores the new
/// one. One rule for every option, so each repeated key is reported the same
/// way: `` `name` is given more than once ``.
pub(crate) fn parse_once<T: Parse>(
    already_given: bool,
    meta: &ParseNestedMeta<'_>,
) -> syn::Result<T> {
    if already_given {
        let error = repeated_key(meta);
        return Err(error);
    }
    parse_value(meta)
}

/// Parses the value written after `=` in `key = value`.
///
/// Finding the value and parsing it can each fail, so each is a statement.
pub(crate) fn parse_value<T: Parse>(meta: &ParseNestedMeta<'_>) -> syn::Result<T> {
    let value_tokens = meta.value()?;
    value_tokens.parse()
}

/// Returns the flag that `meta` names, such as `transparent`, rejecting a
/// flag that was `already_given`.
///
/// Like [`parse_once`], the caller says whether it holds the flag, and stores
/// the new one.
pub(crate) fn flag_once(already_given: bool, meta: ParseNestedMeta<'_>) -> syn::Result<Path> {
    if already_given {
        let error = repeated_key(&meta);
        return Err(error);
    }
    Ok(meta.path)
}

/// Returns the error for a key that is given more than once, at that key.
fn repeated_key(meta: &ParseNestedMeta<'_>) -> syn::Error {
    let key = meta.path.to_token_stream();
    let message = format!("`{key}` is given more than once");
    meta.error(message)
}

/// Returns the item's `///` documentation, one line per comment line.
///
/// The single space that conventionally follows `///` is removed. Returns
/// `None` when the item has no documentation text.
///
/// # Examples
///
/// ```text
/// /// Inspect `resource`.         ->  Some("Inspect `resource`.\n\nIt must be selected.")
/// ///
/// /// It must be selected.
///
/// #[derive(Debug)] only          ->  None
/// ```
pub(crate) fn docs(attributes: &[Attribute]) -> Option<String> {
    let mut documentation = String::new();
    for attribute in attributes {
        let Meta::NameValue(name_value) = &attribute.meta else {
            continue;
        };
        if !name_value.path.is_ident("doc") {
            continue;
        }
        let Expr::Lit(ExprLit {
            lit: Lit::Str(text),
            ..
        }) = &name_value.value
        else {
            continue;
        };
        let comment = text.value();
        for comment_line in comment.lines() {
            let line = comment_line.strip_prefix(' ').unwrap_or(comment_line);
            let trimmed_line = line.trim_end();
            documentation.push_str(trimmed_line);
            documentation.push('\n');
        }
        if comment.is_empty() {
            documentation.push('\n');
        }
    }

    let trimmed_documentation = documentation.trim_matches('\n');
    if trimmed_documentation.is_empty() {
        None
    } else {
        Some(trimmed_documentation.to_owned())
    }
}
