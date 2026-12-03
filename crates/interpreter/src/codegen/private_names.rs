//! Private names (`#x`, `#m()`, `get #x()`) as per-class storage keys.
//!
//! A private name belongs to the class that declares it: a subclass's `#x` is
//! another member than its base's, and both live on one instance. The rest of
//! codegen keys a class's members by name, so before it reads the tree this
//! pass renames each private member to a key that only its class has
//! ([`storage_key`]), and each access whose `private_name` names a class to
//! the key of that class's member. Layout, dispatch and cross-package imports
//! then treat the members as any other: a subclass's `#m` has another key, so
//! it overrides nothing. `classes` marks their slots internal, so no lookup by
//! name and no enumeration finds them, and refuses a member whose name spells
//! a key.
//!
//! See [`crate::TypedClassDecl`] for the contract.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::compiler_error::{CompilerFailure, CompilerStage};
use crate::{
    ExprId, Ident, MangledName, Member, PackageDeclaration, PostfixTarget, Span, Type, TypeKind,
    TypedAst, TypedExprKind, TypedStmtKind, TypedTypeDecl,
};

/// The key the private member `name` of the class `owner` is stored under.
/// No identifier holds `@`, so no other private name's key is the same.
pub(crate) fn storage_key(owner: &MangledName, name: &str) -> String {
    format!("{name}@{owner}")
}

/// The name the source gave the member stored under `name`, for
/// backtraces: a private name's without its key's owner.
pub(crate) fn source_name(name: &str, private_name: bool) -> &str {
    if !private_name {
        return name;
    }
    name.split_once('@').map_or(name, |(name, _)| name)
}

/// `ta` with every private member and every access to one renamed to its
/// storage key, or `ta` itself when it has none.
pub(crate) fn lower(ta: &TypedAst) -> Result<Cow<'_, TypedAst>, CompilerFailure> {
    let classes = LocalClasses::of(ta);
    if !classes.has_private_names() {
        if let Some(span) = first_flagged_access(ta)? {
            return Err(contract_failure(
                span,
                "an access to a private name, but no class of this module declares one".into(),
            ));
        }
        return Ok(Cow::Borrowed(ta));
    }
    let mut lowered = ta.clone();
    for id in ta.expr_ids().map_err(arena_failure)? {
        let expr = lowered.try_expr_mut(id).map_err(arena_failure)?;
        let span = expr.span;
        if let Some((receiver, owner, name)) = private_expr_access(&mut expr.kind, span)? {
            let receiver_ty = &ta.try_expr(receiver).map_err(arena_failure)?.ty;
            name.name = classes.key(receiver_ty, owner, name)?;
        }
    }
    for id in ta.stmt_ids().map_err(arena_failure)? {
        if let TypedStmtKind::AssignField {
            receiver,
            name,
            private_name: Some(owner),
            ..
        } = &mut lowered.try_stmt_mut(id).map_err(arena_failure)?.kind
        {
            let receiver_ty = &ta.try_expr(*receiver).map_err(arena_failure)?.ty;
            name.name = classes.key(receiver_ty, owner, name)?;
        }
    }
    rename_declarations(&mut lowered);
    Ok(Cow::Owned(lowered))
}

/// `declaration` with its classes' private members keyed as [`lower`] keys
/// them, so a subclass in this module lays out an imported class's members
/// (an exported class's, or a hidden base's in `runtime_types`) under the
/// keys the class's own module compiled them with.
pub(crate) fn lower_declaration(
    declaration: &PackageDeclaration,
) -> Result<Cow<'_, PackageDeclaration>, CompilerFailure> {
    let has_private_names = declaration
        .types
        .values()
        .chain(declaration.runtime_types.values())
        .any(|symbol| symbol.kind.has_private_names());
    if !has_private_names {
        return Ok(Cow::Borrowed(declaration));
    }
    let mut lowered = declaration.clone();
    for symbol in lowered
        .types
        .values_mut()
        .chain(lowered.runtime_types.values_mut())
    {
        let owner = &symbol.mangled_name;
        let TypeKind::Class {
            fields,
            methods,
            method_visibility,
            accessors,
            ..
        } = &mut symbol.kind
        else {
            continue;
        };
        let private_accessors: BTreeSet<String> = accessors
            .iter()
            .filter(|accessor| accessor.private_name())
            .map(|accessor| accessor.name().to_string())
            .collect();
        // A private accessor's property field is part of it, flagged or not.
        let private_fields: BTreeSet<String> = fields
            .iter()
            .filter(|(name, field)| field.private_name || private_accessors.contains(*name))
            .map(|(name, _)| name.clone())
            .collect();
        let private_methods: BTreeSet<String> = methods
            .iter()
            .filter(|(_, method)| method.private_name)
            .map(|(name, _)| name.clone())
            .collect();
        rekey(fields, &private_fields, owner)?;
        rekey(methods, &private_methods, owner)?;
        rekey(method_visibility, &private_methods, owner)?;
        for accessor in accessors.iter_mut() {
            if accessor.private_name() {
                let key = storage_key(owner, accessor.name());
                let (crate::AccessorSig::Getter { name, .. }
                | crate::AccessorSig::Setter { name, .. }) = accessor;
                *name = key;
            }
        }
    }
    Ok(Cow::Owned(lowered))
}

/// Re-keys the entries `names` of `map` to their storage keys.
fn rekey<T>(
    map: &mut BTreeMap<String, T>,
    names: &BTreeSet<String>,
    owner: &MangledName,
) -> Result<(), CompilerFailure> {
    for name in names {
        let Some(value) = map.remove(name) else {
            continue;
        };
        let key = storage_key(owner, name);
        if map.insert(key.clone(), value).is_some() {
            return Err(CompilerFailure::Internal {
                stage: CompilerStage::Codegen,
                span: None,
                message: format!(
                    "the class `{owner}` declares the private name `{name}` and a member named `{key}`, the name it is stored under"
                ),
            });
        }
    }
    Ok(())
}

fn rename_declarations(ta: &mut TypedAst) {
    for decl in &mut ta.types {
        let TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        let owner = &class.mangled_name;
        for field in class.fields.iter_mut().filter(|field| field.private_name) {
            field.name.name = storage_key(owner, &field.name.name);
        }
        for method in class
            .methods
            .iter_mut()
            .filter(|method| method.private_name)
        {
            method.name.name = storage_key(owner, &method.name.name);
        }
        for accessor in &mut class.accessors {
            if accessor.private_name() {
                let (crate::TypedClassAccessor::Getter { name, .. }
                | crate::TypedClassAccessor::Setter { name, .. }) = accessor;
                name.name = storage_key(owner, &name.name);
            }
        }
    }
}

/// The receiver, the declaring class and the name of `kind`, when it is an
/// access to a private name (other than `AssignField`, a statement).
fn private_expr_access(
    kind: &mut TypedExprKind,
    span: Span,
) -> Result<Option<(ExprId, &MangledName, &mut Ident)>, CompilerFailure> {
    match kind {
        TypedExprKind::FieldAccess {
            receiver,
            name,
            private_name: Some(owner),
        }
        | TypedExprKind::PostfixUnary {
            target:
                PostfixTarget::Field {
                    receiver,
                    name,
                    private_name: Some(owner),
                    ..
                },
            ..
        } => Ok(Some((*receiver, owner, name))),
        TypedExprKind::MethodCall {
            receiver,
            member,
            private_name: Some(owner),
            ..
        }
        | TypedExprKind::GenericMethodCall {
            receiver,
            member,
            private_name: Some(owner),
            ..
        } => match member {
            Member::Named(name) => Ok(Some((*receiver, owner, name))),
            _ => Err(contract_failure(
                span,
                "a call or construct signature is no private name".into(),
            )),
        },
        _ => Ok(None),
    }
}

/// Where `ta` first accesses a private name.
fn first_flagged_access(ta: &TypedAst) -> Result<Option<Span>, CompilerFailure> {
    for id in ta.expr_ids().map_err(arena_failure)? {
        let expr = ta.try_expr(id).map_err(arena_failure)?;
        if matches!(
            expr.kind,
            TypedExprKind::FieldAccess {
                private_name: Some(_),
                ..
            } | TypedExprKind::MethodCall {
                private_name: Some(_),
                ..
            } | TypedExprKind::GenericMethodCall {
                private_name: Some(_),
                ..
            } | TypedExprKind::PostfixUnary {
                target: PostfixTarget::Field {
                    private_name: Some(_),
                    ..
                },
                ..
            }
        ) {
            return Ok(Some(expr.span));
        }
    }
    for id in ta.stmt_ids().map_err(arena_failure)? {
        let stmt = ta.try_stmt(id).map_err(arena_failure)?;
        if matches!(
            stmt.kind,
            TypedStmtKind::AssignField {
                private_name: Some(_),
                ..
            }
        ) {
            return Ok(Some(stmt.span));
        }
    }
    Ok(None)
}

/// The module's classes, as far as resolving a private name needs them.
struct LocalClasses<'a> {
    classes: BTreeMap<&'a MangledName, LocalClass<'a>>,
}

struct LocalClass<'a> {
    parent: Option<&'a MangledName>,
    /// The private names the class declares.
    private_names: BTreeSet<&'a str>,
}

impl<'a> LocalClasses<'a> {
    fn of(ta: &'a TypedAst) -> Self {
        let classes = ta
            .types
            .iter()
            .filter_map(|decl| match decl {
                TypedTypeDecl::Class(class) => Some(class),
                _ => None,
            })
            .map(|class| {
                let fields = class
                    .fields
                    .iter()
                    .filter(|field| field.private_name)
                    .map(|field| field.name.name.as_str());
                let methods = class
                    .methods
                    .iter()
                    .filter(|method| method.private_name)
                    .map(|method| method.name.name.as_str());
                let accessors = class
                    .accessors
                    .iter()
                    .filter(|accessor| accessor.private_name())
                    .map(|accessor| accessor.name().name.as_str());
                let local = LocalClass {
                    parent: class.parent(),
                    private_names: fields.chain(methods).chain(accessors).collect(),
                };
                (&class.mangled_name, local)
            })
            .collect();
        Self { classes }
    }

    fn has_private_names(&self) -> bool {
        self.classes
            .values()
            .any(|class| !class.private_names.is_empty())
    }

    /// The storage key of the private member `name` of the class `owner`,
    /// for an access on a receiver of type `receiver_ty`, which must be an
    /// instance of `owner` or a subclass.
    fn key(
        &self,
        receiver_ty: &Type,
        owner: &MangledName,
        name: &Ident,
    ) -> Result<String, CompilerFailure> {
        if !self
            .classes
            .get(owner)
            .is_some_and(|class| class.private_names.contains(name.name.as_str()))
        {
            return Err(contract_failure(
                name.span,
                format!(
                    "no class `{owner}` of this module declares the private name `{}`",
                    name.name
                ),
            ));
        }
        let Type::ClassRef { mangled: class, .. } = receiver_ty.peel() else {
            return Err(contract_failure(
                name.span,
                format!(
                    "the private name `{}` is read on a value of type `{receiver_ty}`, which is no class instance",
                    name.name
                ),
            ));
        };
        let mut current = Some(class);
        // TypeScript refuses a cyclic `extends` chain, so a front end gives
        // none; the bound keeps a broken tree from looping.
        for _ in 0..=self.classes.len() {
            let Some(class) = current else {
                break;
            };
            if class == owner {
                return Ok(storage_key(owner, &name.name));
            }
            current = self.classes.get(class).and_then(|local| local.parent);
        }
        Err(contract_failure(
            name.span,
            format!(
                "the private name `{}` of `{owner}` is read on a value of type `{receiver_ty}`, which is no instance of `{owner}`",
                name.name
            ),
        ))
    }
}

fn contract_failure(span: Span, message: String) -> CompilerFailure {
    CompilerFailure::Internal {
        stage: CompilerStage::Codegen,
        span: Some(span),
        message,
    }
}

fn arena_failure(error: crate::arena::ArenaError) -> CompilerFailure {
    error.into_compiler_failure(CompilerStage::Codegen)
}
