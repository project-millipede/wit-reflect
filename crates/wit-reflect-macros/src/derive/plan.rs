//! The plan of a derived item: its exported fields and cases, with their rules.

use proc_macro2::{TokenStream, TokenTree};
use quote::{ToTokens, format_ident};
use syn::{
    Data, DataEnum, DataStruct, DeriveInput, Field, Fields, FieldsNamed, Ident, LitStr, Path,
    Variant,
};

use crate::attributes::{
    ContainerAttributes, Errors, FieldAttributes, FieldRule, VariantAttributes,
};
use crate::names::kebab_name;

/// Reports a field that is exported as declared and whose type names the item
/// itself.
///
/// WIT types cannot be recursive, and the wire parts of such a type would be
/// infinitely nested. Without this check the compiler reports only an
/// overflow while evaluating the parts. Recursion through another type is not
/// visible here and is still reported that way.
///
/// A field with a rule is not checked. A skipped field is not exported, and
/// every other rule exports another type in the field's place, so the item's
/// own type does not reach the contract through it.
pub(super) fn reject_self_reference(shape: &Shape<'_>, item: &Ident, errors: &mut Errors) {
    for field in shape.fields() {
        if field.rule.is_some() {
            continue;
        }
        let field_type = &field.field.ty;
        let type_tokens = field_type.to_token_stream();
        if names_item(type_tokens, item) {
            errors.report(
                field_type,
                "this field contains the type it belongs to; a WIT type cannot be recursive",
            );
        }
    }
}

/// Returns whether `tokens` contain `Self` or `item` as a path of its own.
///
/// `other::Item` and `Item::Associated` name something else, so an identifier
/// next to a path separator does not count.
///
/// # Examples
///
/// ```text
/// item `Tree`:  Vec<Tree>         -> true
///               Option<Box<Self>> -> true
///               other::Tree       -> false
///               Tree::Leaf        -> false
/// ```
fn names_item(tokens: TokenStream, item: &Ident) -> bool {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();

    let numbered_trees = trees.iter().enumerate();
    for (position, tree) in numbered_trees {
        match tree {
            TokenTree::Group(group) => {
                if names_item(group.stream(), item) {
                    return true;
                }
            }
            TokenTree::Ident(ident) => {
                let previous_position = position.checked_sub(1);
                let next_position = position.checked_add(1);
                let is_qualified = is_path_separator(&trees, previous_position)
                    || is_path_separator(&trees, next_position);
                if !is_qualified && (ident == item || ident == "Self") {
                    return true;
                }
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
    false
}

/// Returns whether the token at `position` is a `:`, one half of the `::` that
/// separates the segments of a path. No position is no separator.
fn is_path_separator(trees: &[TokenTree], position: Option<usize>) -> bool {
    let Some(position) = position else {
        return false;
    };
    let Some(tree) = trees.get(position) else {
        return false;
    };
    matches!(tree, TokenTree::Punct(punct) if punct.as_char() == ':')
}

/// What the item exports, decided once for reflection and lowering.
pub(super) enum Shape<'input> {
    /// A struct with named fields: a record.
    Record(Vec<FieldPlan<'input>>),
    /// A single-field struct represented by that field.
    Transparent(FieldPlan<'input>),
    /// An enum: a WIT enum, a variant, or a record of its cases.
    Enum(Vec<CasePlan<'input>>),
}

/// Where a field is declared, which decides the rules it accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldSite {
    /// A named field of a struct: every rule applies.
    StructField,
    /// A named field of a struct-like enum case.
    CaseField,
    /// An unnamed field: a tuple case's payload or a transparent struct's field.
    Unnamed,
}

/// One field as reflection and lowering both see it: its name, its rule and
/// the variable that holds it once the value is taken apart.
pub(super) struct FieldPlan<'input> {
    pub(super) field: &'input Field,
    /// The variable that holds the field once the value is taken apart.
    pub(super) binding: Ident,
    /// The WIT field name. `None` for an unnamed field.
    pub(super) name: Option<LitStr>,
    /// Whether `name = "…"` replaces the name derived from the identifier.
    pub(super) is_renamed: bool,
    pub(super) rule: Option<FieldRule>,
    /// The representation map a field without a rule is looked up in.
    pub(super) map: Option<Path>,
}

/// One enum case as reflection and lowering both see it.
pub(super) struct CasePlan<'input> {
    pub(super) variant: &'input Variant,
    pub(super) name: LitStr,
    /// Whether `name = "…"` replaces the name derived from the identifier.
    pub(super) is_renamed: bool,
    pub(super) payload: CasePayload<'input>,
}

/// What an enum case carries.
pub(super) enum CasePayload<'input> {
    /// Nothing.
    Unit,
    /// One field is the payload itself; several form a tuple.
    Tuple(Vec<FieldPlan<'input>>),
    /// Named fields, exported as a payload record.
    Record {
        /// The declared name of the payload record.
        name: Option<LitStr>,
        fields: Vec<FieldPlan<'input>>,
    },
}

impl<'input> Shape<'input> {
    /// Returns `None` after reporting why the item cannot be exported.
    pub(super) fn plan(
        input: &'input DeriveInput,
        container: &ContainerAttributes,
        errors: &mut Errors,
    ) -> Option<Self> {
        let is_record = matches!(
            &input.data,
            Data::Struct(data) if matches!(data.fields, Fields::Named(_))
        );
        if !is_record || container.transparent.is_some() {
            reject_skip_list(container, errors);
        }
        match &input.data {
            Data::Struct(data) => Self::plan_struct(input, data, container, errors),
            Data::Enum(data) => Self::plan_enum(input, data, container, errors),
            Data::Union(data) => {
                errors.report(data.union_token, "a union has no WIT representation");
                None
            }
        }
    }

    /// Returns every planned field: those of the record, the wrapped field,
    /// or the fields of every case.
    fn fields(&self) -> Vec<&FieldPlan<'input>> {
        let mut planned_fields = Vec::new();
        match self {
            Self::Record(fields) => planned_fields.extend(fields),
            Self::Transparent(field) => planned_fields.push(field),
            Self::Enum(cases) => {
                for case in cases {
                    match &case.payload {
                        CasePayload::Unit => {}
                        CasePayload::Tuple(fields) | CasePayload::Record { fields, .. } => {
                            planned_fields.extend(fields);
                        }
                    }
                }
            }
        }
        planned_fields
    }

    /// Routes every field without a rule through `map`.
    pub(super) fn route_through_map(&mut self, map: &Path) {
        let mut fields: Vec<&mut FieldPlan<'input>> = Vec::new();
        match self {
            Self::Record(record_fields) => fields.extend(record_fields),
            Self::Transparent(field) => fields.push(field),
            Self::Enum(cases) => {
                for case in cases {
                    match &mut case.payload {
                        CasePayload::Unit => {}
                        CasePayload::Tuple(case_fields)
                        | CasePayload::Record {
                            fields: case_fields,
                            ..
                        } => fields.extend(case_fields),
                    }
                }
            }
        }
        for field in fields {
            if field.rule.is_none() {
                field.map = Some(map.clone());
            }
        }
    }

    /// Plans a struct: a record, or a transparent struct's single field.
    fn plan_struct(
        input: &'input DeriveInput,
        data: &'input DataStruct,
        container: &ContainerAttributes,
        errors: &mut Errors,
    ) -> Option<Self> {
        if let Some(cases) = &container.cases {
            errors.report(cases, "`cases` applies only to enums");
        }
        if let Some(transparent) = &container.transparent {
            return Self::plan_transparent(data, transparent, container, errors);
        }

        match &data.fields {
            Fields::Named(fields) => {
                let mut field_plans = plan_named_fields(fields, FieldSite::StructField, errors);
                skip_listed_fields(&mut field_plans, &container.skipped_fields, errors);
                let has_exported_field = field_plans.iter().any(|field| !field.is_skipped());
                if !has_exported_field && container.computed_fields.is_empty() {
                    errors.report(&input.ident, "a WIT record needs at least one field");
                }
                Some(Self::Record(field_plans))
            }
            Fields::Unnamed(fields) => {
                errors.report(
                    fields,
                    "a WIT record needs field names; use named fields, or \
                     `#[wit(transparent)]` on a single-field struct",
                );
                None
            }
            Fields::Unit => {
                errors.report(&input.ident, "a WIT record needs at least one field");
                None
            }
        }
    }

    /// Plans a `#[wit(transparent)]` struct, which has exactly one field.
    fn plan_transparent(
        data: &'input DataStruct,
        transparent: &Path,
        container: &ContainerAttributes,
        errors: &mut Errors,
    ) -> Option<Self> {
        if let Some(name) = &container.name {
            errors.report(
                name,
                "a transparent struct defines no WIT type, so it has no name",
            );
        }
        if let Some(computed_field) = container.computed_fields.first() {
            errors.report(
                &computed_field.name,
                "a transparent struct defines no record, so it has no computed fields",
            );
        }

        let mut fields = data.fields.iter();
        let first_field = fields.next();
        let second_field = fields.next();
        let only_field = match second_field {
            Some(_) => None,
            None => first_field,
        };
        let Some(field) = only_field else {
            errors.report(
                transparent,
                "`transparent` requires a struct with exactly one field",
            );
            return None;
        };
        // The single field is the whole value, so it takes the rules of a payload.
        let field_plan = FieldPlan::plan(field, 0, FieldSite::Unnamed, errors);
        Some(Self::Transparent(field_plan))
    }

    /// Plans an enum and checks that `cases` is given exactly when the enum
    /// has computed fields.
    fn plan_enum(
        input: &'input DeriveInput,
        data: &'input DataEnum,
        container: &ContainerAttributes,
        errors: &mut Errors,
    ) -> Option<Self> {
        if let Some(transparent) = &container.transparent {
            errors.report(transparent, "`transparent` applies only to structs");
        }
        if data.variants.is_empty() {
            errors.report(
                &input.ident,
                "a WIT enum or variant needs at least one case",
            );
            return None;
        }
        let has_computed_fields = !container.computed_fields.is_empty();
        match &container.cases {
            Some(cases) if !has_computed_fields => errors.report(
                cases,
                "`cases` names the field that holds the cases of an enum with computed \
                 fields; this enum has none",
            ),
            None if has_computed_fields => errors.report(
                &input.ident,
                "an enum with computed fields is exported as a record; \
                 name the field that holds its cases with `cases = \"…\"`",
            ),
            Some(_) | None => {}
        }

        let mut case_plans = Vec::with_capacity(data.variants.len());
        for variant in &data.variants {
            let case_plan = CasePlan::plan(variant, errors);
            case_plans.push(case_plan);
        }
        Some(Self::Enum(case_plans))
    }
}

/// Returns the fields that are exported, in declaration order.
pub(super) fn exported_fields<'plans, 'input>(
    fields: &'plans [FieldPlan<'input>],
) -> Vec<&'plans FieldPlan<'input>> {
    let mut exported = Vec::with_capacity(fields.len());
    for field in fields {
        if !field.is_skipped() {
            exported.push(field);
        }
    }
    exported
}

/// Applies the item's `skip(…)` list: each field it names is not exported.
fn skip_listed_fields(fields: &mut [FieldPlan<'_>], listed: &[Ident], errors: &mut Errors) {
    for name in listed {
        let field = fields
            .iter_mut()
            .find(|field| field.field.ident.as_ref() == Some(name));
        match field {
            None => errors.report(name, "this struct has no field of that name"),
            Some(field) if field.rule.is_some() => errors.report(
                name,
                "this field already has a representation rule; a field takes one",
            ),
            Some(field) => field.rule = Some(FieldRule::Skip),
        }
    }
}

/// Reports a `skip(…)` list on an item that is not a struct with named fields.
fn reject_skip_list(container: &ContainerAttributes, errors: &mut Errors) {
    if let Some(first_field) = container.skipped_fields.first() {
        errors.report(
            first_field,
            "`skip(…)` on the item applies to a struct with named fields",
        );
    }
}

/// Plans every named field of a struct or of a struct-like case.
fn plan_named_fields<'input>(
    fields: &'input FieldsNamed,
    site: FieldSite,
    errors: &mut Errors,
) -> Vec<FieldPlan<'input>> {
    let mut field_plans = Vec::with_capacity(fields.named.len());
    let numbered_fields = fields.named.iter().enumerate();
    for (position, field) in numbered_fields {
        let field_plan = FieldPlan::plan(field, position, site, errors);
        field_plans.push(field_plan);
    }
    field_plans
}

impl<'input> FieldPlan<'input> {
    /// Plans `field`, the `position`-th of its parent, and reports a rule that
    /// does not apply at `site`.
    fn plan(field: &'input Field, position: usize, site: FieldSite, errors: &mut Errors) -> Self {
        let attributes = FieldAttributes::parse(&field.attrs, errors);

        let has_own_name = matches!(site, FieldSite::StructField | FieldSite::CaseField);
        let name = match &field.ident {
            Some(ident) if has_own_name => Some(kebab_name(ident, attributes.name.as_ref())),
            _ => {
                if let Some(declared_name) = &attributes.name {
                    errors.report(declared_name, "this field has no WIT name of its own");
                }
                None
            }
        };

        if let Some(declared) = &attributes.rule {
            let takes_whole_value = matches!(
                declared.rule,
                FieldRule::Into {
                    function: Some(_),
                    ..
                }
            );
            if takes_whole_value && site != FieldSite::StructField {
                errors.report(
                    &declared.declared_by,
                    "`with` applies to struct fields; inside an enum case use `into` alone \
                     or `display`",
                );
            }
            if matches!(declared.rule, FieldRule::Skip) && site == FieldSite::Unnamed {
                errors.report(&declared.declared_by, "`skip` applies only to named fields");
            }
        }

        let binding = match &field.ident {
            Some(ident) => ident.clone(),
            None => format_ident!("field_{position}"),
        };
        Self {
            field,
            binding,
            name,
            is_renamed: attributes.name.is_some(),
            rule: attributes.rule.map(|declared| declared.rule),
            map: None,
        }
    }

    /// Returns whether `skip` keeps the field out of the contract.
    fn is_skipped(&self) -> bool {
        matches!(self.rule, Some(FieldRule::Skip))
    }
}

impl<'input> CasePlan<'input> {
    /// Plans `variant` and its payload.
    fn plan(variant: &'input Variant, errors: &mut Errors) -> Self {
        let attributes = VariantAttributes::parse(&variant.attrs, errors);
        let name = kebab_name(&variant.ident, attributes.name.as_ref());

        let payload = match &variant.fields {
            Fields::Named(fields) => {
                let field_plans = plan_named_fields(fields, FieldSite::CaseField, errors);
                let has_exported_field = field_plans.iter().any(|field| !field.is_skipped());
                if !has_exported_field {
                    errors.report(fields, "a WIT record needs at least one field");
                }
                CasePayload::Record {
                    name: attributes.payload,
                    fields: field_plans,
                }
            }
            Fields::Unnamed(fields) => {
                reject_payload_name(&attributes, errors);
                if fields.unnamed.is_empty() {
                    errors.report(
                        variant,
                        "an empty tuple variant carries nothing; write a unit variant",
                    );
                }
                let mut field_plans = Vec::with_capacity(fields.unnamed.len());
                let numbered_fields = fields.unnamed.iter().enumerate();
                for (position, field) in numbered_fields {
                    let field_plan = FieldPlan::plan(field, position, FieldSite::Unnamed, errors);
                    field_plans.push(field_plan);
                }
                CasePayload::Tuple(field_plans)
            }
            Fields::Unit => {
                reject_payload_name(&attributes, errors);
                CasePayload::Unit
            }
        };
        Self {
            variant,
            name,
            is_renamed: attributes.name.is_some(),
            payload,
        }
    }
}

/// Reports `payload = "…"` on a case that has no payload record.
fn reject_payload_name(variant_attributes: &VariantAttributes, errors: &mut Errors) {
    if let Some(payload) = &variant_attributes.payload {
        errors.report(payload, "`payload` applies only to struct-like variants");
    }
}
