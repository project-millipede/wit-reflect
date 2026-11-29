//! Whether a derived type crosses unchanged, and the code that follows.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{DeriveInput, Ident, Path};

use crate::attributes::ContainerAttributes;
use crate::names::public_path;

use super::lowering::Lowering;
use super::plan::{CasePayload, CasePlan, FieldPlan, Shape};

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
pub(super) enum Crossing<'input> {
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
    pub(super) fn of(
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
    pub(super) fn reflected_details(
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
    pub(super) fn code(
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
        let whole_value = quote! { #whole };
        let Lowering { parts, body } = shape.lowering(container, runtime, &whole_value);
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
pub(super) struct CrossingCode {
    /// The associated `Passage` type.
    pub(super) passage: TokenStream,
    /// The associated `Parts` type.
    pub(super) parts: TokenStream,
    /// The body of `lower`.
    pub(super) body: TokenStream,
    /// `impl FromParts<Self> for Self`, or nothing for a converted type.
    pub(super) identity_assembly: TokenStream,
}

/// Returns the path at which the component crate names the type: `path = …` if
/// given, otherwise the owner crate's root.
fn owner_path(ident: &Ident, container: &ContainerAttributes) -> TokenStream {
    public_path(container.public_path.as_ref(), ident, None)
}

impl FieldPlan<'_> {
    /// Returns the field's wire form as its map decides it, for a field that
    /// has one.
    pub(super) fn selection(&self, runtime: &Path) -> Option<TokenStream> {
        let map = self.map.as_ref()?;
        Some(selection(map, &self.field.ty, runtime))
    }

    /// Returns whether the binding could read this field from the owner type
    /// itself: public, under the name its WIT field has, and with no rule.
    fn is_stored_as_declared(&self) -> bool {
        let is_public = matches!(self.field.vis, syn::Visibility::Public(_));
        // A raw identifier is a keyword, which the binding spells differently.
        let is_keyword = self.binding.to_string().starts_with("r#");
        is_public && !is_keyword && !self.is_renamed && self.rule.is_none()
    }
}

impl CasePlan<'_> {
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
}
