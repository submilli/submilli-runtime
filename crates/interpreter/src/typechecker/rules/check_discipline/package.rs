//! What the whole package says about a value, whichever body uses it.

use std::collections::BTreeSet;

use super::origin::ReadKey;
use crate::compiler_error::CompilerFailure;
use crate::typechecker::infer::narrowing::LiteralValue;
use crate::types::LiteralF64;
use crate::{
    ExprId, MangledName, Span, Type, TypedAst, TypedExpr, TypedExprKind, TypedGlobal, TypedParam,
};

/// What the whole package says about a value, whichever body uses it.
pub(super) struct PackageFacts<'a> {
    pub(super) ta: &'a TypedAst,
    /// The globals the root module exports.
    pub(super) exported_globals: BTreeSet<&'a MangledName>,
}

impl<'a> PackageFacts<'a> {
    pub(super) fn expr_at(&self, id: ExprId) -> Result<&'a TypedExpr, CompilerFailure> {
        self.ta
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)
    }

    /// The arguments as written: a call site also holds the defaults of the
    /// ones it omits, and packs the ones a rest parameter takes.
    pub(super) fn authored<'s>(
        &'s self,
        span: Span,
        args: &'s [ExprId],
    ) -> std::borrow::Cow<'s, [ExprId]> {
        match self.ta.authored_call_arguments(span) {
            Some(authored) => std::borrow::Cow::Owned(
                authored
                    .iter()
                    .map(crate::TypedArrayElement::expr_id)
                    .collect(),
            ),
            None => std::borrow::Cow::Borrowed(args),
        }
    }

    /// Where a global the caller can reach is declared, when this package
    /// declares it. `None` for a global the caller cannot change.
    pub(super) fn caller_global(&self, mangled: &MangledName) -> Option<Option<Span>> {
        match self.declared_global(mangled) {
            Some(global) => {
                let reachable =
                    self.is_rebindable(mangled) || self.exported_globals.contains(mangled);
                reachable.then_some(Some(global.span))
            }
            // The runtime's own bindings, such as `console`, hold no state
            // (a write to `console` throws).
            // Another package's global is one the caller can import as well.
            None => (!is_runtime_symbol(mangled)).then_some(None),
        }
    }

    /// Whether `mangled` is a module `let`, this package's or another's, or a
    /// writable static field: code the caller runs can rebind it, through a
    /// package's functions or directly, between two reads.
    pub(super) fn is_rebindable(&self, mangled: &MangledName) -> bool {
        self.ta.rebindable_globals.contains_key(mangled)
    }

    /// How messages name a global, the same at every use whatever an import
    /// renames it to: a static field with its class, as `Config.mode`.
    pub(super) fn global_shown<'s>(
        &'s self,
        mangled: &'s MangledName,
    ) -> std::borrow::Cow<'s, str> {
        if let Some(shown) = self.ta.rebindable_globals.get(mangled) {
            return std::borrow::Cow::Borrowed(shown.as_str());
        }
        self.declared_global(mangled).map_or_else(
            || source_name(mangled),
            |global| std::borrow::Cow::Borrowed(global.name.name.as_str()),
        )
    }

    fn declared_global(&self, mangled: &MangledName) -> Option<&'a TypedGlobal> {
        self.ta
            .globals
            .iter()
            .find(|global| global.mangled_name == *mangled)
    }

    /// The read an index expression makes.
    pub(super) fn index_key(&self, index: ExprId) -> Result<ReadKey, CompilerFailure> {
        let index = self.expr_at(index)?;
        Ok(match &index.kind {
            TypedExprKind::Number(value) => {
                // `-0` and `0` index the same element.
                let value = if *value == 0.0 { 0.0 } else { *value };
                ReadKey::Element(LiteralValue::Number(LiteralF64(value)))
            }
            TypedExprKind::String(name) => ReadKey::Property(name.clone()),
            _ => match index.ty.peel() {
                Type::String | Type::StringLiteral(_) | Type::StringEnum { .. } => {
                    ReadKey::AnyProperty
                }
                _ => ReadKey::AnyElement,
            },
        })
    }
}

/// How messages name the parameter at `position`: a destructured one has
/// only the name the compiler made up.
pub(super) fn parameter_shown(param: &TypedParam, position: usize) -> String {
    if is_synthetic(&param.name.name) {
        format!("parameter {}", position.saturating_add(1))
    } else {
        param.name.name.clone()
    }
}

/// Whether the compiler made the name up, which no source name can start as.
pub(super) fn is_synthetic(name: &str) -> bool {
    name.starts_with('#')
}

/// The name a symbol has in the source: the last segment of its mangled name.
pub(super) fn source_name(mangled: &MangledName) -> std::borrow::Cow<'_, str> {
    crate::mangle::last_segment(mangled)
}

/// Whether `mangled` is one of the runtime's own bindings, such as `console`.
pub(super) fn is_runtime_symbol(mangled: &MangledName) -> bool {
    mangled.as_str().starts_with("submilli:")
}
