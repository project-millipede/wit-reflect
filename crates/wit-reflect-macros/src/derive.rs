//! Expansion of `#[derive(WitType)]`.
//!
//! The item is first turned into a plan: its exported fields and cases with
//! their representation rules. Two things are generated from that one plan,
//! the reflection (`WitType`) and the lowering (`Lower`), so the generated WIT
//! and the generated conversion cannot disagree about a field.
//!
//! Unsupported shapes are rejected while planning, at the declaration.

use proc_macro2::{TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{
    Data, DataEnum, DataStruct, DeriveInput, Field, Fields, FieldsNamed, Generics, Ident, LitStr,
    Path, Variant, WherePredicate, parse_quote,
};

use crate::attributes::{
    ComputedField, ContainerAttributes, Errors, FieldAttributes, FieldRule, VariantAttributes,
};
use crate::names::{kebab_name, public_path, registration, runtime_path, with_docs};
use crate::setting;

/// Expands `#[derive(WitType)]` on `input`.
///
/// # Steps
///
/// 1. Parse the `#[wit(...)]` attributes and reject what no WIT type can
///    express: lifetime parameters and a field that contains the item.
/// 2. Plan the shape once, and route every field without a rule through the
///    item's representation map, if it has one.
/// 3. Generate the parts that do not depend on the plan: the conversion from
///    a `remote` type and the registration in a named interface.
/// 4. Stop with every error collected so far, so one compilation reports them
///    all.
/// 5. Generate the reflection and the lowering from the same plan, and decide
///    whether the type may cross unchanged.
/// 6. Emit the `WitType` and `Lower` implementations with the other parts.
///
/// # Errors
///
/// Returns the combined errors of every unsupported attribute, field or shape.
pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let mut errors = Errors::default();

    // 1. Attributes, and the shapes no WIT type can express.
    let container = ContainerAttributes::parse(&input.attrs, &mut errors);
    let runtime = runtime_path(container.crate_path.as_ref());
    reject_lifetimes(&input.generics, &mut errors);

    // 2. One plan for reflection and lowering.
    let mut shape = Shape::plan(input, &container, &mut errors);
    if let Some(planned_shape) = &shape {
        reject_self_reference(planned_shape, &input.ident, &mut errors);
    }
    let map = item_map(input, &container, &mut errors);
    if let Some(planned_shape) = &mut shape {
        if let Some(map) = &map {
            planned_shape.route_through_map(map);
        }
    }

    // 3. The parts that do not depend on the plan.
    let remote_conversion = match &container.remote {
        Some(remote) => remote_conversion(input, remote, &mut errors),
        None => TokenStream::new(),
    };
    let registration =
        interface_registration(input, &container, &runtime, &quote! { define }, &mut errors);

    // 4. Every error of the item at once.
    errors.finish()?;
    let Some(shape) = shape else {
        // Planning reports an error whenever it yields no shape.
        return Err(syn::Error::new_spanned(
            &input.ident,
            "this item has no WIT representation",
        ));
    };

    // 5. Reflection and lowering from the same plan.
    let name = kebab_name(&input.ident, container.name.as_ref());
    let docs = with_docs(&input.attrs);
    let ident = &input.ident;
    let lower = quote! { #runtime::lower };
    let crossing = Crossing::of(input, &container, &shape);
    let details = crossing.reflected_details(docs, ident, &container, &runtime);
    let reflection = shape.reflection(&name, &details, &container, &runtime);
    let CrossingCode {
        passage,
        parts,
        body,
        identity_assembly,
    } = crossing.code(&shape, ident, &container, &runtime, map.as_ref());

    // 6. The implementations and the other parts.
    let tracked_manifest = setting::tracked_manifest();
    let reflected_generics = with_bounds(&input.generics, &quote! { #runtime::WitType });
    let (reflect_impl, type_generics, reflect_where) = reflected_generics.split_for_impl();
    let lowered_generics = with_bounds(&input.generics, &quote! { #lower::Lower });
    let (lower_impl, _, lower_where) = lowered_generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #reflect_impl #runtime::WitType for #ident #type_generics #reflect_where {
            fn wit_type(graph: &mut #runtime::TypeGraph) -> #runtime::Type {
                #reflection
            }
        }

        #[automatically_derived]
        impl #lower_impl #lower::Lower for #ident #type_generics #lower_where {
            type Passage = #passage;
            type Parts = #parts;

            fn lower(self) -> Self::Parts {
                #body
            }
        }

        #identity_assembly

        #remote_conversion

        #registration

        #tracked_manifest
    })
}

/// Returns the registration that declares the type in the interface it names,
/// if it names one. `declare` is the builder function that takes the type.
pub(crate) fn interface_registration(
    input: &DeriveInput,
    container: &ContainerAttributes,
    runtime: &Path,
    declare: &TokenStream,
    errors: &mut Errors,
) -> TokenStream {
    let Some(interface) = &container.interface else {
        return TokenStream::new();
    };
    if !input.generics.params.is_empty() {
        errors.report(
            interface,
            "a generic type has one definition for each instantiation, so it cannot \
             name an interface; each instantiation is defined where it is used",
        );
        return TokenStream::new();
    }
    let ident = &input.ident;
    let item_name = ident.to_string();
    registration(
        runtime,
        &item_name,
        &quote! { schema.interface(#interface).#declare::<#ident>(); },
    )
}

/// Returns the representation map the item's fields are looked up in, if any:
/// the one the item names, or else the one the crate's manifest names.
///
/// The lookup is a constant expression, which cannot mention a type
/// parameter. A generic item therefore uses no map. Naming one on it is an
/// error, so that its fields are not silently left out; the crate's map just
/// does not reach it.
fn item_map(
    input: &DeriveInput,
    container: &ContainerAttributes,
    errors: &mut Errors,
) -> Option<Path> {
    let is_generic = !input.generics.params.is_empty();
    match (&container.map, is_generic) {
        (Some(map), true) => {
            errors.report(
                map,
                "a generic item cannot use a map: its field types may be type parameters; \
                 put a rule on the fields that need one",
            );
            None
        }
        (Some(map), false) => Some(map.clone()),
        (None, true) => None,
        (None, false) => match setting::crate_map() {
            Ok(crate_map) => crate_map,
            Err(message) => {
                errors.report(&input.ident, message);
                None
            }
        },
    }
}

/// Returns the field's wire form as the map decides it:
/// `<Is<{…}> as Choose<Map, F>>`.
///
/// The constant asks whether the map has an entry for the field's type. The
/// answer selects the entry or the type itself. The tokens carry the field
/// type's location, so a type without either is reported at the field.
fn selection(map: &Path, field_type: &syn::Type, runtime: &Path) -> TokenStream {
    quote_spanned! {field_type.span()=>
        <#runtime::lower::Is<{
            #[allow(unused_imports, reason = "used only when the inherent constant is absent")]
            use #runtime::rule::NotDeclared as _;
            <#runtime::rule::Declared<#map, #field_type>>::BY_MAP
        }> as #runtime::rule::Choose<#map, #field_type>>
    }
}

/// How the derive lets a type cross, from what it can see on the item alone.
enum Crossing<'input> {
    /// Taken apart and assembled into the binding's own type.
    Converted,
    /// A record, or an enum of unit cases, that the binding can use itself
    /// if the type is `Clone` and `Debug` and every one of these field
    /// types crosses unchanged. The compiler decides both.
    Plain(Vec<&'input syn::Type>),
}

impl<'input> Crossing<'input> {
    /// Decides from the item alone whether it may cross unchanged.
    ///
    /// A type may cross unchanged only if the binding could use it as it is:
    /// public, without parameters, with the shape and names its WIT definition
    /// has, and with no rule that changes a value.
    fn of(
        input: &'input DeriveInput,
        container: &ContainerAttributes,
        shape: &Shape<'input>,
    ) -> Self {
        let is_public = matches!(input.vis, syn::Visibility::Public(_));
        let changes_shape = container.convert.is_some()
            || container.remote.is_some()
            || !container.computed_fields.is_empty();
        if !is_public || changes_shape || !input.generics.params.is_empty() {
            return Self::Converted;
        }
        match shape {
            Shape::Record(fields) if fields.iter().all(FieldPlan::is_stored_as_declared) => {
                let mut field_types = Vec::with_capacity(fields.len());
                for field in fields {
                    field_types.push(&field.field.ty);
                }
                Self::Plain(field_types)
            }
            Shape::Enum(cases) if cases.iter().all(CasePlan::is_plain_unit) => {
                Self::Plain(Vec::new())
            }
            Shape::Record(_) | Shape::Transparent(_) | Shape::Enum(_) => Self::Converted,
        }
    }

    /// Returns the documentation of the reflected definition, followed by where
    /// the component crate names the type if it crosses unchanged.
    ///
    /// Whether it does is known only once its field types are resolved, so the
    /// generated code asks the type's own passage.
    fn reflected_details(
        &self,
        docs: TokenStream,
        ident: &Ident,
        container: &ContainerAttributes,
        runtime: &Path,
    ) -> TokenStream {
        match self {
            Self::Converted => docs,
            Self::Plain(_) => {
                let lower = quote! { #runtime::lower };
                let owner_path = owner_path(ident, container);
                quote! {
                    #docs
                    .unchanged_at(
                        if <<Self as #lower::Lower>::Passage as #lower::Passage>::UNCHANGED {
                            ::core::option::Option::Some(#owner_path)
                        } else {
                            ::core::option::Option::None
                        },
                    )
                }
            }
        }
    }

    /// Returns the members of the `Lower` implementation, and the assembly a
    /// plain type needs when a converted parent holds it.
    ///
    /// # Steps
    ///
    /// 1. A converted type lowers `self` into its parts; nothing else is
    ///    needed.
    /// 2. A plain type lowers a whole value the same way, but only if its
    ///    passage says so.
    /// 3. The passage is `Unchanged` only if the bindings can use the type and
    ///    every field type crosses unchanged; the compiler evaluates it.
    /// 4. `Parts` and `lower` follow the passage: the value itself, or its
    ///    parts.
    /// 5. A converted parent assembles a field of this type from the value
    ///    itself, through the identity assembly.
    fn code(
        &self,
        shape: &Shape<'_>,
        ident: &Ident,
        container: &ContainerAttributes,
        runtime: &Path,
        map: Option<&Path>,
    ) -> CrossingCode {
        let lower = quote! { #runtime::lower };
        // 1. A converted type.
        let Self::Plain(field_types) = self else {
            let receiver = quote! { self };
            let Lowering { parts, body } = shape.lowering(container, runtime, &receiver);
            return CrossingCode {
                passage: quote! { #lower::Converted },
                parts,
                body,
                identity_assembly: TokenStream::new(),
            };
        };

        // 2. A plain type's lowering, used only when it is converted after all.
        let whole = format_ident!("__wit_whole");
        let Lowering { parts, body } = shape.lowering(container, runtime, &quote! { #whole });
        // 3. The bindings must be able to use the type itself, which no macro
        // can see: `BY_BINDINGS` is the inherent constant if the type is `Clone`
        // and `Debug`, otherwise the default of the imported trait.
        let usable = quote! {
            <#lower::Is<{
                #[allow(unused_imports, reason = "used only when the inherent constant is absent")]
                use #lower::NotUsable as _;
                <#lower::Usable<#ident>>::BY_BINDINGS
            }> as #lower::Answer>::Passage
        };
        // Unchanged only if every field type is, too.
        let mut passage = usable;
        let field_types_from_last = field_types.iter().rev();
        for field_type in field_types_from_last {
            let field_passage = match map {
                Some(map) => {
                    let selection = selection(map, field_type, runtime);
                    quote_spanned! {field_type.span()=> #selection::Passage }
                }
                None => quote! { <#field_type as #lower::Lower>::Passage },
            };
            passage = quote! { <#field_passage as #lower::Passage>::And<#passage> };
        }
        // 4. and 5. The members that follow the passage, and the identity
        // assembly.
        CrossingCode {
            passage,
            parts: quote! { <Self::Passage as #lower::Passage>::Crossing<Self, #parts> },
            // The closure states its result, which the return type no longer
            // determines once it depends on the passage.
            body: quote! {
                <Self::Passage as #lower::Passage>::cross(self, |#whole: Self| -> #parts { #body })
            },
            // A converted parent assembles a field of this type from the value
            // itself.
            identity_assembly: quote! {
                #[automatically_derived]
                impl #lower::FromParts<#ident> for #ident {
                    fn from_parts(parts: #ident) -> Self {
                        parts
                    }
                }
            },
        }
    }
}

/// What [`Crossing::code`] contributes to the expansion.
struct CrossingCode {
    /// The associated `Passage` type.
    passage: TokenStream,
    /// The associated `Parts` type.
    parts: TokenStream,
    /// The body of `lower`.
    body: TokenStream,
    /// `impl FromParts<Self> for Self`, or nothing for a converted type.
    identity_assembly: TokenStream,
}

/// Returns the path at which the component crate names the type: `path = …` if
/// given, otherwise the owner crate's root.
fn owner_path(ident: &Ident, container: &ContainerAttributes) -> TokenStream {
    public_path(container.public_path.as_ref(), ident, None)
}

/// Reports every lifetime parameter: a boundary value owns its data, so its
/// type has none.
pub(crate) fn reject_lifetimes(generics: &Generics, errors: &mut Errors) {
    for lifetime in generics.lifetimes() {
        errors.report(
            lifetime,
            "a WIT boundary value must own its data; remove the lifetime parameter",
        );
    }
}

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
fn reject_self_reference(shape: &Shape<'_>, item: &Ident, errors: &mut Errors) {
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

    for (position, tree) in trees.iter().enumerate() {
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

/// Returns `generics` with `bound` required of every type parameter.
///
/// # Examples
///
/// ```text
/// <K, V: Clone> where K: Ord   + bound `WitType`
///   -> <K, V: Clone> where K: Ord, K: WitType, V: WitType
/// ```
pub(crate) fn with_bounds(generics: &Generics, bound: &TokenStream) -> Generics {
    let mut bounded = generics.clone();
    let where_clause = bounded.make_where_clause();
    for type_parameter in generics.type_params() {
        let ident = &type_parameter.ident;
        let predicate: WherePredicate = parse_quote!(#ident: #bound);
        where_clause.predicates.push(predicate);
    }
    bounded
}

/// What the item exports, decided once for reflection and lowering.
enum Shape<'input> {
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
struct FieldPlan<'input> {
    field: &'input Field,
    /// The variable that holds the field once the value is taken apart.
    binding: Ident,
    /// The WIT field name. `None` for an unnamed field.
    name: Option<LitStr>,
    /// Whether `name = "…"` replaces the name derived from the identifier.
    is_renamed: bool,
    rule: Option<FieldRule>,
    /// The representation map a field without a rule is looked up in.
    map: Option<Path>,
}

/// One enum case as reflection and lowering both see it.
struct CasePlan<'input> {
    variant: &'input Variant,
    name: LitStr,
    /// Whether `name = "…"` replaces the name derived from the identifier.
    is_renamed: bool,
    payload: CasePayload<'input>,
}

/// What an enum case carries.
enum CasePayload<'input> {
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

/// The associated `Parts` type and the body of `lower`.
struct Lowering {
    parts: TokenStream,
    body: TokenStream,
}

impl<'input> Shape<'input> {
    /// Returns `None` after reporting why the item cannot be exported.
    fn plan(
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
    fn route_through_map(&mut self, map: &Path) {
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
        let (Some(field), None) = (fields.next(), fields.next()) else {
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
        match (container.computed_fields.is_empty(), &container.cases) {
            (true, Some(cases)) => errors.report(
                cases,
                "`cases` names the field that holds the cases of an enum with computed \
                 fields; this enum has none",
            ),
            (false, None) => errors.report(
                &input.ident,
                "an enum with computed fields is exported as a record; \
                 name the field that holds its cases with `cases = \"…\"`",
            ),
            (true, None) | (false, Some(_)) => {}
        }

        let mut case_plans = Vec::with_capacity(data.variants.len());
        for variant in &data.variants {
            let case_plan = CasePlan::plan(variant, errors);
            case_plans.push(case_plan);
        }
        Some(Self::Enum(case_plans))
    }

    /// Returns the body of `wit_type`.
    fn reflection(
        &self,
        name: &LitStr,
        docs: &TokenStream,
        container: &ContainerAttributes,
        runtime: &Path,
    ) -> TokenStream {
        match self {
            Self::Record(fields) => {
                let mut field_definitions = computed_field_definitions(container, runtime);
                field_definitions.extend(record_field_definitions(fields, runtime));
                quote! {
                    graph.define::<Self>(|graph| {
                        #runtime::TypeDef::record(#name, ::std::vec![#(#field_definitions),*]) #docs
                    })
                }
            }
            Self::Transparent(field) => field.reflection(runtime),
            Self::Enum(cases) => enum_reflection(cases, name, docs, container, runtime),
        }
    }

    /// Returns the `Parts` type and the body of `lower` for the value named
    /// `whole`.
    ///
    /// Functions of the whole value, for computed fields and `with` rules,
    /// run first because they borrow the value that is then taken apart.
    fn lowering(
        &self,
        container: &ContainerAttributes,
        runtime: &Path,
        whole: &TokenStream,
    ) -> Lowering {
        let lower = quote! { #runtime::lower };
        let computed = ComputedParts::plan(container, runtime, whole);

        match self {
            Self::Record(fields) => {
                // The computed parts are taken apart and moved, not copied.
                let ComputedParts {
                    computations,
                    types: mut part_types,
                    values: mut part_values,
                } = computed;
                for field in exported_fields(fields) {
                    let field_parts_type = field.parts_type(runtime);
                    part_types.push(field_parts_type);
                    let field_value = field.lowered(runtime);
                    part_values.push(field_value);
                }

                let mut field_computations = Vec::new();
                for field in fields {
                    let computation = field.computation(whole);
                    if let Some(computation) = computation {
                        field_computations.push(computation);
                    }
                }
                let patterns = fields.iter().map(FieldPlan::named_pattern);
                let part_list_type = nested_list(&part_types);
                let part_list = nested_list(&part_values);
                Lowering {
                    parts: quote! { #lower::Fields<#part_list_type> },
                    body: quote! {
                        #(#computations)*
                        #(#field_computations)*
                        let Self { #(#patterns),* } = #whole;
                        #lower::Fields(#part_list)
                    },
                }
            }
            Self::Transparent(field) => {
                let pattern = if field.field.ident.is_some() {
                    let named_pattern = field.named_pattern();
                    quote! { Self { #named_pattern } }
                } else {
                    let binding = &field.binding;
                    quote! { Self(#binding) }
                };
                let value = field.lowered(runtime);
                Lowering {
                    parts: field.parts_type(runtime),
                    body: quote! {
                        let #pattern = #whole;
                        #value
                    },
                }
            }
            Self::Enum(cases) => enum_lowering(cases, computed, container, runtime, whole),
        }
    }
}

/// Returns the body of `wit_type` for an enum: a record of its cases when it
/// has computed fields, an `enum` when no case carries data, a `variant`
/// otherwise.
///
/// # Steps
///
/// 1. With computed fields, define a record that holds the cases.
/// 2. With no case that carries data, define an `enum`.
/// 3. Otherwise define a `variant`.
fn enum_reflection(
    cases: &[CasePlan<'_>],
    name: &LitStr,
    docs: &TokenStream,
    container: &ContainerAttributes,
    runtime: &Path,
) -> TokenStream {
    // 1. An enum with computed fields is a record that holds its cases.
    if let Some(cases_field) = &container.cases {
        let leading_fields = computed_field_definitions(container, runtime);
        let case_definitions = variant_case_definitions(cases, runtime);
        return quote! {
            graph.define::<Self>(|graph| {
                #runtime::TypeDef::record_of_cases(
                    #name,
                    ::std::vec![#(#leading_fields),*],
                    #cases_field,
                    ::std::vec![#(#case_definitions),*],
                ) #docs
            })
        };
    }

    // 2. An enum whose cases carry no data is a WIT `enum`.
    let mut has_only_unit_cases = true;
    for case in cases {
        if !matches!(case.payload, CasePayload::Unit) {
            has_only_unit_cases = false;
        }
    }
    if has_only_unit_cases {
        let mut case_definitions = Vec::with_capacity(cases.len());
        for case in cases {
            let case_name = &case.name;
            let case_docs = with_docs(&case.variant.attrs);
            let case_definition = quote! { #runtime::EnumCase::new(#case_name) #case_docs };
            case_definitions.push(case_definition);
        }
        // No field type is reflected, so the closure's graph is unused.
        return quote! {
            graph.define::<Self>(|_| {
                #runtime::TypeDef::enumeration(
                    #name,
                    ::std::vec![#(#case_definitions),*],
                ) #docs
            })
        };
    }

    // 3. Every other enum is a WIT `variant`.
    let case_definitions = variant_case_definitions(cases, runtime);
    quote! {
        graph.define::<Self>(|graph| {
            #runtime::TypeDef::variant(
                #name,
                ::std::vec![#(#case_definitions),*],
            ) #docs
        })
    }
}

/// Returns the `Case::new(..)` expression of every case, in declaration order.
fn variant_case_definitions(cases: &[CasePlan<'_>], runtime: &Path) -> Vec<TokenStream> {
    let mut case_definitions = Vec::with_capacity(cases.len());
    for case in cases {
        let case_definition = case.definition(runtime);
        case_definitions.push(case_definition);
    }
    case_definitions
}

/// Returns the `Parts` type and the body of `lower` for an enum: the selected
/// case, preceded by the computed fields when the enum has any.
///
/// # Steps
///
/// 1. Build the choice type: one `Either` per case, from the last case to the
///    first.
/// 2. Build one `match` arm per case and select the case with them.
/// 3. With computed fields, put them before the cases in a record.
fn enum_lowering(
    cases: &[CasePlan<'_>],
    computed: ComputedParts,
    container: &ContainerAttributes,
    runtime: &Path,
    whole: &TokenStream,
) -> Lowering {
    let lower = quote! { #runtime::lower };

    // 1. The choice type nests one `Either` per case, built from the last
    //    case to the first: `Either<First, Either<Second, Never>>`.
    let mut choice_type = quote! { #lower::Never };
    let cases_from_last = cases.iter().rev();
    for case in cases_from_last {
        let case_part = case.parts_type(runtime);
        choice_type = quote! { #lower::Either<#case_part, #choice_type> };
    }

    // 2. One `match` arm per case selects its position in that choice.
    let mut arms = Vec::with_capacity(cases.len());
    let numbered_cases = cases.iter().enumerate();
    for (position, case) in numbered_cases {
        let arm = case.arm(position, runtime);
        arms.push(arm);
    }
    let selected_case = quote! {
        #lower::Cases(match #whole {
            #(#arms,)*
        })
    };
    if container.cases.is_none() {
        return Lowering {
            parts: quote! { #lower::Cases<#choice_type> },
            body: selected_case,
        };
    }

    // 3. With computed fields: a record of those fields followed by the cases.
    let ComputedParts {
        computations,
        types: mut part_types,
        values: mut part_values,
    } = computed;
    let cases_type = quote! { #lower::Cases<#choice_type> };
    part_types.push(cases_type);
    let cases_value = quote! { __wit_cases };
    part_values.push(cases_value);
    let part_list_type = nested_list(&part_types);
    let part_list = nested_list(&part_values);
    Lowering {
        parts: quote! { #lower::Fields<#part_list_type> },
        body: quote! {
            #(#computations)*
            let __wit_cases = #selected_case;
            #lower::Fields(#part_list)
        },
    }
}

/// The parts of a container's computed fields, in declaration order.
struct ComputedParts {
    /// `let` statements evaluating each function on the whole value.
    computations: Vec<TokenStream>,
    types: Vec<TokenStream>,
    values: Vec<TokenStream>,
}

impl ComputedParts {
    /// Plans the parts of every computed field of `container`, evaluated on
    /// the value named `whole`.
    fn plan(container: &ContainerAttributes, runtime: &Path, whole: &TokenStream) -> Self {
        let mut computations = Vec::new();
        let mut types = Vec::new();
        let mut values = Vec::new();
        for (position, computed_field) in container.computed_fields.iter().enumerate() {
            let ComputedField {
                wire_type,
                function,
                ..
            } = computed_field;
            let variable = format_ident!("__wit_computed_{position}");
            computations.push(quote! { let #variable: #wire_type = (#function)(&#whole); });
            types.push(quote! { <#wire_type as #runtime::lower::Lower>::Parts });
            values.push(quote! { #runtime::lower::Lower::lower(#variable) });
        }
        Self {
            computations,
            types,
            values,
        }
    }
}

/// Returns the fields that are exported, in declaration order.
fn exported_fields<'plans, 'input>(
    fields: &'plans [FieldPlan<'input>],
) -> impl Iterator<Item = &'plans FieldPlan<'input>> {
    fields.iter().filter(|field| !field.is_skipped())
}

/// Nests `items` as `(first, (second, ()))`, the same syntax for a list of
/// types and of values.
///
/// # Examples
///
/// ```text
/// [a, b, c] -> (a, (b, (c, ())))
/// []        -> ()
/// ```
fn nested_list(items: &[TokenStream]) -> TokenStream {
    let mut list = quote! { () };
    let items_from_last = items.iter().rev();
    for item in items_from_last {
        list = quote! { (#item, #list) };
    }
    list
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

/// Returns `Field::new(..)` expressions for the exported fields, in order.
fn record_field_definitions(fields: &[FieldPlan<'_>], runtime: &Path) -> Vec<TokenStream> {
    let mut field_definitions = Vec::new();
    for field in exported_fields(fields) {
        let name = &field.name;
        let wire_type = field.reflection(runtime);
        let docs = with_docs(&field.field.attrs);
        let field_definition = quote! { #runtime::Field::new(#name, #wire_type) #docs };
        field_definitions.push(field_definition);
    }
    field_definitions
}

/// Returns `Field::new(..)` expressions for the container's computed fields.
fn computed_field_definitions(container: &ContainerAttributes, runtime: &Path) -> Vec<TokenStream> {
    let mut field_definitions = Vec::with_capacity(container.computed_fields.len());
    for computed_field in &container.computed_fields {
        let ComputedField {
            name,
            wire_type,
            function,
        } = computed_field;
        let field_definition = quote! {
            #runtime::Field::new(
                #name,
                #runtime::rule::computed::<Self, #wire_type>(#function, graph),
            )
        };
        field_definitions.push(field_definition);
    }
    field_definitions
}

impl<'input> FieldPlan<'input> {
    /// Plans `field`, the `position`-th of its parent, and reports a rule that
    /// does not apply at `site`.
    fn plan(field: &'input Field, position: usize, site: FieldSite, errors: &mut Errors) -> Self {
        let attributes = FieldAttributes::parse(&field.attrs, errors);

        let name = match (&field.ident, site) {
            (Some(ident), FieldSite::StructField | FieldSite::CaseField) => {
                Some(kebab_name(ident, attributes.name.as_ref()))
            }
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

    /// Returns the field's wire form as its map decides it, for a field that
    /// has one.
    fn selection(&self, runtime: &Path) -> Option<TokenStream> {
        let map = self.map.as_ref()?;
        Some(selection(map, &self.field.ty, runtime))
    }

    /// Returns whether `skip` keeps the field out of the contract.
    fn is_skipped(&self) -> bool {
        matches!(self.rule, Some(FieldRule::Skip))
    }

    /// Returns whether the binding could read this field from the owner type
    /// itself: public, under the name its WIT field has, and with no rule.
    fn is_stored_as_declared(&self) -> bool {
        let is_public = matches!(self.field.vis, syn::Visibility::Public(_));
        // A raw identifier is a keyword, which the binding spells differently.
        let is_keyword = self.binding.to_string().starts_with("r#");
        is_public && !is_keyword && !self.is_renamed && self.rule.is_none()
    }

    /// Returns the expression reflecting the field's wire type.
    ///
    /// Each rule calls the runtime function whose bounds state the rule's
    /// requirements, so an unsatisfiable rule fails at the field's type.
    fn reflection(&self, runtime: &Path) -> TokenStream {
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => quote_spanned! {field_type.span()=>
                    <#selection::Wire as #runtime::WitType>::wit_type(graph)
                },
                None => quote! { <#field_type as #runtime::WitType>::wit_type(graph) },
            },
            Some(FieldRule::Display) => quote! { #runtime::rule::display::<#field_type>(graph) },
            Some(FieldRule::Widen) => quote! { #runtime::rule::widened::<#field_type>(graph) },
            Some(FieldRule::Into {
                wire_type,
                function: None,
            }) => quote! { #runtime::rule::converted::<#field_type, #wire_type>(graph) },
            Some(FieldRule::Into {
                wire_type,
                function: Some(function),
            }) => quote! { #runtime::rule::computed::<Self, #wire_type>(#function, graph) },
        }
    }

    /// Returns the type of the field's wire parts.
    fn parts_type(&self, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower::Lower };
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => {
                    quote_spanned! {field_type.span()=> <#selection::Wire as #lower>::Parts }
                }
                None => quote! { <#field_type as #lower>::Parts },
            },
            Some(FieldRule::Display) => quote! { ::std::string::String },
            Some(FieldRule::Widen) => quote! {
                <<#field_type as #runtime::rule::Widen>::Wire as #lower>::Parts
            },
            Some(FieldRule::Into { wire_type, .. }) => quote! { <#wire_type as #lower>::Parts },
        }
    }

    /// Returns the variable holding a `with` rule's value, computed from the
    /// whole value.
    fn computed_variable(&self) -> Ident {
        format_ident!("__wit_with_{}", self.binding)
    }

    /// Returns the statement evaluating a `with` rule before the value is taken
    /// apart.
    fn computation(&self, whole: &TokenStream) -> Option<TokenStream> {
        let Some(FieldRule::Into {
            wire_type,
            function: Some(function),
        }) = &self.rule
        else {
            return None;
        };
        let variable = self.computed_variable();
        Some(quote! { let #variable: #wire_type = (#function)(&#whole); })
    }

    /// Returns whether the stored field is read when lowering.
    fn is_read(&self) -> bool {
        !matches!(
            self.rule,
            Some(
                FieldRule::Skip
                    | FieldRule::Into {
                        function: Some(_),
                        ..
                    }
            )
        )
    }

    /// Returns the field in a struct pattern: bound by name, or ignored when
    /// unused.
    fn named_pattern(&self) -> TokenStream {
        let binding = &self.binding;
        if self.is_read() {
            quote! { #binding }
        } else {
            quote! { #binding: _ }
        }
    }

    /// Returns the field in a tuple pattern.
    fn unnamed_pattern(&self) -> TokenStream {
        let binding = &self.binding;
        if self.is_read() {
            quote! { #binding }
        } else {
            quote! { _ }
        }
    }

    /// Returns the expression producing the field's wire parts from its
    /// binding.
    fn lowered(&self, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower::Lower };
        let binding = &self.binding;
        let field_type = &self.field.ty;
        match &self.rule {
            None | Some(FieldRule::Skip) => match self.selection(runtime) {
                Some(selection) => quote_spanned! {field_type.span()=>
                    #lower::lower(#selection::choose(#binding))
                },
                None => quote! { #lower::lower(#binding) },
            },
            Some(FieldRule::Display) => quote! { ::std::string::ToString::to_string(&#binding) },
            Some(FieldRule::Widen) => quote! {
                #lower::lower(<#field_type as #runtime::rule::Widen>::widen(#binding))
            },
            Some(FieldRule::Into {
                wire_type,
                function: None,
            }) => quote! {
                #lower::lower(<#wire_type as ::core::convert::From<#field_type>>::from(#binding))
            },
            Some(FieldRule::Into {
                function: Some(_), ..
            }) => {
                let variable = self.computed_variable();
                quote! { #lower::lower(#variable) }
            }
        }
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

    /// Returns whether the binding could use this case of the owner enum
    /// itself.
    ///
    /// The binding lowers an enum by its discriminant, so an explicit
    /// discriminant would select another case without any compile error.
    fn is_plain_unit(&self) -> bool {
        matches!(self.payload, CasePayload::Unit)
            && self.variant.discriminant.is_none()
            && !self.is_renamed
    }

    /// Returns the `Case::new(..)` expression.
    fn definition(&self, runtime: &Path) -> TokenStream {
        let name = &self.name;
        let docs = with_docs(&self.variant.attrs);
        let payload = match &self.payload {
            CasePayload::Unit => quote! { #runtime::Payload::None },
            CasePayload::Tuple(fields) => {
                let mut element_types = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_type = field.reflection(runtime);
                    element_types.push(element_type);
                }
                match element_types.as_slice() {
                    [only_type] => quote! { #runtime::Payload::Type(#only_type) },
                    _ => quote! {
                        #runtime::Payload::Type(#runtime::Type::Tuple(
                            ::std::vec![#(#element_types),*]
                        ))
                    },
                }
            }
            CasePayload::Record {
                name: record_name,
                fields,
            } => {
                let record_name = match record_name {
                    Some(record_name) => quote! { ::core::option::Option::Some(#record_name) },
                    None => quote! { ::core::option::Option::None },
                };
                let field_definitions = record_field_definitions(fields, runtime);
                quote! {
                    #runtime::Payload::Record {
                        name: #record_name,
                        fields: ::std::vec![#(#field_definitions),*],
                    }
                }
            }
        };
        quote! { #runtime::Case::new(#name, #payload) #docs }
    }

    /// Returns the type of the case's payload parts. A unit case has the part
    /// `()`.
    fn parts_type(&self, runtime: &Path) -> TokenStream {
        match &self.payload {
            CasePayload::Unit => quote! { () },
            CasePayload::Tuple(fields) => {
                let mut element_parts = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_part = field.parts_type(runtime);
                    element_parts.push(element_part);
                }
                match element_parts.as_slice() {
                    [only_part] => only_part.clone(),
                    _ => quote! { (#(#element_parts,)*) },
                }
            }
            CasePayload::Record { fields, .. } => {
                let mut field_parts = Vec::new();
                for field in exported_fields(fields) {
                    let field_part = field.parts_type(runtime);
                    field_parts.push(field_part);
                }
                let part_list_type = nested_list(&field_parts);
                quote! { #runtime::lower::Fields<#part_list_type> }
            }
        }
    }

    /// Returns the `match` arm lowering this case, the `position`-th of its
    /// enum.
    fn arm(&self, position: usize, runtime: &Path) -> TokenStream {
        let lower = quote! { #runtime::lower };
        let case = &self.variant.ident;
        let (pattern, payload_parts) = match &self.payload {
            CasePayload::Unit => (quote! { Self::#case }, quote! { () }),
            CasePayload::Tuple(fields) => {
                let patterns = fields.iter().map(FieldPlan::unnamed_pattern);
                let mut element_values = Vec::with_capacity(fields.len());
                for field in fields {
                    let element_value = field.lowered(runtime);
                    element_values.push(element_value);
                }
                let payload_parts = match element_values.as_slice() {
                    [only_value] => only_value.clone(),
                    _ => quote! { (#(#element_values,)*) },
                };
                (quote! { Self::#case(#(#patterns),*) }, payload_parts)
            }
            CasePayload::Record { fields, .. } => {
                let patterns = fields.iter().map(FieldPlan::named_pattern);
                let mut field_values = Vec::new();
                for field in exported_fields(fields) {
                    let field_value = field.lowered(runtime);
                    field_values.push(field_value);
                }
                let part_list = nested_list(&field_values);
                (
                    quote! { Self::#case { #(#patterns),* } },
                    quote! { #lower::Fields(#part_list) },
                )
            }
        };

        // `Next(Next(This(parts)))` selects the case at `position`.
        let mut choice = quote! { #lower::Either::This(#payload_parts) };
        for _ in 0..position {
            choice = quote! { #lower::Either::Next(#choice) };
        }
        quote! { #pattern => #choice }
    }
}

/// Reports `payload = "…"` on a case that has no payload record.
fn reject_payload_name(variant_attributes: &VariantAttributes, errors: &mut Errors) {
    if let Some(payload) = &variant_attributes.payload {
        errors.report(payload, "`payload` applies only to struct-like variants");
    }
}

/// Returns `impl From<Foreign> for Local`, written so the compiler checks the
/// local declaration against the foreign type.
///
/// An enum is matched exhaustively and a struct is destructured completely. A
/// case or field that the foreign type adds, removes or retypes fails to
/// compile here.
fn remote_conversion(input: &DeriveInput, remote: &Path, errors: &mut Errors) -> TokenStream {
    if !input.generics.params.is_empty() {
        errors.report(
            &input.generics,
            "a remote declaration describes one concrete foreign type; remove the parameters",
        );
    }

    let conversion = match &input.data {
        Data::Enum(data) => {
            let mut arms = Vec::with_capacity(data.variants.len());
            for variant in &data.variants {
                let case = &variant.ident;
                let shape = moved_fields(&variant.fields);
                let arm = quote! { #remote::#case #shape => Self::#case #shape };
                arms.push(arm);
            }
            quote! {
                match foreign {
                    #(#arms,)*
                }
            }
        }
        Data::Struct(data) => {
            let shape = moved_fields(&data.fields);
            quote! {
                let #remote #shape = foreign;
                Self #shape
            }
        }
        // Already reported: a union has no WIT representation.
        Data::Union(_) => TokenStream::new(),
    };

    let ident = &input.ident;
    quote! {
        #[automatically_derived]
        impl ::core::convert::From<#remote> for #ident {
            fn from(foreign: #remote) -> Self {
                #conversion
            }
        }
    }
}

/// Returns a pattern binding every field, which is also the expression moving
/// them.
fn moved_fields(fields: &Fields) -> TokenStream {
    match fields {
        Fields::Named(fields) => {
            let mut names = Vec::with_capacity(fields.named.len());
            for field in &fields.named {
                names.push(&field.ident);
            }
            quote! { { #(#names),* } }
        }
        Fields::Unnamed(fields) => {
            let mut bindings = Vec::with_capacity(fields.unnamed.len());
            for position in 0..fields.unnamed.len() {
                let binding = format_ident!("field_{position}");
                bindings.push(binding);
            }
            quote! { ( #(#bindings),* ) }
        }
        Fields::Unit => TokenStream::new(),
    }
}
