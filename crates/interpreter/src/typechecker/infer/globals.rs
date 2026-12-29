//! Step 2 — top-level let/const + non-decl statements (source order).

use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use crate::{ClassMember, StmtKind, TypedStmt, TypedStmtKind, ValueKind};

use std::collections::BTreeSet;

use super::Inferer;
use super::narrowing::BindingId;

impl<'a> Inferer<'a> {
    pub(super) fn infer_global_variables(&mut self) -> Result<(), CompilerFailure> {
        let top_level: Vec<_> = self.ast.top_level.clone();
        self.collect_later_globals()?;
        // Assignments to module `let`s narrow them for later top-level
        // statements. Function bodies are inferred after this frame is gone.
        self.push_narrow_frame(super::narrowing::NarrowEnv::new());
        for &stmt_id in &top_level {
            self.keep_only_global_narrowings();
            let stmt = self
                .ast
                .try_stmt(stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            let span = stmt.span;
            match stmt.kind {
                // Functions are deferred to step 3 so their bodies see the
                // complete top-level symbol table.
                StmtKind::Function { .. } => {}
                StmtKind::InterfaceDecl { .. }
                | StmtKind::EnumDecl { .. }
                | StmtKind::TypeAliasDecl { .. } => {}
                // Static fields are module globals: their initializers
                // evaluate here, in source order interleaved with `let`/`const` —
                // the TS module-initialization order.
                StmtKind::ClassDecl {
                    name,
                    members,
                    extends,
                    ..
                } => {
                    self.reject_parent_declared_later(&name.name, extends.as_ref(), &top_level)?;
                    self.record_class_declaration_point(&name.name);
                    self.infer_static_field_globals(&name, &members)?;
                    self.infer_inherited_static_field_globals(&name)?;
                }
                StmtKind::Import { .. } => {}
                StmtKind::Let {
                    name,
                    ty,
                    value,
                    doc,
                } => {
                    if self.reject_intrinsic_name(&name) {
                        self.forget_later_global(&name.name);
                        continue;
                    }
                    let hint = ty.as_ref().map(|a| self.resolve_type(a)).transpose()?;
                    let (typed_value, value_ty) =
                        self.infer_expr_keeping_literals(value, hint.as_ref(), true)?;
                    let value_ty =
                        self.absorb_into_declared(hint.as_ref(), typed_value, value_ty)?;
                    // Reassignable, so a fresh literal widens, except for an
                    // annotated pattern's default; see the block-scoped `Let`
                    // arm in `stmt.rs`.
                    let annotated_default =
                        self.annotated_default_binding_type(value, &value_ty)?;
                    let bound = match (hint, annotated_default) {
                        (Some(hint), _) => hint,
                        (None, Some(component)) => component,
                        (None, None) => self.widen_fresh_literals(typed_value, &value_ty)?,
                    };
                    let bound = self.evolving_storage_type(&name, bound);
                    let bound = self.pattern_binding_storage_type(value, bound)?;
                    let bound = self.global_storage_ty(&name.name, bound);
                    self.finish_later_global(&name, &bound)?;
                    self.bind_top(
                        &name,
                        ValueKind::Let {
                            ty: bound.clone(),
                            doc: doc.clone(),
                        },
                    )?;
                    let mangled = self.mangle_top_symbol(&name.name)?;
                    let origin =
                        self.initializer_literal_origin(ty.is_some(), typed_value, &bound)?;
                    self.record_global_literal_origin(mangled.clone(), origin);
                    self.typed_ast
                        .rebindable_globals
                        .insert(mangled.clone(), name.name.clone());
                    self.add_typed_global(crate::TypedGlobal {
                        name: name.clone(),
                        mangled_name: mangled.clone(),
                        ty: bound.clone(),
                        kind: crate::GlobalKind::Let,
                        doc,
                        span,
                    })?;
                    self.narrow_global_initializer(
                        &name,
                        &mangled,
                        &bound,
                        ty.is_some(),
                        (value, typed_value),
                        value_ty,
                    )?;
                    self.push_global_assignment(name, mangled, bound, typed_value, span)?;
                }
                StmtKind::Const {
                    name,
                    ty,
                    value,
                    doc,
                } => {
                    if self.reject_intrinsic_name(&name) {
                        self.forget_later_global(&name.name);
                        continue;
                    }
                    // Keeps the literal types its value passes through; see the
                    // block-scoped `Const` arm in `stmt.rs`.
                    let hint = ty.as_ref().map(|a| self.resolve_type(a)).transpose()?;
                    let (typed_value, value_ty) =
                        self.infer_expr_keeping_literals(value, hint.as_ref(), hint.is_none())?;
                    let value_ty =
                        self.absorb_into_declared(hint.as_ref(), typed_value, value_ty)?;
                    let origin =
                        self.initializer_literal_origin(ty.is_some(), typed_value, &value_ty)?;
                    let annotated = hint.is_some();
                    let bound = hint.unwrap_or_else(|| value_ty.clone());
                    let bound = self.evolving_storage_type(&name, bound);
                    let bound = self.pattern_binding_storage_type(value, bound)?;
                    self.finish_later_global(&name, &bound)?;
                    self.bind_top(
                        &name,
                        ValueKind::Const {
                            ty: bound.clone(),
                            doc: doc.clone(),
                        },
                    )?;
                    let mangled = self.mangle_top_symbol(&name.name)?;
                    self.record_global_literal_origin(mangled.clone(), origin);
                    if ty.is_none() {
                        self.record_global_aliased_condition(mangled.clone(), typed_value);
                    }
                    if crate::lower_patterns::is_pattern_value(&name.name) {
                        self.pattern_sources.insert(name.name.clone(), typed_value);
                    }
                    self.add_typed_global(crate::TypedGlobal {
                        name: name.clone(),
                        mangled_name: mangled.clone(),
                        ty: bound.clone(),
                        kind: crate::GlobalKind::Const,
                        doc,
                        span,
                    })?;
                    self.narrow_global_initializer(
                        &name,
                        &mangled,
                        &bound,
                        annotated,
                        (value, typed_value),
                        value_ty,
                    )?;
                    self.push_global_assignment(name, mangled, bound, typed_value, span)?;
                }
                StmtKind::ObjectRest {
                    is_const,
                    name,
                    source,
                    exclude,
                    ty,
                    doc,
                } => {
                    if self.reject_intrinsic_name(&name) {
                        continue;
                    }
                    let (typed_value, bound) =
                        self.infer_object_rest_value(source, &exclude, ty.as_ref(), span)?;
                    self.bind_global_object_rest(name, is_const, bound, typed_value, doc, span)?;
                }
                _ => {
                    if let Some(typed_id) = self.infer_stmt(stmt_id)? {
                        self.typed_ast.top_level_statements.push(typed_id);
                    }
                }
            }
        }
        self.pop_narrow_frame()?;
        Ok(())
    }

    /// Binds a module-level `{ ...rest }` as a module variable holding
    /// `typed_value`, typed `bound`.
    fn bind_global_object_rest(
        &mut self,
        name: crate::Ident,
        is_const: bool,
        bound: crate::Type,
        typed_value: crate::ExprId,
        doc: Option<crate::DocComment>,
        span: crate::Span,
    ) -> Result<(), CompilerFailure> {
        let (value_kind, global_kind) = if is_const {
            let kind = ValueKind::Const {
                ty: bound.clone(),
                doc: doc.clone(),
            };
            (kind, crate::GlobalKind::Const)
        } else {
            let kind = ValueKind::Let {
                ty: bound.clone(),
                doc: doc.clone(),
            };
            (kind, crate::GlobalKind::Let)
        };
        self.bind_top(&name, value_kind)?;
        let mangled = self.mangle_top_symbol(&name.name)?;
        if !is_const {
            self.typed_ast
                .rebindable_globals
                .insert(mangled.clone(), name.name.clone());
        }
        self.add_typed_global(crate::TypedGlobal {
            name: name.clone(),
            mangled_name: mangled.clone(),
            ty: bound.clone(),
            kind: global_kind,
            doc,
            span,
        })?;
        self.push_global_assignment(name, mangled, bound, typed_value, span)
    }

    /// Runs a module variable's initializer in source order.
    fn push_global_assignment(
        &mut self,
        ident: crate::Ident,
        mangled: crate::MangledName,
        target_ty: crate::Type,
        value: crate::ExprId,
        span: crate::Span,
    ) -> Result<(), CompilerFailure> {
        let assign_id = self
            .typed_ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::AssignGlobal {
                    ident,
                    mangled,
                    target_ty,
                    value,
                },
                span,
            })
            .map_err(crate::typechecker::arena_failure)?;
        self.typed_ast.top_level_statements.push(assign_id);
        Ok(())
    }

    /// A module variable declared as a union starts narrowed to its
    /// initializer, as a local one does, unless the initializer was rejected.
    /// A destructured one narrows to its part of the destructured value.
    /// `annotated` tells whether `declared` was written or inferred; `value` is
    /// the initializer and its typed form.
    fn narrow_global_initializer(
        &mut self,
        name: &crate::Ident,
        mangled: &crate::MangledName,
        declared: &crate::Type,
        annotated: bool,
        (value, typed_value): (crate::ExprId, crate::ExprId),
        value_ty: crate::Type,
    ) -> Result<(), CompilerFailure> {
        if !super::assignable(&value_ty, declared, self.resolver()) {
            return Ok(());
        }
        let flow_ty = match self.pattern_binding_flow_type(value)? {
            Some(flow_ty) => flow_ty,
            None => self.assigned_flow_type(declared, annotated, typed_value, value_ty)?,
        };
        if self.evolving_bindings.contains(&name.span) {
            return self.narrow_evolving_binding(name, flow_ty);
        }
        if !super::stmt::initializer_may_narrow(declared, &flow_ty) {
            return Ok(());
        }
        let narrowed = self.initializer_narrowed_ty(declared, flow_ty);
        self.renarrow_global_after_write(name, mangled, declared, narrowed, None)
    }

    /// Top-level statements are not wrapped in narrowing regions, so only a
    /// module variable's own narrowing, read live, carries to the next one,
    /// and only for a variable no function writes: a statement between may
    /// call that function.
    fn keep_only_global_narrowings(&mut self) {
        let written = self.function_written_global_names();
        let is_unwritten_global = |path: &super::narrowing::ReferencePath| {
            path.chain.is_empty()
                && matches!(&path.root, BindingId::Global(mangled) if !written.contains(mangled))
        };
        if let Some(env) = self.narrow_scopes.last_mut() {
            env.retain(|path, _| is_unwritten_global(path));
        }
    }

    /// The mangled names of the module variables some function assigns.
    fn function_written_global_names(&self) -> BTreeSet<crate::MangledName> {
        self.top_symbols
            .iter()
            .filter(|(name, _)| self.function_written_globals.contains(*name))
            .map(|(_, entry)| entry.mangled_name.clone())
            .collect()
    }

    /// `class Sub extends Later` where `Later` is declared further down this
    /// module: the `extends` clause reads `Later` before its declaration has
    /// run, which throws in JavaScript, and tsc rejects it (TS2449).
    fn reject_parent_declared_later(
        &mut self,
        class_name: &str,
        extends: Option<&crate::TypeAnnotation>,
        top_level: &[crate::StmtId],
    ) -> Result<(), CompilerFailure> {
        let Some(annotation) = extends else {
            return Ok(());
        };
        let parent = match self.types.lookup(class_name).map(|sym| &sym.kind) {
            Some(crate::TypeKind::Class {
                extends: Some(extends),
                ..
            }) => extends.parent.clone(),
            _ => return Ok(()),
        };
        if self
            .typed_ast
            .class_declaration_points
            .contains_key(&parent)
        {
            return Ok(());
        }
        let Some(parent_name) = self.later_class_declaration(&parent, top_level)? else {
            return Ok(());
        };
        self.error(
            annotation.span,
            ts::class_used_before_declaration(parent_name),
        );
        Ok(())
    }

    /// The name of the class `mangled` when one of the module's `top_level`
    /// statements declares it.
    fn later_class_declaration(
        &self,
        mangled: &crate::MangledName,
        top_level: &[crate::StmtId],
    ) -> Result<Option<String>, CompilerFailure> {
        for &stmt_id in top_level {
            let stmt = self.ast.try_stmt(stmt_id).map_err(super::arena_failure)?;
            let StmtKind::ClassDecl { name, .. } = &stmt.kind else {
                continue;
            };
            let declares = self
                .types
                .lookup(&name.name)
                .is_some_and(|sym| &sym.mangled_name == mangled);
            if declares {
                return Ok(Some(name.name.clone()));
            }
        }
        Ok(None)
    }

    fn record_class_declaration_point(&mut self, class_name: &str) {
        let Some(sym) = self.types.lookup(class_name) else {
            return;
        };
        let point = self.typed_ast.top_level_statements.len();
        self.typed_ast
            .class_declaration_points
            .insert(sym.mangled_name.clone(), point);
    }

    /// One module global per static field, keyed `Class#static#name`. Fields
    /// whose signature was rejected in `bind_class` (uninitialized) are absent
    /// from `static_fields` and skipped here.
    fn infer_static_field_globals(
        &mut self,
        class_name: &crate::Ident,
        members: &[ClassMember],
    ) -> Result<(), CompilerFailure> {
        let Some(sym) = self.types.lookup(&class_name.name) else {
            return Ok(());
        };
        let crate::TypeKind::Class { static_fields, .. } = &sym.kind else {
            return Ok(());
        };
        let static_fields = static_fields.clone();
        let class_mangled = sym.mangled_name.clone();
        for member in members {
            let ClassMember::Field {
                name,
                modifiers,
                initializer,
                doc,
                span,
                ..
            } = member
            else {
                continue;
            };
            if modifiers.static_span.is_none() {
                continue;
            }
            let (Some(sig), Some(init)) = (static_fields.get(&name.name), initializer) else {
                continue;
            };
            let prev_static = self
                .current_static
                .replace((class_name.name.clone(), name.name.clone()));
            let (typed_value, value_ty) = self.infer_expr(*init, Some(&sig.ty))?;
            let value_ty = self.absorb_into_declared(Some(&sig.ty), typed_value, value_ty)?;
            self.current_static = prev_static;
            if !super::assignable(&value_ty, &sig.ty, self.resolver())
                && !matches!(value_ty, crate::Type::Error)
            {
                let init_span = self.ast.try_expr(*init).map_err(super::arena_failure)?.span;
                self.drop_contextual_mismatch(init_span, &sig.ty, &value_ty);
                self.error_with_help(
                    init_span,
                    self.mismatch_message(
                        super::mismatch::MismatchSite::Assignment,
                        &sig.ty,
                        &value_ty,
                    ),
                    vec![format!(
                        "static field `{}` initializer is `{value_ty}`, expected `{}`",
                        name.name, sig.ty
                    )],
                );
            }
            let ident = crate::Ident {
                name: format!("{}.{}", class_name.name, name.name),
                span: name.span,
            };
            let mangled = crate::mangle::static_member(&class_mangled, &name.name);
            if !sig.readonly {
                self.typed_ast
                    .rebindable_globals
                    .insert(mangled.clone(), ident.name.clone());
            }
            self.add_typed_global(crate::TypedGlobal {
                name: ident.clone(),
                mangled_name: mangled.clone(),
                ty: sig.ty.clone(),
                kind: crate::GlobalKind::Const,
                doc: doc.clone(),
                span: *span,
            })?;
            let assign_id = self
                .typed_ast
                .try_push_stmt(TypedStmt {
                    kind: TypedStmtKind::AssignGlobal {
                        ident,
                        mangled,
                        target_ty: sig.ty.clone(),
                        value: typed_value,
                    },
                    span: *span,
                })
                .map_err(crate::typechecker::arena_failure)?;
            self.typed_ast.top_level_statements.push(assign_id);
        }

        Ok(())
    }

    /// Own-property backing slots for mutable static fields inherited by
    /// `class_name` from an ancestor. Unwritten slots delegate to the parent
    /// at read time; a write through the subclass populates the subclass's own
    /// slot and leaves the ancestor's unchanged, matching JavaScript.
    fn infer_inherited_static_field_globals(
        &mut self,
        class_name: &crate::Ident,
    ) -> Result<(), CompilerFailure> {
        let Some(sym) = self.types.lookup(&class_name.name) else {
            return Ok(());
        };
        let crate::TypeKind::Class {
            extends,
            statics,
            static_fields,
            ..
        } = &sym.kind
        else {
            return Ok(());
        };
        let Some(mut cursor) = extends.as_ref().map(|e| e.parent.clone()) else {
            return Ok(());
        };
        let class_mangled = sym.mangled_name.clone();
        let mut seen: BTreeSet<String> = static_fields
            .keys()
            .chain(statics.keys())
            .cloned()
            .collect();
        let mut inherited: Vec<(String, crate::Type)> = Vec::new();
        let mut visited: BTreeSet<crate::MangledName> = BTreeSet::from([class_mangled.clone()]);
        while visited.insert(cursor.clone()) {
            let Some(ancestor) = self.class_by_mangled(&cursor) else {
                break;
            };
            let crate::TypeKind::Class {
                extends,
                statics,
                static_fields,
                ..
            } = &ancestor.kind
            else {
                break;
            };
            for name in statics.keys() {
                seen.insert(name.clone());
            }
            for (name, field) in static_fields {
                if !seen.insert(name.clone()) {
                    continue;
                }
                if field.readonly {
                    continue;
                }
                if field.visibility == crate::Visibility::Private
                    && !self.local_class_mangles.contains(&cursor)
                {
                    continue;
                }
                if self.inherited_static_field_target_class(
                    &class_mangled,
                    &cursor,
                    name,
                    &field.ty,
                    false,
                ) != class_mangled
                {
                    continue;
                }
                inherited.push((name.clone(), field.ty.clone()));
            }
            match extends {
                Some(e) => cursor = e.parent.clone(),
                None => break,
            }
        }
        let synthetic_name_span = crate::Span::at(crate::FileId::COMPILER);
        for (name, ty) in inherited {
            let ident = crate::Ident {
                name: format!("{}.{name}", class_name.name),
                span: synthetic_name_span,
            };
            let mangled = crate::mangle::static_member(&class_mangled, &name);
            self.typed_ast
                .rebindable_globals
                .insert(mangled.clone(), ident.name.clone());
            self.add_typed_global(crate::TypedGlobal {
                name: ident,
                mangled_name: mangled,
                ty,
                kind: crate::GlobalKind::Const,
                doc: None,
                span: class_name.span,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{nth_decl_value_ty, run, run_clean};
    use crate::{PackageDeclaration, Type, ValueKind};

    #[test]
    fn let_without_annotation_infers_initializer_type() {
        let ta = run_clean("let x = 1;");
        // The initializer keeps its literal type; the binding widens it.
        assert_eq!(
            nth_decl_value_ty(&ta, 0),
            Type::NumberLiteral(crate::types::LiteralF64(1.0))
        );
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("x").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::Number),
            _ => panic!("expected Let"),
        }
    }

    /// A `const` cannot be reassigned, so the literal type stays true for the whole
    /// program and is kept — as in TypeScript, where this is what lets a `const` be
    /// passed to a literal-union parameter. `let` widens; see
    /// `let_without_annotation_widens_to_the_base_primitive`.
    #[test]
    fn const_without_annotation_infers_the_literal_type() {
        let ta = run_clean(r#"const y = "hi";"#);
        assert_eq!(
            nth_decl_value_ty(&ta, 0),
            Type::StringLiteral("hi".to_string())
        );
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("y").unwrap().kind {
            ValueKind::Const { ty, .. } => {
                assert_eq!(*ty, Type::StringLiteral("hi".to_string()));
            }
            _ => panic!("expected Const"),
        }
    }

    /// The reason the literal is kept: a `const` reaches a literal-union parameter,
    /// which is what `spec.md` lists literal types as being for.
    #[test]
    fn a_const_literal_is_accepted_by_a_literal_union_parameter() {
        let (_ta, diags) = run(
            "function f(t: \"a\" | \"b\"): number { return t === \"a\" ? 1 : 2; } \
             const t = \"a\"; function main(): void { const n: number = f(t); }",
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A literal still reaches everything its base type does: arithmetic, methods,
    /// template interpolation, and a base-typed parameter.
    #[test]
    fn a_const_literal_behaves_as_its_base_type() {
        let (_ta, diags) = run("function g(s: string): number { return s.length; } \
             function main(): void { const n = 1; const m = n + 1; \
             const s = \"hi\"; const r = s.repeat(2); const t = `${n}`; \
             const l: number = g(s); }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn let_without_annotation_widens_to_the_base_primitive() {
        let ta = run_clean(r#"let y = "hi";"#);
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("y").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::String),
            _ => panic!("expected Let"),
        }
    }

    /// Only a bare literal keeps its type; a computed initializer widens even under
    /// `const`, matching TypeScript (`const a = 1 + 1` is `number`, not `2`).
    #[test]
    fn const_with_a_computed_initializer_widens() {
        let ta = run_clean("const y = 1 + 1;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Number);
    }

    /// The literal survives the `const` but not the `let`: a reassignable binding
    /// takes the base type, or its first write would be a type error. Asserted on the
    /// binding rather than the initializer, since the initializer expression `a` is
    /// still `1` — it is the binding that widens.
    #[test]
    fn let_initialized_from_a_const_literal_widens() {
        let ta = run_clean("const a = 1; let b = a;");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("b").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::Number),
            other => panic!("expected Let, got {other:?}"),
        }
    }

    /// Parentheses group, they do not compute, so the literal survives them.
    #[test]
    fn const_bound_to_a_parenthesized_literal_keeps_the_literal_type() {
        let ta = run_clean("const y = (1);");
        assert_eq!(
            nth_decl_value_ty(&ta, 0),
            Type::NumberLiteral(crate::types::LiteralF64(1.0))
        );
    }

    /// Reassigning a top-level `const` reports the reassignment and nothing else.
    /// Inferring the new value against the const's own literal type would always
    /// mismatch, stacking a spurious `expected 1, got 2` beneath the real error.
    #[test]
    fn reassigning_a_top_level_const_reports_only_the_reassignment() {
        let (_, diags) = run("const a = 1; function main(): void { a = 2; }");
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert!(
            diags[0].message.contains("because it is a constant."),
            "got: {}",
            diags[0].message
        );
    }

    #[test]
    fn top_level_forward_reference_in_initializer_diagnoses() {
        let (ta, diags) = run("let a: number = b; let b: number = 1;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'b'.");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Error);
    }

    #[test]
    fn top_level_self_reference_diagnoses() {
        let (_, diags) = run("let a: number = a;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'a'.");
    }

    #[test]
    fn function_body_can_reference_later_let() {
        let _ = run_clean("function f(): number { return r; } let r: number = 1;");
    }

    #[test]
    fn let_initializer_can_call_function_declared_later() {
        let _ = run_clean("let a: number = f(); function f(): number { return 1; }");
    }

    #[test]
    fn let_inferred_from_call_propagates() {
        let ta = run_clean(r#"function f(): string { return "x"; } let s = f();"#);
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("s").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::String),
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn let_inferred_used_later() {
        let _ = run_clean("let a = 1; let b: number = a;");
    }

    #[test]
    fn let_inferred_then_misused() {
        let (_, diags) = run("let a = 1; let b: string = a;");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Type 'number' is not assignable to type 'string'."
        );
    }

    #[test]
    fn let_annotation_mismatch_inferred_initializer() {
        let (ta, diags) = run("let a: string = 1;");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Type 'number' is not assignable to type 'string'."
        );
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("a").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::String),
            _ => panic!("expected Let"),
        }
    }
}
