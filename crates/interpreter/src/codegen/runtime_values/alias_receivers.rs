//! Receivers and callees typed by a bare alias reference.
//!
//! `Type::AliasRef` carries no body and lowers to `(ref null $Object)`, so an
//! operation that depends on what its receiver is (an element read or write, a
//! closure call, a string-keyed record's property) can't tell from the type.
//! This records the alias's body as the receiver's source type. The value keeps
//! its slot, and each operation checks it as it checks any wider one.

use crate::alias_bodies::AliasBodies;
use crate::codegen::arena_failure;
use crate::compiler_error::{CompilerFailure, CompilerStage};
use crate::type_size::TypeLimits;
use crate::{
    ExprId, PackageDeclaration, PostfixTarget, Type, TypedAst, TypedChainPart, TypedExprKind,
    TypedStmtKind,
};

/// A copy of `ast` with those source types, or `None` when it needs none.
pub(super) fn resolve(
    ast: &TypedAst,
    dependencies: &[&PackageDeclaration],
) -> Result<Option<TypedAst>, CompilerFailure> {
    let mut receivers = Receivers {
        ast,
        dependencies,
        bodies: None,
        limits: TypeLimits::default(),
        source_types: Vec::new(),
        chain_types: Vec::new(),
    };
    receivers.visit_statements()?;
    receivers.visit_expressions()?;
    let Receivers {
        source_types,
        chain_types,
        ..
    } = receivers;
    if source_types.is_empty() && chain_types.is_empty() {
        return Ok(None);
    }
    let mut resolved = ast.clone();
    resolved.runtime_source_types.extend(source_types);
    resolved.runtime_chain_types.extend(chain_types);
    Ok(Some(resolved))
}

struct Receivers<'a> {
    ast: &'a TypedAst,
    dependencies: &'a [&'a PackageDeclaration],
    /// Collected at the first alias reference: most programs have none.
    bodies: Option<AliasBodies>,
    limits: TypeLimits,
    source_types: Vec<(ExprId, Type)>,
    chain_types: Vec<(ExprId, Vec<Type>)>,
}

/// What an operation reads its receiver's type for.
#[derive(Clone, Copy)]
enum Operation {
    /// An element access or a call, which every receiver type changes.
    ElementOrCall,
    /// A property access. Only a string-keyed record needs its body: the others
    /// find the property on the value.
    Property,
}

impl Receivers<'_> {
    fn visit_statements(&mut self) -> Result<(), CompilerFailure> {
        for id in self.ast.stmt_ids().map_err(arena_failure)? {
            match &self.ast.try_stmt(id).map_err(arena_failure)?.kind {
                TypedStmtKind::AssignIndex { receiver, .. } => {
                    self.receiver(*receiver, Operation::ElementOrCall)?;
                }
                TypedStmtKind::AssignField { receiver, .. } => {
                    self.receiver(*receiver, Operation::Property)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn visit_expressions(&mut self) -> Result<(), CompilerFailure> {
        for id in self.ast.expr_ids().map_err(arena_failure)? {
            match &self.ast.try_expr(id).map_err(arena_failure)?.kind {
                TypedExprKind::IndexAccess { receiver, .. }
                | TypedExprKind::CallClosure {
                    callee: receiver, ..
                }
                | TypedExprKind::PostfixUnary {
                    target: PostfixTarget::Index { receiver, .. },
                    ..
                } => self.receiver(*receiver, Operation::ElementOrCall)?,
                TypedExprKind::FieldAccess { receiver, .. }
                | TypedExprKind::PostfixUnary {
                    target: PostfixTarget::Field { receiver, .. },
                    ..
                } => self.receiver(*receiver, Operation::Property)?,
                TypedExprKind::OptionalChain { base, parts } => self.chain(id, *base, parts)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn receiver(&mut self, id: ExprId, operation: Operation) -> Result<(), CompilerFailure> {
        let ast = self.ast;
        let ty = &ast.try_expr(id).map_err(arena_failure)?.ty;
        if let Some(body) = self.body_for(ty, operation)? {
            self.source_types.push((id, body));
        }
        Ok(())
    }

    fn chain(
        &mut self,
        id: ExprId,
        base: ExprId,
        parts: &[TypedChainPart],
    ) -> Result<(), CompilerFailure> {
        let mut types = super::chain_source_types(self.ast, base, parts)?;
        let mut resolved = false;
        for (index, (part, receiver)) in parts.iter().zip(&mut types).enumerate() {
            let operation = match part {
                TypedChainPart::Index { .. } | TypedChainPart::Call { .. } => {
                    Operation::ElementOrCall
                }
                TypedChainPart::Field { .. } => Operation::Property,
                TypedChainPart::InterfaceProperty { .. }
                | TypedChainPart::MethodCall { .. }
                | TypedChainPart::NonNull { .. }
                | TypedChainPart::Constraint { .. } => continue,
            };
            let Some(body) = self.body_for(receiver, operation)? else {
                continue;
            };
            // The base is read both as an expression and as the chain's start.
            if index == 0 {
                self.source_types.push((base, body.clone()));
            }
            *receiver = body;
            resolved = true;
        }
        if resolved {
            self.chain_types.push((id, types));
        }
        Ok(())
    }

    fn body_for(
        &mut self,
        ty: &Type,
        operation: Operation,
    ) -> Result<Option<Type>, CompilerFailure> {
        if !names_alias(ty) {
            return Ok(None);
        }
        let bodies = self
            .bodies
            .get_or_insert_with(|| AliasBodies::of(self.ast, self.dependencies));
        let body = bodies
            .resolve_members(ty, &self.limits)
            .map_err(|exceeded| exceeded.into_failure(CompilerStage::Codegen, None))?;
        Ok(body.filter(|body| match operation {
            Operation::ElementOrCall => true,
            Operation::Property => self.ast.has_string_index(body),
        }))
    }
}

fn names_alias(ty: &Type) -> bool {
    match ty.peel() {
        Type::AliasRef { .. } => true,
        Type::Union(members) => members.iter().any(names_alias),
        _ => false,
    }
}
