//! Signature pass: resolve and register top-level function and interface declarations.

use crate::compiler_error::CompilerFailure;
use crate::lower_local_types::display_type_name;
use crate::typescript_messages as ts;

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    Diagnostic, Ident, InterfaceMember, Intrinsic, MethodSig, Param, PropertySig, Severity, Span,
    StmtKind, Type, TypeKind, TypeSymbol, ValueKind,
};

use super::{Inferer, ValueEntry};
impl<'a> Inferer<'a> {
    pub(super) fn signatures(&mut self) -> Result<bool, CompilerFailure> {
        self.pending_index_checks = Some(Vec::new());
        self.pending_constraint_checks = Some(Vec::new());
        // Enums first — their bodies are value initializers, never type
        // references, so they have no forward-reference concern and
        // their names must be visible before any other body resolves.
        let top_level: Vec<_> = self.ast.top_level.clone();
        for stmt_id in &top_level {
            let stmt = self
                .ast
                .try_stmt(*stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            if let StmtKind::EnumDecl { name, members, doc } = stmt.kind {
                self.bind_enum(name, members, doc)?;
            }
        }
        // Forward-declare every interface + alias name before resolving
        // any body, so a body can reference any user type regardless of
        // source order — recursive, forward, and mutually-recursive
        // references all resolve. Duplicate + intrinsic-name detection
        // runs in the pre-pass; the returned `skip` set names the decls
        // that hit one of those so the body binders below skip them.
        let skip = self.pre_register_type_names(&top_level)?;
        self.rejected_class_names = skip.clone();
        if !self.bind_interfaces_in_order(&top_level, &skip)? {
            return Ok(false);
        }
        // Class signatures. Names are forward-declared, so `extends` /
        // field+method types may reference any class or interface.
        for stmt_id in &top_level {
            let stmt = self
                .ast
                .try_stmt(*stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            if let StmtKind::ClassDecl {
                name,
                generics,
                extends,
                implements,
                members,
                doc,
            } = stmt.kind
            {
                if skip.contains(&name.name) {
                    continue;
                }
                let span = name.span;
                self.with_binding(name.name.clone(), |this| {
                    this.bind_class(name, generics, extends, implements, members, doc)
                })?;
                self.type_size_checkpoint(Some(span))?;
            }
        }
        // Reject `extends` cycles and incompatible overrides once every class
        // signature is bound (so the parent chain is fully resolvable), then
        // check `implements` conformance against those complete chains.
        self.check_class_inheritance(&top_level)?;
        self.check_pending_implements()?;
        for stmt_id in &top_level {
            let stmt = self
                .ast
                .try_stmt(*stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            if let StmtKind::Function {
                name,
                generics,
                params,
                return_type,
                type_predicate,
                doc,
                ..
            } = stmt.kind
            {
                if Intrinsic::from_name(&name.name).is_some() {
                    self.error(
                        name.span,
                        format!(
                            "`{}` is a reserved compiler intrinsic and cannot be redeclared",
                            name.name,
                        ),
                    );
                    continue;
                }
                // Push generics for name visibility only — no body instantiation.
                let generic_names = self.push_declared_generics(&generics)?;
                let resolved_params: Vec<Param> = self.resolve_params(&params)?;
                let (resolved_return, resolved_predicate) = match (&return_type, &type_predicate) {
                    (Some(annot), _) => (self.resolve_type(annot)?, None),
                    (None, Some(pred)) => {
                        let resolved = self.resolve_type_predicate(pred, &resolved_params)?;
                        (pred.kind().return_type(), resolved)
                    }
                    (None, None) => {
                        return Err(super::inference_failure(
                            "function declaration has no return annotation or predicate",
                        ));
                    }
                };
                self.pop_signature_generics();
                self.type_size_checkpoint(Some(name.span))?;
                self.bind_top(
                    &name,
                    ValueKind::Function {
                        overloads: Vec::new(),
                        generics: generic_names,
                        params: resolved_params,
                        ret: resolved_return,
                        type_predicate: resolved_predicate,
                        doc,
                    },
                )?;
            }
        }
        // Drain any aliases never referenced by an interface / function
        // signature so declared-but-unused aliases still resolve their
        // body (validating it + mirroring onto the typed AST). Already-
        // resolved aliases are no-ops.
        let pending: Vec<String> = self.pending_aliases.keys().cloned().collect();
        for name in pending {
            self.resolve_alias_body(&name)?;
        }
        self.validate_bound_interfaces(&top_level, &skip)?;
        // Lazy member forms exist only where forward forms were kept.
        let kept_lazy = !self.forward_forms.is_empty();
        self.check_forward_forms()?;
        if kept_lazy {
            self.settle_member_types()?;
        }
        self.check_pending_indexes();
        self.check_pending_constraints()?;
        Ok(true)
    }

    /// forward-declare every interface + alias name with a
    /// placeholder symbol so bodies resolved later can reference any
    /// type regardless of source order. Runs the duplicate-declaration
    /// and intrinsic-name checks (the binders no longer do, since after
    /// this pass every name is already present). Returns the set of
    /// names that hit a duplicate / intrinsic error, which the body
    /// binders skip. Enums are bound in full before this pass, so an
    /// enum name already present here is a genuine prior declaration.
    fn pre_register_type_names(
        &mut self,
        top_level: &[crate::StmtId],
    ) -> Result<BTreeSet<String>, CompilerFailure> {
        let mut skip: BTreeSet<String> = BTreeSet::new();
        for stmt_id in top_level {
            let stmt = self
                .ast
                .try_stmt(*stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            match stmt.kind {
                StmtKind::InterfaceDecl { name, generics, .. } => {
                    if self.types.blocking_type(&name.name).is_some() {
                        self.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            span: name.span,
                            message: match self
                                .types
                                .blocking_type(&name.name)
                                .map(|symbol| &symbol.kind)
                            {
                                Some(TypeKind::Interface { .. } | TypeKind::Class { .. }) => {
                                    format!(
                                        "duplicate declaration of interface `{}`",
                                        display_type_name(&name.name)
                                    )
                                }
                                _ => ts::duplicate_identifier(display_type_name(&name.name)),
                            },
                            help: Vec::new(),
                            notes: Vec::new(),
                        });
                        skip.insert(name.name.clone());
                        continue;
                    }
                    let generic_names = crate::GenericParameters::unconstrained(
                        generics.iter().map(|g| g.name.clone()).collect(),
                    );
                    let mangled = self.mangle_top_symbol(&name.name)?;
                    self.types.insert(
                        name.name.clone(),
                        self.package_name.to_string(),
                        TypeSymbol {
                            name: name.name.clone(),
                            mangled_name: mangled,
                            declaration_span: name.span,
                            kind: TypeKind::Interface {
                                extends: Vec::new(),
                                index: None,
                                more_indexes: Vec::new(),
                                generics: generic_names,
                                methods: BTreeMap::new(),
                                properties: BTreeMap::new(),
                                call: None,
                                construct: None,
                                dispatch: crate::Dispatch::VTable,
                                doc: None,
                            },
                            type_only: false,
                        },
                    );
                    self.unbound_types.insert(name.name.clone());
                }
                StmtKind::ClassDecl { name, generics, .. } => {
                    if self.types.blocking_type(&name.name).is_some() {
                        self.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            span: name.span,
                            message: match self
                                .types
                                .blocking_type(&name.name)
                                .map(|symbol| &symbol.kind)
                            {
                                Some(TypeKind::Interface { .. }) => {
                                    format!("duplicate declaration of class `{}`", name.name)
                                }
                                _ => ts::duplicate_identifier(display_type_name(&name.name)),
                            },
                            help: Vec::new(),
                            notes: Vec::new(),
                        });
                        skip.insert(name.name.clone());
                        continue;
                    }
                    let generic_names = crate::GenericParameters::unconstrained(
                        generics.iter().map(|g| g.name.clone()).collect(),
                    );
                    let mangled = self.mangle_top_symbol(&name.name)?;
                    self.types.insert(
                        name.name.clone(),
                        self.package_name.to_string(),
                        TypeSymbol {
                            name: name.name.clone(),
                            mangled_name: mangled,
                            declaration_span: name.span,
                            kind: TypeKind::Class {
                                abstract_class: false,
                                generics: generic_names,
                                fields: BTreeMap::new(),
                                narrowing_checks: BTreeMap::new(),
                                methods: BTreeMap::new(),
                                method_visibility: BTreeMap::new(),
                                accessors: Vec::new(),
                                constructor: Vec::new(),
                                constructor_visibility: crate::Visibility::Public,
                                statics: BTreeMap::new(),
                                static_visibility: BTreeMap::new(),
                                static_fields: BTreeMap::new(),
                                static_accessors: Vec::new(),
                                extends: None,
                                implements: Vec::new(),
                                doc: None,
                            },
                            type_only: false,
                        },
                    );
                    self.unbound_types.insert(name.name.clone());
                }
                StmtKind::TypeAliasDecl {
                    name,
                    generics,
                    ty,
                    doc,
                } => {
                    if self.reject_intrinsic_name(&name) {
                        skip.insert(name.name.clone());
                        continue;
                    }
                    if let Some(prev) = self.types.blocking_type(&name.name) {
                        let prev_span = prev.declaration_span;
                        self.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            span: name.span,
                            message: ts::duplicate_identifier(display_type_name(&name.name)),
                            help: Vec::new(),
                            notes: vec![(prev_span, "previously declared here".into())],
                        });
                        skip.insert(name.name.clone());
                        continue;
                    }
                    let generic_names = crate::GenericParameters::unconstrained(
                        generics.iter().map(|g| g.name.clone()).collect(),
                    );
                    let mangled = self.mangle_top_symbol(&name.name)?;
                    self.types.insert(
                        name.name.clone(),
                        self.package_name.to_string(),
                        TypeSymbol {
                            name: name.name.clone(),
                            mangled_name: mangled,
                            declaration_span: name.span,
                            kind: TypeKind::Alias {
                                generics: generic_names.clone(),
                                // Placeholder body — filled in by
                                // `resolve_alias_body` on first reference.
                                ty: Type::Error,
                                doc: doc.clone(),
                            },
                            type_only: false,
                        },
                    );
                    self.pending_aliases.insert(
                        name.name.clone(),
                        super::PendingAlias {
                            name,
                            generics,
                            annotation: ty,
                            doc,
                        },
                    );
                }
                _ => {}
            }
        }
        Ok(skip)
    }

    /// `toString` and `toJson` fill the universal vtable slots that `String(x)`,
    /// string interpolation and `JSON.stringify` call, whose shape is fixed at
    /// `(): string`, so an interface may declare them only so. A class's method
    /// may also take parameters that a caller can omit: the slot then calls it
    /// without them.
    pub(super) fn check_conversion_method(
        &mut self,
        owner: &str,
        name: &Ident,
        callable_without_arguments: bool,
        generics: &[String],
        ret: &crate::Type,
    ) {
        if !matches!(name.name.as_str(), "toString" | "toJson") {
            return;
        }
        if callable_without_arguments && generics.is_empty() && self.returns_string(ret) {
            return;
        }
        let parameters = if owner == "class" {
            ", with parameters only if a caller can omit them (`options?: T`),"
        } else {
            ""
        };
        self.error_with_help(
            name.span,
            format!(
                "{owner} method `{}` must have signature `(): string`",
                name.name
            ),
            vec![format!(
                "`{}` overrides the built-in conversion used by `String(x)`, \
                 string interpolation, and `JSON.stringify`; declare it as \
                 `{}(): string`{parameters} or pick another method name",
                name.name, name.name
            )],
        );
    }

    /// An interface property named `toString` or `toJson` is called by the
    /// same conversions as the method, so it must have exactly the method's
    /// type. It may be optional: an object without it converts as a plain
    /// object.
    fn check_conversion_property(&mut self, name: &Ident, ty: &crate::Type) {
        let Some(expected) = super::reserved::override_field_signature(&name.name) else {
            return;
        };
        if self.is_conversion_function(ty) {
            return;
        }
        self.error(
            name.span,
            format!(
                "interface property `{}` must have type `{expected}` (got `{ty}`)",
                name.name
            ),
        );
    }

    /// Whether `ty` is a function the conversions can call: no parameters and
    /// a return that is always a string.
    fn is_conversion_function(&self, ty: &crate::Type) -> bool {
        let crate::Type::Function {
            params,
            ret,
            has_rest: false,
            ..
        } = ty.peel()
        else {
            return false;
        };
        params.is_empty() && self.returns_string(ret)
    }

    /// Whether a conversion returning `ret` always yields a string. Any string
    /// subtype qualifies, as it does for an assignment; a type parameter
    /// doesn't, since an instance may bind it to a non-string.
    fn returns_string(&self, ret: &crate::Type) -> bool {
        !mentions_generic_param(ret)
            && super::assignable(ret, &crate::Type::String, self.resolver())
    }

    pub(super) fn bind_interface(
        &mut self,
        name: Ident,
        generics: Vec<crate::TypeParameterAnnotation>,
        members: Vec<InterfaceMember>,
        extends: Vec<crate::TypeAnnotation>,
        doc: Option<crate::DocComment>,
    ) -> Result<(), CompilerFailure> {
        // Duplicate detection happened in `pre_register_type_names`;
        // this binder is only reached for a non-duplicate name and
        // overwrites that name's forward-declared placeholder.
        let generic_names = self.push_declared_generics(&generics)?;
        let mut method_sigs: BTreeMap<String, MethodSig> = BTreeMap::new();
        let mut property_sigs: BTreeMap<String, PropertySig> = BTreeMap::new();
        let mut typed_members: Vec<crate::TypedInterfaceMember> = Vec::new();
        let mut inherited = Vec::new();
        let mut signatures = super::records::InheritedSignatures::default();
        let mut bases = Vec::new();
        for base in extends {
            bases.extend(self.inherit_interface(
                &base,
                &mut method_sigs,
                &mut signatures,
                &mut property_sigs,
                &mut inherited,
            )?);
        }
        let own_indexes: Vec<_> = members
            .iter()
            .filter_map(|member| match member {
                InterfaceMember::IndexSignature(annotation) => Some(annotation.clone()),
                _ => None,
            })
            .collect();
        let own_indexes = self.resolve_index_signatures(&own_indexes)?;
        // An own signature replaces an inherited one of the same key.
        inherited.retain(|base: &crate::IndexSignature| {
            !own_indexes
                .iter()
                .any(|own| own.key.peel() == base.key.peel())
        });
        inherited.extend(own_indexes);
        let (index, more_indexes) = crate::split_index_signatures(inherited);
        let mut own_names = BTreeSet::new();
        let mut method_names = BTreeSet::new();
        let (mut own_call, mut own_construct) = (None, None);
        for member in members {
            match member {
                InterfaceMember::IndexSignature(_) => {}
                InterfaceMember::CallSignature {
                    params,
                    return_type,
                    span,
                    doc: s_doc,
                } => {
                    if own_call.is_some() {
                        self.error(
                            span,
                            format!(
                                "duplicate call signature on interface `{}`",
                                display_type_name(&name.name)
                            ),
                        );
                        continue;
                    }
                    let (_, resolved_params, resolved_ret) =
                        self.resolve_method_signature(&[], &params, Some(&return_type))?;
                    typed_members.push(crate::TypedInterfaceMember::CallSignature {
                        span,
                        generics: Default::default(),
                        params: typed_interface_params(&params, &resolved_params),
                        return_type: resolved_ret.clone(),
                        doc: s_doc.clone(),
                    });
                    own_call = Some(MethodSig {
                        overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: resolved_params,
                        ret: resolved_ret,
                        predicate: None,
                        doc: s_doc,
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    });
                }
                InterfaceMember::ConstructSignature {
                    generics: s_generics,
                    params,
                    return_type,
                    span,
                    doc: s_doc,
                } => {
                    if own_construct.is_some() {
                        self.error(
                            span,
                            format!(
                                "duplicate construct signature on interface `{}`",
                                display_type_name(&name.name)
                            ),
                        );
                        continue;
                    }
                    if self.reject_shadowing_method_generics(&s_generics, &generic_names) {
                        continue;
                    }
                    let (s_generic_names, resolved_params, resolved_ret) =
                        self.resolve_method_signature(&s_generics, &params, Some(&return_type))?;
                    typed_members.push(crate::TypedInterfaceMember::ConstructSignature {
                        span,
                        generics: s_generic_names.clone(),
                        params: typed_interface_params(&params, &resolved_params),
                        return_type: resolved_ret.clone(),
                        doc: s_doc.clone(),
                    });
                    own_construct = Some(MethodSig {
                        overloads: Vec::new(),
                        optional: false,
                        generics: s_generic_names,
                        params: resolved_params,
                        ret: resolved_ret,
                        predicate: None,
                        doc: s_doc,
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    });
                }
                InterfaceMember::Method {
                    name: m_name,
                    generics: m_generics,
                    optional,
                    params,
                    return_type,
                    span: _,
                    doc: m_doc,
                } => {
                    if !own_names.insert(m_name.name.clone()) {
                        // TypeScript reads a second method of one name as an
                        // overload, which Submilli's interfaces don't have.
                        let duplicate = format!(
                            "duplicate member `{}` on interface `{}`",
                            m_name.name,
                            display_type_name(&name.name),
                        );
                        self.error(
                            m_name.span,
                            if method_names.contains(&m_name.name) {
                                duplicate
                            } else {
                                ts::duplicate_identifier(&m_name.name)
                            },
                        );
                        continue;
                    }
                    method_names.insert(m_name.name.clone());
                    let shadow_rejected =
                        self.reject_shadowing_method_generics(&m_generics, &generic_names);
                    // Even on shadow rejection, keep resolving the
                    // sig so any downstream type errors surface in
                    // one pass.
                    let (m_generic_names, resolved_params, resolved_ret) =
                        self.resolve_method_signature(&m_generics, &params, Some(&return_type))?;
                    if shadow_rejected {
                        continue;
                    }
                    self.check_conversion_method(
                        "interface",
                        &m_name,
                        resolved_params.is_empty(),
                        &m_generic_names,
                        &resolved_ret,
                    );
                    typed_members.push(crate::TypedInterfaceMember::Method {
                        name: m_name.clone(),
                        generics: m_generic_names.clone(),
                        params: typed_interface_params(&params, &resolved_params),
                        return_type: resolved_ret.clone(),
                        doc: m_doc.clone(),
                    });
                    property_sigs.remove(&m_name.name);
                    method_sigs.insert(
                        m_name.name,
                        MethodSig {
                            overloads: Vec::new(),
                            optional,
                            generics: m_generic_names,
                            params: resolved_params,
                            ret: resolved_ret,
                            predicate: None,
                            doc: m_doc,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    );
                }
                InterfaceMember::Property {
                    name: p_name,
                    ty,
                    optional,
                    readonly,
                    span: _,
                    doc: p_doc,
                } => {
                    if !own_names.insert(p_name.name.clone()) {
                        self.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            span: p_name.span,
                            message: ts::duplicate_identifier(&p_name.name),
                            help: vec![format!(
                                "duplicate member `{}` on interface `{}`",
                                p_name.name,
                                display_type_name(&name.name),
                            )],
                            notes: Vec::new(),
                        });
                        continue;
                    }
                    let resolved_ty = self.resolve_type(&ty)?;
                    self.check_conversion_property(&p_name, &resolved_ty);
                    typed_members.push(crate::TypedInterfaceMember::Property {
                        name: p_name.clone(),
                        ty: resolved_ty.clone(),
                        readonly,
                        optional,
                        doc: p_doc.clone(),
                    });
                    method_sigs.remove(&p_name.name);
                    property_sigs.insert(
                        p_name.name,
                        PropertySig {
                            ty: resolved_ty,
                            readonly,
                            optional,
                            intrinsic: false,
                            doc: p_doc,
                        },
                    );
                }
            }
        }
        self.pop_signature_generics();
        let typed_decl = crate::TypedTypeDecl::Interface(crate::TypedInterfaceDecl {
            more_indexes: more_indexes.clone(),
            property_names: property_sigs.keys().cloned().collect(),
            name: name.clone(),
            generics: generic_names.clone(),
            extends: bases.clone(),
            members: typed_members,
            index: index.clone(),
            doc: doc.clone(),
        });
        let mangled = self.mangle_top_symbol(&name.name)?;
        let symbol = TypeSymbol {
            name: name.name.clone(),
            mangled_name: mangled,
            declaration_span: name.span,
            kind: TypeKind::Interface {
                extends: bases,
                more_indexes,
                index,
                generics: generic_names,
                methods: method_sigs,
                properties: property_sigs,
                call: own_call.or(signatures.call),
                construct: own_construct.or(signatures.construct),
                // User-declared interfaces use vtable dispatch; the prelude opts into direct/static dispatch.
                dispatch: crate::Dispatch::VTable,
                doc,
            },
            type_only: false,
        };
        self.add_typed_type_decl(typed_decl, symbol.clone())?;
        self.types
            .insert(name.name.clone(), self.package_name.to_string(), symbol);

        Ok(())
    }

    /// Reports each of a method's or construct signature's type parameters
    /// that shadows one of the interface's: a declaration has no body to walk,
    /// so no unique body-form IDs are available for substitution.
    fn reject_shadowing_method_generics(
        &mut self,
        generics: &[crate::TypeParameterAnnotation],
        interface_generics: &crate::GenericParameters,
    ) -> bool {
        let mut rejected = false;
        for g in generics {
            if interface_generics.iter().any(|i| i == &g.name) {
                self.error(
                    g.span,
                    format!(
                        "method generic `{}` shadows interface generic `{}`",
                        g.name, g.name,
                    ),
                );
                rejected = true;
            }
        }
        rejected
    }

    pub(super) fn reject_intrinsic_name(&mut self, name: &Ident) -> bool {
        if Intrinsic::from_name(&name.name).is_some() {
            self.error(
                name.span,
                format!(
                    "`{}` is a reserved compiler intrinsic and cannot be redeclared",
                    name.name,
                ),
            );
            true
        } else {
            false
        }
    }

    /// A method's generics, parameters and return type, resolved
    /// [`with_method_signature`](Self::with_method_signature).
    pub(super) fn resolve_method_signature(
        &mut self,
        generics: &[crate::TypeParameterAnnotation],
        params: &[crate::ParamDecl],
        return_type: Option<&crate::TypeAnnotation>,
    ) -> Result<(crate::GenericParameters, Vec<Param>, Type), CompilerFailure> {
        let names = self.with_method_signature(|this| this.push_declared_generics(generics))?;
        let resolved = self.with_method_signature(|this| {
            let params = this.resolve_params(params)?;
            let ret = match return_type {
                Some(annotation) => this.resolve_type(annotation)?,
                None => Type::Void,
            };
            Ok((params, ret))
        });
        self.pop_signature_generics();
        let (params, ret) = resolved?;
        Ok((names, params, ret))
    }

    /// Run `resolve` with [`Inferer::resolving_method_signature`] set: a
    /// reference there to the type being bound (`patch(changes:
    /// Partial<User>)`) is no cycle.
    pub(super) fn with_method_signature<T>(
        &mut self,
        resolve: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        self.resolving_method_signature = true;
        let result = resolve(self);
        self.resolving_method_signature = false;
        result
    }

    /// Resolves a whole parameter list. The list is resolved together because a
    /// default value has to know the *sibling* parameter names: a default is
    /// evaluated in the function's own scope, so an identifier naming a
    /// parameter refers to that parameter, never to a global of the same name.
    pub(super) fn resolve_params(
        &mut self,
        params: &[crate::ParamDecl],
    ) -> Result<Vec<Param>, CompilerFailure> {
        self.report_duplicate_params(params.iter().map(|p| &p.name));
        // Symbols seeded for an unannotated default are temporary: they are
        // removed here whether resolving succeeds or fails.
        let mut seeded = Vec::new();
        let needs_seeding = params
            .iter()
            .any(|param| param.ty.is_none() && param.default.is_some());
        let result = if needs_seeding {
            self.seed_default_signature_symbols(&mut seeded)
        } else {
            Ok(())
        }
        .and_then(|()| self.resolve_params_in_scope(params));
        for name in seeded {
            self.top_symbols.remove(&name);
        }
        result
    }

    fn resolve_params_in_scope(
        &mut self,
        params: &[crate::ParamDecl],
    ) -> Result<Vec<Param>, CompilerFailure> {
        self.scopes.push();
        let result = (|| {
            let mut resolved = Vec::new();
            for param in params {
                let slot = self.resolve_param(param)?;
                self.scopes.insert(
                    param.name.name.clone(),
                    slot.ty.clone(),
                    false,
                    param.name.span,
                );
                resolved.push(slot);
            }
            Ok(resolved)
        })();
        self.scopes.pop();
        result
    }

    /// Default inference precedes global initializer inference. Make declared
    /// value types available temporarily, recording each name in `seeded`;
    /// runtime defaults still resolve and execute in the later callee-body pass.
    fn seed_default_signature_symbols(
        &mut self,
        seeded: &mut Vec<String>,
    ) -> Result<(), CompilerFailure> {
        let statements = self
            .ast
            .top_level
            .iter()
            .map(|id| {
                self.ast
                    .try_stmt(*id)
                    .cloned()
                    .map_err(super::arena_failure)
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Function return annotations are independent of declaration order,
        // and annotated globals can be forward references from an initializer.
        self.seed_function_signatures(&statements, seeded)?;
        self.seed_annotated_globals(&statements, seeded)?;
        self.seed_inferred_globals(&statements, seeded)
    }

    fn seed_function_signatures(
        &mut self,
        statements: &[crate::Stmt],
        seeded: &mut Vec<String>,
    ) -> Result<(), CompilerFailure> {
        for statement in statements {
            let StmtKind::Function {
                name,
                generics,
                params,
                return_type,
                type_predicate,
                doc,
                ..
            } = &statement.kind
            else {
                continue;
            };
            if self.top_symbols.contains_key(&name.name) {
                continue;
            }
            let names = self.push_declared_generics(generics)?;
            let signature = self
                .seed_signature_parts(params, return_type.as_ref(), type_predicate.as_ref())
                .map(|(params, ret)| ValueKind::Function {
                    overloads: Vec::new(),
                    generics: names,
                    params,
                    ret,
                    type_predicate: None,
                    doc: doc.clone(),
                });
            self.pop_signature_generics();
            self.bind_top(name, signature?)?;
            seeded.push(name.name.clone());
        }
        Ok(())
    }

    /// A seeded function's parameters and return type, from its annotations
    /// alone: an unannotated parameter is `unknown`, and an unannotated return
    /// is `Error`, so nothing is inferred from a body that hasn't been checked.
    fn seed_signature_parts(
        &mut self,
        params: &[crate::ParamDecl],
        return_type: Option<&crate::TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
    ) -> Result<(Vec<Param>, Type), CompilerFailure> {
        let params = params
            .iter()
            .map(|param| {
                let ty = param
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_type(ty))
                    .transpose()?
                    .unwrap_or(Type::Unknown);
                let seeded = Param {
                    name: param.name.name.clone(),
                    ty,
                    optional: param.is_omittable(),
                    rest: param.rest,
                    default: param.default.map(|_| crate::DefaultValue::Undefined),
                };
                Ok(Param {
                    ty: super::expr::callable_parameter_type(&seeded),
                    ..seeded
                })
            })
            .collect::<Result<Vec<_>, CompilerFailure>>()?;
        let ret = match return_type {
            Some(ret) => self.resolve_type(ret)?,
            None => type_predicate.map_or(Type::Error, |pred| pred.kind().return_type()),
        };
        Ok((params, ret))
    }

    fn seed_annotated_globals(
        &mut self,
        statements: &[crate::Stmt],
        seeded: &mut Vec<String>,
    ) -> Result<(), CompilerFailure> {
        for statement in statements {
            let (StmtKind::Let {
                name,
                ty: Some(ty),
                doc,
                ..
            }
            | StmtKind::Const {
                name,
                ty: Some(ty),
                doc,
                ..
            }) = &statement.kind
            else {
                continue;
            };
            if self.top_symbols.contains_key(&name.name) {
                continue;
            }
            let ty = self.resolve_type(ty)?;
            self.bind_top(
                name,
                ValueKind::Const {
                    ty,
                    doc: doc.clone(),
                },
            )?;
            seeded.push(name.name.clone());
        }
        Ok(())
    }

    fn seed_inferred_globals(
        &mut self,
        statements: &[crate::Stmt],
        seeded: &mut Vec<String>,
    ) -> Result<(), CompilerFailure> {
        for statement in statements {
            let (StmtKind::Let {
                name,
                ty: None,
                value,
                doc,
            }
            | StmtKind::Const {
                name,
                ty: None,
                value,
                doc,
            }) = &statement.kind
            else {
                continue;
            };
            if self.top_symbols.contains_key(&name.name) {
                continue;
            }
            let (_, ty) = self.infer_expr(*value, None)?;
            self.bind_top(
                name,
                ValueKind::Const {
                    ty: ty.widen_literal(),
                    doc: doc.clone(),
                },
            )?;
            seeded.push(name.name.clone());
        }
        Ok(())
    }

    /// Reject a parameter name declared twice in one list, anchored at the
    /// second occurrence and pointing back at the first.
    ///
    /// The later binding wins, so the earlier parameter is unreachable — the
    /// body can never name it, and the failure mode is a wrong value rather than
    /// an error. Takes the names alone so the two lists that do not reach
    /// [`resolve_params`](Self::resolve_params) — an arrow's parameters, and a
    /// function-*type* annotation's, whose names are documentary but still have
    /// to be distinct — can call it with what they have.
    pub(super) fn report_duplicate_params<'p>(
        &mut self,
        names: impl IntoIterator<Item = &'p Ident>,
    ) {
        let mut seen: BTreeMap<&str, Span> = BTreeMap::new();
        for ident in names {
            let name = ident.name.as_str();
            match seen.get(name) {
                Some(prev) => self.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    span: ident.span,
                    message: ts::duplicate_identifier(name),
                    help: vec![format!(
                        "the later `{name}` wins, so the first is unreachable — rename one"
                    )],
                    notes: vec![(*prev, "previously declared here".to_string())],
                }),
                None => {
                    seen.insert(name, ident.span);
                }
            }
        }
    }

    fn resolve_param(&mut self, p: &crate::ParamDecl) -> Result<Param, CompilerFailure> {
        let ty = if let Some(annotation) = &p.ty {
            self.resolve_type(annotation)?
        } else if let Some(default) = p.default {
            self.parameter_default_type(default)?
        } else {
            Type::Error
        };
        // Parameter properties keep the initializer's type before omission widens
        // the callable input to include undefined.
        self.record_authored_parameter_type(
            p.name.span,
            &crate::ObjectField::widen_optional(p.optional, ty.clone()),
        );
        // Parser already rejects rest + default and non-trailing rest; here we check the
        // annotation is present and resolves to an array.
        if p.rest {
            if p.ty.is_none() {
                self.error_with_help(
                    p.name.span,
                    ts::rest_parameter_implicitly_any(&p.name.name),
                    vec![format!(
                        "rest parameter `{}` requires a type annotation",
                        p.name.name,
                    )],
                );
            // NOT peeled: an aliased array type passes this gate but the
            // rest-param lowering still dispatches on the unpeeled type and
            // emits a scalar where a ref is expected.
            } else if ty.rest_element().is_none() && !matches!(ty, Type::Error) {
                self.error_with_help(
                    p.name.span,
                    ts::rest_parameter_not_array(),
                    vec![format!(
                        "rest parameter `{}` type must be an array, got `{}`",
                        p.name.name, ty,
                    )],
                );
            }
            return Ok(Param::rest(p.name.name.clone(), ty));
        }
        let optional = p.is_omittable();
        let ty = if optional {
            Type::union(vec![ty, Type::Undefined])
        } else {
            ty
        };
        Ok(Param {
            name: p.name.name.clone(),
            ty,
            rest: false,
            optional,
            default: p.default.map(|_| crate::DefaultValue::Undefined),
        })
    }

    pub(super) fn bind_top(
        &mut self,
        name: &Ident,
        kind: ValueKind,
    ) -> Result<(), CompilerFailure> {
        if let Some(existing) = self.top_symbols.get(&name.name) {
            let prev_span = existing.declaration_span;
            let message = if self.imported_values.contains(&name.name) {
                ts::import_conflicts_with_local(&name.name)
            } else if existing.package_name != self.package_name {
                redeclared_builtin_message(&name.name)
            } else {
                redeclared_value_message(&name.name, &existing.kind, &kind)
            };
            self.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                span: name.span,
                message,
                help: vec![],
                notes: vec![(prev_span, "previously declared here".to_string())],
            });
            return Ok(());
        }
        let mangled_name = self.mangle_top_symbol(&name.name)?;
        self.top_symbols.insert(
            name.name.clone(),
            ValueEntry {
                declaration_span: name.span,
                package_name: self.package_name.to_string(),
                symbol_name: name.name.clone(),
                kind,
                mangled_name,
            },
        );

        Ok(())
    }
}

/// The part of `ty` a caller can't choose: `ty` itself, or — for a union —
/// its non-type-variable members. `None` when nothing is left, i.e. the type
/// is a type variable or a union of them.
///
/// Returns `ty` unchanged when it holds no type variable, so a caller can read
/// "something was stripped" off the result differing from what it passed in.
pub(super) fn without_type_vars(ty: &Type) -> Option<Type> {
    fn is_type_var(ty: &Type) -> bool {
        matches!(ty.peel(), Type::TypeVar(_) | Type::GenericParam { .. })
    }
    if is_type_var(ty) {
        return None;
    }
    match ty.peel() {
        Type::Union(members) => {
            let concrete: Vec<Type> = members
                .iter()
                .filter(|m| !is_type_var(m))
                .cloned()
                .collect();
            if concrete.len() == members.len() {
                return Some(ty.clone());
            }
            (!concrete.is_empty()).then(|| Type::union(concrete))
        }
        _ => Some(ty.clone()),
    }
}

/// Whether `ty` is a type parameter or a union with one among its members.
fn mentions_generic_param(ty: &crate::Type) -> bool {
    match ty.peel() {
        crate::Type::TypeVar(_) | crate::Type::GenericParam { .. } => true,
        crate::Type::Union(members) => members.iter().any(mentions_generic_param),
        _ => false,
    }
}

/// The typed form of an interface member's parameters.
fn typed_interface_params(
    params: &[crate::ParamDecl],
    resolved: &[Param],
) -> Vec<crate::TypedParam> {
    params
        .iter()
        .zip(resolved)
        .map(|(p, rp)| crate::TypedParam {
            name: p.name.clone(),
            ty: rp.ty.clone(),
            boxed: false,
            rest: rp.rest,
            optional: rp.optional,
            default: rp.default.clone(),
        })
        .collect()
}

/// The error for a top-level name that a built-in has. TypeScript lets a module
/// declare or import the name, so the wording is Submilli's.
pub(super) fn redeclared_builtin_message(name: &str) -> String {
    format!("`{name}` is a built-in and can't be declared again")
}

/// TypeScript's sentence for a second top-level value of one name, which
/// depends on what the two declarations are.
fn redeclared_value_message(name: &str, existing: &ValueKind, kind: &ValueKind) -> String {
    let is_variable =
        |kind: &ValueKind| matches!(kind, ValueKind::Let { .. } | ValueKind::Const { .. });
    if is_variable(existing) && is_variable(kind) {
        ts::cannot_redeclare_variable(name)
    } else if is_variable(existing) || is_variable(kind) {
        ts::duplicate_identifier(name)
    } else {
        ts::duplicate_function_implementation()
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{run, run_clean};

    use crate::{PackageDeclaration, Param, Type, ValueKind};

    /// `resolve_params` has five call sites and a signature can be resolved by
    /// more than one pass, so "reported once" is the property at risk — and it
    /// is a *count*, which no `expect-error` fixture directive can express.
    #[test]
    fn a_duplicate_parameter_reports_once_per_list() {
        for source in [
            "function dup(a: number, a: number): number { return a; }\n\
             function main(): string { return dup(1, 2).toString(); }",
            "function main(): string { let f = (a: number, a: number): number => a; return \"x\"; }",
            "function main(): string { let f: (a: number, a: number) => number = null; return \"x\"; }",
            "class C { m(a: number, a: number): number { return a; } }\n\
             function main(): string { return \"x\"; }",
            "interface I { m(a: number, a: number): number; }\n\
             function main(): string { return \"x\"; }",
        ] {
            let (_, diags) = run(source);
            let reported = diags
                .iter()
                .filter(|d| d.message == "Duplicate identifier 'a'.")
                .count();
            assert_eq!(
                reported, 1,
                "expected one report for:\n{source}\ngot {diags:?}"
            );
        }
    }

    /// Three of a name is two duplicates, each pointing back at the first — not
    /// one report, and not a chain where the second points at the first and the
    /// third at the second.
    #[test]
    fn three_of_a_name_reports_twice_against_the_first() {
        let (_, diags) = run(
            "function three(h: number, h: number, h: number): number { return h; }\n\
             function main(): string { return \"x\"; }",
        );
        let reports: Vec<&crate::Diagnostic> = diags
            .iter()
            .filter(|d| d.message == "Duplicate identifier 'h'.")
            .collect();
        assert_eq!(reports.len(), 2, "got {diags:?}");
        let first_note = reports[0].notes.first().map(|(span, _)| *span);
        assert_eq!(
            first_note,
            reports[1].notes.first().map(|(span, _)| *span),
            "both reports should point back at the first declaration",
        );
    }

    #[test]
    fn empty_program() {
        let ta = run_clean("");
        assert!(PackageDeclaration::from_typed_ast(&ta).values.is_empty());
    }

    #[test]
    fn function_signature_in_definitions() {
        let ta = run_clean("function f(a: number, b: string): boolean { }");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        let sym = reg.values.get("f").expect("f not found");
        match &sym.kind {
            ValueKind::Function { params, ret, .. } => {
                assert_eq!(
                    params,
                    &[Param::new("a", Type::Number), Param::new("b", Type::String),]
                );
                assert_eq!(*ret, Type::Boolean);
            }
            other => panic!("expected Function, got {other:?}"),
        }
    }

    #[test]
    fn function_void_return() {
        let ta = run_clean("function f(): void { }");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { params, ret, .. } => {
                assert!(params.is_empty());
                assert_eq!(*ret, Type::Void);
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn let_with_annotation_in_definitions() {
        let ta = run_clean("let x: number = 1;");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("x").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::Number),
            _ => panic!("expected Let"),
        }
    }

    #[test]
    fn const_with_annotation_in_definitions() {
        let ta = run_clean(r#"const y: string = "hi";"#);
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("y").unwrap().kind {
            ValueKind::Const { ty, .. } => assert_eq!(*ty, Type::String),
            _ => panic!("expected Const"),
        }
    }

    #[test]
    fn multiple_top_level_decls_in_definitions() {
        let ta = run_clean(r#"function f(): void { } let x: number = 1; const y: string = "hi";"#);
        let reg = PackageDeclaration::from_typed_ast(&ta);
        assert_eq!(reg.values.len(), 3);
        assert!(reg.values.contains_key("f"));
        assert!(reg.values.contains_key("x"));
        assert!(reg.values.contains_key("y"));
    }

    #[test]
    fn default_on_a_type_parameter_slot_diagnoses() {
        let (_, diags) = run("function f<T>(v: T = 5): void { }");
        assert_eq!(
            diags[0].message,
            "Type 'number' is not assignable to type 'T'.",
        );
    }

    /// The default has to fit the part of the union the caller can't pick, and
    /// the help says which part that is — plain "not assignable to `T | null`"
    /// reads as false, since `5` obviously fits.
    #[test]
    fn default_against_the_concrete_arm_of_a_type_parameter_union() {
        let (_, diags) = run("function f<T>(v: T | null = 5): void { }");
        assert_eq!(
            diags[0].message,
            "Type 'number' is not assignable to type 'T | null'.",
        );
        assert_eq!(diags[0].help.len(), 2);
        assert!(
            diags[0].help[1].contains("has to fit `null`"),
            "help should name the arm the default must fit, got {:?}",
            diags[0].help[1],
        );
    }

    /// A union with no type parameter in it takes the plain message — the help
    /// above would point at a type parameter that isn't there.
    #[test]
    fn default_against_a_plain_union_has_no_type_parameter_help() {
        let (_, diags) = run("type NumOrStr = number | string;\n\
             function f(v: NumOrStr = true): void { }");
        assert_eq!(
            diags[0].message,
            "Type 'boolean' is not assignable to type 'NumOrStr'.",
        );
        assert_eq!(
            diags[0].help,
            vec!["this is the default value of parameter `v`"]
        );
    }

    #[test]
    fn duplicate_function_diagnoses() {
        let (_, diags) = run("function f(): void { } function f(): void { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Duplicate function implementation.");
        assert_eq!(diags[0].notes.len(), 1);
        assert_eq!(diags[0].notes[0].1, "previously declared here");
    }

    #[test]
    fn duplicate_let_const_collision_diagnoses() {
        let (_, diags) = run("let x: number = 1; const x: number = 2;");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "Cannot redeclare block-scoped variable 'x'."
        );
    }

    #[test]
    fn top_level_expr_stmt_ignored_in_definitions() {
        let ta = run_clean("42;");
        assert!(PackageDeclaration::from_typed_ast(&ta).values.is_empty());
    }

    #[test]
    fn if_at_top_level_ignored_in_definitions() {
        let ta = run_clean("if (true) { }");
        assert!(PackageDeclaration::from_typed_ast(&ta).values.is_empty());
    }

    #[test]
    fn forward_references_supported() {
        let ta = run_clean("function a(): void { } function b(): void { }");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        assert!(reg.values.contains_key("a"));
        assert!(reg.values.contains_key("b"));
    }

    #[test]
    fn definitions_iteration_order_is_deterministic() {
        let ta = run_clean("function b(): void { } function a(): void { }");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        let names: Vec<&str> = reg.values.keys().map(std::string::String::as_str).collect();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn definitions_from_typed_ast_round_trip() {
        let src = r#"function f(a: number, b: string): boolean { return true; } let x: number = 1; const y: string = "hi";"#;
        let ta = run_clean(src);
        let reg = PackageDeclaration::from_typed_ast(&ta);
        assert_eq!(reg.values.len(), 3);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { params, ret, .. } => {
                assert_eq!(
                    params,
                    &[Param::new("a", Type::Number), Param::new("b", Type::String),]
                );
                assert_eq!(*ret, Type::Boolean);
            }
            _ => panic!("expected Function"),
        }
        match &reg.values.get("x").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::Number),
            _ => panic!("expected Let"),
        }
        match &reg.values.get("y").unwrap().kind {
            ValueKind::Const { ty, .. } => assert_eq!(*ty, Type::String),
            _ => panic!("expected Const"),
        }
    }

    #[test]
    fn definitions_from_typed_ast_skips_non_decls() {
        let ta = run_clean("42; if (true) { } let x: number = 1;");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        assert_eq!(reg.values.len(), 1);
        assert!(reg.values.contains_key("x"));
    }

    #[test]
    fn redeclaring_number_emits_duplicate_binding() {
        let (_, diags) =
            run("function Number(s: string): number { return 0; } function main(): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "`Number` is a built-in and can't be declared again"),
            "expected duplicate-binding diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn redeclaring_string_emits_duplicate_binding() {
        let (_, diags) = run("let String: number = 42; function main(): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "`String` is a built-in and can't be declared again"),
            "expected duplicate-binding diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn cannot_redeclare_console_as_function() {
        let (_, diags) = run("function console(): void { } function main(): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message == "`console` is a built-in and can't be declared again"),
            "expected duplicate-declaration diagnostic, got: {diags:?}"
        );
    }
}
