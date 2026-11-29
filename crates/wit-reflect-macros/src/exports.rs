//! Expansion of `#[exports]` on an `impl` block or on a trait.
//!
//! `#[export]` on a method cannot register the method. A registration is an
//! item of its own, and an attribute on a method can only add associated
//! items to its block. The attribute on the block sees the type and every
//! function, so it emits one registration for all exported ones.
//!
//! A function is exported when the attribute lists its name or the function
//! carries `#[export]` itself. A listed function is given that mark here, so
//! both forms are reflected and checked by the same code.
//!
//! On a trait the attribute registers functions of an interface that the
//! component crate implements.

use proc_macro2::{TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Ident, ImplItem, ImplItemFn, Item, ItemImpl, ItemTrait, LitStr, Meta, Path, Token,
    TraitItem, TraitItemFn, Type, parse_quote,
};

use crate::attributes::{Errors, parse_once};
use crate::export::reflected_function;
use crate::names::{companion_ident, public_path, registration, runtime_path};

/// `#[exports(...)]` arguments.
#[derive(Default)]
struct ExportsOptions {
    /// The functions named in the attribute, in the order written.
    listed: Vec<Ident>,
    /// `interface = "…"`: the interface that exports a trait's functions.
    interface: Option<LitStr>,
    /// `path = …`: where the component crate can name the type.
    public_path: Option<Path>,
    crate_path: Option<Path>,
}

impl ExportsOptions {
    /// Parses the arguments of `#[exports(...)]`: listed functions and
    /// options.
    fn parse(arguments: TokenStream) -> syn::Result<Self> {
        let mut options = Self::default();
        let parser = syn::meta::parser(|meta| {
            // An option has a value. A bare name is a function of the block,
            // also when the function is called `path`.
            let is_option = meta.input.peek(Token![=]);
            if !is_option {
                let function = meta.path.require_ident()?.clone();
                options.listed.push(function);
                Ok(())
            } else if meta.path.is_ident("interface") {
                let interface = parse_once(options.interface.is_some(), &meta)?;
                options.interface = Some(interface);
                Ok(())
            } else if meta.path.is_ident("path") {
                let public_path = parse_once(options.public_path.is_some(), &meta)?;
                options.public_path = Some(public_path);
                Ok(())
            } else if meta.path.is_ident("crate") {
                let crate_path = parse_once(options.crate_path.is_some(), &meta)?;
                options.crate_path = Some(crate_path);
                Ok(())
            } else {
                Err(meta.error("expected `interface = …`, `path = …` or `crate = …`"))
            }
        });
        parser.parse2(arguments)?;
        options.reject_repeated_functions()?;
        Ok(options)
    }

    /// Reports a function that the attribute lists more than once, at its
    /// second listing.
    ///
    /// Listing marks a function, so a second listing would otherwise be
    /// reported as a function that is listed and marked, or, on a trait,
    /// define its companion twice.
    fn reject_repeated_functions(&self) -> syn::Result<()> {
        let numbered_functions = self.listed.iter().enumerate();
        for (position, function) in numbered_functions {
            let earlier_functions = &self.listed[..position];
            if earlier_functions.contains(function) {
                let message = format!("`{function}` is listed more than once");
                let error = syn::Error::new_spanned(function, message);
                return Err(error);
            }
        }
        Ok(())
    }
}

/// A function of the block that is exported.
struct MarkedFunction<'block> {
    ident: &'block Ident,
    /// The `cfg` predicates under which the function is compiled and marked.
    conditions: Vec<TokenStream>,
}

/// Expands `#[exports(...)]` on an `impl` block or on a trait.
///
/// # Errors
///
/// Returns the combined errors of the arguments and of the item; any other
/// item is an error.
pub(crate) fn expand(arguments: TokenStream, item: &TokenStream) -> syn::Result<TokenStream> {
    let options = ExportsOptions::parse(arguments)?;
    let runtime = runtime_path(options.crate_path.as_ref());
    match syn::parse2(item.clone())? {
        Item::Impl(block) => expand_block(&options, block, &runtime),
        Item::Trait(declaration) => expand_trait(&options, &declaration, &runtime),
        other => Err(syn::Error::new_spanned(
            other,
            "`exports` applies to an `impl` block or to a trait",
        )),
    }
}

/// Expands `exports` on an inherent `impl` block: the functions of a resource.
///
/// # Steps
///
/// 1. Give each listed function the `#[export]` mark, so listed and marked
///    functions are reflected by the same code.
/// 2. Reject what no resource can export from: an `interface` option, a trait
///    implementation and a generic block.
/// 3. Find the resource's name and every marked function with the `cfg`
///    predicates it is compiled under.
/// 4. Stop with every error collected so far.
/// 5. Emit the block and one registration that exports each marked function
///    under its predicates.
fn expand_block(
    options: &ExportsOptions,
    mut block: ItemImpl,
    runtime: &Path,
) -> syn::Result<TokenStream> {
    let mut errors = Errors::default();
    // 1. Listed functions become marked ones.
    mark_listed_functions(&mut block, options, runtime, &mut errors);

    // 2. What no resource can export from.
    if let Some(interface) = &options.interface {
        errors.report(
            interface,
            "`interface` applies to a trait; a resource's functions are exported from \
             the resource's interface",
        );
    }
    if let Some((trait_path, _)) = &block.trait_ {
        errors.report(
            trait_path,
            "`exports` applies to an inherent `impl` block or to the declaration of a \
             trait, not to an implementation of one",
        );
    }
    if !block.generics.params.is_empty() {
        errors.report(
            &block.generics,
            "a generic `impl` block has no single resource to export from",
        );
    }
    // 3. The resource and its marked functions.
    let resource = resource_ident(&block.self_ty, &mut errors);
    let marked_functions = marked_functions(&block, &mut errors);
    if marked_functions.is_empty() {
        errors.report(
            &block.self_ty,
            "this block exports nothing; list its exported functions in `exports(…)` \
             or mark them with `#[export]`",
        );
    }
    // 4. Every error of the block at once.
    errors.finish()?;
    let Some(resource) = resource else {
        // `resource_ident` reports an error whenever it yields no name.
        return Err(syn::Error::new_spanned(
            &block.self_ty,
            "this type cannot export functions",
        ));
    };

    // 5. One registration for every marked function.
    let resource_type = &block.self_ty;
    let mut declarations = Vec::with_capacity(marked_functions.len());
    for function in &marked_functions {
        let companion = companion_ident(function.ident);
        let rust_path = public_path(options.public_path.as_ref(), resource, Some(function.ident));
        let conditions = &function.conditions;
        let condition = if conditions.is_empty() {
            TokenStream::new()
        } else {
            quote! { #[cfg(all(#(#conditions),*))] }
        };
        let declaration = quote! {
            #condition
            schema.resource_method::<#resource_type>(
                #runtime::Operation::new(<#resource_type>::#companion, #rust_path),
            );
        };
        declarations.push(declaration);
    }
    // Two blocks of one resource export different functions, so the
    // functions are part of what the registration is named by.
    let mut function_names = Vec::with_capacity(marked_functions.len());
    for function in &marked_functions {
        let function_name = function.ident.to_string();
        function_names.push(function_name);
    }
    let joined_names = function_names.join(",");
    let item_name = format!("{resource}::{joined_names}");
    let all_declarations = quote! { #(#declarations)* };
    let registration = registration(runtime, &item_name, &all_declarations);
    Ok(quote! {
        #block

        #registration
    })
}

/// Expands `exports` on a trait: the functions a component crate implements.
///
/// The owner crate declares the functions and the component crate implements
/// the trait for the `Component` type of its generated forwarding file. Each
/// listed function is exported from `interface` and called through the trait.
///
/// # Steps
///
/// 1. Require an interface and at least one listed function, and reject a
///    generic trait.
/// 2. For each listed function, find it in the trait, reject a receiver and
///    reflect its signature into a companion.
/// 3. Emit the trait, the companions and one registration, inside an anonymous
///    constant so the companions add no names to the crate.
fn expand_trait(
    options: &ExportsOptions,
    declaration: &ItemTrait,
    runtime: &Path,
) -> syn::Result<TokenStream> {
    let mut errors = Errors::default();
    // 1. The trait as a whole.
    if options.interface.is_none() {
        errors.report(
            &declaration.ident,
            "state the interface that exports this trait's functions: \
             `exports(interface = \"…\", …)`",
        );
    }
    if !declaration.generics.params.is_empty() {
        errors.report(
            &declaration.generics,
            "a generic trait has no single set of functions to export",
        );
    }
    if options.listed.is_empty() {
        errors.report(
            &declaration.ident,
            "this trait exports nothing; list its exported functions in `exports(…)`",
        );
    }

    // 2. Each listed function.
    let interface = options.interface.as_ref();
    let trait_path = public_path(options.public_path.as_ref(), &declaration.ident, None);
    let mut companions = Vec::new();
    let mut declarations = Vec::new();
    for listed in &options.listed {
        let function = trait_function(declaration, listed);
        let Some(function) = function else {
            errors.report(listed, "this trait has no function of that name");
            continue;
        };
        if let Some(receiver) = function.sig.receiver() {
            errors.report(
                receiver,
                "an exported function of a trait takes no `self`: the component implements \
                 the trait for the `Component` type of its generated forwarding",
            );
            continue;
        }
        let reflected = reflected_function(&function.sig, &function.attrs, runtime, &mut errors);
        let companion = companion_ident(listed);
        let function_suffix = format!(">::{listed}");
        let companion_function = quote! {
            #[allow(dead_code)]
            fn #companion(graph: &mut #runtime::TypeGraph) -> #runtime::Function {
                #reflected
            }
        };
        let declaration = quote! {
            schema.interface(#interface).function(#runtime::Operation::new(
                #companion,
                ::core::concat!("<Component as ", #trait_path, #function_suffix),
            ));
        };
        companions.push(companion_function);
        declarations.push(declaration);
    }
    errors.finish()?;

    // 3. The trait, its companions and the registration.
    let mut function_names = Vec::with_capacity(options.listed.len());
    for function in &options.listed {
        let function_name = function.to_string();
        function_names.push(function_name);
    }
    let joined_names = function_names.join(",");
    let item_name = format!("{}::{joined_names}", declaration.ident);
    let all_declarations = quote! { #(#declarations)* };
    let registration = registration(runtime, &item_name, &all_declarations);
    Ok(quote! {
        #declaration

        const _: () = {
            #(#companions)*

            #registration
        };
    })
}

/// Gives every function the attribute lists the `#[export]` mark.
///
/// From here on a listed function is handled like one marked by hand: the
/// mark reflects its signature and reports a signature that cannot be
/// exported at the function itself.
fn mark_listed_functions(
    block: &mut ItemImpl,
    options: &ExportsOptions,
    runtime: &Path,
    errors: &mut Errors,
) {
    let export_mark: Attribute = match &options.crate_path {
        Some(crate_path) => parse_quote!(#[#runtime::export(crate = #crate_path)]),
        None => parse_quote!(#[#runtime::export]),
    };
    for listed in &options.listed {
        let function = block_function(block, listed);
        let Some(function) = function else {
            errors.report(listed, "this block has no function of that name");
            continue;
        };
        let is_marked = function.attrs.iter().any(is_export_mark);
        if is_marked {
            errors.report(
                listed,
                "this function already carries a mark of its own; \
                 list it or mark it, not both",
            );
            continue;
        }
        function.attrs.insert(0, export_mark.clone());
    }
}

/// Returns the function of the trait that is named `name`, if it has one.
fn trait_function<'declaration>(
    declaration: &'declaration ItemTrait,
    name: &Ident,
) -> Option<&'declaration TraitItemFn> {
    for item in &declaration.items {
        if let TraitItem::Fn(function) = item {
            if function.sig.ident == *name {
                return Some(function);
            }
        }
    }
    None
}

/// Returns the function of the block that is named `name`, if it has one.
fn block_function<'block>(
    block: &'block mut ItemImpl,
    name: &Ident,
) -> Option<&'block mut ImplItemFn> {
    for item in &mut block.items {
        if let ImplItem::Fn(function) = item {
            if function.sig.ident == *name {
                return Some(function);
            }
        }
    }
    None
}

/// Returns the name of the type the block implements, when it is a plain path.
fn resource_ident<'block>(self_type: &'block Type, errors: &mut Errors) -> Option<&'block Ident> {
    let last_segment = match self_type {
        Type::Path(type_path) if type_path.qself.is_none() => type_path.path.segments.last(),
        _ => None,
    };
    let plain_segment = match last_segment {
        Some(segment) if segment.arguments.is_none() => Some(segment),
        _ => None,
    };
    match plain_segment {
        Some(segment) => Some(&segment.ident),
        None => {
            errors.report(
                self_type,
                "`exports` needs the resource's own name here, without type arguments",
            );
            None
        }
    }
}

/// Returns the functions of `block` that carry the `#[export]` mark, in the
/// order they are written.
fn marked_functions<'block>(
    block: &'block ItemImpl,
    errors: &mut Errors,
) -> Vec<MarkedFunction<'block>> {
    let mut marked_functions = Vec::new();
    for item in &block.items {
        let ImplItem::Fn(function) = item else {
            continue;
        };
        let Some(conditions) = export_conditions(function, errors) else {
            continue;
        };
        marked_functions.push(MarkedFunction {
            ident: &function.sig.ident,
            conditions,
        });
    }
    marked_functions
}

/// Returns the `cfg` predicates of a marked function, or `None` if it is not
/// marked.
///
/// An attribute on the block receives the functions' attributes as written,
/// so `#[cfg_attr(predicate, export)]` is recognized here together with its
/// predicate.
fn export_conditions(function: &ImplItemFn, errors: &mut Errors) -> Option<Vec<TokenStream>> {
    let mut conditions = Vec::new();
    let mut is_marked = false;
    for attribute in &function.attrs {
        if attribute.path().is_ident("cfg") {
            if let Meta::List(condition) = &attribute.meta {
                conditions.push(condition.tokens.clone());
            }
        } else if names_export(attribute.path()) {
            is_marked = true;
            require_resource_function(function, &attribute.meta, errors);
        } else if let Some((condition, export)) = export_in_cfg_attr(attribute) {
            conditions.push(condition);
            is_marked = true;
            require_resource_function(function, &export, errors);
        }
    }
    is_marked.then_some(conditions)
}

/// Returns whether `attribute` is the `export` mark, written directly or
/// inside a `cfg_attr`.
fn is_export_mark(attribute: &Attribute) -> bool {
    names_export(attribute.path()) || export_in_cfg_attr(attribute).is_some()
}

/// Returns whether `token` is the word `static` or `constructor`.
fn is_association_word(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Ident(word) if word == "static" || word == "constructor")
}

/// Returns whether `path` names the `export` attribute, under any prefix.
fn names_export(path: &Path) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| segment.ident == "export")
}

/// Returns the predicate and the mark of
/// `#[cfg_attr(predicate, …, export, …)]`.
fn export_in_cfg_attr(attribute: &Attribute) -> Option<(TokenStream, Meta)> {
    if !attribute.path().is_ident("cfg_attr") {
        return None;
    }
    let entries = attribute
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .ok()?;
    let mut entries = entries.into_iter();
    let predicate = entries.next()?;
    let export = entries.find(|entry| names_export(entry.path()))?;
    Some((predicate.to_token_stream(), export))
}

/// Reports a function without `self` whose mark states neither `static` nor
/// `constructor`.
///
/// Such a function belongs to the resource only as a `static` function or a
/// `constructor`. Unmarked, `#[export]` reflects it as a free function, which
/// no resource can export.
fn require_resource_function(function: &ImplItemFn, export: &Meta, errors: &mut Errors) {
    if function.sig.receiver().is_some() {
        return;
    }
    let states_association = match export {
        Meta::List(arguments) => {
            let tokens = arguments.tokens.clone();
            tokens.into_iter().any(|token| is_association_word(&token))
        }
        Meta::Path(_) | Meta::NameValue(_) => false,
    };
    if !states_association {
        errors.report(
            &function.sig.ident,
            "a function without `self` is exported from a resource as \
             `#[export(static)]` or `#[export(constructor)]`",
        );
    }
}
