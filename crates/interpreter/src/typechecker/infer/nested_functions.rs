//! Function declarations inside a block, which become local closures.
//!
//! JavaScript hoists a function declaration: its binding holds the function
//! from the start of the enclosing block, so it can be called before the
//! declaration and can call itself or a later sibling. Here, every nested
//! function's binding is declared at the block's start holding a placeholder,
//! and assigned its closure afterwards, so recursion goes through the binding.
//!
//! A closure captures what it uses when it is created. One that uses no
//! `let`/`const` of its own block is created at the block's start, as
//! JavaScript would. One that does is created as soon as the last of those is
//! declared: using it earlier would read a variable before its declaration,
//! which JavaScript rejects at runtime and this rejects at compile time.

use crate::compiler_error::CompilerFailure;

use crate::{
    ArrowBody, ClosureBody, Ident, ParamDecl, Span, StmtId, StmtKind, Type, TypeAnnotation,
    TypedExpr, TypedExprKind, TypedParam, TypedStmt, TypedStmtKind,
};

use super::Inferer;
use super::expr::DeclaredFunctionSignature;

#[derive(Clone)]
pub(in crate::typechecker) struct NestedFunction {
    name: Ident,
    stmt: StmtId,
    ty: Type,
    /// Expected signature passed to `infer_arrow` when defining the body:
    /// identical to `ty` except unannotated defaulted parameters stay
    /// unwidened so their authored write type excludes `undefined`.
    body_expected: Type,
    /// Which parameters had their authored type inferred from a default during
    /// `declared_function_signature` without writing to earlier parameters.
    inferred_from_default: Vec<bool>,
    /// The block declaring it; its siblings share it.
    block: StmtId,
    /// The last declared `let`/`const` of its block that it uses, if any: its
    /// closure is created right after that declaration, not at the block's start.
    created_after: Option<Ident>,
    /// Its closure has been assigned.
    defined: bool,
    /// The sibling functions its body uses, which must be defined before it
    /// can be called.
    uses: Vec<usize>,
}

/// A nested function declaration's parts, cloned out of the AST.
struct Declaration {
    name: Ident,
    generics: Vec<crate::TypeParameterAnnotation>,
    params: Vec<ParamDecl>,
    return_type: Option<TypeAnnotation>,
    type_predicate: Option<crate::TypePredicateAnnotation>,
    body: StmtId,
}

impl Inferer<'_> {
    /// Bind every function `block` declares directly and return the statements
    /// that open the block: each binding with its placeholder, then the closures
    /// of the functions that capture none of its locals.
    pub(super) fn declare_nested_functions(
        &mut self,
        block: StmtId,
        stmts: &[StmtId],
    ) -> Result<Vec<StmtId>, CompilerFailure> {
        let mut opening = Vec::new();
        let mut hoisted = Vec::new();
        for &stmt in stmts {
            // A function in a `switch` clause was declared with the whole body.
            if self.is_hoisted_to_switch_body(stmt) {
                continue;
            }
            let Some(declaration) = self.nested_declaration(stmt)? else {
                continue;
            };
            let Some(signature) = self.nested_function_type(block, &declaration, stmts)? else {
                self.scopes.insert(
                    declaration.name.name.clone(),
                    Type::Error,
                    true,
                    declaration.name.span,
                );
                continue;
            };
            let ty = signature.callable;
            let body_expected = signature.body_expected;
            let inferred_from_default = signature.inferred_from_default;
            let created_after = self
                .nested_function_creation_points
                .get(&declaration.name.span)
                .cloned();
            let index = self.nested_functions.len();
            if created_after.is_none() {
                hoisted.push(index);
            }
            self.nested_functions.push(NestedFunction {
                name: declaration.name.clone(),
                stmt,
                ty: ty.clone(),
                body_expected,
                inferred_from_default,
                block,
                created_after,
                defined: false,
                uses: Vec::new(),
            });
            self.scopes.insert_nested_function(
                declaration.name.name.clone(),
                ty.clone(),
                declaration.name.span,
                index,
            );
            opening.push(self.placeholder_binding(&declaration, &ty)?);
        }
        for index in hoisted {
            opening.push(self.define_nested_function(index)?);
        }
        Ok(opening)
    }

    /// The closures to create after `stmt`: those of the nested functions of
    /// its block whose last captured local it declares.
    pub(super) fn define_nested_functions_after(
        &mut self,
        stmt: StmtId,
    ) -> Result<Vec<StmtId>, CompilerFailure> {
        let declared = match &self.ast.try_stmt(stmt).map_err(super::arena_failure)?.kind {
            StmtKind::Let { name, .. }
            | StmtKind::Const { name, .. }
            | StmtKind::ObjectRest { name, .. } => name.span,
            _ => return Ok(Vec::new()),
        };
        let ready: Vec<usize> = self
            .nested_functions
            .iter()
            .enumerate()
            .filter(|(_, function)| {
                !function.defined
                    && function
                        .created_after
                        .as_ref()
                        .is_some_and(|local| local.span == declared)
            })
            .map(|(index, _)| index)
            .collect();
        ready
            .into_iter()
            .map(|index| self.define_nested_function(index))
            .collect::<Result<_, _>>()
    }

    /// The functions `block` declares that are not defined yet.
    pub(super) fn nested_functions_not_yet_defined(&self, block: StmtId) -> Vec<usize> {
        self.nested_functions
            .iter()
            .enumerate()
            .filter(|(_, function)| function.block == block && !function.defined)
            .map(|(index, _)| index)
            .collect()
    }

    /// Mark functions as not defined again, past the clause that created them.
    pub(super) fn mark_nested_functions_undefined(
        &mut self,
        indices: &[usize],
    ) -> Result<(), CompilerFailure> {
        for &index in indices {
            self.nested_functions
                .get_mut(index)
                .ok_or_else(|| super::inference_failure("invalid nested function index"))?
                .defined = false;
        }
        Ok(())
    }

    /// Check a use of nested function `index`. Inside a sibling's body, it is
    /// recorded as that sibling's dependency; anywhere else, it and every
    /// sibling it uses must already be defined.
    pub(super) fn check_nested_function_use(
        &mut self,
        index: usize,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        let block = self
            .nested_functions
            .get(index)
            .ok_or_else(|| super::inference_failure("invalid nested function index"))?
            .block;
        let mut enclosing = None;
        for &body in &self.nested_function_bodies {
            let function = self
                .nested_functions
                .get(body)
                .ok_or_else(|| super::inference_failure("missing enclosing nested function"))?;
            if function.block == block {
                enclosing = Some(body);
                break;
            }
        }
        if let Some(user) = enclosing {
            let uses = &mut self
                .nested_functions
                .get_mut(user)
                .ok_or_else(|| super::inference_failure("invalid nested function index"))?
                .uses;
            if !uses.contains(&index) {
                uses.push(index);
            }
            return Ok(());
        }
        let Some(missing) = self.first_undefined(index)? else {
            return Ok(());
        };
        let name = &self
            .nested_functions
            .get(index)
            .ok_or_else(|| super::inference_failure("invalid nested function index"))?
            .name
            .name;
        let missing = self
            .nested_functions
            .get(missing)
            .ok_or_else(|| super::inference_failure("invalid nested function index"))?;
        let local = missing.created_after.as_ref().ok_or_else(|| {
            super::inference_failure("missing nested function creation point").with_span(span)
        })?;
        if self.declaration_in_another_case_clause(&local.name) == Some(local.span) {
            let local = local.clone();
            let user = if missing.name.name == *name {
                "it".to_string()
            } else {
                format!("`{}`", missing.name.name)
            };
            let name = name.clone();
            self.report_function_used_outside_clause(&name, &user, &local, span);
            return Ok(());
        }
        let message = if missing.name.name == *name {
            format!(
                "`{name}` is used before `{}`, which it uses, is declared",
                local.name
            )
        } else {
            format!(
                "`{name}` is used before `{}`, which `{}` uses, is declared",
                local.name, missing.name.name
            )
        };
        let help = format!(
            "move this use below the declaration of `{}`: a nested function can \
             only be called once the variables it uses exist",
            local.name
        );
        let note = (local.span, format!("`{}` is declared here", local.name));
        self.error_with_help_and_notes(span, message, vec![help], vec![note]);
        Ok(())
    }

    /// A function that captures a local of one `switch` clause exists only once
    /// that clause has run, so another clause, which may be entered directly,
    /// can't use it.
    fn report_function_used_outside_clause(
        &mut self,
        name: &str,
        user: &str,
        local: &Ident,
        span: Span,
    ) {
        self.error_with_help_and_notes(
            span,
            format!(
                "`{name}` can't be used here: {user} uses `{}`, which is declared in \
                 another `case` clause",
                local.name
            ),
            vec![format!(
                "declare `{0}` before the `switch`, or use `{name}` only in the clause \
                 that declares `{0}`",
                local.name
            )],
            vec![(local.span, format!("`{}` is declared here", local.name))],
        );
    }

    /// The first function not yet defined among `index` and the siblings it
    /// uses, directly or through one another.
    fn first_undefined(&self, index: usize) -> Result<Option<usize>, CompilerFailure> {
        let mut pending = vec![index];
        let mut seen = vec![index];
        while let Some(next) = pending.pop() {
            let function = self
                .nested_functions
                .get(next)
                .ok_or_else(|| super::inference_failure("invalid nested function index"))?;
            if !function.defined {
                return Ok(Some(next));
            }
            for &used in &function.uses {
                if !seen.contains(&used) {
                    seen.push(used);
                    pending.push(used);
                }
            }
        }
        Ok(None)
    }

    fn nested_declaration(&self, stmt: StmtId) -> Result<Option<Declaration>, CompilerFailure> {
        let StmtKind::Function {
            name,
            generics,
            params,
            return_type,
            type_predicate,
            body,
            ..
        } = &self.ast.try_stmt(stmt).map_err(super::arena_failure)?.kind
        else {
            return Ok(None);
        };
        Ok(Some(Declaration {
            name: name.clone(),
            generics: generics.clone(),
            params: params.clone(),
            return_type: return_type.clone(),
            type_predicate: type_predicate.clone(),
            body: *body,
        }))
    }

    /// The declared callable and body-expected types, or `None` after
    /// reporting what a closure can't have.
    fn nested_function_type(
        &mut self,
        block: StmtId,
        declaration: &Declaration,
        block_stmts: &[StmtId],
    ) -> Result<Option<DeclaredFunctionSignature>, CompilerFailure> {
        if let Some((span, message)) = nested_function_rejection(declaration) {
            self.error_with_help(
                span,
                message.to_string(),
                vec!["declare the function at the top level of the module".to_string()],
            );
            return Ok(None);
        }
        Ok(Some(self.declared_function_signature(
            &declaration.params,
            declaration.return_type.as_ref(),
            declaration.type_predicate.as_ref(),
            None,
            &[],
            super::param_defaults::TrialMode::ParameterType,
            true,
            |this| {
                this.seed_block_bindings_for_default_trial(
                    block,
                    declaration.name.span,
                    block_stmts,
                )
            },
        )?))
    }

    /// Seed a block's sibling nested functions and `let`/`const`/object-rest
    /// bindings inside a parameter-default trial scope so a hoisted nested
    /// function's default initializer can reference block locals or sibling
    /// functions declared in the same block.
    fn seed_block_bindings_for_default_trial(
        &mut self,
        block: StmtId,
        current_span: Span,
        stmts: &[StmtId],
    ) -> Result<(), CompilerFailure> {
        enum BlockLocal {
            Binding {
                name: Ident,
                ty: Option<TypeAnnotation>,
                value: crate::ExprId,
                is_const: bool,
            },
            ObjectRest {
                name: Ident,
                source: crate::ExprId,
                exclude: Vec<Ident>,
                ty: Option<TypeAnnotation>,
                is_const: bool,
                span: Span,
            },
        }

        struct ForwardSibling {
            name: Ident,
            params: Vec<ParamDecl>,
            return_type: Option<TypeAnnotation>,
            type_predicate: Option<crate::TypePredicateAnnotation>,
            last_ty: Type,
        }

        let mut locals = Vec::new();
        let mut forward_siblings = Vec::new();

        // Pass 1: seed already-declared siblings with their resolved types and
        // forward siblings with lightweight placeholders (without running
        // default trials before block locals shadow outer bindings).
        for &stmt in stmts {
            let stmt_node = self.ast.try_stmt(stmt).map_err(super::arena_failure)?;
            let stmt_span = stmt_node.span;
            match &stmt_node.kind {
                StmtKind::Function {
                    name,
                    generics,
                    params,
                    return_type,
                    type_predicate,
                    ..
                } if generics.is_empty() => {
                    let name = name.clone();
                    if let Some(existing_ty) = self
                        .nested_functions
                        .iter()
                        .find(|f| f.block == block && f.name.span == name.span)
                        .map(|f| f.ty.clone())
                    {
                        self.scopes.insert(name.name, existing_ty, true, name.span);
                    } else {
                        let params = params.clone();
                        let return_type = return_type.clone();
                        let type_predicate = type_predicate.clone();
                        let fn_ty = self.sibling_function_placeholder_type(
                            &params,
                            return_type.as_ref(),
                            type_predicate.as_ref(),
                            name.span,
                        )?;
                        self.scopes
                            .insert(name.name.clone(), fn_ty.clone(), true, name.span);
                        if name.span != current_span
                            && params.iter().any(|p| p.ty.is_none() && p.default.is_some())
                        {
                            forward_siblings.push(ForwardSibling {
                                name,
                                params,
                                return_type,
                                type_predicate,
                                last_ty: fn_ty,
                            });
                        }
                    }
                }
                StmtKind::Let {
                    name, ty, value, ..
                } => locals.push(BlockLocal::Binding {
                    name: name.clone(),
                    ty: ty.clone(),
                    value: *value,
                    is_const: false,
                }),
                StmtKind::Const {
                    name, ty, value, ..
                } => locals.push(BlockLocal::Binding {
                    name: name.clone(),
                    ty: ty.clone(),
                    value: *value,
                    is_const: true,
                }),
                StmtKind::ObjectRest {
                    is_const,
                    name,
                    source,
                    exclude,
                    ty,
                    ..
                } => locals.push(BlockLocal::ObjectRest {
                    name: name.clone(),
                    source: *source,
                    exclude: exclude.clone(),
                    ty: ty.clone(),
                    is_const: *is_const,
                    span: stmt_span,
                }),
                _ => {}
            }
        }

        // Pass 2 & 3: block locals execute in flow under the block's entry
        // narrowing (each speculative trial restores it), while hoisted forward
        // sibling defaults run inside `with_parameter_type_trial` (empty
        // narrowing). Iterate up to a bounded fixpoint so both multi-hop
        // sibling chains and block locals aliasing forward siblings converge.
        for iter in 0..=forward_siblings.len() {
            if iter > 0 {
                self.spend_default_trial_work(current_span)?;
            }
            for local in &locals {
                let (name, is_const) = match local {
                    BlockLocal::Binding { name, is_const, .. }
                    | BlockLocal::ObjectRest { name, is_const, .. } => (name, *is_const),
                };
                self.scopes
                    .insert(name.name.clone(), Type::Error, is_const, name.span);
            }
            for local in &locals {
                match local {
                    BlockLocal::Binding {
                        name,
                        ty,
                        value,
                        is_const,
                    } => {
                        let binding_ty = if let Some(ann) = ty {
                            self.resolve_type(ann)?
                        } else if let Some(inferred) =
                            self.speculative_expr_type(*value, *is_const, true)?
                        {
                            self.evolving_storage_type(name, inferred)
                        } else {
                            Type::Error
                        };
                        self.scopes
                            .insert(name.name.clone(), binding_ty, *is_const, name.span);
                    }
                    BlockLocal::ObjectRest {
                        name,
                        source,
                        exclude,
                        ty,
                        is_const,
                        span,
                    } => {
                        let binding_ty = self.with_expression_trial(|this| {
                            let errors_before = this.error_count();
                            let (_, rest_ty) =
                                this.infer_object_rest_value(*source, exclude, ty.as_ref(), *span)?;
                            if this.error_count() == errors_before {
                                Ok(rest_ty)
                            } else {
                                Ok(Type::Error)
                            }
                        })?;
                        self.scopes
                            .insert(name.name.clone(), binding_ty, *is_const, name.span);
                    }
                }
            }
            if forward_siblings.is_empty() {
                break;
            }
            let mut changed = false;
            for sibling in &mut forward_siblings {
                self.spend_default_trial_work(sibling.name.span)?;
                let fn_ty = self.sibling_function_trial_type(
                    &sibling.params,
                    sibling.return_type.as_ref(),
                    sibling.type_predicate.as_ref(),
                    sibling.name.span,
                )?;
                if fn_ty != sibling.last_ty {
                    sibling.last_ty = fn_ty.clone();
                    self.scopes
                        .insert(sibling.name.name.clone(), fn_ty, true, sibling.name.span);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }

    fn spend_default_trial_work(&mut self, span: Span) -> Result<(), CompilerFailure> {
        if !self.type_limits.spend_work(1) {
            return self.type_size_checkpoint(Some(span)).and_then(|()| {
                Err(
                    super::inference_failure("nested function default trial budget exhausted")
                        .with_span(span),
                )
            });
        }
        Ok(())
    }

    /// Lightweight signature for a forward-declared sibling nested function
    /// using only its explicit annotations (unannotated parameters default to
    /// `unknown`).
    fn sibling_function_placeholder_type(
        &mut self,
        params: &[ParamDecl],
        return_type: Option<&TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
        span: Span,
    ) -> Result<Type, CompilerFailure> {
        let mut param_types = Vec::with_capacity(params.len());
        for p in params {
            let base =
                p.ty.as_ref()
                    .map(|ty| self.resolve_type(ty))
                    .transpose()?
                    .unwrap_or(Type::Unknown);
            param_types.push(crate::ObjectField::widen_optional(p.is_omittable(), base));
        }
        self.build_sibling_function_type(params, param_types, return_type, type_predicate, span)
    }

    /// Approximate signature for a forward-declared sibling nested function
    /// inside a parameter-default trial, inferring unannotated defaults in a
    /// parameter scope so chained, destructured, and forward closure defaults
    /// resolve cleanly.
    fn sibling_function_trial_type(
        &mut self,
        params: &[ParamDecl],
        return_type: Option<&TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
        span: Span,
    ) -> Result<Type, CompilerFailure> {
        let param_types = self.with_parameter_type_trial(|this| {
            this.scopes.push();
            this.preseed_parameter_names(params)?;
            let mut resolved = Vec::with_capacity(params.len());
            let mut unresolved_defaults = Vec::new();
            for (index, p) in params.iter().enumerate() {
                let (base, scope_ty) = if let Some(ty) = p.ty.as_ref() {
                    let ty = this.resolve_type(ty)?;
                    (ty.clone(), ty)
                } else if let Some(default) = p.default {
                    let errors_before = this.error_count();
                    let (ty, _) = this.probe_default_isolating_writes(default)?;
                    if this.error_count() == errors_before && !super::expr::type_contains_error(&ty)
                    {
                        (ty.clone(), ty)
                    } else {
                        unresolved_defaults.push((index, default, false));
                        (Type::Unknown, Type::Error)
                    }
                } else {
                    (Type::Unknown, Type::Error)
                };
                let in_scope =
                    crate::ObjectField::widen_optional(p.optional && p.default.is_none(), scope_ty);
                this.scopes
                    .insert(p.name.name.clone(), in_scope, false, p.name.span);
                this.infer_parameter_destructuring(p, &mut Vec::new())?;
                resolved.push(crate::ObjectField::widen_optional(p.is_omittable(), base));
            }
            for _ in 0..unresolved_defaults.len() {
                let mut changed = false;
                for (index, default, done) in &mut unresolved_defaults {
                    if *done {
                        continue;
                    }
                    let errors_before = this.error_count();
                    let (ty, _) = this.probe_default_isolating_writes(*default)?;
                    if this.error_count() == errors_before && !super::expr::type_contains_error(&ty)
                    {
                        let p = &params[*index];
                        resolved[*index] =
                            crate::ObjectField::widen_optional(p.is_omittable(), ty.clone());
                        this.scopes
                            .insert(p.name.name.clone(), ty, false, p.name.span);
                        this.infer_parameter_destructuring(p, &mut Vec::new())?;
                        *done = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            Ok(resolved)
        })?;
        self.build_sibling_function_type(params, param_types, return_type, type_predicate, span)
    }

    fn build_sibling_function_type(
        &mut self,
        params: &[ParamDecl],
        param_types: Vec<Type>,
        return_type: Option<&TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
        span: Span,
    ) -> Result<Type, CompilerFailure> {
        let has_rest = params.last().is_some_and(|p| p.rest);
        let predicate = type_predicate
            .map(|predicate| {
                let signature_params = params
                    .iter()
                    .zip(&param_types)
                    .map(|(param, ty)| crate::Param::new(param.name.name.clone(), ty.clone()))
                    .collect::<Vec<_>>();
                self.resolve_type_predicate(predicate, &signature_params)
            })
            .transpose()?
            .flatten();
        let ret = return_type
            .map(|ty| self.resolve_type(ty))
            .transpose()?
            .unwrap_or(Type::Unknown);
        let optional = params
            .iter()
            .rev()
            .skip_while(|p| p.rest)
            .take_while(|p| p.is_omittable())
            .count();
        let fn_ty = Type::Function {
            generics: Default::default(),
            params: param_types,
            ret: Box::new(type_predicate.map_or(ret, |pred| pred.kind().return_type())),
            predicate: predicate.map(Box::new),
            has_rest,
            optional,
        };
        crate::type_size::check(&fn_ty).map_err(super::type_limit_at(span))?;
        Ok(fn_ty)
    }

    /// `let name = <placeholder closure>`: the binding each nested function is
    /// assigned into. Every use before the real closure is assigned is
    /// rejected, so the placeholder never runs.
    fn placeholder_binding(
        &mut self,
        declaration: &Declaration,
        ty: &Type,
    ) -> Result<StmtId, crate::compiler_error::CompilerFailure> {
        let Type::Function { params, ret, .. } = ty else {
            return Err(
                super::inference_failure("nested function signature is not a function")
                    .with_span(declaration.name.span),
            );
        };
        let span = declaration.name.span;
        let body = self
            .typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Block(Vec::new()),
                span,
            })
            .map_err(crate::typechecker::arena_failure)?;
        let params = declaration
            .params
            .iter()
            .zip(params)
            .map(|(param, ty)| TypedParam {
                name: param.name.clone(),
                ty: ty.clone(),
                boxed: false,
                rest: param.rest,
                optional: param.is_omittable(),
                default: None,
            })
            .collect();
        let placeholder = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Closure {
                    generics: Default::default(),
                    runtime_generics: Vec::new(),
                    params,
                    return_type: (**ret).clone(),
                    body: ClosureBody::Block(body),
                    captured: Vec::new(),
                },
                span,
                ty: ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.typed_ast.placeholder_closures.insert(placeholder);
        self.typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Let {
                    name: declaration.name.clone(),
                    ty: ty.clone(),
                    value: placeholder,
                    boxed: false,
                    doc: None,
                },
                span,
            })
            .map_err(crate::typechecker::arena_failure)
    }

    /// Infer nested function `index`'s body as a closure and assign it to its
    /// binding.
    fn define_nested_function(&mut self, index: usize) -> Result<StmtId, CompilerFailure> {
        let declaration = self
            .nested_declaration(
                self.nested_functions
                    .get(index)
                    .ok_or_else(|| super::inference_failure("invalid nested function index"))?
                    .stmt,
            )?
            .ok_or_else(|| {
                super::inference_failure("registered nested function is not a declaration")
            })?;
        let (ty, body_expected, inferred_from_default) = {
            let function = self
                .nested_functions
                .get(index)
                .ok_or_else(|| super::inference_failure("invalid nested function index"))?;
            (
                function.ty.clone(),
                function.body_expected.clone(),
                function.inferred_from_default.clone(),
            )
        };
        let span = self
            .ast
            .try_stmt(declaration.body)
            .map_err(super::arena_failure)?
            .span;
        self.nested_function_bodies.push(index);
        self.enter_function_declaration_narrow_boundary();
        // A declaration's returns widen whatever it is passed to.
        let keeps_returned_literals = false;
        let (kind, closure_ty, _reported) = self.infer_arrow_with_inferred_defaults(
            declaration.params.clone(),
            declaration.return_type.clone(),
            declaration.type_predicate.clone(),
            ArrowBody::Block(declaration.body),
            Some(&body_expected),
            &inferred_from_default,
            keeps_returned_literals,
            span,
        )?;
        self.exit_closure_narrow_boundary()?;
        self.nested_function_bodies.pop();
        self.nested_functions
            .get_mut(index)
            .ok_or_else(|| super::inference_failure("invalid nested function index"))?
            .defined = true;
        let value = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span,
                ty: closure_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.typed_ast
            .nested_function_names
            .insert(value, declaration.name.clone());
        self.typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::AssignLocal {
                    ident: declaration.name,
                    target_ty: ty,
                    value,
                    boxed: false,
                    narrowed_shadow_ty: None,
                },
                span,
            })
            .map_err(crate::typechecker::arena_failure)
    }
}

/// What a nested declaration has that a closure can't — type parameters or a
/// default value — and where.
fn nested_function_rejection(declaration: &Declaration) -> Option<(Span, &'static str)> {
    if let Some(generic) = declaration.generics.first() {
        return Some((generic.span, "a nested function cannot be generic"));
    }
    None
}
