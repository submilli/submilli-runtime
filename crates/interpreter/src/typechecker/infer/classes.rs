//! Class declarations: signature binding, inheritance validation, and the
//! method/constructor body pass. Mirrors the interface binder
//! ([`super::Inferer::bind_interface`]) for signatures and the function-body
//! pass ([`super::generic::Inferer::infer_functions`]) for bodies. Codegen is a
//! later slice (SUB-480+); this pass only typechecks.

use super::diagnostics::with_fact;
use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use crate::{
    AccessorKind, AccessorSig, ClassMember, FieldSig, Ident, MangledName, MethodSig, Param, Span,
    StmtKind, Type, TypeAnnotation, TypeKind, TypeSymbol, TypedClassAccessor,
    TypedClassConstructor, TypedClassDecl, TypedClassField, TypedClassMethod, TypedParam,
    Visibility,
};

use super::{EarlyRead, Inferer, type_limit_at, type_limit_unlocated};
use crate::type_size::{TypeLimits, TypeTooLarge};

use super::assignable::ImplementsFailure;
use super::generic::{
    erase_generic_params, erase_generic_params_in_expr, erase_generic_params_in_stmt,
    substitute_typevars,
};

const MAX_PARTIAL_RUNTIME_TEST_OUTCOMES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuntimeTestMode {
    General,
    AllowAliasRefs,
}

/// Cached dependency summary for a [`Type`] whose runtime-test walk stopped at
/// one or more enclosing declarations in `active`.
pub(in crate::typechecker) struct PartialRuntimeTestOutcome {
    blocked: BTreeSet<MangledName>,
    expanded: BTreeSet<MangledName>,
}

#[derive(Default)]
struct RuntimeTestSubtree {
    blocked: BTreeSet<MangledName>,
    expanded: BTreeSet<MangledName>,
    open_cycle_depth: Option<usize>,
}

impl RuntimeTestSubtree {
    fn merge(&mut self, child: Self) {
        self.blocked.extend(child.blocked);
        self.expanded.extend(child.expanded);
        self.open_cycle_depth = match (self.open_cycle_depth, child.open_cycle_depth) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
    }

    fn close_declaration(&mut self, id: MangledName) {
        self.blocked.remove(&id);
        self.expanded.insert(id);
    }
}

#[derive(Default)]
struct RuntimeTestWalk {
    active: BTreeSet<MangledName>,
    in_progress: BTreeMap<(Type, BTreeSet<MangledName>), usize>,
}

/// A static member found by [`Inferer::class_static_in_chain`].
// This transient result owns declaration metadata; boxing both variants would
// add an allocation to every static-member lookup.
#[allow(clippy::large_enum_variant)]
pub(super) enum StaticResolution {
    Method(MethodSig, Visibility),
    Field(FieldSig),
}

/// One class's `implements` clause, held until every class signature is bound.
pub(in crate::typechecker) struct PendingImplements {
    class_name: String,
    mangled: MangledName,
    generic_names: crate::GenericParameters,
    /// Each target's annotation span and resolved type. Non-interface targets
    /// are already diagnosed and ride along as `Type::Error`.
    targets: Vec<(Span, Type)>,
}

/// What a class's `extends` clause resolved to.
enum ExtendsTarget {
    Absent,
    /// A usable parent. Its member surface is known even when a diagnosed
    /// type-argument error left the args erased.
    Class(crate::ClassExtends),
    /// The clause named something unusable — already diagnosed. Nothing is
    /// known about what the class inherits (see
    /// [`Inferer::unresolved_parents`]).
    Unresolved,
}

/// An *instance* member of a class that has a parent, and so *might* redeclare
/// an inherited name — a method, a field (plain or parameter property), or an
/// accessor. Whether an ancestor actually declares the name, and at which kind,
/// is resolved by the checks themselves.
struct RedeclarationCandidate {
    name: String,
    span: Span,
    child_class: MangledName,
    kind: MemberKind,
    /// For an accessor property, where each half is declared. `get x` and `set
    /// x` are one property and one candidate, but they are checked against the
    /// inherited accessor separately, and each mismatch has to point its caret
    /// at the half that is wrong. Empty for every other kind.
    accessor_spans: BTreeMap<AccessorKind, Span>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    Method,
    Field,
    Accessor,
}

/// TypeScript's sentence for a member that redeclares an inherited one as
/// another kind, or `None` where TypeScript accepts the redeclaration.
fn cross_kind_message(
    child: MemberKind,
    parent: MemberKind,
    name: &str,
    child_class: &str,
    parent_class: &str,
) -> Option<String> {
    match (parent, child) {
        (MemberKind::Field, MemberKind::Method) => Some(ts::property_overridden_by_method(
            parent_class,
            name,
            child_class,
        )),
        (MemberKind::Accessor, MemberKind::Method) => Some(ts::accessor_overridden_by_method(
            parent_class,
            name,
            child_class,
        )),
        (MemberKind::Method, MemberKind::Accessor) => Some(ts::method_overridden_by_accessor(
            parent_class,
            name,
            child_class,
        )),
        (MemberKind::Accessor, MemberKind::Field) => Some(ts::accessor_overridden_by_property(
            name,
            parent_class,
            child_class,
        )),
        (MemberKind::Field, MemberKind::Accessor) => Some(ts::property_overridden_by_accessor(
            name,
            parent_class,
            child_class,
        )),
        _ => None,
    }
}

impl MemberKind {
    /// How the kind is named in a diagnostic.
    fn noun(self) -> &'static str {
        match self {
            MemberKind::Method => "method",
            MemberKind::Field => "field",
            MemberKind::Accessor => "accessor",
        }
    }

    /// The indefinite article [`noun`](Self::noun) takes.
    fn article(self) -> &'static str {
        match self {
            MemberKind::Accessor => "an",
            MemberKind::Method | MemberKind::Field => "a",
        }
    }
}

/// The read and write types of a field-write target. They coincide for data
/// fields and diverge only for an accessor whose getter return type and setter
/// parameter type differ.
pub(super) struct FieldRw {
    pub(super) read: Type,
    pub(super) write: Type,
}

impl FieldRw {
    pub(super) fn uniform(ty: Type) -> Self {
        FieldRw {
            read: ty.clone(),
            write: ty,
        }
    }
}

impl<'a> Inferer<'a> {
    pub(super) fn bind_class(
        &mut self,
        name: Ident,
        generics: Vec<crate::TypeParameterAnnotation>,
        extends: Option<TypeAnnotation>,
        implements: Vec<TypeAnnotation>,
        members: Vec<ClassMember>,
        doc: Option<crate::DocComment>,
    ) -> Result<(), CompilerFailure> {
        let generic_names = self.push_declared_generics(&generics)?;

        let mangled = self.mangle_top_symbol(&name.name)?;
        let extends_clause = match self.resolve_extends_target(extends.as_ref())? {
            ExtendsTarget::Class(e) => {
                if let Some(annot) = &extends
                    && self.reject_private_constructor(
                        &e.parent,
                        super::expr::ConstructorUse::Extend,
                        annot.span,
                    )
                {
                    self.hidden_parent_constructors.insert(mangled.clone());
                }
                Some(e)
            }
            ExtendsTarget::Absent => None,
            ExtendsTarget::Unresolved => {
                self.unresolved_parents.insert(mangled.clone());
                None
            }
        };
        let implements_types = self.resolve_implements_targets(&implements)?;
        let implements_mangled: Vec<MangledName> = implements_types
            .iter()
            .filter_map(|t| match t.peel() {
                Type::InterfaceRef { mangled, .. } => Some(mangled.clone()),
                _ => None,
            })
            .collect();

        let mut fields: BTreeMap<String, FieldSig> = BTreeMap::new();
        let mut methods: BTreeMap<String, MethodSig> = BTreeMap::new();
        let mut method_visibility: BTreeMap<String, Visibility> = BTreeMap::new();
        let mut statics: BTreeMap<String, MethodSig> = BTreeMap::new();
        let mut static_visibility: BTreeMap<String, Visibility> = BTreeMap::new();
        let mut static_fields: BTreeMap<String, FieldSig> = BTreeMap::new();
        let mut constructor: Vec<Param> = Vec::new();
        let mut constructor_visibility = Visibility::Public;
        let mut seen_constructor = false;
        // Each `get`/`set` is its own declaration. `(property, is_setter)` guards
        // duplicates; the property's `FieldSig` is updated incrementally below.
        let mut accessor_sigs: Vec<AccessorSig> = Vec::new();
        let mut seen_accessor: std::collections::BTreeSet<(String, bool)> =
            std::collections::BTreeSet::new();

        for member in &members {
            match member {
                ClassMember::Field {
                    name: f_name,
                    modifiers,
                    ty,
                    initializer,
                    doc: f_doc,
                    ..
                } if modifiers.static_span.is_some() => {
                    if self.reject_bad_static_name(&statics, &static_fields, f_name, &name) {
                        continue;
                    }
                    if initializer.is_none() {
                        self.error_with_help(
                            f_name.span,
                            "a static field must be initialized".to_string(),
                            vec![format!(
                                "add `= <value>` — there is no constructor moment to assign \
                                 `{}.{}`",
                                name.name, f_name.name
                            )],
                        );
                        continue;
                    }
                    let resolved = self.resolve_type(ty)?;
                    if self.reject_class_generic_in_static(
                        f_name,
                        &generic_names,
                        &[],
                        std::iter::once(&resolved),
                    ) {
                        continue;
                    }
                    static_fields.insert(
                        f_name.name.clone(),
                        FieldSig {
                            ty: resolved,
                            visibility: modifiers.visibility,
                            readonly: modifiers.readonly.is_some(),
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            doc: f_doc.clone(),
                            private_name: false,
                            inherited_from: None,
                        },
                    );
                }
                ClassMember::Method {
                    name: m_name,
                    modifiers,
                    optional,
                    generics: m_generics,
                    params,
                    return_type,
                    doc: m_doc,
                    ..
                } if modifiers.static_span.is_some() => {
                    if self.reject_bad_static_name(&statics, &static_fields, m_name, &name) {
                        continue;
                    }
                    let (m_generic_names, resolved_params, resolved_ret) =
                        self.resolve_method_signature(m_generics, params, Some(return_type))?;
                    if self.reject_class_generic_in_static(
                        m_name,
                        &generic_names,
                        &m_generic_names,
                        resolved_params.iter().map(|p| &p.ty).chain([&resolved_ret]),
                    ) {
                        continue;
                    }
                    statics.insert(
                        m_name.name.clone(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: *optional,
                            generics: m_generic_names,
                            params: resolved_params,
                            ret: resolved_ret,
                            predicate: None,
                            doc: m_doc.clone(),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    );
                    static_visibility.insert(m_name.name.clone(), modifiers.visibility);
                }
                ClassMember::Field {
                    name: f_name,
                    modifiers,
                    optional,
                    method_signature,
                    ty,
                    doc: f_doc,
                    ..
                } => {
                    if self.reject_duplicate_member(&fields, &methods, f_name, &name) {
                        continue;
                    }
                    let resolved = self.resolve_type(ty)?;
                    fields.insert(
                        f_name.name.clone(),
                        FieldSig {
                            ty: resolved,
                            visibility: modifiers.visibility,
                            readonly: modifiers.readonly.is_some(),
                            optional: *optional,
                            method: *method_signature,
                            over_prototype: false,
                            abstract_property: false,
                            doc: f_doc.clone(),
                            private_name: false,
                            inherited_from: None,
                        },
                    );
                }
                ClassMember::Method {
                    name: m_name,
                    modifiers,
                    optional,
                    generics: m_generics,
                    params,
                    return_type,
                    doc: m_doc,
                    ..
                } => {
                    if self.reject_duplicate_member(&fields, &methods, m_name, &name) {
                        continue;
                    }
                    let (m_generic_names, resolved_params, resolved_ret) =
                        self.resolve_method_signature(m_generics, params, Some(return_type))?;
                    self.check_conversion_method(
                        "class",
                        m_name,
                        resolved_params.iter().all(|p| p.is_omittable() || p.rest),
                        &m_generic_names,
                        &resolved_ret,
                    );
                    methods.insert(
                        m_name.name.clone(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: *optional,
                            generics: m_generic_names,
                            params: resolved_params,
                            ret: resolved_ret,
                            predicate: None,
                            doc: m_doc.clone(),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    );
                    method_visibility.insert(m_name.name.clone(), modifiers.visibility);
                }
                ClassMember::Constructor {
                    visibility,
                    params,
                    span,
                    ..
                } => {
                    if seen_constructor {
                        self.error_with_help(
                            *span,
                            ts::multiple_constructor_implementations(),
                            vec![format!(
                                "class `{}` declares more than one constructor",
                                name.name
                            )],
                        );
                        continue;
                    }
                    seen_constructor = true;
                    constructor_visibility = *visibility;
                    constructor = self.with_method_signature(|this| this.resolve_params(params))?;
                    // Parameter properties declare a field with the param's type.
                    for (decl, resolved) in params.iter().zip(constructor.iter()) {
                        let Some(modifiers) = &decl.modifiers else {
                            continue;
                        };
                        if self.reject_duplicate_member(&fields, &methods, &decl.name, &name) {
                            continue;
                        }
                        let field_ty = match &decl.ty {
                            Some(annotation) => crate::ObjectField::widen_optional(
                                decl.optional,
                                self.resolve_type(annotation)?,
                            ),
                            None if decl.default.is_some() => self
                                .typed_ast
                                .authored_parameter_types
                                .get(&(
                                    decl.name.span.file.0,
                                    decl.name.span.start,
                                    decl.name.span.end,
                                ))
                                .cloned()
                                .ok_or_else(|| {
                                    super::inference_failure(
                                        "missing inferred parameter-property source type",
                                    )
                                    .with_span(decl.name.span)
                                })?,
                            None => resolved.ty.clone(),
                        };
                        fields.insert(
                            decl.name.name.clone(),
                            FieldSig {
                                ty: field_ty,
                                visibility: modifiers.visibility,
                                readonly: modifiers.readonly.is_some(),
                                optional: false,
                                method: false,
                                over_prototype: false,
                                abstract_property: false,
                                doc: None,
                                private_name: false,
                                inherited_from: None,
                            },
                        );
                    }
                }
                ClassMember::Accessor {
                    name: a_name,
                    modifiers,
                    kind,
                    param,
                    return_type,
                    span,
                    ..
                } => {
                    let is_setter = *kind == AccessorKind::Set;
                    // The first accessor for a property guards against a clash with a
                    // field or method of the same name.
                    let first = !seen_accessor.contains(&(a_name.name.clone(), false))
                        && !seen_accessor.contains(&(a_name.name.clone(), true));
                    if !seen_accessor.insert((a_name.name.clone(), is_setter)) {
                        self.error_with_help(
                            *span,
                            ts::duplicate_identifier(&a_name.name),
                            vec![format!(
                                "duplicate `{}` accessor `{}`",
                                if is_setter { "set" } else { "get" },
                                a_name.name
                            )],
                        );
                        continue;
                    }
                    if first && self.reject_duplicate_member(&fields, &methods, a_name, &name) {
                        continue;
                    }
                    // A getter contributes the read type; a setter makes the property
                    // writable (its independent write type lives on the `AccessorSig`).
                    // The getter/setter read/write types are independent (TS 4.3+).
                    let visibility = modifiers.visibility;
                    match kind {
                        AccessorKind::Get => {
                            let ret_ty = return_type
                                .as_ref()
                                .map(|t| self.resolve_type(t))
                                .transpose()?
                                .unwrap_or(Type::Error);
                            fields
                                .entry(a_name.name.clone())
                                .and_modify(|f| f.ty = ret_ty.clone())
                                .or_insert_with(|| FieldSig {
                                    ty: ret_ty.clone(),
                                    visibility,
                                    readonly: true,
                                    optional: false,
                                    method: false,
                                    over_prototype: false,
                                    abstract_property: false,
                                    doc: None,
                                    private_name: false,
                                    inherited_from: None,
                                });
                            accessor_sigs.push(AccessorSig::Getter {
                                name: a_name.name.clone(),
                                ret_ty,
                                private_name: false,
                                abstract_member: false,
                            });
                        }
                        AccessorKind::Set => {
                            let write_ty = param
                                .as_ref()
                                .and_then(|p| p.ty.as_ref())
                                .map(|t| self.resolve_type(t))
                                .transpose()?
                                .unwrap_or(Type::Error);
                            let param_name = param
                                .as_ref()
                                .map_or_else(|| "value".to_string(), |p| p.name.name.clone());
                            fields
                                .entry(a_name.name.clone())
                                .and_modify(|f| f.readonly = false)
                                .or_insert_with(|| FieldSig {
                                    ty: write_ty.clone(),
                                    visibility,
                                    readonly: false,
                                    optional: false,
                                    method: false,
                                    over_prototype: false,
                                    abstract_property: false,
                                    doc: None,
                                    private_name: false,
                                    inherited_from: None,
                                });
                            accessor_sigs.push(AccessorSig::Setter {
                                name: a_name.name.clone(),
                                param: crate::Param {
                                    name: param_name,
                                    ty: write_ty,
                                    optional: false,
                                    default: None,
                                    rest: false,
                                },
                                private_name: false,
                                abstract_member: false,
                            });
                        }
                    }
                }
            }
        }

        self.pop_signature_generics();

        self.local_class_mangles.insert(mangled.clone());
        let symbol = TypeSymbol {
            name: name.name.clone(),
            mangled_name: mangled.clone(),
            declaration_span: name.span,
            kind: TypeKind::Class {
                abstract_class: false,
                generics: generic_names.clone(),
                fields,
                narrowing_checks: BTreeMap::new(),
                methods,
                method_visibility,
                accessors: accessor_sigs,
                constructor,
                constructor_visibility,
                statics,
                static_visibility,
                static_fields,
                static_accessors: Vec::new(),
                extends: extends_clause,
                implements: implements_mangled,
                doc,
            },
            type_only: false,
        };
        self.types
            .insert(name.name.clone(), self.package_name.to_string(), symbol);

        // `implements` conformance needs every class signature bound — an
        // inherited member may come from a parent declared further down the
        // file — so the check itself is deferred to
        // `check_pending_implements`.
        self.pending_implements.push(PendingImplements {
            class_name: name.name.clone(),
            mangled,
            generic_names,
            targets: implements
                .iter()
                .map(|a| a.span)
                .zip(implements_types)
                .collect(),
        });

        Ok(())
    }

    /// Check that every class satisfies each interface it declares. Runs once
    /// all class signatures are bound, so a member inherited from a
    /// later-declared parent counts.
    pub(super) fn check_pending_implements(&mut self) -> Result<(), CompilerFailure> {
        for pending in std::mem::take(&mut self.pending_implements) {
            // An unresolvable parent could have supplied any of the interface's
            // members, so conformance is unknowable rather than broken.
            if !self.inherits_unresolved_parent(&pending.mangled) {
                self.check_class_implements(&pending)?;
            }
            let first_target = pending.targets.first().map(|(span, _)| *span);
            self.type_size_checkpoint(first_target)?;
        }
        Ok(())
    }

    fn check_class_implements(
        &mut self,
        pending: &PendingImplements,
    ) -> Result<(), CompilerFailure> {
        // A generic class is checked at fresh opaque parameters, applied to
        // both sides, so `Box<T> implements Container<T>` still matches member
        // for member while `Box<T> implements Container<string>` is caught —
        // instantiating with bare `TypeVar`s would make both pass.
        let opaque = self.push_body_generics(pending.generic_names.clone())?;
        self.pop_body_generics();
        let class_args: Vec<Type> = pending
            .generic_names
            .iter()
            .map(|name| {
                opaque.get(name).cloned().ok_or_else(|| {
                    super::inference_failure("class parameter has no body instantiation")
                })
            })
            .collect::<Result<_, _>>()?;
        for (span, iface_ty) in &pending.targets {
            // Peeled to agree with `resolve_implements_targets`, which admits an
            // aliased interface. An unpeeled match reads `type N = Named` as a
            // non-interface and skips conformance with no diagnostic at all.
            let failures = match iface_ty.peel() {
                Type::InterfaceRef {
                    mangled: iface_mangled,
                    name: iface_name,
                    args: iface_args,
                    ..
                } => {
                    let iface_args: Vec<Type> = iface_args
                        .iter()
                        .map(|a| substitute_typevars(a, &opaque, &self.type_limits))
                        .collect::<Result<_, _>>()
                        .map_err(type_limit_at(*span))?;
                    self.resolver().implements_failures(
                        &pending.mangled,
                        &class_args,
                        iface_mangled,
                        iface_name,
                        &iface_args,
                    )
                }
                Type::Object { fields, .. } => {
                    let fields = fields
                        .iter()
                        .map(|(name, field)| {
                            Ok((
                                name.clone(),
                                crate::ObjectField {
                                    ty: substitute_typevars(&field.ty, &opaque, &self.type_limits)?,
                                    ..field.clone()
                                },
                            ))
                        })
                        .collect::<Result<BTreeMap<_, _>, _>>()
                        .map_err(type_limit_at(*span))?;
                    self.resolver()
                        .implements_form_failures(&pending.mangled, &class_args, &fields)
                }
                _ => continue,
            };
            if !failures.is_empty() {
                self.report_implements_failures(*span, &pending.class_name, iface_ty, &failures);
            }
        }
        Ok(())
    }

    /// Render a class→interface conformance failure as an LLM-native diagnostic:
    /// the message names the offending members, and the `help` block lifts the
    /// interface's expected shape plus the class's actual signature for every
    /// member whose type is incompatible.
    fn report_implements_failures(
        &mut self,
        span: Span,
        class_name: &str,
        iface_ty: &Type,
        failures: &[ImplementsFailure],
    ) {
        let mut clauses: Vec<String> = Vec::new();
        let mut help = vec![self.format_definition(iface_ty)];
        for failure in failures {
            match failure {
                ImplementsFailure::Missing(member) => {
                    clauses.push(format!("missing member `{member}`"));
                }
                ImplementsFailure::Incompatible {
                    member,
                    expected,
                    actual,
                } => {
                    clauses.push(format!("member `{member}` has an incompatible signature"));
                    help.push(format!(
                        "`{class_name}.{member}` is `{actual}`, but `{iface_ty}` declares it as `{expected}`"
                    ));
                }
                ImplementsFailure::NotReadable { member, ty } => {
                    clauses.push(format!("member `{member}` is write-only (no getter)"));
                    help.push(format!(
                        "`{iface_ty}` requires a readable `{member}: {ty}`; add a \
                         `get {member}(): {ty}` accessor to `{class_name}`"
                    ));
                }
                ImplementsFailure::NotWritable { member, ty } => {
                    clauses.push(format!("member `{member}` is not writable"));
                    // The interface-side fix leads because it is the one that always
                    // applies: the class member may be a method or a get-only
                    // accessor, neither of which takes a setter the way a field does.
                    help.push(format!(
                        "`{iface_ty}` declares `{member}: {ty}` as settable, but \
                         `{class_name}.{member}` only reads — declare the interface \
                         property `readonly {member}: {ty}`, or make the class member \
                         writable (a non-`readonly` field, or a \
                         `set {member}(value: {ty})` accessor)"
                    ));
                }
                ImplementsFailure::Signature(signature) => {
                    clauses.push(format!("its instances have no signature `{signature}`"));
                }
                ImplementsFailure::OptionalityMismatch { member, ty } => {
                    clauses.push(format!("member `{member}` is optional"));
                    help.push(format!(
                        "`{iface_ty}` requires `{member}: {ty}`, but \
                         `{class_name}.{member}` is declared `{member}?: {ty}` — \
                         drop the `?` on the class, or mark the interface \
                         property `{member}?: {ty}`"
                    ));
                }
            }
        }
        self.error_with_help(
            span,
            ts::class_incorrectly_implements(class_name, iface_ty),
            with_fact(
                format!(
                    "class `{class_name}` does not implement `{iface_ty}`: {}",
                    clauses.join(", ")
                ),
                help,
            ),
        );
    }

    fn reject_duplicate_member(
        &mut self,
        fields: &BTreeMap<String, FieldSig>,
        methods: &BTreeMap<String, MethodSig>,
        member: &Ident,
        class: &Ident,
    ) -> bool {
        if fields.contains_key(&member.name) || methods.contains_key(&member.name) {
            self.error_with_help(
                member.span,
                ts::duplicate_identifier(&member.name),
                vec![format!(
                    "duplicate member `{}` on class `{}`",
                    member.name, class.name
                )],
            );
            return true;
        }
        false
    }

    /// Duplicate-or-reserved check for the statics namespace. Statics and instance
    /// members live in disjoint namespaces, so a static may share a name with an
    /// instance member (TS-compatible) — only other statics collide.
    fn reject_bad_static_name(
        &mut self,
        statics: &BTreeMap<String, MethodSig>,
        static_fields: &BTreeMap<String, FieldSig>,
        member: &Ident,
        class: &Ident,
    ) -> bool {
        if statics.contains_key(&member.name) || static_fields.contains_key(&member.name) {
            self.error_with_help(
                member.span,
                ts::duplicate_identifier(&member.name),
                vec![format!(
                    "duplicate static member `{}` on class `{}`",
                    member.name, class.name
                )],
            );
            return true;
        }
        if matches!(member.name.as_str(), "prototype" | "name" | "length") {
            self.error_with_help(
                member.span,
                if member.name == "prototype" {
                    ts::static_conflicts_with_function_property(&member.name, &class.name)
                } else {
                    format!(
                        "static member `{}` conflicts with a built-in class property",
                        member.name
                    )
                },
                vec![
                    "a class already has `prototype`, `name` and `length`; pick another name"
                        .to_string(),
                ],
            );
            return true;
        }
        false
    }

    /// A static runs without an instance, so the class's type parameters have no
    /// binding there (TS rule). Method-level generics shadow class generics and
    /// stay allowed.
    fn reject_class_generic_in_static<'t>(
        &mut self,
        member: &Ident,
        class_generics: &[String],
        method_generics: &[String],
        signature_types: impl Iterator<Item = &'t Type> + Clone,
    ) -> bool {
        let mentioned = class_generics
            .iter()
            .filter(|g| !method_generics.contains(g))
            .find(|g| {
                signature_types
                    .clone()
                    .any(|ty| signature_mentions_typevar(ty, g))
            });
        let Some(g) = mentioned else {
            return false;
        };
        self.error_with_help(
            member.span,
            ts::static_member_reads_class_type_parameter(),
            vec![
                format!(
                    "static member `{}` cannot reference class type parameter `{g}`",
                    member.name
                ),
                format!(
                    "a static runs without an instance, so the class's `{g}` has no binding; \
                 declare the parameter on the method itself: `static {}<{g}>(…)`",
                    member.name
                ),
            ],
        );
        true
    }

    /// Recover the parent of an `extends` clause whose type arguments failed to
    /// resolve, instantiated at erased args so member lookup still works.
    /// `None` when the clause named no class at all — the caller then treats the
    /// whole inherited surface as unknown.
    fn errored_extends_parent(&self, annot: &TypeAnnotation) -> Option<crate::ClassExtends> {
        let name = match &annot.kind {
            crate::TypeAnnotationKind::Name { name, .. } => name.name.clone(),
            crate::TypeAnnotationKind::Qualified { path, .. } => path
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<&str>>()
                .join("."),
            _ => return None,
        };
        self.lookup_named_type(&name).and_then(|s| match &s.kind {
            TypeKind::Class { generics, .. } => Some(crate::ClassExtends {
                parent: s.mangled_name.clone(),
                // `Error`, not `unknown`: inherited members come back poisoned
                // so operations on them stay silent, instead of drawing a
                // second diagnostic that advises narrowing an `unknown`.
                args: vec![Type::Error; generics.len()],
            }),
            _ => None,
        })
    }

    fn resolve_extends_target(
        &mut self,
        extends: Option<&TypeAnnotation>,
    ) -> Result<ExtendsTarget, CompilerFailure> {
        let Some(annot) = extends else {
            return Ok(ExtendsTarget::Absent);
        };
        // Runs inside the class's signature-generics scope, so a generic
        // parent's args may name the child's own type params
        // (`class Tagged<T> extends Box<T>` → args `[TypeVar(T)]`).
        // Arity/void violations surface in `resolve_class_reference` and come
        // back as `Type::Error`.
        if let Some(name) = self.value_only_name(annot) {
            let sentence = self.lookup_value_type(name).map(ts::not_a_constructor_type);
            let fact =
                format!("a class can only `extends` another class, but `{name}` is not a class");
            self.error_with_fact(annot.span, sentence, fact, vec![]);
            return Ok(ExtendsTarget::Unresolved);
        }
        let ty = self.resolve_type(annot)?;
        Ok(match ty.peel() {
            Type::ClassRef { mangled, args, .. } => ExtendsTarget::Class(crate::ClassExtends {
                parent: mangled.clone(),
                args: args.clone(),
            }),
            // The clause named a real class but got its type arguments wrong.
            // That error is already reported; keep the parent link (at erased
            // args) so `super(...)` and inherited members still resolve —
            // dropping it would bury the real diagnostic under a pile of
            // "requires a parent class" / "field does not exist" follow-ons.
            Type::Error => match self.errored_extends_parent(annot) {
                Some(parent) => ExtendsTarget::Class(parent),
                None => ExtendsTarget::Unresolved,
            },
            other => {
                let fact = format!(
                    "a class can only `extends` another class, but `{other}` is not a class"
                );
                let repair =
                    "to share a shape without inheritance, use `implements` with an interface"
                        .to_string();
                let sentence = self.unextendable_type_message(annot, other);
                self.error_with_fact(annot.span, sentence, fact, vec![repair]);
                ExtendsTarget::Unresolved
            }
        })
    }

    /// TypeScript's sentence for a class that extends `ty`, which isn't a class
    /// here. `None` for `null` and for a built-in such as `Array` or `Object`:
    /// TypeScript lets a class extend those.
    fn unextendable_type_message(&self, annot: &TypeAnnotation, ty: &Type) -> Option<String> {
        let crate::TypeAnnotationKind::Name { name, .. } = &annot.kind else {
            return None;
        };
        match ty {
            Type::Null | Type::Uint8Array => None,
            Type::Array(_) if name.name == "Array" => None,
            Type::InterfaceRef { mangled, name, .. } => {
                (!crate::mangle::is_builtin(mangled)).then(|| {
                    ts::cannot_extend_interface(crate::lower_local_types::display_type_name(name))
                })
            }
            Type::String | Type::Number | Type::Boolean => {
                Some(ts::cannot_extend_primitive(&name.name))
            }
            Type::NumberEnum { .. } | Type::StringEnum { .. } => {
                Some(ts::not_a_constructor_type(format!(
                    "typeof {}",
                    crate::lower_local_types::display_type_name(&name.name)
                )))
            }
            _ => Some(ts::type_used_as_value(
                crate::lower_local_types::display_type_name(&name.name),
            )),
        }
    }

    /// Resolve each `implements` target to its `Type`. Targets other than an
    /// interface or an object type (named by an alias) are diagnosed and resolved
    /// to `Type::Error` so positions line up with the annotation list (the caller
    /// derives mangled names and conformance from these).
    fn resolve_implements_targets(
        &mut self,
        implements: &[TypeAnnotation],
    ) -> Result<Vec<Type>, CompilerFailure> {
        let mut out = Vec::new();
        for annot in implements {
            let ty = self.resolve_type(annot)?;
            match ty.peel() {
                Type::InterfaceRef { .. } | Type::Object { .. } | Type::Error => out.push(ty),
                other => {
                    let other = other.clone();
                    // tsc implements a class's public shape.
                    let sentence = (!matches!(other, Type::ClassRef { .. }))
                        .then(ts::class_implements_non_object);
                    self.error_with_fact(
                        annot.span,
                        sentence,
                        format!(
                            "a class can only `implements` an interface or object type, but \
                             `{other}` is neither"
                        ),
                        vec![
                            "`extends` a class for inheritance; `implements` lists interfaces \
                             and object types"
                                .to_string(),
                        ],
                    );
                    out.push(Type::Error);
                }
            }
        }
        Ok(out)
    }

    /// Reject `extends` cycles and signature-incompatible overrides. Runs after
    /// every class signature is bound so parent chains are fully resolvable.
    pub(super) fn check_class_inheritance(
        &mut self,
        top_level: &[crate::StmtId],
    ) -> Result<(), CompilerFailure> {
        // (class name, `extends` annotation span) for every class with a parent.
        let extending: Vec<(String, Span)> = top_level
            .iter()
            .map(|id| {
                Ok::<_, CompilerFailure>(
                    match &self.ast.try_stmt(*id).map_err(super::arena_failure)?.kind {
                        StmtKind::ClassDecl {
                            name,
                            extends: Some(ext),
                            ..
                        } => Some((name.name.clone(), ext.span)),
                        _ => None,
                    },
                )
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;

        for (class_name, ext_span) in &extending {
            let Some(start) = self.class_mangled(class_name) else {
                continue;
            };
            let mut chain = vec![start.clone()];
            let mut parent = self.class_parent(&start);
            let mut cyclic = false;
            while let Some(p) = parent {
                if chain.contains(&p) {
                    cyclic = true;
                    break;
                }
                if chain.len() >= crate::compiler_limits::MAX_CLASS_CHAIN_LEN {
                    return Err(CompilerFailure::Limit {
                        stage: crate::compiler_error::CompilerStage::Infer,
                        span: Some(*ext_span),
                        message: format!(
                            "class `{class_name}` has more than {} classes in its inheritance \
                             chain, counting itself and every ancestor",
                            crate::compiler_limits::MAX_CLASS_CHAIN_LEN
                        ),
                        help: vec![
                            "flatten the hierarchy, or compose behavior instead of extending"
                                .into(),
                        ],
                    });
                }
                chain.push(p.clone());
                parent = self.class_parent(&p);
            }
            self.type_size_checkpoint(Some(*ext_span))?;
            if cyclic {
                self.invalid_class_hierarchies.insert(start);
                self.error_with_help(*ext_span, ts::circular_base(class_name), vec![format!(
                        "circular inheritance: class `{class_name}` is part of an `extends` cycle"
                    ),
                        "classes form a single-inheritance tree; break the cycle so no class is its own ancestor"
                            .to_string(),
                    ]);
            }
        }

        self.resolve_implicit_constructors(top_level)?;
        self.check_member_redeclarations(top_level)?;

        Ok(())
    }

    /// A subclass with no `constructor` member inherits the nearest ancestor's
    /// constructor signature, so `new Sub(...)` and `super(...)` check against it
    /// (codegen forwards the same params to the parent init). Runs after every
    /// class signature is bound, so the parent chain is fully resolvable.
    fn resolve_implicit_constructors(
        &mut self,
        top_level: &[crate::StmtId],
    ) -> Result<(), CompilerFailure> {
        let has_explicit = |members: &[ClassMember]| {
            members
                .iter()
                .any(|m| matches!(m, ClassMember::Constructor { .. }))
        };
        let explicit_ctor: std::collections::BTreeSet<MangledName> = top_level
            .iter()
            .map(|id| {
                Ok::<_, CompilerFailure>(
                    match &self.ast.try_stmt(*id).map_err(super::arena_failure)?.kind {
                        StmtKind::ClassDecl { name, members, .. } if has_explicit(members) => {
                            self.class_mangled(&name.name)
                        }
                        _ => None,
                    },
                )
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        let implicit: Vec<(String, MangledName)> = top_level
            .iter()
            .map(|id| {
                Ok::<_, CompilerFailure>(
                    match &self.ast.try_stmt(*id).map_err(super::arena_failure)?.kind {
                        StmtKind::ClassDecl {
                            name,
                            members,
                            extends: Some(_),
                            ..
                        } if !has_explicit(members) => self
                            .class_mangled(&name.name)
                            .map(|m| (name.name.clone(), m)),
                        _ => None,
                    },
                )
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;

        for (child_name, child) in implicit {
            // An unresolvable parent, or one whose constructor is private to
            // another module, takes its constructor signature with it: stand in a
            // variadic one so `new Sub(…)` accepts whatever the program passes
            // rather than reporting an arity the class never had.
            let inherited = if self.hidden_parent_constructors.contains(&child) {
                Some(erased_constructor())
            } else {
                self.nearest_explicit_ctor(&child, &explicit_ctor)
                    .or_else(|| {
                        self.inherits_unresolved_parent(&child)
                            .then(erased_constructor)
                    })
            };
            if let Some((params, visibility)) = inherited
                && let Some(sym) = self.types.lookup_mut(&child_name)
                && let TypeKind::Class {
                    constructor,
                    constructor_visibility,
                    ..
                } = &mut sym.kind
            {
                *constructor = params;
                *constructor_visibility = visibility;
            }
        }

        Ok(())
    }

    /// Constructor signature and visibility of the nearest ancestor of `child`
    /// that declares an explicit constructor (cycle-guarded), the signature
    /// substituted at the bindings the intervening extends clauses instantiate —
    /// an implicit subclass of a generic parent stores concrete ctor params. The
    /// implicit constructor is the inherited one, so a `private` one stays
    /// private, as in TypeScript. An implicit local ancestor whose own parent's
    /// constructor is hidden from it yields the erased stand-in instead. `None`
    /// when no ancestor declares one.
    fn nearest_explicit_ctor(
        &self,
        child: &MangledName,
        explicit_ctor: &std::collections::BTreeSet<MangledName>,
    ) -> Option<(Vec<Param>, Visibility)> {
        use super::generic::substitute_typevars;
        self.walk_ancestors(child, |sym, bindings| {
            let p = &sym.mangled_name;
            // An imported ancestor's `constructor` field already holds its
            // effective (possibly inherited) params, resolved in its own package —
            // so any imported ancestor is a valid stopping point, the same way a
            // local ancestor with an explicit constructor is.
            let imported = !self.local_class_mangles.contains(p);
            if !imported && !explicit_ctor.contains(p) {
                // An implicit local ancestor that may not use its parent's
                // constructor stands in for it: walking past would reach the
                // private one, and this pass may not have filled its own yet.
                return if self.hidden_parent_constructors.contains(p) {
                    ControlFlow::Break(Some(erased_constructor()))
                } else {
                    ControlFlow::Continue(())
                };
            }
            let TypeKind::Class {
                constructor,
                constructor_visibility,
                ..
            } = &sym.kind
            else {
                return ControlFlow::Break(None);
            };
            let visibility = *constructor_visibility;
            let params = constructor
                .iter()
                .map(|param| {
                    Ok(Param {
                        ty: substitute_typevars(&param.ty, bindings, &self.type_limits)?,
                        ..param.clone()
                    })
                })
                .collect();
            ControlFlow::Break(
                self.type_limits
                    .ok_or_record(params)
                    .map(|params| (params, visibility)),
            )
        })
    }

    fn check_member_redeclarations(
        &mut self,
        top_level: &[crate::StmtId],
    ) -> Result<(), CompilerFailure> {
        for member in self.redeclaration_candidates(top_level)? {
            // A cross-kind redeclaration has no same-kind check to run — the
            // ancestor walk each one does looks for its own kind and would sail
            // past the declaration that actually collides.
            if self.reported_cross_kind_redeclaration(&member)? {
                continue;
            }
            match member.kind {
                MemberKind::Method => self.check_method_override(&member)?,
                MemberKind::Field => self.check_field_redeclaration(&member)?,
                MemberKind::Accessor => self.check_accessor_redeclaration(&member)?,
            }
            self.type_size_checkpoint(Some(member.span))?;
        }

        Ok(())
    }

    /// Every instance member of every class that has a parent, in source order —
    /// except a class's accessor properties, which land last, by property name,
    /// since the get/set pair is collected into one candidate after the walk.
    /// Materialized rather than checked in place because the walk borrows the
    /// AST out of `self`, while the checks need `self` mutably to report.
    fn redeclaration_candidates(
        &self,
        top_level: &[crate::StmtId],
    ) -> Result<Vec<RedeclarationCandidate>, CompilerFailure> {
        let mut found: Vec<RedeclarationCandidate> = Vec::new();
        for id in top_level {
            let StmtKind::ClassDecl {
                name: class_name,
                members,
                ..
            } = &self.ast.try_stmt(*id).map_err(super::arena_failure)?.kind
            else {
                continue;
            };
            let Some(child_class) = self.class_mangled(&class_name.name) else {
                continue;
            };
            // Only classes with a parent can redeclare.
            if self.class_parent(&child_class).is_none() {
                continue;
            }
            let redeclared =
                |name: &crate::Ident, span: Span, kind: MemberKind| RedeclarationCandidate {
                    name: name.name.clone(),
                    span,
                    child_class: child_class.clone(),
                    kind,
                    accessor_spans: BTreeMap::new(),
                };
            // `get x` and `set x` are one property under one name, and the
            // checks run per property, so the pair contributes one candidate —
            // built after the member walk, once both halves' spans are known.
            let mut accessor_candidates: BTreeMap<&str, RedeclarationCandidate> = BTreeMap::new();
            for member in members {
                match member {
                    ClassMember::Method {
                        name,
                        modifiers,
                        span,
                        ..
                    } if modifiers.static_span.is_none() => {
                        found.push(redeclared(name, *span, MemberKind::Method));
                    }
                    ClassMember::Field {
                        name,
                        modifiers,
                        span,
                        ..
                    } if modifiers.static_span.is_none() => {
                        found.push(redeclared(name, *span, MemberKind::Field));
                    }
                    ClassMember::Accessor {
                        name,
                        modifiers,
                        kind,
                        span,
                        ..
                    } if modifiers.static_span.is_none() => {
                        accessor_candidates
                            .entry(name.name.as_str())
                            .or_insert_with(|| redeclared(name, *span, MemberKind::Accessor))
                            .accessor_spans
                            .insert(*kind, *span);
                    }
                    // A parameter property declares a field just as a `Field`
                    // member does, and codegen lays it out identically — so it
                    // shadows identically and needs the same check.
                    ClassMember::Constructor { params, .. } => found.extend(
                        params
                            .iter()
                            .filter(|p| p.modifiers.is_some())
                            .map(|p| redeclared(&p.name, p.name.span, MemberKind::Field)),
                    ),
                    // Statics live in their own namespace and share no slot with
                    // anything inherited.
                    ClassMember::Method { .. }
                    | ClassMember::Field { .. }
                    | ClassMember::Accessor { .. } => {}
                }
            }
            found.extend(accessor_candidates.into_values());
        }
        Ok(found)
    }

    /// Reject a member that redeclares an inherited name at a *different* kind.
    /// The two never unify: an accessor over an inherited field leaves the field
    /// winning every access and the accessor bodies dead, a field over an
    /// inherited accessor appends a second, independent property under one name,
    /// and a field over an inherited method leaves `c.v` and `p.v()` naming
    /// different members.
    fn reported_cross_kind_redeclaration(
        &mut self,
        member: &RedeclarationCandidate,
    ) -> Result<bool, CompilerFailure> {
        let opaque = self.opaque_own_generics(&member.child_class)?;
        let Some((inherited_kind, owner)) =
            self.ancestor_member_kind(&member.child_class, &member.name, &opaque)
        else {
            return Ok(false);
        };
        if inherited_kind == member.kind {
            return Ok(false);
        }
        if member.kind == MemberKind::Method
            && inherited_kind == MemberKind::Field
            && let Some((field, _)) = self
                .ancestor_field_decl(&member.child_class, &member.name, &opaque)
                .filter(|(field, _)| field.method)
        {
            self.check_optional_method_override(member, &field, &opaque)?;
            return Ok(true);
        }
        let owner_name = self.class_name_of(&owner);
        let (child, parent) = (member.kind.noun(), inherited_kind.noun());
        let redeclared = format!(
            "`{}` redeclares an inherited {parent} as {} {child}",
            member.name,
            member.kind.article()
        );
        let sentence = cross_kind_message(
            member.kind,
            inherited_kind,
            &member.name,
            &self.class_name_of(&member.child_class),
            &owner_name,
        );
        self.error_with_fact(
            member.span,
            sentence,
            redeclared,
            vec![
                format!("inherited: {parent} `{}` on `{owner_name}`", member.name),
                format!(
                    "a redeclaration shares the inherited member's storage or vtable slot, so it \
                     has to keep its kind — declare `{}` as {} {parent}, or rename it",
                    member.name,
                    inherited_kind.article()
                ),
            ],
        );
        Ok(true)
    }

    /// A method may override an inherited optional method declared without a
    /// body (`f?(): T;`), which is a field: the method also fills that field,
    /// so its type has to fit the field's, and only a non-generic method gets
    /// the closure that fills it.
    fn check_optional_method_override(
        &mut self,
        member: &RedeclarationCandidate,
        inherited: &FieldSig,
        opaque: &BTreeMap<String, Type>,
    ) -> Result<(), CompilerFailure> {
        let Some(child_sig) = self.class_method_sig(&member.child_class, &member.name) else {
            return Ok(());
        };
        let name = &member.name;
        if !child_sig.generics.is_empty() {
            self.error_with_help(
                member.span,
                format!("override of optional method `{name}` cannot declare type parameters"),
                vec![format!(
                    "the inherited `{name}` holds one function value, so its override must be \
                     non-generic"
                )],
            );
            return Ok(());
        }
        let child_fn = substitute_typevars(&method_fn_type(&child_sig), opaque, &self.type_limits)
            .map_err(type_limit_at(member.span))?;
        if !super::assignable(&child_fn, &inherited.ty, self.resolver()) {
            self.error_with_help(
                member.span,
                ts::incompatible_override(
                    name,
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!("method `{name}` is not compatible with the inherited optional method"),
                    format!("inherited: {}", inherited.ty),
                    format!("override:  {child_fn}"),
                    format!("give `{name}` a type assignable to `{}`", inherited.ty),
                ],
            );
            return Ok(());
        }
        let visibility = self
            .class_method_visibility(&member.child_class, name)
            .unwrap_or(Visibility::Public);
        if visibility != inherited.visibility {
            let expected = visibility_keyword(inherited.visibility);
            self.error_with_help(
                member.span,
                ts::class_incorrectly_extends(
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!("override of optional method `{name}` changes its visibility"),
                    format!("declare `{name}` {expected}, as the inherited method is"),
                ],
            );
        }
        Ok(())
    }

    /// An accessor redeclaring an inherited accessor shares its vtable slot, so
    /// the slot's recorded signature is the *base* declarer's: a getter whose
    /// return doesn't fit it (or a setter that won't accept what the inherited
    /// one does) miscompiles rather than dispatching.
    fn check_accessor_redeclaration(
        &mut self,
        member: &RedeclarationCandidate,
    ) -> Result<(), CompilerFailure> {
        let opaque = self.opaque_own_generics(&member.child_class)?;
        for own in self.class_own_accessors(&member.child_class, &member.name) {
            let Some(inherited) = self.ancestor_accessor(&member.child_class, &own, &opaque) else {
                continue;
            };
            let Some(cmp) =
                accessor_comparison(&member.name, &own, &inherited, &opaque, &self.type_limits)
                    .map_err(type_limit_at(member.span))?
            else {
                continue;
            };
            if super::assignable(&cmp.subtype, &cmp.supertype, self.resolver()) {
                continue;
            }
            let span = member
                .accessor_spans
                .get(&cmp.half)
                .copied()
                .unwrap_or(member.span);
            self.error_with_help(
                span,
                ts::incompatible_override(
                    &member.name,
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!(
                        "accessor `{}` is not compatible with the inherited accessor",
                        cmp.accessor
                    ),
                    format!("inherited:  {}", cmp.inherited),
                    format!("redeclared: {}", cmp.redeclared),
                    format!(
                        "the two share one vtable slot — keep the inherited signature, or rename \
                         `{}`",
                        member.name
                    ),
                ],
            );
        }
        Ok(())
    }

    /// The class's own getter and setter for `name` (either may be absent).
    fn class_own_accessors(&self, mangled: &MangledName, name: &str) -> Vec<AccessorSig> {
        let Some(sym) = self.class_by_mangled(mangled) else {
            return Vec::new();
        };
        let TypeKind::Class { accessors, .. } = &sym.kind else {
            return Vec::new();
        };
        accessors
            .iter()
            .filter(|a| a.name() == name)
            .cloned()
            .collect()
    }

    /// Nearest ancestor's accessor matching `own`'s half (getter against getter,
    /// setter against setter), substituted at the bindings the child's `extends`
    /// clause instantiates.
    fn ancestor_accessor(
        &self,
        child: &MangledName,
        own: &AccessorSig,
        own_bindings: &BTreeMap<String, Type>,
    ) -> Option<AccessorSig> {
        let name = own.name().to_string();
        let want_getter = matches!(own, AccessorSig::Getter { .. });
        self.walk_ancestors_at(child, own_bindings, |sym, bindings| {
            let TypeKind::Class { accessors, .. } = &sym.kind else {
                return ControlFlow::Continue(());
            };
            let found = accessors.iter().find(|a| {
                a.name() == name && matches!(a, AccessorSig::Getter { .. }) == want_getter
            });
            match found {
                Some(sig) => {
                    ControlFlow::Break(self.type_limits.ok_or_record(substitute_accessor_sig(
                        sig,
                        bindings,
                        &self.type_limits,
                    )))
                }
                // Keep walking past a class that declares only the other half so
                // override checks still validate against the originating slot's
                // signature; runtime descriptor clearing is handled separately.
                None => ControlFlow::Continue(()),
            }
        })
    }

    /// The kind the nearest ancestor declares `name` at, with the class that
    /// declares it.
    fn ancestor_member_kind(
        &self,
        child: &MangledName,
        name: &str,
        own_bindings: &BTreeMap<String, Type>,
    ) -> Option<(MemberKind, MangledName)> {
        self.walk_ancestors_at(child, own_bindings, |sym, _| {
            match declared_member_kind(sym, name) {
                Some(kind) => ControlFlow::Break(Some((kind, sym.mangled_name.clone()))),
                None => ControlFlow::Continue(()),
            }
        })
    }

    fn check_method_override(
        &mut self,
        member: &RedeclarationCandidate,
    ) -> Result<(), CompilerFailure> {
        let Some(child_sig) = self.class_method_sig(&member.child_class, &member.name) else {
            return Ok(());
        };
        // A generic declared on the method itself is not in this map and keeps
        // its existing (lenient) treatment.
        let opaque = self.opaque_own_generics(&member.child_class)?;
        let inherited = self.ancestor_method_sigs(&member.child_class, &member.name, &opaque);
        let Some((_, parent_sig)) = inherited.first() else {
            return Ok(());
        };
        let child_fn = substitute_typevars(&method_fn_type(&child_sig), &opaque, &self.type_limits)
            .map_err(type_limit_at(member.span))?;
        let parent_fn = method_fn_type(parent_sig);
        // A generic method's slot takes its type arguments; one inherited
        // from a method without type parameters doesn't, so its override
        // would run without them.
        if !child_sig.generics.is_empty() && parent_sig.generics.is_empty() {
            self.error_with_help(
                member.span,
                format!(
                    "method `{}` declares type parameters, but the method it overrides does not",
                    member.name
                ),
                vec![
                    format!("inherited: {parent_fn}"),
                    "declare the type parameters on the inherited method too, or give the \
                     override a different name"
                        .to_string(),
                ],
            );
            return Ok(());
        }
        // TypeScript lets an override declare fewer parameters, as any function
        // may. Submilli requires a non-rest override to spell at least the
        // inherited parameter count (an override with a rest parameter accepts
        // trailing inherited arguments there). `toString` and `toJson` are
        // exempt: `toString(): string` is the form a class usually declares,
        // and a built-in's takes options (`Temporal.PlainDate`'s).
        let child_has_rest = child_sig.params.last().is_some_and(|p| p.rest);
        let is_conversion = matches!(member.name.as_str(), "toString" | "toJson");
        if !child_has_rest && !is_conversion && child_sig.params.len() < parent_sig.params.len() {
            self.error_with_help(
                member.span,
                format!(
                    "override of method `{}` must declare the inherited method's {} parameter(s)",
                    member.name,
                    parent_sig.params.len()
                ),
                vec![
                    format!("inherited: {parent_fn}"),
                    format!("override:  {child_fn}"),
                    "declare the parameters it ignores too".to_string(),
                ],
            );
            return Ok(());
        }
        // The slot's return convention is fixed as well: callers of the
        // inherited method read a value a `void` override doesn't leave.
        let drops_inherited_value =
            child_sig.ret.is_void() && !matches!(parent_sig.ret.peel(), Type::Void | Type::Error);
        if drops_inherited_value || !super::assignable(&child_fn, &parent_fn, self.resolver()) {
            self.error_with_help(
                member.span,
                ts::incompatible_override(
                    &member.name,
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!(
                        "override of method `{}` is not compatible with the inherited signature",
                        member.name
                    ),
                    format!("inherited: {parent_fn}"),
                    format!("override:  {child_fn}"),
                ]
                .into_iter()
                .chain(required_where_omittable(parent_sig, &child_sig))
                .collect(),
            );
            return Ok(());
        }
        // The parent's `toString` may leave out parameters that an ancestor's
        // takes, so a call through the ancestor can pass this one an argument
        // that the parent's signature doesn't describe.
        if is_conversion {
            let incompatible = inherited.iter().skip(1).find(|(_, ancestor_sig)| {
                !super::assignable(&child_fn, &method_fn_type(ancestor_sig), self.resolver())
            });
            if let Some((ancestor, ancestor_sig)) = incompatible {
                self.error_with_help(
                    member.span,
                    ts::incompatible_override(
                        &member.name,
                        self.class_name_of(&member.child_class),
                        ancestor.clone(),
                    ),
                    vec![
                        format!("inherited: {}", method_fn_type(ancestor_sig)),
                        format!("override:  {child_fn}"),
                    ],
                );
            }
        }
        Ok(())
    }

    /// A redeclared field shadows the inherited one into a single property
    /// sharing one payload slot, so a parent-typed receiver reads the child's
    /// value through the *parent's* declared type, and a parent method writes
    /// the child's storage. Sound only if the child's type still satisfies the
    /// parent's, and only if the redeclaration doesn't reach storage it has no
    /// business naming.
    fn check_field_redeclaration(
        &mut self,
        member: &RedeclarationCandidate,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let Some(child_field) = self.class_own_field_sig(&member.child_class, &member.name) else {
            return Ok(());
        };
        let opaque = self.opaque_own_generics(&member.child_class)?;
        let Some((parent_field, parent_class)) =
            self.ancestor_field_decl(&member.child_class, &member.name, &opaque)
        else {
            return Ok(());
        };
        // As in tsc, a bodyless optional method can't redeclare a property:
        // a subclass method could then override the property through it.
        if child_field.method && !parent_field.method {
            self.error_with_help(
                member.span,
                ts::property_overridden_by_method(
                    self.parent_name_of(&member.child_class),
                    &member.name,
                    self.class_name_of(&member.child_class),
                ),
                vec![
                    format!(
                        "`{}` redeclares an inherited property as an optional method",
                        member.name
                    ),
                    format!(
                        "declare `{0}` as a property (`{0}?: (...) => T`), or rename it",
                        member.name
                    ),
                ],
            );
            return Ok(());
        }

        let child_ty =
            substitute_typevars(&field_read_ty(&child_field), &opaque, &self.type_limits)
                .map_err(type_limit_at(member.span))?;
        let parent_ty = field_read_ty(&parent_field);
        if !super::assignable(&child_ty, &parent_ty, self.resolver()) {
            self.error_with_help(
                member.span,
                ts::incompatible_override(
                    &member.name,
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!(
                        "field `{}` is not compatible with the inherited declaration",
                        member.name
                    ),
                    format!("inherited:  {}: {parent_ty}", member.name),
                    format!("redeclared: {}: {child_ty}", member.name),
                    format!(
                        "give `{}` a type assignable to `{parent_ty}`, or rename it",
                        member.name
                    ),
                ],
            );
            return Ok(());
        }

        // `private` is module-scoped, so a field private to another module is a
        // name this class cannot see — yet the shared slot would hand it write
        // access to that module's encapsulated state.
        if parent_field.visibility != Visibility::Public
            && !self.local_class_mangles.contains(&parent_class)
        {
            let owner = self.class_name_of(&parent_class);
            let fact = format!(
                "field `{}` redeclares a field that is private to another module",
                member.name
            );
            let repair = format!(
                "the two would share one storage slot, so this would alias state \
                 `{owner}` encapsulates — rename the field"
            );
            // TypeScript doesn't see a built-in class's internal state.
            let sentence = (!crate::mangle::is_prelude_symbol(&parent_class)).then(|| {
                ts::class_incorrectly_extends(
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                )
            });
            self.error_with_fact(member.span, sentence, fact, vec![repair]);
            return Ok(());
        }

        if child_field.visibility != parent_field.visibility {
            let inherited = visibility_keyword(parent_field.visibility);
            self.error_with_help(
                member.span,
                ts::class_incorrectly_extends(
                    self.class_name_of(&member.child_class),
                    self.parent_name_of(&member.child_class),
                ),
                vec![
                    format!(
                        "field `{}` redeclares an inherited field at a different visibility",
                        member.name
                    ),
                    format!("inherited:  {inherited} {}", member.name),
                    format!(
                        "redeclared: {} {}",
                        visibility_keyword(child_field.visibility),
                        member.name
                    ),
                    format!("declare `{}` as `{inherited}`, or rename it", member.name),
                ],
            );
        }

        self.record_narrowing_check(member, &child_ty, &opaque)?;
        Ok(())
    }

    /// Records the read guard for a redeclaration that *narrows* the inherited
    /// type — see [`crate::FieldNarrowingCheck`] for what it buys.
    ///
    /// Mutual assignability means no narrowing and so no guard: the parent
    /// cannot write anything the child does not already admit.
    fn record_narrowing_check(
        &mut self,
        member: &RedeclarationCandidate,
        child_ty: &Type,
        opaque: &BTreeMap<String, Type>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        // Against the *widest* ancestor, not the nearest: the slot is shared with
        // every declaration above, so an intermediate class narrowing it first
        // must not shrink what this guard defends against.
        let Some((widest_field, widest_class)) =
            self.widest_ancestor_field_decl(&member.child_class, &member.name, opaque)
        else {
            return Ok(());
        };
        let parent_ty = field_read_ty(&widest_field);
        if super::assignable(&parent_ty, child_ty, self.resolver()) {
            return Ok(());
        }
        let Some(test) = self.narrowing_test(&parent_ty, child_ty) else {
            return Ok(());
        };
        let child_name = self.class_name_of(&member.child_class);
        let parent_name = self.class_name_of(&widest_class);
        let field = &member.name;
        let check = crate::FieldNarrowingCheck {
            declaration: Some(member.child_class.clone()),
            minimal_test_target: (self.array_representation_distinguishes(&parent_ty, child_ty)
                || (matches!(test, crate::FieldNarrowingTest::NonNull)
                    && !type_mentions_erased_parameter(child_ty)))
            .then(|| child_ty.clone()),
            test,
            message: format!(
                "field `{field}` holds a value its declaration does not admit: \
                 `{child_name}.{field}: {child_ty}` narrows the inherited \
                 `{parent_name}.{field}: {parent_ty}` and the two share one storage slot, \
                 so code that only sees the inherited declaration can write it"
            ),
        };
        self.field_narrowing_checks
            .insert((member.child_class.clone(), field.clone()), check.clone());
        let _: () = if let Some(symbol) = self.types.lookup_mut(&child_name)
            && let TypeKind::Class {
                narrowing_checks, ..
            } = &mut symbol.kind
        {
            narrowing_checks.insert(field.clone(), check);
        };
        Ok(())
    }

    /// Only skip the element walk when every array the ancestor admits also
    /// satisfies the child. Unknown, structural, and other erased alternatives
    /// require the full validator because they can conceal incompatible arrays.
    fn array_representation_distinguishes(&self, parent: &Type, child: &Type) -> bool {
        let child_non_null = super::narrowing::strip_null(child);
        if !matches!(child_non_null.peel(), Type::Array(_)) {
            return false;
        }
        match parent.peel() {
            Type::Union(members) => members
                .iter()
                .all(|member| self.array_representation_distinguishes(member, child)),
            Type::Array(_) | Type::Tuple(_) => super::assignable(parent, child, self.resolver()),
            Type::Null
            | Type::Undefined
            | Type::Number
            | Type::NumberLiteral(_)
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::String
            | Type::StringLiteral(_)
            | Type::BigInt
            | Type::BigIntLiteral(_) => true,
            _ => false,
        }
    }

    /// What the read has to verify, or `None` when nothing it can lower would.
    /// Prefers [`crate::FieldNarrowingTest::NonNull`] when stripping `null` is the
    /// whole difference — see the variant for why that is worth a case of its own
    /// — and otherwise tests structural conformance to the narrowed type.
    /// Interfaces retain a descriptor for both data properties and methods;
    /// data-only interfaces simply carry an empty method set.
    ///
    /// `None` is not a safe default, only the status quo: for a leaf whose Wasm
    /// lowering the parent's value also satisfies the bare cast *succeeds* and the
    /// wrong-typed value escapes to fail somewhere else. Widening the allowlist
    /// shrinks that hole.
    fn narrowing_test(
        &self,
        parent_ty: &Type,
        child_ty: &Type,
    ) -> Option<crate::FieldNarrowingTest> {
        // A presence check can never reject a value the child's declaration
        // admits, so it is sound whenever that declaration rejects `null`. An
        // erased type parameter cannot promise that here — `Sub<T>`'s `v: T` is
        // `string | null` at `Sub<string | null>` — but it does not have to:
        // `emit_narrowed_field_read` re-asks at the read, where the substitution
        // is known, and skips the test when the read's own type admits `null`.
        let child_rejects_null = !super::expr::type_admits_null(child_ty, self.resolver());
        // Reaching here means the parent is not assignable to the child, so if
        // every *non-null* parent value is, `null` is the whole difference and
        // presence is the complete check.
        let parent_non_null = super::narrowing::strip_null(parent_ty);
        if child_rejects_null && super::assignable(&parent_non_null, child_ty, self.resolver()) {
            return Some(crate::FieldNarrowingTest::NonNull);
        }
        if crate::typed_ast::field_runtime_type_is_testable(child_ty) {
            return Some(crate::FieldNarrowingTest::Shape(child_ty.peel().clone()));
        }
        if let Some(test) = self.interface_narrowing_test(child_ty) {
            return Some(crate::FieldNarrowingTest::Interface(test));
        }
        if type_mentions_erased_parameter(child_ty) {
            return Some(crate::FieldNarrowingTest::Substituted);
        }
        // Nothing in `runtime_type_is_testable`, no interface metadata, and no
        // erased parameter to re-ask at the read. Presence still catches the
        // part of the narrowing that removes `null`.
        (child_rejects_null && super::expr::type_admits_null(parent_ty, self.resolver()))
            .then_some(crate::FieldNarrowingTest::NonNull)
    }

    pub(super) fn interface_narrowing_test(
        &self,
        child_ty: &Type,
    ) -> Option<crate::InterfaceNarrowingTest> {
        if let Type::Object {
            fields,
            index,
            more_indexes,
        } = child_ty.peel()
        {
            let mut non_shape_carriers = self.primitive_interface_carriers(child_ty);
            non_shape_carriers.extend(self.collection_interface_carriers(child_ty, "", fields));
            return Some(crate::InterfaceNarrowingTest {
                members: fields.clone(),
                index: index.clone(),
                more_indexes: more_indexes.clone(),
                methods: Default::default(),
                call: None,
                shape_allowed: true,
                non_shape_carriers,
                nullable: false,
                undefined: false,
            });
        }
        let (interface_ty, nullable, undefined) = match child_ty.peel() {
            Type::InterfaceRef { .. } => (child_ty.peel(), false, false),
            Type::Union(members) => {
                let nullable = members
                    .iter()
                    .any(|member| matches!(member.peel(), Type::Null));
                let undefined = members
                    .iter()
                    .any(|member| matches!(member.peel(), Type::Undefined));
                let mut non_null = members
                    .iter()
                    .filter(|member| !matches!(member.peel(), Type::Null | Type::Undefined));
                let interface = non_null.next()?;
                if non_null.next().is_some() {
                    return None;
                }
                (interface.peel(), nullable, undefined)
            }
            _ => return None,
        };
        let Type::InterfaceRef {
            mangled,
            name,
            args,
            package,
            ..
        } = interface_ty
        else {
            return None;
        };
        let members = self.resolver().interface_full_form(mangled, name, args)?;
        let crate::TypeKind::Interface {
            methods, dispatch, ..
        } = &self.resolver().lookup(mangled, name)?.kind
        else {
            return None;
        };
        let target = interface_ty.clone();
        let call = self.resolver().interface_signature(
            mangled,
            name,
            args,
            super::assignable::Signature::Call,
        );
        let non_shape_carriers = self.non_shape_interface_carriers(
            &target,
            package,
            name,
            dispatch,
            &members,
            call.as_ref(),
        );
        let (index, more_indexes) =
            crate::split_index_signatures(self.resolver().index_signatures(interface_ty));
        let all_methods = members
            .iter()
            .filter(|(_, field)| field.method)
            .map(|(name, _)| name.clone())
            .chain(methods.keys().cloned())
            .collect();
        Some(crate::InterfaceNarrowingTest {
            more_indexes,
            index,
            members,
            methods: all_methods,
            call,
            shape_allowed: *dispatch == crate::Dispatch::VTable
                || non_shape_carriers.contains(&crate::InterfaceCarrier::ObjectShape)
                || super::assignable::is_wrapper_interface(interface_ty),
            non_shape_carriers,
            nullable,
            undefined,
        })
    }

    fn non_shape_interface_carriers(
        &self,
        target: &Type,
        package: &crate::Package,
        name: &str,
        dispatch: &crate::Dispatch,
        members: &std::collections::BTreeMap<String, crate::ObjectField>,
        call: Option<&Type>,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let mut carriers = self.primitive_interface_carriers(target);
        carriers.extend(self.collection_interface_carriers(target, name, members));
        carriers.extend(self.direct_interface_carriers(package, name, dispatch));
        if let Some(call) = call {
            if matches!(call.peel(), Type::Function { .. })
                && super::assignable(call, target, self.resolver())
            {
                carriers.insert(crate::InterfaceCarrier::Function(call.clone()));
            }
        } else if super::assignable::interface_may_hold_function(target, self.resolver()) {
            carriers.insert(crate::InterfaceCarrier::FunctionAny);
        }
        carriers
    }

    fn primitive_interface_carriers(
        &self,
        target: &Type,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let mut carriers = std::collections::BTreeSet::new();
        for (carrier, ty) in [
            (crate::InterfaceCarrier::Number, Type::Number),
            (crate::InterfaceCarrier::Boolean, Type::Boolean),
            (crate::InterfaceCarrier::String, Type::String),
            (crate::InterfaceCarrier::BigInt, Type::BigInt),
            (crate::InterfaceCarrier::Uint8Array, Type::Uint8Array),
        ] {
            if super::assignable(&ty, target, self.resolver()) {
                carriers.insert(carrier);
            }
        }
        carriers
    }

    fn collection_interface_carriers(
        &self,
        target: &Type,
        name: &str,
        members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let target_args = match target.peel() {
            Type::InterfaceRef { args, .. } => args.as_slice(),
            _ => &[],
        };
        // Only inspect nested member types when compatibility depends on
        // the collection's type arguments.
        let candidates = LazyCell::new(|| runtime_carrier_candidates(members));
        let mut carriers =
            self.array_and_set_interface_carriers(target, name, target_args, &candidates, members);
        carriers.extend(self.map_interface_carriers(
            target,
            name,
            target_args,
            &candidates,
            members,
        ));
        if !carriers.contains(&crate::InterfaceCarrier::ArrayAny) {
            for (carrier_name, carrier) in [
                (
                    "RegExpMatchArray",
                    crate::InterfaceCarrier::RegExpMatchArray,
                ),
                ("RegExpExecArray", crate::InterfaceCarrier::RegExpMatch),
            ] {
                if self.interface_carrier_member_names_fit(carrier_name, target, members)
                    && super::assignable(
                        &Type::prelude_interface(carrier_name, Vec::new()),
                        target,
                        self.resolver(),
                    )
                {
                    carriers.insert(carrier);
                    break;
                }
            }
        }
        carriers
    }

    /// Cheap member-name pre-filter for non-generic prelude interface carriers
    /// (such as `RegExpMatchArray` and `RegExpExecArray`) before invoking full
    /// structural assignability. Avoids instantiating inherited generic bases
    /// like `Array<string>` for unrelated interfaces in diamond graphs.
    /// Returns `true` conservatively when a declaration or non-`InterfaceRef`
    /// base cannot be inspected.
    fn interface_carrier_member_names_fit(
        &self,
        carrier_name: &str,
        target: &Type,
        target_members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> bool {
        if target_members.is_empty() {
            return true;
        }
        let resolver = self.resolver();
        let root_mangled = crate::mangle::prelude(carrier_name);
        let mut carrier_members = std::collections::BTreeSet::new();
        let mut has_signature = false;
        let mut seen = std::collections::BTreeSet::new();
        let mut stack = vec![(&root_mangled, carrier_name)];
        while let Some((mangled, name)) = stack.pop() {
            if !seen.insert(mangled) {
                continue;
            }
            let Some(symbol) = resolver.lookup(mangled, name) else {
                return true;
            };
            let TypeKind::Interface {
                extends,
                properties,
                methods,
                call,
                construct,
                ..
            } = &symbol.kind
            else {
                return true;
            };
            has_signature |= call.is_some() || construct.is_some();
            carrier_members.extend(properties.keys().map(String::as_str));
            carrier_members.extend(methods.keys().map(String::as_str));
            for base in extends {
                if let Type::InterfaceRef {
                    mangled: base_mangled,
                    name: base_name,
                    ..
                } = base.peel()
                {
                    stack.push((base_mangled, base_name.as_str()));
                } else {
                    return true;
                }
            }
        }
        let apply_weak_check = !has_signature && !resolver.has_index_signature(target);
        member_names_fit(
            target_members,
            !carrier_members.is_empty(),
            apply_weak_check,
            |member| carrier_members.contains(member),
        )
    }

    /// How the instantiations of a collection carrier relate to `target`, where
    /// that can be decided without trying each one. A field typed as a union of
    /// hundreds of literals makes hundreds of candidate arguments, and `Map`
    /// tries every pair of them.
    ///
    /// Member names do not depend on type arguments, so a missing required
    /// member, or a weak target sharing no member with the carrier, rules out
    /// every instantiation. When none of the carrier members the target names
    /// mentions the carrier's type parameters, and the target has no index
    /// signature constraining member types, every instantiation compares the
    /// same members, so one answers for all.
    fn carrier_fit(
        &self,
        template: &Type,
        target: &Type,
        target_members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> CarrierFit {
        // A built-in collection is a class (`Map`, `Set`); other carriers
        // are interfaces.
        let (mangled, name, form) = if let Type::ClassRef {
            mangled,
            name,
            args,
            ..
        } = template.peel()
        {
            (
                mangled.clone(),
                name.as_str(),
                self.resolver().class_full_form(mangled, args),
            )
        } else {
            let Some((mangled, _, name, args)) = template.interface_routing() else {
                return CarrierFit::TryEach;
            };
            let form = self.resolver().interface_full_form(&mangled, name, &args);
            (mangled, name, form)
        };
        let Some(form) = form else {
            return CarrierFit::TryEach;
        };
        if !member_names_fit(target_members, !form.is_empty(), true, |member| {
            form.contains_key(member)
        }) {
            return CarrierFit::None;
        }
        // An index signature of `unknown` admits every member of every
        // instantiation: only `void` is not assignable to `unknown`, and no
        // candidate is `void`.
        let index_constrains_members = self
            .resolver()
            .index_signatures(target)
            .iter()
            .any(|index| !matches!(index.value.peel(), Type::Unknown));
        if index_constrains_members
            || self.carrier_members_mention_parameters(&mangled, name, target_members)
        {
            return CarrierFit::TryEach;
        }
        if super::assignable(template, target, self.resolver()) {
            CarrierFit::Every
        } else {
            CarrierFit::None
        }
    }

    /// Whether any member of the carrier interface `name` that `target_members`
    /// also names mentions one of the carrier's type parameters. True when the
    /// declaration cannot be read, which keeps the per-instantiation search.
    fn carrier_members_mention_parameters(
        &self,
        mangled: &MangledName,
        name: &str,
        target_members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> bool {
        let Some(symbol) = self.resolver().lookup(mangled, name) else {
            return true;
        };
        let (generics, methods, member_types): (_, _, std::collections::BTreeMap<&String, &Type>) =
            match &symbol.kind {
                TypeKind::Interface {
                    generics,
                    methods,
                    properties,
                    ..
                } => (
                    generics,
                    methods,
                    properties
                        .iter()
                        .map(|(name, property)| (name, &property.ty))
                        .collect(),
                ),
                TypeKind::Class {
                    generics,
                    methods,
                    fields,
                    ..
                } => (
                    generics,
                    methods,
                    fields
                        .iter()
                        .map(|(name, field)| (name, &field.ty))
                        .collect(),
                ),
                _ => return true,
            };
        let mentions = |ty: &Type| {
            generics
                .iter()
                .any(|generic| signature_mentions_typevar(ty, generic))
        };
        target_members.keys().any(|member| {
            methods.get(member).is_some_and(|sig| {
                sig.params.iter().any(|param| mentions(&param.ty)) || mentions(&sig.ret)
            }) || member_types.get(member).is_some_and(|ty| mentions(ty))
        })
    }

    fn array_and_set_interface_carriers(
        &self,
        target: &Type,
        name: &str,
        target_args: &[Type],
        candidates: &LazyCell<Vec<Type>, impl FnOnce() -> Vec<Type>>,
        members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let mut carriers = std::collections::BTreeSet::new();
        let exact_element = matches!(name, "Iterable" | "Set")
            .then(|| target_args.first())
            .flatten();
        if let Some(element) = exact_element {
            let array = Type::Array(Box::new(element.clone()));
            if super::assignable(&array, target, self.resolver()) {
                carriers.insert(crate::InterfaceCarrier::Array(array));
            }
            let candidate = Type::prelude_class("Set", vec![element.clone()]);
            if super::assignable(&candidate, target, self.resolver()) {
                carriers.insert(crate::InterfaceCarrier::Set(element.clone()));
            }
        } else {
            // Candidate instantiations only answer whether the backing's
            // non-generic surface (for example `length`) satisfies the target.
            // When every instantiation matches, the target leaves contents
            // unconstrained and an `Any` carrier is sound. Otherwise retain
            // only the matching instantiations and validate their contents.
            let array_fit =
                self.carrier_fit(&Type::Array(Box::new(Type::Unknown)), target, members);
            carriers.extend(array_fit.unary_carriers(
                candidates,
                crate::InterfaceCarrier::ArrayAny,
                |element| crate::InterfaceCarrier::Array(Type::Array(Box::new(element))),
                |element| {
                    let array = Type::Array(Box::new(element.clone()));
                    let tuple = Type::Tuple(vec![element.clone()].into());
                    super::assignable(&array, target, self.resolver())
                        || super::assignable(&tuple, target, self.resolver())
                },
            ));
            let set_fit = self.carrier_fit(
                &Type::prelude_class("Set", vec![Type::Unknown]),
                target,
                members,
            );
            carriers.extend(set_fit.unary_carriers(
                candidates,
                crate::InterfaceCarrier::SetAny,
                crate::InterfaceCarrier::Set,
                |element| {
                    let set = Type::prelude_class("Set", vec![element.clone()]);
                    super::assignable(&set, target, self.resolver())
                },
            ));
        }
        carriers
    }

    fn map_interface_carriers(
        &self,
        target: &Type,
        name: &str,
        target_args: &[Type],
        candidates: &LazyCell<Vec<Type>, impl FnOnce() -> Vec<Type>>,
        members: &std::collections::BTreeMap<String, crate::ObjectField>,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let mut carriers = std::collections::BTreeSet::new();
        let exact_map_pair = if name == "Map" {
            target_args.first().zip(target_args.get(1))
        } else if name == "Iterable" {
            target_args
                .first()
                .and_then(|element| match element.peel() {
                    Type::Tuple(items) if items.len() == 2 => items.first().zip(items.get(1)),
                    _ => None,
                })
        } else {
            None
        };
        if let Some((key, value)) = exact_map_pair {
            let candidate = Type::prelude_class("Map", vec![key.clone(), value.clone()]);
            if super::assignable(&candidate, target, self.resolver()) {
                carriers.insert(crate::InterfaceCarrier::Map(key.clone(), value.clone()));
            }
        } else {
            let fit = self.carrier_fit(
                &Type::prelude_class("Map", vec![Type::Unknown, Type::Unknown]),
                target,
                members,
            );
            match fit {
                CarrierFit::None => {}
                CarrierFit::Every => {
                    carriers.insert(crate::InterfaceCarrier::MapAny);
                }
                CarrierFit::TryEach => {
                    let map_matches: Vec<(Type, Type)> = candidates
                        .iter()
                        .flat_map(|key| {
                            candidates.iter().filter_map(|value| {
                                let map =
                                    Type::prelude_class("Map", vec![key.clone(), value.clone()]);
                                super::assignable(&map, target, self.resolver())
                                    .then(|| (key.clone(), value.clone()))
                            })
                        })
                        .collect();
                    if map_matches.len() == candidates.len() * candidates.len() {
                        carriers.insert(crate::InterfaceCarrier::MapAny);
                    } else {
                        carriers.extend(
                            map_matches
                                .into_iter()
                                .map(|(key, value)| crate::InterfaceCarrier::Map(key, value)),
                        );
                    }
                }
            }
        }
        carriers
    }

    fn direct_interface_carriers(
        &self,
        package: &crate::Package,
        name: &str,
        dispatch: &crate::Dispatch,
    ) -> std::collections::BTreeSet<crate::InterfaceCarrier> {
        let mut carriers = std::collections::BTreeSet::new();
        if *dispatch != crate::Dispatch::VTable {
            match name {
                "RegExpMatchArray" => {
                    carriers.insert(crate::InterfaceCarrier::RegExpMatchArray);
                }
                "RegExpExecArray" => {
                    carriers.insert(crate::InterfaceCarrier::RegExpMatch);
                }
                _ => {}
            }
            let host_carrier = match (package.as_str(), name) {
                ("submilli:fs", "Stat") => Some(crate::InterfaceCarrier::FsStat),
                ("submilli:fs", "Peek") => Some(crate::InterfaceCarrier::FsPeek),
                ("submilli:fs", "DirEntry") => Some(crate::InterfaceCarrier::FsDirEntry),
                ("submilli:fs", "Info") => Some(crate::InterfaceCarrier::FsInfo),
                ("submilli:fs", "MountInfo") => Some(crate::InterfaceCarrier::FsMountInfo),
                ("submilli:fs", "FileWriter") => Some(crate::InterfaceCarrier::FsFileWriter),
                ("submilli:http", "Response") => Some(crate::InterfaceCarrier::HttpResponse),
                ("submilli:http", "DownloadResult") => {
                    Some(crate::InterfaceCarrier::HttpDownloadResult)
                }
                ("submilli:session", "Entry") => Some(crate::InterfaceCarrier::SessionEntry),
                ("submilli:session", "Page") => Some(crate::InterfaceCarrier::SessionPage),
                ("submilli:url", "URL") => Some(crate::InterfaceCarrier::Url),
                _ => None,
            };
            carriers.extend(host_carrier);
        }
        carriers
    }

    pub(super) fn record_runtime_type_test(&mut self, ty: &Type) -> Result<(), CompilerFailure> {
        // A type holding an error type belongs to an expression whose error
        // stops compilation, or to one inferred only to bind type
        // parameters early (see `literal_prebinding`), which codegen never
        // reaches; neither needs a runtime test. Once a type limit is already
        // pending, compilation will fail at its owning checkpoint.
        if super::literal_prebinding::holds_error_type(ty) || self.type_limits.limit_reached() {
            return Ok(());
        }
        let mut walk = RuntimeTestWalk::default();
        self.record_runtime_type_test_inner(ty, RuntimeTestMode::General, &mut walk)?;
        Ok(())
    }

    fn upgrade_runtime_type_test_for_alias_refs(&mut self, key: &Type, mode: RuntimeTestMode) {
        if mode == RuntimeTestMode::AllowAliasRefs
            && matches!(
                self.typed_ast.runtime_type_tests.get(key),
                Some(crate::FieldNarrowingTest::Representation)
            )
            && crate::typed_ast::field_runtime_type_is_testable(key)
        {
            self.typed_ast
                .runtime_type_tests
                .insert(key.clone(), crate::FieldNarrowingTest::Shape(key.clone()));
        }
    }

    fn record_runtime_type_test_inner(
        &mut self,
        ty: &Type,
        mode: RuntimeTestMode,
        walk: &mut RuntimeTestWalk,
    ) -> Result<RuntimeTestSubtree, CompilerFailure> {
        let key = super::generic::erase_generic_params(ty.peel());
        if self.complete_runtime_type_tests.contains(&key) {
            self.upgrade_runtime_type_test_for_alias_refs(&key, mode);
            return Ok(RuntimeTestSubtree::default());
        }
        let in_progress_key = (key.clone(), walk.active.clone());
        if let Some(&target_depth) = walk.in_progress.get(&in_progress_key) {
            self.upgrade_runtime_type_test_for_alias_refs(&key, mode);
            return Ok(RuntimeTestSubtree {
                blocked: BTreeSet::new(),
                expanded: BTreeSet::new(),
                open_cycle_depth: Some(target_depth),
            });
        }
        if let Some((blocked, expanded)) =
            self.partial_runtime_type_tests
                .get(&key)
                .and_then(|outcomes| {
                    outcomes
                        .iter()
                        .find(|outcome| {
                            outcome.blocked.is_subset(&walk.active)
                                && walk.active.is_disjoint(&outcome.expanded)
                        })
                        .map(|outcome| (outcome.blocked.clone(), outcome.expanded.clone()))
                })
        {
            self.upgrade_runtime_type_test_for_alias_refs(&key, mode);
            return Ok(RuntimeTestSubtree {
                blocked,
                expanded,
                open_cycle_depth: None,
            });
        }
        if !self.type_limits.spend_work(1) {
            return Err(self.pending_limit_or(type_limit_unlocated(TypeTooLarge::Work)));
        }
        // Break exact `(Type, active)` cycles conservatively. A later outer
        // call replaces this placeholder with the resolved descriptor.
        let my_depth = walk.in_progress.len();
        walk.in_progress.insert(in_progress_key.clone(), my_depth);
        self.typed_ast
            .runtime_type_tests
            .entry(key.clone())
            .or_insert(crate::FieldNarrowingTest::Representation);
        let mut subtree = RuntimeTestSubtree::default();
        self.record_runtime_test_dependencies(&key, walk, &mut subtree)?;
        self.record_runtime_class_fields(&key, walk, &mut subtree)?;
        let testable = if mode == RuntimeTestMode::AllowAliasRefs {
            crate::typed_ast::field_runtime_type_is_testable(&key)
        } else {
            crate::typed_ast::runtime_type_is_testable(&key)
        };
        let test = if let Some(members) = self.enum_runtime_members(&key) {
            crate::FieldNarrowingTest::Shape(members)
        } else if let Some(interface) = match self.typed_ast.runtime_type_tests.get(&key) {
            Some(crate::FieldNarrowingTest::Interface(existing)) => Some(existing.clone()),
            _ => self.interface_narrowing_test(&key),
        } {
            self.typed_ast.runtime_type_tests.insert(
                key.clone(),
                crate::FieldNarrowingTest::Interface(interface.clone()),
            );
            let interface_ref = match key.peel() {
                ty @ Type::InterfaceRef { .. } => Some(ty.clone()),
                Type::Union(members) => members.iter().find_map(|member| match member.peel() {
                    ty @ Type::InterfaceRef { .. } => Some(ty.clone()),
                    _ => None,
                }),
                _ => None,
            };
            let interface_identity = match &interface_ref {
                Some(Type::InterfaceRef { mangled, .. }) => Some(mangled.clone()),
                _ => None,
            };
            if let Some(identity) = interface_identity.as_ref()
                && !walk.active.insert(identity.clone())
            {
                subtree.blocked.insert(identity.clone());
                if let Some(blocked_ref) = interface_ref.as_ref() {
                    self.record_generic_validator_key(blocked_ref)?;
                }
                crate::FieldNarrowingTest::Interface(interface)
            } else {
                let mut inner_subtree = RuntimeTestSubtree::default();
                for index in
                    crate::stored_index_signatures(&interface.index, &interface.more_indexes)
                {
                    inner_subtree.merge(self.record_runtime_type_test_inner(
                        &index.value,
                        RuntimeTestMode::AllowAliasRefs,
                        walk,
                    )?);
                }
                for member in interface.members.values() {
                    inner_subtree.merge(self.record_runtime_type_test_inner(
                        &member.ty,
                        RuntimeTestMode::AllowAliasRefs,
                        walk,
                    )?);
                }
                if let Some(identity) = interface_identity {
                    walk.active.remove(&identity);
                    inner_subtree.close_declaration(identity);
                }
                subtree.merge(inner_subtree);
                crate::FieldNarrowingTest::Interface(interface)
            }
        } else if testable {
            crate::FieldNarrowingTest::Shape(key.clone())
        } else {
            crate::FieldNarrowingTest::Representation
        };
        walk.in_progress.remove(&in_progress_key);
        let keep_existing_shape = matches!(test, crate::FieldNarrowingTest::Representation)
            && matches!(
                self.typed_ast.runtime_type_tests.get(&key),
                Some(crate::FieldNarrowingTest::Shape(_))
            );
        if !keep_existing_shape {
            self.typed_ast.runtime_type_tests.insert(key.clone(), test);
        }
        if subtree
            .open_cycle_depth
            .is_some_and(|depth| depth >= my_depth)
        {
            subtree.open_cycle_depth = None;
        }
        if subtree.open_cycle_depth.is_none() {
            if subtree.blocked.is_empty() {
                self.partial_runtime_type_tests.remove(&key);
                self.complete_runtime_type_tests.insert(key);
            } else if !self.complete_runtime_type_tests.contains(&key) {
                let outcomes = self.partial_runtime_type_tests.entry(key).or_default();
                if outcomes.len() >= MAX_PARTIAL_RUNTIME_TEST_OUTCOMES {
                    outcomes.remove(0);
                }
                outcomes.push(PartialRuntimeTestOutcome {
                    blocked: subtree.blocked.clone(),
                    expanded: subtree.expanded.clone(),
                });
            }
        }
        Ok(subtree)
    }

    pub(super) fn enum_runtime_members(&self, ty: &Type) -> Option<Type> {
        let (Type::NumberEnum { mangled, .. } | Type::StringEnum { mangled, .. }) = ty else {
            return None;
        };
        // A member type `E.A` holds its own value alone.
        if let Some(value) = ty.enum_member_value() {
            return Some(value.literal_type());
        }
        let symbol = self
            .type_registry
            .lookup(mangled)
            .or_else(|| self.types.lookup_by_mangled(mangled))?;
        let members = match &symbol.kind {
            TypeKind::NumberEnum { variants, .. } => variants
                .iter()
                .map(|(_, value)| Type::NumberLiteral(crate::types::LiteralF64(*value)))
                .collect(),
            TypeKind::StringEnum { variants, .. } => variants
                .iter()
                .map(|(_, value)| Type::StringLiteral(value.clone()))
                .collect(),
            _ => return None,
        };
        Some(Type::union(members))
    }

    fn record_runtime_class_fields(
        &mut self,
        ty: &Type,
        walk: &mut RuntimeTestWalk,
        subtree: &mut RuntimeTestSubtree,
    ) -> Result<(), CompilerFailure> {
        let Type::ClassRef { mangled, args, .. } = ty else {
            return Ok(());
        };
        // Diagnosed source cycles have no runtime descriptor; compilation will
        // return their diagnostics. Unexplained dependency cycles remain fatal.
        if self.invalid_class_hierarchies.contains(mangled) {
            return Ok(());
        }
        if !walk.active.insert(mangled.clone()) {
            subtree.blocked.insert(mangled.clone());
            self.typed_ast
                .runtime_class_fields
                .entry(ty.clone())
                .or_insert(Type::Never);
            return Ok(());
        }
        let mut fields = BTreeMap::new();
        let mut guards = Vec::new();
        let mut contexts = Vec::new();
        let mut chain = Vec::new();
        for_each_class_in_chain(
            |name| self.class_by_mangled(name),
            &self.type_limits,
            mangled,
            args,
            |symbol, bindings| chain.push((symbol.clone(), bindings.clone())),
        )
        .ok_or_else(|| {
            self.pending_limit_or(super::inference_failure(
                "incomplete runtime class metadata",
            ))
        })?;
        for (symbol, bindings) in &chain {
            let TypeKind::Class {
                generics,
                fields: declared,
                narrowing_checks,
                accessors,
                ..
            } = &symbol.kind
            else {
                return Err(super::inference_failure(
                    "runtime class metadata is not a class",
                ));
            };
            if !generics.is_empty() {
                contexts.push(crate::typed_ast::InstanceTypeContext {
                    declaration: symbol.mangled_name.clone(),
                    args: generics
                        .iter()
                        .map(|name| {
                            bindings.get(name).cloned().ok_or_else(|| {
                                super::inference_failure("missing runtime class generic binding")
                            })
                        })
                        .collect::<Result<_, _>>()?,
                });
            }
            for (name, check) in narrowing_checks {
                let field = declared
                    .get(name)
                    .ok_or_else(|| super::inference_failure("missing guarded-field signature"))?;
                guards.push(crate::typed_ast::InstantiatedFieldGuard {
                    field: name.clone(),
                    target: substitute_typevars(&field_read_ty(field), bindings, &self.type_limits)
                        .map_err(type_limit_unlocated)?,
                    check: check.clone(),
                });
            }
            for (name, field) in declared {
                // An accessor reads no stored field, and neither a private
                // name nor an internal slot is readable by name.
                if accessors.iter().any(|accessor| accessor.name() == name)
                    || field.private_name
                    || crate::package_declaration::is_internal_slot(
                        symbol.mangled_name.as_str(),
                        name,
                        field,
                    )
                {
                    continue;
                }
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    fields.entry(name.clone())
                {
                    entry.insert(crate::ObjectField {
                        ty: substitute_typevars(&field.ty, bindings, &self.type_limits)
                            .map_err(type_limit_unlocated)?,
                        optional: field.optional,
                        readonly: field.readonly,
                        method: false,
                    });
                }
            }
        }
        self.typed_ast
            .runtime_class_contexts
            .insert(ty.clone(), contexts);
        self.typed_ast
            .runtime_field_guards
            .insert(ty.clone(), guards.clone());
        let mut class_subtree = RuntimeTestSubtree::default();
        for guard in guards {
            class_subtree.merge(self.record_runtime_type_test_inner(
                &guard.target,
                RuntimeTestMode::AllowAliasRefs,
                walk,
            )?);
        }
        let shape = Type::Object {
            index: None,
            more_indexes: Vec::new(),
            fields,
        };
        self.typed_ast
            .runtime_class_fields
            .insert(ty.clone(), shape.clone());
        class_subtree.merge(self.record_runtime_type_test_inner(
            &shape,
            RuntimeTestMode::AllowAliasRefs,
            walk,
        )?);
        walk.active.remove(mangled);
        class_subtree.close_declaration(mangled.clone());
        subtree.merge(class_subtree);
        Ok(())
    }

    fn record_runtime_test_dependencies(
        &mut self,
        ty: &Type,
        walk: &mut RuntimeTestWalk,
        subtree: &mut RuntimeTestSubtree,
    ) -> Result<(), CompilerFailure> {
        let mut record = |dependency: &Type, subtree: &mut RuntimeTestSubtree| {
            let child = self.record_runtime_type_test_inner(
                dependency,
                RuntimeTestMode::AllowAliasRefs,
                walk,
            )?;
            subtree.merge(child);
            Ok::<(), CompilerFailure>(())
        };
        match ty.peel() {
            Type::Array(element) => record(element, subtree)?,
            Type::Tuple(elements) => {
                for element in elements.all_types() {
                    record(element, subtree)?;
                }
            }
            Type::Union(elements) | Type::ClassRef { args: elements, .. } => {
                for element in elements {
                    record(element, subtree)?;
                }
            }
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                for i in crate::stored_index_signatures(index, more_indexes) {
                    record(&i.value, subtree)?;
                }
                for field in fields.values() {
                    record(&field.ty, subtree)?;
                }
            }
            Type::Function { params, ret, .. } => {
                for param in params {
                    record(param, subtree)?;
                }
                record(ret, subtree)?;
            }
            Type::AliasRef { mangled, args, .. } => {
                let mut arg_subtree = RuntimeTestSubtree::default();
                for arg in args {
                    arg_subtree.merge(self.record_runtime_type_test_inner(
                        arg,
                        RuntimeTestMode::AllowAliasRefs,
                        walk,
                    )?);
                }
                if super::utility_types::utility(mangled).is_some() {
                    let mut operand_decls = BTreeSet::new();
                    for arg in args {
                        collect_type_declarations(arg, &mut operand_decls);
                    }
                    if walk.active.is_disjoint(&operand_decls) {
                        walk.active.extend(operand_decls.iter().cloned());
                        let expanded =
                            super::assignable::expand_alias_ref(ty.peel(), self.resolver());
                        let mut utility_subtree = if &expanded == ty.peel() {
                            RuntimeTestSubtree::default()
                        } else {
                            self.record_runtime_type_test_inner(
                                &expanded,
                                RuntimeTestMode::AllowAliasRefs,
                                walk,
                            )?
                        };
                        for decl in operand_decls {
                            walk.active.remove(&decl);
                            utility_subtree.close_declaration(decl);
                        }
                        subtree.merge(arg_subtree);
                        subtree.merge(utility_subtree);
                    } else {
                        arg_subtree
                            .blocked
                            .extend(operand_decls.intersection(&walk.active).cloned());
                        subtree.merge(arg_subtree);
                    }
                } else if walk.active.insert(mangled.clone()) {
                    let expanded = super::assignable::expand_alias_ref(ty.peel(), self.resolver());
                    let mut alias_subtree = if &expanded == ty.peel() {
                        RuntimeTestSubtree::default()
                    } else {
                        self.record_runtime_type_test_inner(
                            &expanded,
                            RuntimeTestMode::AllowAliasRefs,
                            walk,
                        )?
                    };
                    walk.active.remove(mangled);
                    alias_subtree.close_declaration(mangled.clone());
                    subtree.merge(arg_subtree);
                    subtree.merge(alias_subtree);
                } else {
                    arg_subtree.blocked.insert(mangled.clone());
                    self.record_generic_validator_key(ty.peel())?;
                    subtree.merge(arg_subtree);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn record_generic_validator_key(&mut self, blocked_ty: &Type) -> Result<(), CompilerFailure> {
        let generic_key = match blocked_ty.peel() {
            Type::AliasRef {
                package,
                mangled,
                name,
                ..
            } if super::utility_types::utility(mangled).is_none() => {
                let Some(symbol) = self.resolver().lookup(mangled, name) else {
                    return Ok(());
                };
                let TypeKind::Alias { generics, .. } = &symbol.kind else {
                    return Ok(());
                };
                if generics.is_empty() {
                    return Ok(());
                }
                Type::AliasRef {
                    package: package.clone(),
                    mangled: mangled.clone(),
                    name: name.clone(),
                    args: generics.iter().cloned().map(Type::TypeVar).collect(),
                }
            }
            Type::InterfaceRef {
                package,
                mangled,
                name,
                ..
            } => {
                let Some(symbol) = self.resolver().lookup(mangled, name) else {
                    return Ok(());
                };
                let TypeKind::Interface { generics, .. } = &symbol.kind else {
                    return Ok(());
                };
                if generics.is_empty() {
                    return Ok(());
                }
                Type::InterfaceRef {
                    package: package.clone(),
                    mangled: mangled.clone(),
                    name: name.clone(),
                    args: generics.iter().cloned().map(Type::TypeVar).collect(),
                }
            }
            _ => return Ok(()),
        };
        if !self
            .recorded_generic_validator_keys
            .insert(generic_key.clone())
        {
            return Ok(());
        }
        let mut generic_walk = RuntimeTestWalk::default();
        self.record_runtime_type_test_inner(
            &generic_key,
            RuntimeTestMode::AllowAliasRefs,
            &mut generic_walk,
        )?;
        Ok(())
    }

    fn narrowing_check_for(
        &self,
        class: &MangledName,
        field: &str,
    ) -> Option<Box<crate::FieldNarrowingCheck>> {
        self.field_narrowing_checks
            .get(&(class.clone(), field.to_string()))
            .cloned()
            .map(Box::new)
    }

    fn class_name_of(&self, mangled: &MangledName) -> String {
        self.class_by_mangled(mangled)
            .map_or_else(|| mangled.to_string(), |sym| sym.name.clone())
    }

    /// The name of the class `mangled` extends, as its `extends` clause gives it.
    fn parent_name_of(&self, mangled: &MangledName) -> String {
        self.class_parent(mangled)
            .map_or_else(|| mangled.to_string(), |parent| self.class_name_of(&parent))
    }

    /// The class's own type parameters as fresh opaque [`Type::GenericParam`]s,
    /// keyed by name for [`substitute_typevars`]. Same guard
    /// `check_class_implements` uses: comparing at bare `TypeVar`s would make
    /// every parameterized member match everything.
    fn opaque_own_generics(
        &mut self,
        mangled: &MangledName,
    ) -> Result<BTreeMap<String, Type>, CompilerFailure> {
        let Some(sym) = self.class_by_mangled(mangled) else {
            return Ok(BTreeMap::new());
        };
        let TypeKind::Class { generics, .. } = &sym.kind else {
            return Ok(BTreeMap::new());
        };
        let bindings = self.push_body_generics(generics.clone())?;
        self.pop_body_generics();
        Ok(bindings)
    }

    /// The mangled name of a class declared with `name`, if it resolves to a class.
    fn class_mangled(&self, name: &str) -> Option<MangledName> {
        let sym = self.types.lookup(name)?;
        matches!(sym.kind, TypeKind::Class { .. }).then(|| sym.mangled_name.clone())
    }

    /// Resolve a class symbol by its mangled name — current-module classes live
    /// in the type namespace, imported parents in the FQN registry.
    pub(super) fn class_by_mangled(&self, mangled: &MangledName) -> Option<TypeSymbol> {
        if let Some(sym) = self.type_registry.lookup(mangled)
            && matches!(sym.kind, TypeKind::Class { .. })
        {
            return Some(sym.clone());
        }
        self.types
            .iter_names()
            .filter_map(|n| self.types.lookup(n))
            .find(|s| &s.mangled_name == mangled && matches!(s.kind, TypeKind::Class { .. }))
            .cloned()
    }

    /// Walk the `extends` chain from `start` (instantiated at `start_args`),
    /// yielding each class symbol with the type-parameter bindings active AT
    /// that class. Cycle-guarded.
    ///
    /// `visit` returns [`ControlFlow::Continue`] to keep climbing, or
    /// `Break(answer)` to stop — `Break(None)` being "this class settles the
    /// question, with nothing to report" (a hidden member shadowing an
    /// inherited one, say).
    fn walk_class_chain<T>(
        &self,
        start: &MangledName,
        start_args: &[Type],
        visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>) -> ControlFlow<Option<T>>,
    ) -> Option<T> {
        walk_class_chain_with(
            |m| self.class_by_mangled(m),
            &self.type_limits,
            start,
            start_args,
            visit,
        )
    }

    /// [`walk_class_chain`](Self::walk_class_chain) starting at `child`'s
    /// parent — for questions about what a class *inherits*, where the class
    /// itself must not answer (override compatibility, an implicit
    /// constructor's inherited signature).
    fn walk_ancestors<T>(
        &self,
        child: &MangledName,
        visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>) -> ControlFlow<Option<T>>,
    ) -> Option<T> {
        let sym = self.class_by_mangled(child)?;
        self.walk_ancestors_at(child, &identity_bindings(&sym), visit)
    }

    /// [`walk_ancestors`](Self::walk_ancestors) with the child's own type
    /// parameters bound to something other than themselves. Comparing an
    /// inherited member against a redeclaration needs both sides instantiated
    /// at the *same* opaque parameters: left as bare `TypeVar`s, either side
    /// makes [`super::assignable`] answer `true` unconditionally.
    fn walk_ancestors_at<T>(
        &self,
        child: &MangledName,
        own_bindings: &BTreeMap<String, Type>,
        visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>) -> ControlFlow<Option<T>>,
    ) -> Option<T> {
        let sym = self.class_by_mangled(child)?;
        // The child stands at its own parameters, so its extends-args resolve
        // through them before the walk proper begins.
        let (parent, parent_args) = self
            .type_limits
            .ok_or_record(parent_hop(&sym, own_bindings, &self.type_limits))
            .flatten()?;
        self.walk_class_chain(&parent, &parent_args, visit)
    }

    /// True when this class or an ancestor failed to resolve its `extends`
    /// clause. That parent could have declared any member, so a member that
    /// looks missing here is unknowable rather than wrong — callers report
    /// nothing and resolve to [`Type::Error`] instead
    /// (see [`Inferer::unresolved_parents`]).
    pub(super) fn inherits_unresolved_parent(&self, class_mangled: &MangledName) -> bool {
        if self.unresolved_parents.is_empty() {
            return false;
        }
        self.walk_class_chain(class_mangled, &[], |sym, _| {
            if self.unresolved_parents.contains(&sym.mangled_name) {
                ControlFlow::Break(Some(()))
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
    }

    /// [`inherits_unresolved_parent`](Self::inherits_unresolved_parent) for a
    /// receiver type: true only for a class instance with an unknowable
    /// inherited surface.
    pub(super) fn receiver_inherits_unresolved_parent(&self, receiver_ty: &Type) -> bool {
        match receiver_ty.peel() {
            Type::ClassRef { mangled, .. } => self.inherits_unresolved_parent(mangled),
            _ => false,
        }
    }

    /// [`inherits_unresolved_parent`](Self::inherits_unresolved_parent) for the
    /// class whose body is being checked — the question `super(...)` and
    /// `super.method(...)` ask before reporting a missing parent.
    fn current_class_inherits_unresolved_parent(&self) -> bool {
        self.current_class
            .as_ref()
            .is_some_and(|ty| self.receiver_inherits_unresolved_parent(ty))
    }

    /// True inside a class whose parent's constructor is private to another
    /// module (see [`Inferer::hidden_parent_constructors`]).
    fn current_class_hides_parent_constructor(&self) -> bool {
        matches!(
            self.current_class.as_ref().map(Type::peel),
            Some(Type::ClassRef { mangled, .. })
                if self.hidden_parent_constructors.contains(mangled)
        )
    }

    /// A class field visible at the current access site: it exists on the class
    /// or an ancestor, and is either public or declared in the current module
    /// (module-scoped privacy). Returns `None` for a missing or hidden field.
    /// The field type comes back with the declaring class's generics
    /// substituted from `class_args`.
    pub(super) fn class_field_visible(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        field: &str,
    ) -> Option<(FieldSig, MangledName)> {
        self.walk_class_chain(class_mangled, class_args, |sym, bindings| {
            let TypeKind::Class { fields, .. } = &sym.kind else {
                return ControlFlow::Break(None);
            };
            let Some(f) = fields.get(field) else {
                return ControlFlow::Continue(());
            };
            let m = &sym.mangled_name;
            // A private field still shadows an inherited one of the same name:
            // the walk stops here either way.
            if f.visibility != Visibility::Public && !self.local_class_mangles.contains(m) {
                return ControlFlow::Break(None);
            }
            let Some(ty) = self
                .type_limits
                .ok_or_record(super::generic::substitute_typevars(
                    &f.ty,
                    bindings,
                    &self.type_limits,
                ))
            else {
                return ControlFlow::Break(None);
            };
            ControlFlow::Break(Some((FieldSig { ty, ..f.clone() }, m.clone())))
        })
    }

    /// Type of reading field `name` off a class receiver: the visible field's
    /// type, widened to `T | null` when optional. Reports the write-only case
    /// (setter, no getter) — a property with no readable value. Shared by
    /// `obj.f` and `obj?.f` so the two never disagree about what a class field
    /// reads as. `None` means no such visible field.
    pub(super) fn class_field_read_ty(
        &mut self,
        class_mangled: &MangledName,
        class_args: &[Type],
        name: &crate::Ident,
    ) -> Option<Type> {
        let (field, _decl) = self.class_field_visible(class_mangled, class_args, &name.name)?;
        // The getter wins over the synthesized field entry: a class declaring
        // only `set name` records the *setter's* parameter type there, while the
        // read runs an inherited getter whose return type is what comes back.
        if let Some(read) = self.class_getter(class_mangled, class_args, &name.name) {
            return Some(read);
        }
        if self
            .class_setter(class_mangled, class_args, &name.name)
            .is_some()
        {
            self.error_with_help(
                name.span,
                format!("property `{}` is write-only (no getter)", name.name),
                vec![format!("add a `get {}()` accessor to read it", name.name)],
            );
        }
        Some(field_read_ty(&field))
    }

    /// Reports reading a static member off an *instance* receiver, if a static
    /// of that name exists on the class or an ancestor. Shared by `obj.f` and
    /// `obj?.f` so both name the same fix instead of one falling back to a
    /// bare "no such field".
    pub(super) fn report_static_on_instance(
        &mut self,
        receiver_ty: &Type,
        class_mangled: &MangledName,
        name: &crate::Ident,
    ) -> bool {
        if self
            .class_static_in_chain(class_mangled, &name.name)
            .is_none()
        {
            return false;
        }
        let class_display = receiver_ty.peel().clone();
        // The help must be code that parses: a static is reached through the bare
        // class name, so `Box<number>.kind` — what the receiver's `Display` gives —
        // would hand the reader a parse error as its fix.
        let class_name = match receiver_ty.peel() {
            Type::ClassRef { name, .. } => name.clone(),
            other => other.to_string(),
        };
        self.error_with_help(
            name.span,
            ts::did_you_mean_static_member(
                &name.name,
                &class_display,
                format!("{class_name}.{}", name.name),
            ),
            vec![format!("write `{class_name}.{}`", name.name)],
        );
        true
    }

    /// A `readonly` data field is writable only through `this` in the
    /// constructor of the class that declares it.
    pub(super) fn readonly_write_allowed(
        &self,
        receiver: crate::ExprId,
        decl_mangled: &MangledName,
    ) -> Result<bool, CompilerFailure> {
        let current_class_mangled = match &self.current_class {
            Some(Type::ClassRef { mangled, .. }) => Some(mangled.clone()),
            _ => None,
        };
        Ok(self.in_constructor
            && matches!(
                self.ast
                    .try_expr(receiver)
                    .map_err(super::arena_failure)?
                    .kind,
                crate::ExprKind::This
            )
            && current_class_mangled.as_ref() == Some(decl_mangled))
    }

    /// The read and write types of class field or accessor `name`, for the
    /// read-modify-write forms (`x.f += v`, `x.f++`) which need both. Reports
    /// and returns `None` when the target is missing, one-sided (getter-only /
    /// setter-only), or optional. A `readonly` violation is reported but still
    /// yields the field's types, so the RHS keeps typechecking.
    pub(super) fn class_read_write_target(
        &mut self,
        mangled: &MangledName,
        class_args: &[Type],
        receiver: crate::ExprId,
        receiver_ty: &Type,
        name: &Ident,
        op: super::diagnostics::RwOp,
    ) -> Result<Option<FieldRw>, CompilerFailure> {
        let Some((field, decl_mangled)) = self.class_field_visible(mangled, class_args, &name.name)
        else {
            if !self.try_report_method_assignment(name.span, receiver_ty, &name.name) {
                let help = self.interface_member_miss_help(receiver_ty, &name.name);
                self.error_with_help(
                    name.span,
                    self.property_does_not_exist(receiver_ty, &name.name),
                    help,
                );
            }
            return Ok(None);
        };
        // An accessor is readable iff it has a getter and writable iff it has a
        // setter; `(None, None)` is a data field, where the `readonly` ctor-only
        // rule applies instead.
        match (
            self.class_getter(mangled, class_args, &name.name),
            self.class_setter(mangled, class_args, &name.name),
        ) {
            (Some(read), Some(write)) => return Ok(Some(FieldRw { read, write })),
            (None, Some(_)) => {
                self.error_with_help(
                    name.span,
                    format!(
                        "property `{}` on `{receiver_ty}` is write-only (no getter)",
                        name.name
                    ),
                    vec![format!("add a `get {}()` accessor to read it", name.name)],
                );
                return Ok(None);
            }
            (Some(_), None) => {
                self.error_with_help(
                    name.span,
                    ts::read_only_property(&name.name),
                    vec![
                        format!(
                            "cannot assign to read-only accessor `{}` on `{receiver_ty}`",
                            name.name,
                        ),
                        format!("add a `set {}(v: T)` accessor to write it", name.name),
                    ],
                );
                return Ok(None);
            }
            (None, None) => {}
        }
        if field.readonly && !self.readonly_write_allowed(receiver, &decl_mangled)? {
            self.error_with_help(
                name.span,
                ts::read_only_property(&name.name),
                vec![
                    format!(
                        "cannot assign to readonly field `{}` on `{receiver_ty}`",
                        name.name,
                    ),
                    "a `readonly` field is writable only in the constructor of its declaring class"
                        .to_string(),
                ],
            );
        }
        // Reported here rather than left to the operator check, which would
        // blame `+=` without naming the null.
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        if self.try_report_nullable_rw_target(
            recv_span,
            receiver_ty,
            name,
            &field.ty,
            field.optional,
            op,
        ) {
            return Ok(None);
        }
        Ok(Some(FieldRw::uniform(field.ty.clone())))
    }

    /// The read (getter return) type of accessor property `prop`, searching up the
    /// `extends` chain. `None` if `prop` has no getter — a plain data field or a
    /// write-only accessor.
    pub(super) fn class_getter(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        prop: &str,
    ) -> Option<Type> {
        self.find_accessor(class_mangled, class_args, prop, |a| match a {
            AccessorSig::Getter { ret_ty, .. } => Some(ret_ty.clone()),
            AccessorSig::Setter { .. } => None,
        })
    }

    /// The write (setter parameter) type of accessor property `prop`, searching up
    /// the `extends` chain. `None` if `prop` has no setter — a plain data field or a
    /// read-only accessor.
    pub(super) fn class_setter(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        prop: &str,
    ) -> Option<Type> {
        self.find_accessor(class_mangled, class_args, prop, |a| match a {
            AccessorSig::Setter { param, .. } => Some(param.ty.clone()),
            AccessorSig::Getter { .. } => None,
        })
    }

    /// The nearest class up the `extends` chain that declares `prop`, as a
    /// field or an accessor half.
    pub(super) fn property_owner(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        prop: &str,
    ) -> Option<MangledName> {
        self.walk_class_chain(class_mangled, class_args, |sym, _| {
            let TypeKind::Class {
                fields, accessors, ..
            } = &sym.kind
            else {
                return ControlFlow::Break(None);
            };
            if fields.contains_key(prop) || accessors.iter().any(|a| a.name() == prop) {
                return ControlFlow::Break(Some(sym.mangled_name.clone()));
            }
            ControlFlow::Continue(())
        })
    }

    /// Walk the `extends` chain to the nearest class declaring `prop` and
    /// `extract` the requested accessor half, substituted at that class's
    /// bindings.
    ///
    /// As in JavaScript, declaring one accessor half (`get` or `set`) on a
    /// class replaces the whole prototype descriptor for `prop`: the other half
    /// is absent rather than inherited from an ancestor. A plain data field of
    /// the same name also stops the search.
    fn find_accessor(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        prop: &str,
        extract: impl Fn(&AccessorSig) -> Option<Type>,
    ) -> Option<Type> {
        self.walk_class_chain(class_mangled, class_args, |sym, bindings| {
            let TypeKind::Class {
                fields, accessors, ..
            } = &sym.kind
            else {
                return ControlFlow::Break(None);
            };
            if let Some(ty) = accessors
                .iter()
                .filter(|a| a.name() == prop)
                .find_map(&extract)
            {
                return ControlFlow::Break(self.type_limits.ok_or_record(
                    super::generic::substitute_typevars(&ty, bindings, &self.type_limits),
                ));
            }
            // Any own declaration of `prop` — either a data field or the other
            // half of an accessor — owns the whole property on this class.
            if fields.contains_key(prop) || accessors.iter().any(|a| a.name() == prop) {
                return ControlFlow::Break(None);
            }
            ControlFlow::Continue(())
        })
    }

    /// A class method resolved up the inheritance chain: its declared signature
    /// (unsubstituted — callers deciding boxing must see the raw `TypeVar`s),
    /// the type-parameter bindings active at the declaring class, the mangled
    /// name of that class, and the method's visibility.
    pub(super) fn class_method_in_chain(
        &self,
        class_mangled: &MangledName,
        class_args: &[Type],
        method: &str,
    ) -> Option<ResolvedMethod> {
        self.walk_class_chain(class_mangled, class_args, |sym, bindings| {
            let TypeKind::Class {
                methods,
                method_visibility,
                ..
            } = &sym.kind
            else {
                return ControlFlow::Break(None);
            };
            let Some(sig) = methods.get(method) else {
                return ControlFlow::Continue(());
            };
            ControlFlow::Break(Some(ResolvedMethod {
                sig: sig.clone(),
                bindings: bindings.clone(),
                declared_by: sym.mangled_name.clone(),
                visibility: method_visibility
                    .get(method)
                    .copied()
                    .unwrap_or(Visibility::Public),
            }))
        })
    }

    /// Compiled instances carry callable method payloads; native instances
    /// expose only their host/vtable methods. Imported compiler metadata records
    /// the same distinction used when reconstructing their runtime layouts.
    pub(super) fn class_method_has_mutable_payload(&self, receiver: &Type, method: &str) -> bool {
        let Type::ClassRef {
            mangled,
            package,
            args,
            ..
        } = receiver.peel()
        else {
            return false;
        };
        let compiled = package.as_str() == self.package_name
            || self
                .packages_by_name
                .get(package.as_str())
                .or_else(|| self.type_only_packages.get(package.as_str()))
                .is_some_and(|package| package.runtime_types.contains_key(mangled.as_str()));
        compiled
            && self
                .class_method_in_chain(mangled, args, method)
                .is_some_and(|resolved| resolved.sig.generics.is_empty())
    }

    /// A static member resolved up the inheritance chain (TS hands statics down
    /// to subclasses): the resolution plus the mangled name of the *defining*
    /// class — the dispatch key is minted from the definer, so `B.f()` calls
    /// `A#static#f`.
    pub(super) fn class_static_in_chain(
        &self,
        class_mangled: &MangledName,
        member: &str,
    ) -> Option<(StaticResolution, MangledName)> {
        let mut cur = Some(class_mangled.clone());
        let mut seen: Vec<MangledName> = Vec::new();
        while let Some(m) = cur {
            if seen.contains(&m) {
                break;
            }
            seen.push(m.clone());
            let TypeKind::Class {
                statics,
                static_visibility,
                static_fields,
                extends,
                ..
            } = self.class_by_mangled(&m)?.kind
            else {
                break;
            };
            if let Some(sig) = statics.get(member) {
                let vis = static_visibility
                    .get(member)
                    .copied()
                    .unwrap_or(Visibility::Public);
                return Some((StaticResolution::Method(sig.clone(), vis), m));
            }
            if let Some(field) = static_fields.get(member) {
                return Some((StaticResolution::Field(field.clone()), m));
            }
            cur = extends.map(|e| e.parent);
        }
        None
    }

    /// Whether the chain declares an *instance* member (field, method, or
    /// accessor-backed property) of this name — used to steer the
    /// instance-member-on-class-object diagnostic.
    pub(super) fn class_instance_member_in_chain(
        &self,
        class_mangled: &MangledName,
        member: &str,
    ) -> bool {
        let mut cur = Some(class_mangled.clone());
        let mut seen: Vec<MangledName> = Vec::new();
        while let Some(m) = cur {
            if seen.contains(&m) {
                break;
            }
            seen.push(m.clone());
            let Some(sym) = self.class_by_mangled(&m) else {
                break;
            };
            let TypeKind::Class {
                fields,
                methods,
                extends,
                ..
            } = sym.kind
            else {
                break;
            };
            if fields.contains_key(member) || methods.contains_key(member) {
                return true;
            }
            cur = extends.map(|e| e.parent);
        }
        false
    }

    /// All static member names visible on the class (own + inherited), for
    /// did-you-mean and the bare-class-name help.
    pub(super) fn class_static_names(&self, class_mangled: &MangledName) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut cur = Some(class_mangled.clone());
        let mut seen: Vec<MangledName> = Vec::new();
        while let Some(m) = cur {
            if seen.contains(&m) {
                break;
            }
            seen.push(m.clone());
            let Some(sym) = self.class_by_mangled(&m) else {
                break;
            };
            let TypeKind::Class {
                statics,
                static_fields,
                extends,
                ..
            } = sym.kind
            else {
                break;
            };
            names.extend(statics.keys().cloned());
            names.extend(static_fields.keys().cloned());
            cur = extends.map(|e| e.parent);
        }
        names.sort();
        names.dedup();
        names
    }

    /// Typecheck `super(...)`: delegate to the parent constructor. Valid only in
    /// a constructor body of a class with a parent.
    pub(super) fn infer_super_call(
        &mut self,
        args: Vec<crate::ExprId>,
        span: Span,
    ) -> Result<(crate::TypedExprKind, Type), CompilerFailure> {
        // Taken before the arguments are inferred, so a `super(...)` among
        // them isn't mistaken for the statement.
        let is_statement = std::mem::take(&mut self.super_call_is_statement);
        self.check_super_call_position(span, is_statement);

        let parent = self.current_super.clone();
        // The parent's ctor params, substituted at the extends clause's type
        // args (`class Tagged<T> extends Box<T>` checks `super(v)` against
        // `Box`'s ctor with its generics bound to the clause's args).
        let ctor_params = match parent
            .as_ref()
            .and_then(|e| self.class_by_mangled(&e.parent).map(|sym| (e, sym)))
        {
            Some((e, sym)) => match sym.kind {
                TypeKind::Class {
                    constructor,
                    generics,
                    ..
                } => {
                    if generics.len() != e.args.len() {
                        return Err(super::inference_failure(
                            "parent class generic argument mismatch",
                        ));
                    }
                    let bindings: BTreeMap<String, Type> = generics
                        .iter()
                        .cloned()
                        .zip(e.args.iter().cloned())
                        .collect();
                    Some(
                        constructor
                            .iter()
                            .map(|p| {
                                // Extends args may name the child's own type
                                // params — map those to the body's live GPs.
                                let ty = super::generic::substitute_typevars(
                                    &p.ty,
                                    &bindings,
                                    &self.type_limits,
                                )
                                .and_then(|ty| self.apply_body_instantiations(&ty))
                                .map_err(type_limit_at(span))?;
                                Ok(Param { ty, ..p.clone() })
                            })
                            .collect::<Result<Vec<_>, CompilerFailure>>()?,
                    )
                }
                _ => None,
            },
            None => None,
        };
        let ctor_params = ctor_params.filter(|_| !self.current_class_hides_parent_constructor());
        let (Some(params), Some(parent)) = (ctor_params, parent) else {
            if self.in_constructor
                && !self.current_class_inherits_unresolved_parent()
                && !self.current_class_hides_parent_constructor()
            {
                self.error_with_help(
                    span,
                    ts::super_outside_derived_class(),
                    vec![
                        "`super(...)` requires a parent class".to_string(),
                        "only a class with an `extends` clause can call `super(...)`".to_string(),
                    ],
                );
            }
            let outer = std::mem::replace(&mut self.in_super_arguments, true);
            for arg in &args {
                let _ = self.infer_expr(*arg, None)?;
            }
            self.in_super_arguments = outer;
            return Ok((crate::TypedExprKind::Null, Type::Void));
        };
        let parent_ty = self.super_receiver_type(&parent)?;
        let outer = std::mem::replace(&mut self.in_super_arguments, true);
        let typed_args = self.bind_param_call_args(
            &params,
            &Type::Void,
            super::expr::CallLift::Constructor {
                class_ty: &parent_ty,
            },
            &args,
            span,
        )?;
        self.in_super_arguments = outer;
        Ok((
            crate::TypedExprKind::SuperCtorCall {
                parent: parent.parent,
                args: typed_args,
            },
            Type::Void,
        ))
    }

    /// Report a `super(...)` outside a subclass constructor's own body, or
    /// not a statement of its own. Record any call in that body for the
    /// once-only and read-before-`super` checks.
    fn check_super_call_position(&mut self, span: Span, is_statement: bool) {
        if !self.in_constructor {
            self.error_with_help(
                span,
                ts::super_call_outside_constructor(),
                vec![
                    "`super(...)` is only valid inside a constructor".to_string(),
                    "call the parent constructor from this class's `constructor`".to_string(),
                ],
            );
            return;
        }
        // A class with no `extends` clause is told so by `infer_super_call`
        // instead. One whose parent failed to resolve is still checked.
        if self.current_super.is_none() && !self.current_class_inherits_unresolved_parent() {
            return;
        }
        if self.in_nested_function {
            // Not the constructor's own call: it can run late or never, so it
            // neither counts toward `super_seen` nor ends the window before it.
            self.error_with_help(
                span,
                ts::super_call_outside_constructor(),
                vec![
                    "`super(...)` can't be called from a function nested in a constructor"
                        .to_string(),
                    "call the parent constructor directly in the `constructor` body".to_string(),
                ],
            );
            return;
        }
        // Still recorded below: the call is made, so the end-of-body check
        // mustn't also report it missing.
        if !is_statement {
            self.error_with_help(
                span,
                "`super(...)` must be a statement of its own".to_string(),
                vec!["write `super(...);` on its own line, so it runs on every path".to_string()],
            );
        }
        self.note_constructor_super_call(span);
    }

    /// A read of `this`, or of a `super` member, in a subclass constructor.
    /// Until `super(...)` returns the instance isn't built: a read in the
    /// call's own arguments, or in a `catch` or `finally` around it, is
    /// reported here, and one before the call is flagged for the call to
    /// report. A read inside an arrow or nested function counts too, since
    /// nothing stops the parent's constructor, or the handler, calling it
    /// early. A function expression is skipped: it clears `current_class`
    /// because its `this` is its own, and `super` in it is a parse error.
    pub(super) fn note_read_before_super(&mut self, span: Span, reads_super_member: bool) {
        if !self.in_constructor || self.current_super.is_none() || self.current_class.is_none() {
            return;
        }
        let reported = if self.in_super_arguments {
            Some((
                "the arguments of `super(...)` can't read `this` or a `super` member",
                "compute the argument from the constructor's parameters",
            ))
        } else if self.in_super_handler {
            Some((
                "a `catch` or `finally` around `super(...)` can't read `this` or a `super` \
                 member",
                "it also runs when `super(...)` throws, before the instance is built",
            ))
        } else {
            None
        };
        if let Some((fact, repair)) = reported {
            // tsc accepts the read in a nested function, which runs later as
            // far as it knows.
            let sentence = (!self.in_nested_function).then(|| {
                if reads_super_member {
                    ts::super_property_before_super()
                } else {
                    ts::this_before_super()
                }
            });
            self.error_with_fact(span, sentence, fact.to_string(), vec![repair.to_string()]);
            return;
        }
        if !self.super_seen {
            let read = if self.in_nested_function {
                EarlyRead::InNestedFunction
            } else {
                EarlyRead::Direct
            };
            self.read_before_super = self.read_before_super.max(Some(read));
        }
    }

    /// TS2729: a field initializer reading `this.x` before `x` is set. Field
    /// initializers run in declaration order, before the constructor assigns
    /// its parameter properties; a closure reading it later is fine.
    pub(super) fn note_uninitialized_member_read(
        &mut self,
        receiver: crate::ExprId,
        name: &crate::Ident,
        span: Span,
    ) -> Result<(), CompilerFailure> {
        if self.in_nested_function
            || !self
                .uninitialized_members
                .as_ref()
                .is_some_and(|members| members.contains(&name.name))
        {
            return Ok(());
        }
        let mut receiver = receiver;
        while let crate::ExprKind::Paren(inner) = &self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .kind
        {
            receiver = *inner;
        }
        if !matches!(
            self.ast
                .try_expr(receiver)
                .map_err(super::arena_failure)?
                .kind,
            crate::ExprKind::This
        ) {
            return Ok(());
        }
        self.error_with_help(
            span,
            ts::property_used_before_initialization(&name.name),
            vec![
                format!(
                    "field initializers run in declaration order, before the constructor \
                     assigns parameter properties, so `this.{}` is still `undefined` here",
                    name.name
                ),
                "read it in the constructor instead, or declare the field it depends on first"
                    .to_string(),
            ],
        );
        Ok(())
    }

    /// Whether `expr` is a `super(...)` call, parenthesized or not, as opposed
    /// to one inside it.
    pub(super) fn is_super_call(&self, expr: crate::ExprId) -> Result<bool, CompilerFailure> {
        match &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind {
            crate::ExprKind::Paren(inner) => self.is_super_call(*inner),
            crate::ExprKind::Call { callee, .. } => Ok(matches!(
                self.ast
                    .try_expr(*callee)
                    .map_err(super::arena_failure)?
                    .kind,
                crate::ExprKind::Super { .. }
            )),
            _ => Ok(false),
        }
    }

    /// A subclass constructor may call `super(...)` exactly once, before any
    /// read of `this` or a `super` member. Record that we've seen it for the end-of-body check.
    fn note_constructor_super_call(&mut self, span: Span) {
        if self.super_seen {
            self.error(span, "`super(...)` may only be called once".to_string());
        }
        if let Some(read) = self.read_before_super {
            let fact = "`super(...)` must be called before accessing `this` or a `super` member"
                .to_string();
            let repair = "move the `super(...)` call to the top of the constructor".to_string();
            let sentence = matches!(read, EarlyRead::Direct).then(ts::this_before_super);
            self.error_with_fact(span, sentence, fact, vec![repair]);
        }
        self.super_seen = true;
    }

    /// Typecheck `super.method(...)`: resolve the method on the parent chain and
    /// emit a direct call of the declaring class's body. Valid only inside a
    /// subclass body.
    pub(super) fn infer_super_method_call(
        &mut self,
        name: crate::Ident,
        args: Vec<crate::ExprId>,
        span: Span,
    ) -> Result<(crate::TypedExprKind, Type), CompilerFailure> {
        self.note_read_before_super(span, true);
        let Some(parent) = self.current_super.clone() else {
            let in_derived_static = self.current_static.as_ref().is_some_and(|(class, _)| {
                self.lookup_named_type(class)
                    .is_some_and(|sym| self.class_parent(&sym.mangled_name).is_some())
            });
            if in_derived_static {
                self.error_with_help(
                    span,
                    "`super.method(...)` is not supported in a static member".to_string(),
                    vec![format!("name the parent class: `Parent.{}(…)`", name.name)],
                );
            } else if !self.current_class_inherits_unresolved_parent() {
                self.error_with_help(
                    span,
                    ts::super_outside_derived_class(),
                    vec![
                        "`super.method(...)` is only valid inside a subclass".to_string(),
                        "only a class with an `extends` clause can call `super.method(...)`"
                            .to_string(),
                    ],
                );
            }
            for arg in &args {
                let _ = self.infer_expr(*arg, None)?;
            }
            return Ok((crate::TypedExprKind::Null, Type::Error));
        };
        let Some(resolved) = self.class_method_in_chain(&parent.parent, &parent.args, &name.name)
        else {
            if !self.inherits_unresolved_parent(&parent.parent) {
                let parent_ty = Type::class_ref(
                    crate::Package(self.package_name.to_string()),
                    self.class_name_of(&parent.parent),
                    parent.parent.clone(),
                    parent.args.clone(),
                );
                self.error_with_help(
                    span,
                    self.property_does_not_exist(&parent_ty, &name.name),
                    vec![format!("no method `{}` on the parent class", name.name)],
                );
            }
            for arg in &args {
                let _ = self.infer_expr(*arg, None)?;
            }
            return Ok((crate::TypedExprKind::Null, Type::Error));
        };
        let ResolvedMethod {
            sig,
            bindings,
            declared_by: owner,
            ..
        } = resolved;
        if sig.optional {
            self.error_with_help(
                name.span,
                ts::invokes_possibly_undefined(),
                vec![
                    format!("method `{}` may be undefined", name.name),
                    "check the optional method before invoking it".into(),
                ],
            );
        }
        if !sig.generics.is_empty() {
            self.error(
                span,
                format!(
                    "`super.{}(...)` on a generic method is not supported yet",
                    name.name
                ),
            );
        }
        let sig = substitute_method_sig(&sig, &bindings, &self.type_limits)
            .map_err(type_limit_at(span))?;
        let sig = MethodSig {
            params: sig
                .params
                .iter()
                .map(|p| {
                    Ok(Param {
                        ty: self.apply_body_instantiations(&p.ty)?,
                        ..p.clone()
                    })
                })
                .collect::<Result<_, TypeTooLarge>>()
                .map_err(type_limit_at(span))?,
            ret: self
                .apply_body_instantiations(&sig.ret)
                .map_err(type_limit_at(span))?,
            ..sig
        };
        let parent_ty = self.super_receiver_type(&parent)?;
        let typed_args = self.bind_param_call_args(
            &sig.params,
            &sig.ret,
            super::expr::CallLift::Method {
                receiver_ty: &parent_ty,
                member: crate::MemberKey::Named(&name.name),
                sig: &sig,
            },
            &args,
            span,
        )?;
        Ok((
            crate::TypedExprKind::SuperMethodCall {
                owner,
                name,
                args: typed_args,
                type_args: Vec::new(),
            },
            sig.ret,
        ))
    }

    fn super_receiver_type(&self, parent: &crate::ClassExtends) -> Result<Type, CompilerFailure> {
        let sym = self
            .class_by_mangled(&parent.parent)
            .ok_or_else(|| super::inference_failure("missing resolved parent class"))?;
        Ok(Type::class_ref(
            self.type_package(&sym.name),
            sym.name.clone(),
            parent.parent.clone(),
            parent
                .args
                .iter()
                .map(|ty| self.apply_body_instantiations(ty))
                .collect::<Result<_, _>>()
                .map_err(type_limit_unlocated)?,
        ))
    }

    fn class_parent(&self, mangled: &MangledName) -> Option<MangledName> {
        match self.class_by_mangled(mangled)?.kind {
            TypeKind::Class { extends, .. } => extends.map(|e| e.parent),
            _ => None,
        }
    }

    fn class_method_visibility(&self, mangled: &MangledName, method: &str) -> Option<Visibility> {
        match self.class_by_mangled(mangled)?.kind {
            TypeKind::Class {
                method_visibility, ..
            } => method_visibility.get(method).copied(),
            _ => None,
        }
    }

    fn class_method_sig(&self, mangled: &MangledName, method: &str) -> Option<MethodSig> {
        match self.class_by_mangled(mangled)?.kind {
            TypeKind::Class { methods, .. } => methods.get(method).cloned(),
            _ => None,
        }
    }

    /// The signature of `method` in each ancestor that declares it, nearest
    /// first, with the ancestor's name. Walks the `extends` chain
    /// (cycle-guarded) and substitutes the bindings the child's extends clause
    /// instantiates — so an override check compares against the inherited sig
    /// as the child actually sees it.
    fn ancestor_method_sigs(
        &self,
        child: &MangledName,
        method: &str,
        own_bindings: &BTreeMap<String, Type>,
    ) -> Vec<(String, MethodSig)> {
        let mut inherited = Vec::new();
        self.walk_ancestors_at(child, own_bindings, |sym, bindings| {
            if let TypeKind::Class { methods, .. } = &sym.kind
                && let Some(sig) = methods.get(method)
                && let Some(sig) = self.type_limits.ok_or_record(substitute_method_sig(
                    sig,
                    bindings,
                    &self.type_limits,
                ))
            {
                inherited.push((self.class_name_of(&sym.mangled_name), sig));
            }
            ControlFlow::<Option<()>>::Continue(())
        });
        inherited
    }

    /// The class's *own* [`data_field`], ignoring anything inherited. Statics
    /// live in a separate map and never resolve here.
    fn class_own_field_sig(&self, mangled: &MangledName, field: &str) -> Option<FieldSig> {
        data_field(&self.class_by_mangled(mangled)?, field).cloned()
    }

    /// The *widest* ancestor declaring `field` — the farthest one up the chain.
    /// Declarations narrow monotonically downward, so this is the type through
    /// which the largest set of values can be written into the shared slot, and
    /// therefore the one a read guard has to defend against.
    /// [`ancestor_field_decl`](Self::ancestor_field_decl) answers the
    /// redeclaration *rules*, which are about the adjacent pair.
    fn widest_ancestor_field_decl(
        &self,
        child: &MangledName,
        field: &str,
        own_bindings: &BTreeMap<String, Type>,
    ) -> Option<(FieldSig, MangledName)> {
        let mut widest = None;
        self.walk_ancestors_at::<()>(child, own_bindings, |sym, bindings| {
            if let Some(sig) = data_field(sym, field) {
                let Some(ty) = self.type_limits.ok_or_record(substitute_typevars(
                    &sig.ty,
                    bindings,
                    &self.type_limits,
                )) else {
                    widest = None;
                    return ControlFlow::Break(None);
                };
                widest = Some((FieldSig { ty, ..sig.clone() }, sym.mangled_name.clone()));
            }
            ControlFlow::Continue(())
        });
        widest
    }

    /// Nearest ancestor declaring `field` as a data field, with the class that
    /// declares it, substituted at the bindings the child's `extends` clause
    /// instantiates. The counterpart of
    /// [`ancestor_method_sig`](Self::ancestor_method_sig) for data fields.
    fn ancestor_field_decl(
        &self,
        child: &MangledName,
        field: &str,
        own_bindings: &BTreeMap<String, Type>,
    ) -> Option<(FieldSig, MangledName)> {
        self.walk_ancestors_at(child, own_bindings, |sym, bindings| {
            match data_field(sym, field) {
                Some(sig) => {
                    let ty = self.type_limits.ok_or_record(substitute_typevars(
                        &sig.ty,
                        bindings,
                        &self.type_limits,
                    ));
                    ControlFlow::Break(
                        ty.map(|ty| (FieldSig { ty, ..sig.clone() }, sym.mangled_name.clone())),
                    )
                }
                None => ControlFlow::Continue(()),
            }
        })
    }

    fn declaration_was_rejected(&self, span: Span) -> bool {
        self.diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == crate::Severity::Error && diagnostic.span == span
        })
    }

    /// Typecheck every class's field initializers, method bodies, and
    /// constructor body, then mirror the result into the typed AST. Runs after
    /// `infer_functions` so bodies can construct sibling classes and call
    /// top-level functions.
    pub(super) fn infer_classes(&mut self) -> Result<(), CompilerFailure> {
        let top_level: Vec<_> = self.ast.top_level.clone();
        for stmt_id in top_level {
            let stmt = self
                .ast
                .try_stmt(stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            let StmtKind::ClassDecl {
                name,
                extends: _,
                implements: _,
                members,
                doc,
                ..
            } = stmt.kind
            else {
                continue;
            };
            if self.rejected_class_names.contains(&name.name) {
                continue;
            }
            let Some(sym) = self.types.lookup(&name.name) else {
                if self.declaration_was_rejected(name.span) {
                    continue;
                }
                return Err(
                    super::inference_failure("missing class signature").with_span(name.span)
                );
            };
            let TypeKind::Class {
                generics: class_generics,
                fields: field_sigs,
                methods: method_sigs,
                method_visibility,
                statics: static_sigs,
                static_visibility,
                static_fields,
                constructor: ctor_params,
                extends: parent,
                implements,
                ..
            } = sym.kind.clone()
            else {
                if self.declaration_was_rejected(name.span) {
                    continue;
                }
                return Err(
                    super::inference_failure("class signature has the wrong symbol kind")
                        .with_span(name.span),
                );
            };
            let mangled = sym.mangled_name.clone();

            // Static bodies run without an instance: checked before `current_class`
            // is set so `this`/`super` get the static-specific rejections — and
            // before the class generics enter body scope (a static can't
            // reference them).
            self.check_static_methods(&members, &static_sigs, &mangled, &name.name)?;

            // Class-level generics live for the whole set of instance bodies:
            // `this` is the class instantiated at its own params
            // (`Box<GP(T)>`), so `this.value: T` reads as the body's `T` and
            // `T` / `Box<T>` annotations inside bodies resolve. Member
            // signature types entering body scopes go through `class_inst`
            // (TypeVar → GenericParam); typed-AST decl types keep the raw
            // signature TypeVar forms codegen expects.
            let class_inst = if class_generics.is_empty() {
                BTreeMap::new()
            } else {
                self.push_body_generics(class_generics.clone())?
            };
            let class_ty = Type::class_ref(
                crate::Package(self.package_name.to_string()),
                name.name.clone(),
                mangled.clone(),
                class_generics
                    .iter()
                    .map(|g| {
                        class_inst.get(g).cloned().ok_or_else(|| {
                            super::inference_failure("missing class body generic binding")
                        })
                    })
                    .collect::<Result<_, _>>()?,
            );

            let prev_class = self.current_class.replace(class_ty.clone());
            let prev_super = std::mem::replace(&mut self.current_super, parent.clone());
            let exprs_before = self.typed_ast.exprs_len();
            let stmts_before = self.typed_ast.stmts_len();

            let typed_fields =
                self.check_class_fields(&members, &mangled, &field_sigs, &class_inst)?;
            let typed_ctor = self.check_constructor(&members, &ctor_params, &class_inst)?;
            let typed_methods =
                self.check_class_methods(&members, &method_sigs, &method_visibility, &class_inst)?;
            let accessors = self.check_class_accessors(&members, &field_sigs)?;

            self.current_class = prev_class;
            self.current_super = prev_super;
            if !class_generics.is_empty() {
                self.pop_body_generics();
                // Erase the class-level GPs from every body typed here —
                // ctor, field initializers, and accessors don't have their own
                // erasure loops (methods do; a second pass over their ranges
                // is a no-op).
                for id in self
                    .typed_ast
                    .expr_ids()
                    .map_err(crate::typechecker::arena_failure)?
                    .skip(exprs_before)
                {
                    erase_generic_params_in_expr(
                        self.typed_ast
                            .try_expr_mut(id)
                            .map_err(crate::typechecker::arena_failure)?,
                    );
                }
                for id in self
                    .typed_ast
                    .stmt_ids()
                    .map_err(crate::typechecker::arena_failure)?
                    .skip(stmts_before)
                {
                    erase_generic_params_in_stmt(
                        self.typed_ast
                            .try_stmt_mut(id)
                            .map_err(crate::typechecker::arena_failure)?,
                    );
                }
            }

            let decl = TypedClassDecl {
                name: name.clone(),
                generics: class_generics.clone(),
                fields: typed_fields,
                static_methods: static_sigs
                    .keys()
                    .map(|name| {
                        (
                            name.clone(),
                            static_visibility
                                .get(name)
                                .copied()
                                .unwrap_or(Visibility::Public),
                        )
                    })
                    .collect(),
                static_fields,
                inherited_ctor_params: if typed_ctor.is_some() {
                    Vec::new()
                } else {
                    ctor_params
                        .iter()
                        .map(|p| TypedParam {
                            name: crate::Ident {
                                name: p.name.clone(),
                                span: name.span,
                            },
                            ty: p.ty.clone(),
                            boxed: false,
                            rest: p.rest,
                            optional: p.optional,
                            default: p.default.clone(),
                        })
                        .collect()
                },
                constructor: typed_ctor,
                methods: typed_methods,
                accessors,
                extends: parent,
                implements,
                mangled_name: mangled,
                doc,
            };
            self.add_typed_type_decl(
                crate::TypedTypeDecl::Class(decl),
                sym_for_export(self, &name)?,
            )?;
            self.type_size_checkpoint(Some(name.span))?;
        }

        Ok(())
    }

    fn check_class_fields(
        &mut self,
        members: &[ClassMember],
        mangled: &MangledName,
        field_sigs: &BTreeMap<String, FieldSig>,
        class_inst: &BTreeMap<String, Type>,
    ) -> Result<Vec<TypedClassField>, CompilerFailure> {
        let mut out = Vec::new();
        // Members an initializer would read before they are set: every
        // parameter property, and each instance field from the current one on.
        let mut pending: std::collections::BTreeSet<String> = members
            .iter()
            .filter_map(|member| match member {
                ClassMember::Field {
                    name, modifiers, ..
                } if modifiers.static_span.is_none() => Some(name.name.clone()),
                _ => None,
            })
            .collect();
        if let Some(ClassMember::Constructor { params, .. }) = members
            .iter()
            .find(|m| matches!(m, ClassMember::Constructor { .. }))
        {
            pending.extend(
                params
                    .iter()
                    .filter(|param| param.modifiers.is_some())
                    .map(|param| param.name.name.clone()),
            );
        }
        for member in members {
            let ClassMember::Field {
                name,
                modifiers,
                initializer,
                doc,
                ..
            } = member
            else {
                continue;
            };
            // Statics live in a separate namespace and may shadow an instance
            // field's name; their initializers are checked as module globals.
            if modifiers.static_span.is_some() {
                continue;
            }
            let Some(sig) = field_sigs.get(&name.name) else {
                if self.declaration_was_rejected(name.span) {
                    continue;
                }
                return Err(
                    super::inference_failure("missing class member signature").with_span(name.span)
                );
            };
            // Field initializers may read `this`; `current_class` is already set.
            let body_ty = substitute_typevars(&sig.ty, class_inst, &self.type_limits)
                .map_err(type_limit_at(name.span))?;
            let previous = self.uninitialized_members.replace(pending.clone());
            let typed_init = initializer
                .map(|expr| {
                    let (typed, value_ty) = self.infer_expr(expr, Some(&body_ty))?;
                    // A field whose type names `undefined`, or an optional
                    // one, takes a missing value.
                    let slot = if sig.optional {
                        Type::union(vec![body_ty.clone(), Type::Undefined])
                    } else {
                        body_ty.clone()
                    };
                    self.absorb_missing_into(typed, &slot)?;
                    if !super::assignable(&value_ty, &body_ty, self.resolver())
                        && !matches!(value_ty, Type::Error)
                    {
                        let span = self.ast.try_expr(expr).map_err(super::arena_failure)?.span;
                        self.drop_contextual_mismatch(span, &body_ty, &value_ty);
                        self.error_with_help(
                            span,
                            self.mismatch_message(
                                super::mismatch::MismatchSite::Assignment,
                                &body_ty,
                                &value_ty,
                            ),
                            vec![format!(
                                "field `{}` initializer is `{value_ty}`, expected `{}`",
                                name.name, sig.ty
                            )],
                        );
                    }
                    Ok::<_, CompilerFailure>(typed)
                })
                .transpose();
            self.uninitialized_members = previous;
            let typed_init = typed_init?;
            pending.remove(&name.name);
            out.push(TypedClassField {
                name: name.clone(),
                ty: sig.ty.clone(),
                visibility: sig.visibility,
                readonly: sig.readonly,
                optional: sig.optional,
                initializer: typed_init,
                auto_assigned: false,
                method_signature: sig.method,
                over_prototype: false,
                abstract_property: sig.abstract_property,
                narrowing_check: self.narrowing_check_for(mangled, &name.name),
                doc: doc.clone(),
                private_name: false,
            });
        }
        // Parameter properties: declared on the constructor, assigned from the
        // param. Materialized as auto-assigned fields (no initializer) so they
        // get struct slots and satisfy interface conformance like a plain field.
        if let Some(ClassMember::Constructor { params, .. }) = members
            .iter()
            .find(|m| matches!(m, ClassMember::Constructor { .. }))
        {
            for param in params {
                if param.modifiers.is_none() {
                    continue;
                }
                let Some(sig) = field_sigs.get(&param.name.name) else {
                    if self.declaration_was_rejected(param.name.span) {
                        continue;
                    }
                    return Err(
                        super::inference_failure("missing parameter-property signature")
                            .with_span(param.name.span),
                    );
                };
                out.push(TypedClassField {
                    name: param.name.clone(),
                    ty: sig.ty.clone(),
                    visibility: sig.visibility,
                    readonly: sig.readonly,
                    optional: sig.optional,
                    initializer: None,
                    auto_assigned: true,
                    method_signature: false,
                    over_prototype: false,
                    abstract_property: false,
                    narrowing_check: self.narrowing_check_for(mangled, &param.name.name),
                    doc: None,
                    private_name: false,
                });
            }
        }
        Ok(out)
    }

    fn check_constructor(
        &mut self,
        members: &[ClassMember],
        ctor_params: &[Param],
        class_inst: &BTreeMap<String, Type>,
    ) -> Result<Option<TypedClassConstructor>, CompilerFailure> {
        let Some((params, body, doc, span)) = members.iter().find_map(|m| match m {
            ClassMember::Constructor {
                params,
                body,
                doc,
                span,
                ..
            } => Some((params, *body, doc, *span)),
            _ => None,
        }) else {
            return Ok(None);
        };

        let prev_in_ctor = std::mem::replace(&mut self.in_constructor, true);
        let prev_super_seen = std::mem::replace(&mut self.super_seen, false);
        let prev_read_before = self.read_before_super.take();
        let prev_nested = std::mem::replace(&mut self.in_nested_function, false);
        // A constructor returns no value; a bare `return;` is fine.
        let prev_return = self.current_return.replace(Type::Void);
        let prev_reachable = self.enter_body_reachability();
        let (typed_params, prologue) = bind_params_for_body(self, params, ctor_params, class_inst)?;
        let body_id = self
            .infer_body_with_narrowing_boundary(body)?
            .ok_or_else(|| super::inference_failure("constructor body is a Block"))?;
        let body_id = self.prepend_parameter_defaults(prologue, body_id)?;
        // A subclass constructor must initialize the parent via `super(...)`.
        if self.current_super.is_some() && !self.super_seen {
            let ctor_span = members
                .iter()
                .find_map(|m| match m {
                    ClassMember::Constructor { span, .. } => Some(*span),
                    _ => None,
                })
                .map_or_else(
                    || {
                        Ok::<_, CompilerFailure>(
                            self.ast.try_stmt(body).map_err(super::arena_failure)?.span,
                        )
                    },
                    Ok,
                )?;
            self.error_with_help(
                ctor_span,
                ts::constructor_without_super_call(),
                vec![
                    "a subclass constructor must call `super(...)`".to_string(),
                    "call the parent constructor with `super(...)` before using `this`".to_string(),
                ],
            );
        }
        self.current_return = prev_return;
        self.restore_reachability(prev_reachable);
        self.in_constructor = prev_in_ctor;
        self.super_seen = prev_super_seen;
        self.read_before_super = prev_read_before;
        self.in_nested_function = prev_nested;
        self.scopes.pop();

        Ok(Some(TypedClassConstructor {
            doc: doc.clone().map(Box::new),
            span,
            params: typed_params,
            body: body_id,
        }))
    }

    fn check_class_methods(
        &mut self,
        members: &[ClassMember],
        method_sigs: &BTreeMap<String, MethodSig>,
        method_visibility: &BTreeMap<String, Visibility>,
        class_inst: &BTreeMap<String, Type>,
    ) -> Result<Vec<TypedClassMethod>, CompilerFailure> {
        let mut out = Vec::new();
        for member in members {
            let ClassMember::Method {
                name,
                modifiers,
                params,
                body,
                doc,
                ..
            } = member
            else {
                continue;
            };
            // A static may share an instance method's name — don't let the name
            // lookup bind its body against the instance signature.
            if modifiers.static_span.is_some() {
                continue;
            }
            let Some(sig) = method_sigs.get(&name.name) else {
                if self.declaration_was_rejected(name.span) {
                    continue;
                }
                return Err(
                    super::inference_failure("missing class member signature").with_span(name.span)
                );
            };

            if params.len() != sig.params.len() && !self.declaration_was_rejected(name.span) {
                return Err(
                    super::inference_failure("method parameter/signature length mismatch")
                        .with_span(name.span),
                );
            }
            let body_instantiation = self.push_body_generics(sig.generics.clone())?;
            // Method-level generics shadow class-level ones of the same name.
            let mut merged = class_inst.clone();
            merged.extend(body_instantiation);
            let mut body_param_types: Vec<Type> = sig
                .params
                .iter()
                .map(|p| substitute_typevars(&p.ty, &merged, &self.type_limits))
                .collect::<Result<_, _>>()
                .map_err(type_limit_at(name.span))?;
            // A rejected duplicate is checked against the first declaration's
            // signature; parameters that signature lacks type as errors.
            body_param_types.resize(params.len(), Type::Error);
            let body_ret = substitute_typevars(&sig.ret, &merged, &self.type_limits)
                .map_err(type_limit_at(name.span))?;

            let typed_params: Vec<TypedParam> = params
                .iter()
                .zip(sig.params.iter())
                .map(|(p, rp)| TypedParam {
                    name: p.name.clone(),
                    ty: rp.ty.clone(),
                    boxed: false,
                    rest: rp.rest,
                    optional: rp.optional,
                    default: rp.default.clone(),
                })
                .collect();

            self.scopes.push();
            let prev_return = self.current_return.replace(body_ret);
            let prev_reachable = self.enter_body_reachability();
            let exprs_before = self.typed_ast.exprs_len();
            let stmts_before = self.typed_ast.stmts_len();
            let prologue = self.infer_parameter_defaults(params, &body_param_types)?;
            let body_id = self
                .infer_body_with_narrowing_boundary(*body)?
                .ok_or_else(|| super::inference_failure("method body is a Block"))?;
            let body_id = self.prepend_parameter_defaults(prologue, body_id)?;
            self.current_return = prev_return;
            self.restore_reachability(prev_reachable);
            self.scopes.pop();
            self.pop_body_generics();
            for id in self
                .typed_ast
                .expr_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(exprs_before)
            {
                erase_generic_params_in_expr(
                    self.typed_ast
                        .try_expr_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }
            for id in self
                .typed_ast
                .stmt_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(stmts_before)
            {
                erase_generic_params_in_stmt(
                    self.typed_ast
                        .try_stmt_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }

            out.push(TypedClassMethod {
                name: name.clone(),
                generics: sig.generics.clone(),
                params: typed_params,
                return_type: sig.ret.clone(),
                body: body_id,
                visibility: method_visibility
                    .get(&name.name)
                    .copied()
                    .unwrap_or(Visibility::Public),
                doc: doc.clone(),
                private_name: false,
                abstract_member: false,
            });
        }
        Ok(out)
    }

    /// Typecheck each static method body into an ordinary [`crate::TypedFunction`]
    /// keyed `Class#static#name` — codegen, DWARF, and the export surface treat a
    /// static as a plain top-level function. Runs with `current_class` unset (no
    /// receiver); `current_static` routes `this` to its tailored diagnostic.
    fn check_static_methods(
        &mut self,
        members: &[ClassMember],
        static_sigs: &BTreeMap<String, MethodSig>,
        class_mangled: &MangledName,
        class_name: &str,
    ) -> Result<(), CompilerFailure> {
        for member in members {
            let ClassMember::Method {
                name,
                modifiers,
                params,
                body,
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
            let Some(sig) = static_sigs.get(&name.name) else {
                if self.declaration_was_rejected(name.span) {
                    continue;
                }
                return Err(
                    super::inference_failure("missing class member signature").with_span(name.span)
                );
            };

            if params.len() != sig.params.len() && !self.declaration_was_rejected(name.span) {
                return Err(
                    super::inference_failure("method parameter/signature length mismatch")
                        .with_span(name.span),
                );
            }
            let body_instantiation = self.push_body_generics(sig.generics.clone())?;
            let mut body_param_types: Vec<Type> = sig
                .params
                .iter()
                .map(|p| substitute_typevars(&p.ty, &body_instantiation, &self.type_limits))
                .collect::<Result<_, _>>()
                .map_err(type_limit_at(name.span))?;
            // A rejected duplicate is checked against the first declaration's
            // signature; parameters that signature lacks type as errors.
            body_param_types.resize(params.len(), Type::Error);
            let body_ret = substitute_typevars(&sig.ret, &body_instantiation, &self.type_limits)
                .map_err(type_limit_at(name.span))?;
            let typed_params: Vec<TypedParam> = params
                .iter()
                .zip(sig.params.iter())
                .map(|(p, rp)| TypedParam {
                    name: p.name.clone(),
                    ty: rp.ty.clone(),
                    boxed: false,
                    rest: rp.rest,
                    optional: rp.optional,
                    default: rp.default.clone(),
                })
                .collect();

            self.scopes.push();
            let prev_return = self.current_return.replace(body_ret);
            let prev_reachable = self.enter_body_reachability();
            let prev_static = self
                .current_static
                .replace((class_name.to_string(), name.name.clone()));
            let exprs_before = self.typed_ast.exprs_len();
            let stmts_before = self.typed_ast.stmts_len();
            let prologue = self.infer_parameter_defaults(params, &body_param_types)?;
            let body_id = self
                .infer_body_with_narrowing_boundary(*body)?
                .ok_or_else(|| super::inference_failure("static method body is a Block"))?;
            let body_id = self.prepend_parameter_defaults(prologue, body_id)?;
            self.current_return = prev_return;
            self.restore_reachability(prev_reachable);
            self.current_static = prev_static;
            self.scopes.pop();
            self.pop_body_generics();
            for id in self
                .typed_ast
                .expr_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(exprs_before)
            {
                erase_generic_params_in_expr(
                    self.typed_ast
                        .try_expr_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }
            for id in self
                .typed_ast
                .stmt_ids()
                .map_err(crate::typechecker::arena_failure)?
                .skip(stmts_before)
            {
                erase_generic_params_in_stmt(
                    self.typed_ast
                        .try_stmt_mut(id)
                        .map_err(crate::typechecker::arena_failure)?,
                );
            }

            self.add_typed_function(crate::TypedFunction {
                name: Ident {
                    name: format!("{class_name}.{}", name.name),
                    span: name.span,
                },
                mangled_name: crate::mangle::static_member(class_mangled, &name.name),
                generics: sig.generics.clone(),
                params: typed_params,
                return_type: sig.ret.clone(),
                type_predicate: None,
                body: body_id,
                doc: doc.clone(),
                span: *span,
            })?;
        }

        Ok(())
    }

    /// Typecheck each accessor body into a [`TypedClassAccessor`] (one per
    /// `get`/`set`). A getter returns its own read type; a setter takes its own
    /// write type — the two are independent. Codegen lowers each to a vtable
    /// method — they never become `TypedClassMethod`s.
    fn check_class_accessors(
        &mut self,
        members: &[ClassMember],
        field_sigs: &BTreeMap<String, FieldSig>,
    ) -> Result<Vec<TypedClassAccessor>, CompilerFailure> {
        let mut accessors: Vec<TypedClassAccessor> = Vec::new();
        for member in members {
            let ClassMember::Accessor {
                name,
                kind,
                modifiers,
                param,
                return_type,
                body,
                ..
            } = member
            else {
                continue;
            };
            // Duplicate members may have no property signature. Their annotations
            // and bodies still need checking to report independent errors.
            let visibility = field_sigs
                .get(&name.name)
                .map_or(modifiers.visibility, |sig| sig.visibility);
            match kind {
                AccessorKind::Get => {
                    // Annotations resolve inside the class's body-generics
                    // scope (`T` → GenericParam) so the body checks against
                    // the live form; the stored decl type is erased back to
                    // the signature TypeVar form codegen expects.
                    let ret_ty = return_type
                        .as_ref()
                        .map(|t| self.re_resolve_type(t))
                        .transpose()?
                        .unwrap_or(Type::Error);
                    let body_id = self.check_accessor_body(*body, None, &ret_ty)?;
                    accessors.push(TypedClassAccessor::Getter {
                        name: name.clone(),
                        ret_ty: erase_generic_params(&ret_ty),
                        visibility,
                        body: body_id,
                        private_name: false,
                        abstract_member: false,
                    });
                }
                AccessorKind::Set => {
                    let write_ty = param
                        .as_ref()
                        .and_then(|p| p.ty.as_ref())
                        .map(|t| self.re_resolve_type(t))
                        .transpose()?
                        .unwrap_or(Type::Error);
                    let pname = param.as_ref().map_or_else(
                        || Ident {
                            name: "value".to_string(),
                            span: name.span,
                        },
                        |p| p.name.clone(),
                    );
                    let typed_param = TypedParam {
                        name: pname,
                        ty: write_ty,
                        boxed: false,
                        rest: false,
                        optional: false,
                        default: None,
                    };
                    let body_id = self.check_accessor_body(
                        *body,
                        Some((param.as_deref(), &typed_param)),
                        &Type::Void,
                    )?;
                    accessors.push(TypedClassAccessor::Setter {
                        name: name.clone(),
                        param: TypedParam {
                            ty: erase_generic_params(&typed_param.ty),
                            ..typed_param
                        },
                        visibility,
                        body: body_id,
                        private_name: false,
                        abstract_member: false,
                    });
                }
            }
        }
        Ok(accessors)
    }

    /// Typecheck an accessor body with the given return type. A setter's
    /// parameter is in scope, its destructuring pattern decomposed by the
    /// body's prologue; one the parser recovered without a declaration binds
    /// by name alone.
    fn check_accessor_body(
        &mut self,
        body: crate::StmtId,
        setter_param: Option<(Option<&crate::ParamDecl>, &TypedParam)>,
        ret: &Type,
    ) -> Result<crate::StmtId, CompilerFailure> {
        self.scopes.push();
        let prologue = match setter_param {
            Some((Some(decl), typed)) => self.infer_parameter_defaults(
                std::slice::from_ref(decl),
                std::slice::from_ref(&typed.ty),
            )?,
            Some((None, typed)) => {
                let body_ty = self.local_storage_ty(&typed.name, typed.ty.clone());
                self.scopes.insert_annotated_param(
                    typed.name.name.clone(),
                    body_ty,
                    typed.name.span,
                );
                Vec::new()
            }
            None => Vec::new(),
        };
        let prev_return = self.current_return.replace(ret.clone());
        let prev_reachable = self.enter_body_reachability();
        let body_id = self
            .infer_body_with_narrowing_boundary(body)?
            .ok_or_else(|| super::inference_failure("accessor body is a Block"))?;
        let body_id = self.prepend_parameter_defaults(prologue, body_id)?;
        self.current_return = prev_return;
        self.restore_reachability(prev_reachable);
        self.scopes.pop();
        Ok(body_id)
    }
}

/// What [`Inferer::carrier_fit`] decided about a collection carrier's
/// instantiations.
enum CarrierFit {
    /// No instantiation satisfies the target.
    None,
    /// Every instantiation does.
    Every,
    /// It depends on the arguments, so each candidate is tried.
    TryEach,
}

impl CarrierFit {
    fn unary_carriers(
        self,
        candidates: &LazyCell<Vec<Type>, impl FnOnce() -> Vec<Type>>,
        unrestricted: crate::InterfaceCarrier,
        exact: impl FnMut(Type) -> crate::InterfaceCarrier,
        mut satisfies: impl FnMut(&Type) -> bool,
    ) -> BTreeSet<crate::InterfaceCarrier> {
        match self {
            Self::None => BTreeSet::new(),
            Self::Every => BTreeSet::from([unrestricted]),
            Self::TryEach => {
                let matching: Vec<_> = candidates
                    .iter()
                    .filter(|candidate| satisfies(candidate))
                    .cloned()
                    .collect();
                if matching.len() == candidates.len() {
                    BTreeSet::from([unrestricted])
                } else {
                    matching.into_iter().map(exact).collect()
                }
            }
        }
    }
}

fn member_names_fit(
    target_members: &std::collections::BTreeMap<String, crate::ObjectField>,
    carrier_non_empty: bool,
    apply_weak_check: bool,
    mut has_member: impl FnMut(&str) -> bool,
) -> bool {
    if target_members
        .iter()
        .any(|(member, field)| !field.optional && !has_member(member))
    {
        return false;
    }
    if apply_weak_check
        && carrier_non_empty
        && !target_members.is_empty()
        && target_members.values().all(|field| field.optional)
        && !target_members.keys().any(|member| has_member(member))
    {
        return false;
    }
    true
}

fn runtime_carrier_candidates(
    members: &std::collections::BTreeMap<String, crate::ObjectField>,
) -> Vec<Type> {
    let mut candidates = vec![
        Type::Unknown,
        Type::Number,
        Type::Boolean,
        Type::String,
        Type::BigInt,
        Type::Uint8Array,
    ];
    for member in members.values() {
        collect_runtime_carrier_candidates(&member.ty, &mut candidates);
    }
    candidates
}

fn collect_runtime_carrier_candidates(ty: &Type, out: &mut Vec<Type>) {
    let ty = ty.peel();
    if !out.contains(ty) && !matches!(ty, Type::Void | Type::Error) {
        out.push(ty.clone());
    }
    match ty {
        Type::Array(element) => collect_runtime_carrier_candidates(element, out),
        Type::Tuple(elements) => {
            for element in elements.all_types() {
                collect_runtime_carrier_candidates(element, out);
            }
        }
        Type::Union(elements) => {
            for element in elements {
                collect_runtime_carrier_candidates(element, out);
            }
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            for index in crate::stored_index_signatures(index, more_indexes) {
                collect_runtime_carrier_candidates(&index.value, out);
            }
            for field in fields.values() {
                collect_runtime_carrier_candidates(&field.ty, out);
            }
        }
        Type::Function { params, ret, .. } => {
            for param in params {
                collect_runtime_carrier_candidates(param, out);
            }
            collect_runtime_carrier_candidates(ret, out);
        }
        Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. }
        | Type::AliasRef { args, .. } => {
            for arg in args {
                collect_runtime_carrier_candidates(arg, out);
            }
        }
        _ => {}
    }
}

fn collect_type_declarations(ty: &Type, out: &mut BTreeSet<MangledName>) {
    let mut stack = vec![ty];
    while let Some(current) = stack.pop() {
        match current.peel() {
            Type::ClassRef { mangled, args, .. } | Type::InterfaceRef { mangled, args, .. } => {
                out.insert(mangled.clone());
                stack.extend(args.iter());
            }
            Type::AliasRef { mangled, args, .. } => {
                if super::utility_types::utility(mangled).is_none() {
                    out.insert(mangled.clone());
                }
                stack.extend(args.iter());
            }
            other => crate::type_size::for_each_child(other, |child| stack.push(child)),
        }
    }
}

/// A method resolved somewhere up a class's `extends` chain.
pub(super) struct ResolvedMethod {
    /// The declared signature — unsubstituted, so callers deciding physical
    /// boxing still see the raw type variables.
    pub sig: MethodSig,
    /// Type-parameter bindings active at the declaring class.
    pub bindings: BTreeMap<String, Type>,
    pub declared_by: MangledName,
    pub visibility: Visibility,
}

/// [`Inferer::walk_class_chain`](Inferer::walk_class_chain) over any symbol
/// source, so the assignability resolver — which has its own lookup tables —
/// climbs chains by the same rules rather than by a second hand-rolled loop.
pub(super) fn walk_class_chain_with<T>(
    lookup: impl Fn(&MangledName) -> Option<TypeSymbol>,
    limits: &TypeLimits,
    start: &MangledName,
    start_args: &[Type],
    visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>) -> ControlFlow<Option<T>>,
) -> Option<T> {
    walk_chain(lookup, limits, start, start_args, visit).0
}

/// The walk, plus whether the whole chain was seen. A chain is *not* whole when
/// a link fails to resolve or turns out not to be a class, or when a parent's
/// type arguments pass a type limit (recorded in `limits`); callers that
/// accumulate need that distinction, callers that search do not.
fn walk_chain<T>(
    lookup: impl Fn(&MangledName) -> Option<TypeSymbol>,
    limits: &TypeLimits,
    start: &MangledName,
    start_args: &[Type],
    mut visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>) -> ControlFlow<Option<T>>,
) -> (Option<T>, bool) {
    let mut cur = Some((start.clone(), start_args.to_vec()));
    let mut seen: Vec<MangledName> = Vec::new();
    while let Some((m, cur_args)) = cur {
        if seen.contains(&m) {
            return (None, false);
        }
        seen.push(m.clone());
        let Some(sym) = lookup(&m) else {
            return (None, false);
        };
        let TypeKind::Class { generics, .. } = &sym.kind else {
            return (None, false);
        };
        if generics.len() != cur_args.len() {
            return (None, false);
        }
        let bindings: BTreeMap<String, Type> = generics
            .iter()
            .cloned()
            .zip(cur_args.iter().cloned())
            .collect();
        if let ControlFlow::Break(answer) = visit(&sym, &bindings) {
            return (answer, true);
        }
        cur = match parent_hop(&sym, &bindings, limits) {
            Ok(hop) => hop,
            Err(exceeded) => {
                limits.record(exceeded);
                return (None, false);
            }
        };
    }
    (None, true)
}

/// A class's own type parameters bound to themselves — the standpoint of the
/// class's own declaration, where `T` still means `T`.
fn identity_bindings(sym: &TypeSymbol) -> BTreeMap<String, Type> {
    let TypeKind::Class { generics, .. } = &sym.kind else {
        return BTreeMap::new();
    };
    generics
        .iter()
        .map(|g| (g.clone(), Type::TypeVar(g.clone())))
        .collect()
}

/// Stand-in constructor for a class whose parent's constructor it can't know:
/// the parent is unresolvable, or its constructor is private to another module.
/// Public and variadic, at the type that silences argument diagnostics.
fn erased_constructor() -> (Vec<Param>, Visibility) {
    (vec![erased_ctor_rest_param()], Visibility::Public)
}

/// The parameter of [`erased_constructor`].
fn erased_ctor_rest_param() -> Param {
    Param {
        name: "args".to_string(),
        ty: Type::Array(Box::new(Type::Error)),
        optional: false,
        default: None,
        rest: true,
    }
}

/// Visit every class in an `extends` chain from `start`, accumulating rather
/// than searching. `None` means the chain broke — a symbol that could not be
/// resolved, or a non-class in the middle — which callers must not mistake for
/// a complete walk.
pub(super) fn for_each_class_in_chain(
    lookup: impl Fn(&MangledName) -> Option<TypeSymbol>,
    limits: &TypeLimits,
    start: &MangledName,
    start_args: &[Type],
    mut visit: impl FnMut(&TypeSymbol, &BTreeMap<String, Type>),
) -> Option<()> {
    let (_, whole) = walk_chain(lookup, limits, start, start_args, |sym, bindings| {
        visit(sym, bindings);
        ControlFlow::<Option<()>>::Continue(())
    });
    whole.then_some(())
}

/// One hop up an `extends` chain: the parent's mangled name paired with the
/// clause's type arguments resolved through the child's bindings. `None` for a
/// root class or a non-class symbol.
pub(super) fn parent_hop(
    sym: &TypeSymbol,
    bindings: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Result<Option<(MangledName, Vec<Type>)>, TypeTooLarge> {
    let TypeKind::Class {
        extends: Some(extends),
        ..
    } = &sym.kind
    else {
        return Ok(None);
    };
    let args = extends
        .args
        .iter()
        .map(|a| substitute_typevars(a, bindings, limits))
        .collect::<Result<_, _>>()?;
    Ok(Some((extends.parent.clone(), args)))
}

/// A method signature with the declaring class's type parameters substituted
/// from `bindings` — param types, return, and the guard predicate's asserted
/// type. Method-level generics and doc pass through unchanged.
pub(super) fn substitute_method_sig(
    sig: &MethodSig,
    bindings: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Result<MethodSig, TypeTooLarge> {
    super::generic::instantiate_method_signature(sig, bindings, limits)
}

/// A class's own instance field `name`, if it is backed by a payload slot.
/// `None` when an accessor of that name owns the property instead: an accessor
/// appears in `fields` for typing but stores nothing, so
/// [`shadows_inherited_field`](crate::codegen::classes::shadows_inherited_field)
/// looks straight past it when laying out the payload. Every walk that reasons
/// about slot sharing has to skip the same entries, or an accessor anywhere in
/// a chain silently changes which declaration a redeclaration is checked
/// against.
fn data_field<'a>(sym: &'a TypeSymbol, name: &str) -> Option<&'a FieldSig> {
    let TypeKind::Class {
        fields, accessors, ..
    } = &sym.kind
    else {
        return None;
    };
    if accessors.iter().any(|a| a.name() == name) {
        return None;
    }
    fields.get(name)
}

/// One accessor half compared against the inherited declaration of the same
/// half: `subtype` must be assignable to `supertype`, and the two rendered
/// signatures are what the diagnostic prints.
struct AccessorComparison {
    /// Which half this compares, so the diagnostic lands on that declaration.
    half: AccessorKind,
    accessor: String,
    inherited: String,
    redeclared: String,
    subtype: Type,
    supertype: Type,
}

/// Build the comparison for `own` against `inherited`, both halves of the same
/// kind. A getter is covariant in its return — a parent-typed read must see a
/// value the inherited declaration admits — and a setter contravariant in its
/// parameter, since a parent-typed write hands over whatever the inherited
/// declaration accepts. `None` when the two halves don't match, which
/// [`Inferer::ancestor_accessor`] already rules out.
fn accessor_comparison(
    name: &str,
    own: &AccessorSig,
    inherited: &AccessorSig,
    opaque: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Result<Option<AccessorComparison>, TypeTooLarge> {
    Ok(match (own, inherited) {
        (
            AccessorSig::Getter { ret_ty: own, .. },
            AccessorSig::Getter {
                ret_ty: inherited, ..
            },
        ) => {
            let own = substitute_typevars(own, opaque, limits)?;
            Some(AccessorComparison {
                half: AccessorKind::Get,
                accessor: format!("get {name}"),
                inherited: format!("get {name}(): {inherited}"),
                redeclared: format!("get {name}(): {own}"),
                subtype: own,
                supertype: inherited.clone(),
            })
        }
        (
            AccessorSig::Setter { param: own, .. },
            AccessorSig::Setter {
                param: inherited, ..
            },
        ) => {
            let own = substitute_typevars(&own.ty, opaque, limits)?;
            Some(AccessorComparison {
                half: AccessorKind::Set,
                accessor: format!("set {name}"),
                inherited: format!("set {name}(v: {})", inherited.ty),
                redeclared: format!("set {name}(v: {own})"),
                subtype: inherited.ty.clone(),
                supertype: own,
            })
        }
        _ => None,
    })
}

/// Which kind of member `sym` declares `name` as, if any. Accessors are tested
/// first: an accessor's property also appears in `fields` for typing while
/// backing no data slot (see [`data_field`]), so reading `fields` first would
/// report every accessor as a field.
fn declared_member_kind(sym: &TypeSymbol, name: &str) -> Option<MemberKind> {
    let TypeKind::Class {
        fields,
        methods,
        accessors,
        ..
    } = &sym.kind
    else {
        return None;
    };
    if accessors.iter().any(|a| a.name() == name) {
        return Some(MemberKind::Accessor);
    }
    if methods.contains_key(name) {
        return Some(MemberKind::Method);
    }
    fields.contains_key(name).then_some(MemberKind::Field)
}

/// [`substitute_typevars`] applied through an accessor signature, so an
/// inherited accessor is compared at the type arguments the child's `extends`
/// clause instantiates.
fn substitute_accessor_sig(
    sig: &AccessorSig,
    bindings: &BTreeMap<String, Type>,
    limits: &TypeLimits,
) -> Result<AccessorSig, TypeTooLarge> {
    Ok(match sig {
        AccessorSig::Getter {
            name,
            ret_ty,
            private_name,
            abstract_member,
        } => AccessorSig::Getter {
            name: name.clone(),
            ret_ty: substitute_typevars(ret_ty, bindings, limits)?,
            private_name: *private_name,
            abstract_member: *abstract_member,
        },
        AccessorSig::Setter {
            name,
            param,
            private_name,
            abstract_member,
        } => AccessorSig::Setter {
            name: name.clone(),
            param: Param {
                ty: substitute_typevars(&param.ty, bindings, limits)?,
                ..param.clone()
            },
            private_name: *private_name,
            abstract_member: *abstract_member,
        },
    })
}

/// Help for an override that requires a parameter the inherited method lets
/// callers omit. Unlike tsc, which accepts it, the override would receive
/// `undefined` in a parameter whose type excludes it when called through the
/// parent's type, since an omitted argument takes the callee's own default.
fn required_where_omittable(parent: &MethodSig, child: &MethodSig) -> Option<String> {
    let (_, param) = parent
        .params
        .iter()
        .zip(&child.params)
        .find(|(inherited, own)| inherited.is_omittable() && !own.is_omittable() && !own.rest)?;
    Some(format!(
        "a call through the inherited method may omit `{}`, which the override would then \
         receive as undefined — give it a default, or make it optional",
        param.name
    ))
}

/// How a visibility renders as the source keyword that produces it. `public` is
/// the default and usually written implicitly, but a diagnostic naming the fix
/// has to spell it.
fn visibility_keyword(v: Visibility) -> &'static str {
    match v {
        Visibility::Public => "public",
        Visibility::Private => "private",
        Visibility::Protected => "protected",
    }
}

/// What a field reads as: its declared type, widened to `T | null` when
/// optional. Shared by [`Inferer::class_field_read_ty`] and the shadowing
/// check, so the latter compares the types access sites actually see.
fn field_read_ty(field: &FieldSig) -> Type {
    if field.optional {
        Type::union(vec![field.ty.clone(), Type::Undefined])
    } else {
        field.ty.clone()
    }
}

/// Build the `(params) => ret` function form of a method signature for the
/// override-compatibility check (param-contravariant, return-covariant via
/// [`super::assignable`]).
fn method_fn_type(sig: &MethodSig) -> Type {
    Type::Function {
        generics: sig.generics.clone(),
        params: sig.params.iter().map(|p| p.ty.clone()).collect(),
        ret: Box::new(sig.ret.clone()),
        predicate: None,
        has_rest: sig.params.last().is_some_and(|p| p.rest),
        optional: crate::package_declaration::optional_parameter_count(&sig.params),
    }
}

/// Push a fresh scope and bind the body's parameters (using the resolved
/// signature types). Mirrors the parameter-binding loop in `infer_functions`.
/// Caller owns the matching `scopes.pop()`.
fn bind_params_for_body(
    tc: &mut Inferer<'_>,
    params: &[crate::ParamDecl],
    sig_params: &[Param],
    bindings: &BTreeMap<String, Type>,
) -> Result<(Vec<TypedParam>, Vec<crate::StmtId>), CompilerFailure> {
    if params.len() != sig_params.len() {
        return Err(super::inference_failure(
            "constructor parameter/signature length mismatch",
        ));
    }
    tc.scopes.push();
    let input_types = params
        .iter()
        .zip(sig_params)
        .map(|(p, sp)| {
            substitute_typevars(&sp.ty, bindings, &tc.type_limits)
                .map_err(type_limit_at(p.name.span))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let prologue = tc.infer_parameter_defaults(params, &input_types)?;
    Ok((
        params
            .iter()
            .zip(sig_params.iter())
            .map(|(p, sp)| TypedParam {
                name: p.name.clone(),
                ty: sp.ty.clone(),
                boxed: false,
                rest: sp.rest,
                optional: sp.optional,
                default: sp.default.clone(),
            })
            .collect(),
        prologue,
    ))
}

/// Signature-space scan for a `TypeVar` mention, over the one child traversal
/// that covers every `Type` variant, so this can't drift from the enum.
fn signature_mentions_typevar(ty: &Type, name: &str) -> bool {
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        if matches!(ty, Type::TypeVar(var) if var == name) {
            return true;
        }
        crate::type_size::for_each_child(ty, |child| pending.push(child));
    }
    false
}

/// Re-fetch the class's bound symbol for the export surface (it was registered
/// in `bind_class`; `add_typed_type_decl` records it into the module's exports).
fn sym_for_export(tc: &Inferer<'_>, name: &Ident) -> Result<TypeSymbol, CompilerFailure> {
    tc.types.lookup(&name.name).cloned().ok_or_else(|| {
        super::inference_failure("missing class symbol from signature pass").with_span(name.span)
    })
}

fn type_mentions_erased_parameter(ty: &Type) -> bool {
    match ty.peel() {
        Type::TypeVar(_) | Type::GenericParam { .. } => true,
        Type::Array(elem) => type_mentions_erased_parameter(elem),
        Type::Tuple(elems) => elems.all_types().any(type_mentions_erased_parameter),
        Type::Union(elems) => elems.iter().any(type_mentions_erased_parameter),
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            crate::stored_index_signatures(index, more_indexes)
                .any(|i| type_mentions_erased_parameter(&i.value))
                || fields
                    .values()
                    .any(|field| type_mentions_erased_parameter(&field.ty))
        }
        Type::Function { params, ret, .. } => {
            params.iter().any(type_mentions_erased_parameter) || type_mentions_erased_parameter(ret)
        }
        Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. }
        | Type::AliasRef { args, .. } => args.iter().any(type_mentions_erased_parameter),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{run, run_clean};

    /// The source text a diagnostic's span covers.
    fn spanned<'a>(source: &'a str, diag: &crate::Diagnostic) -> &'a str {
        &source[diag.span.start as usize..diag.span.end as usize]
    }

    /// `get p` and `set p` are one property and one candidate, but each half is
    /// compared against the inherited accessor on its own — so each mismatch has
    /// to point its caret at the half that is wrong. The fixture harness matches
    /// only `Diagnostic.message`, so nothing there can pin this.
    #[test]
    fn an_incompatible_setter_reports_on_the_setter_not_the_getter() {
        let source = r#"
            class Base {
              private n: string = "b";
              get p(): string { return this.n; }
              set p(x: string | null) { this.n = x === null ? "n" : x; }
            }
            class Sub extends Base {
              get p(): string { return "child"; }
              set p(x: string) { this.q = x; }
              private q: string = "";
            }
            export function main(): string { return "x"; }
            "#;
        let (_, diags) = run(source);
        let reported: Vec<&crate::Diagnostic> = diags
            .iter()
            .filter(|d| {
                d.message
                    == "Property 'p' in type 'Sub' is not assignable to the same property in base type 'Base'."
            })
            .collect();
        assert_eq!(
            reported.len(),
            1,
            "only the setter is incompatible: {:?}",
            diags.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        assert!(
            reported[0].help.iter().any(|h| h.contains("`set p`")),
            "names the setter: {}",
            reported[0].message
        );
        let at = spanned(source, reported[0]);
        assert!(
            at.starts_with("set p"),
            "caret sits on the setter, not the getter above it: {at:?}"
        );
    }

    /// See [`an_incompatible_setter_reports_on_the_setter_not_the_getter`] for
    /// why this is a unit test rather than a fixture.
    #[test]
    fn both_accessor_halves_report_separately() {
        let source = r#"
            class Base {
              private n: string = "b";
              get p(): string { return this.n; }
              set p(x: string | null) { this.n = x === null ? "n" : x; }
            }
            class Sub extends Base {
              get p(): string | null { return null; }
              set p(x: string) { this.q = x; }
              private q: string = "";
            }
            export function main(): string { return "x"; }
            "#;
        let (_, diags) = run(source);
        let spans: Vec<&str> = diags
            .iter()
            .filter(|d| {
                d.message
                    == "Property 'p' in type 'Sub' is not assignable to the same property in base type 'Base'."
            })
            .map(|d| spanned(source, d))
            .collect();
        assert_eq!(
            spans.len(),
            2,
            "one diagnostic per incompatible half: {:?}",
            diags.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        assert!(
            spans.iter().any(|at| at.starts_with("get p")),
            "one caret on the getter: {spans:?}"
        );
        assert!(
            spans.iter().any(|at| at.starts_with("set p")),
            "one caret on the setter: {spans:?}"
        );
    }

    #[test]
    fn static_members_bind_into_the_statics_maps() {
        let ta = run_clean(
            r#"
            export class Calc {
              static readonly MAX: number = 10;
              private static key(): number { return 1; }
              static make(n: number): number { return Calc.key() + n; }
              make(): number { return 0; }
            }
            "#,
        );
        // A static method lands in `ta.functions` under `Calc#static#name`
        // (disjoint from the instance method `make`, which is vtable-bound and
        // absent from the top-level functions); a static field becomes a module
        // global under the same key scheme.
        let fn_mangles: Vec<&str> = ta
            .functions
            .iter()
            .map(|f| f.mangled_name.as_str())
            .collect();
        assert!(
            fn_mangles.iter().any(|m| m.ends_with("Calc#static#make")),
            "{fn_mangles:?}"
        );
        assert!(
            fn_mangles.iter().any(|m| m.ends_with("Calc#static#key")),
            "{fn_mangles:?}"
        );
        assert!(
            ta.globals
                .iter()
                .any(|g| g.mangled_name.as_str().ends_with("Calc#static#MAX")),
        );
        // Only the public statics reach the export surface.
        let export_names: Vec<&str> = ta.exports.iter().map(|e| e.public_name.as_str()).collect();
        assert!(
            export_names.iter().any(|m| m.ends_with("Calc#static#make")),
            "{export_names:?}"
        );
        assert!(
            export_names.iter().any(|m| m.ends_with("Calc#static#MAX")),
            "{export_names:?}"
        );
        assert!(
            !export_names.iter().any(|m| m.ends_with("Calc#static#key")),
            "{export_names:?}"
        );
    }

    #[test]
    fn duplicate_static_member_diagnoses() {
        let (_, diags) =
            run("class C { static f(): number { return 1; } static readonly f: number = 2; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Duplicate identifier 'f'.")),
            "got: {diags:?}"
        );
    }

    #[test]
    fn static_referencing_class_generic_diagnoses() {
        let (_, diags) = run("class Box<T> { static id(x: T): number { return 1; } }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Static members cannot reference class type parameters.")),
            "got: {diags:?}"
        );
    }

    #[test]
    fn constructor_calls_share_argument_diagnostics() {
        let (_, diags) = run(r#"
            class Point {
                constructor(readonly x: number, readonly y: number = 0, ...labels: string[]) {}
                move(dx: number, dy: number = 0): number { return dx + dy; }
            }
            class Child extends Point {
                constructor() { super(); }
                bad(): number { return super.move(); }
            }
            function main(): void { new Point(); new Point("wrong"); }
        "#);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == crate::Severity::Error)
            .collect();
        assert_eq!(errors.len(), 4, "{errors:?}");
        let arity: Vec<_> = errors
            .iter()
            .filter(|d| d.message.contains(" arguments, but got "))
            .collect();
        assert_eq!(arity.len(), 3, "{errors:?}");
        assert!(arity.iter().all(|d| !d.help.is_empty()), "{errors:?}");
        assert!(
            arity
                .iter()
                .filter(|d| d.help.iter().any(|h| h.contains("Point(")))
                .all(|d| d
                    .help
                    .iter()
                    .any(|h| h.contains("y?: number, ...labels: string[]"))),
            "{errors:?}"
        );
        assert!(
            arity.iter().any(|d| d
                .help
                .iter()
                .any(|h| h.contains("Point.move(dx: number, dy?: number)"))),
            "{errors:?}"
        );
    }

    const ANIMAL: &str = r#"
        class Animal {
          name: string;
          private sound: string;
          readonly species: string;

          constructor(name: string, sound: string, species: string) {
            this.name = name;
            this.sound = sound;
            this.species = species;
          }

          speak(): string {
            return this.name + " says " + this.sound;
          }
        }
    "#;

    #[test]
    fn animal_class_typechecks() {
        run_clean(ANIMAL);
    }

    #[test]
    fn dog_extends_animal_with_super() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              private tricks: string[];
              constructor(name: string) {{
                super(name, "woof", "canis familiaris");
                this.tricks = [];
              }}
              learn(trick: string): void {{
                this.tricks.push(trick);
              }}
            }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn super_method_call_typechecks() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              constructor(name: string) {{ super(name, "woof", "dog"); }}
              speak(): string {{ return super.speak() + " (bark)"; }}
            }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn implicit_constructor_inherits_parent_signature() {
        // `Dog` declares no constructor, so `new Dog(...)` must check against
        // `Animal`'s constructor signature.
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              bark(): string {{ return this.name; }}
            }}
            function make(): Dog {{ return new Dog("rex", "woof", "dog"); }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn subclass_constructor_without_super_rejected() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              private tricks: number;
              constructor() {{ this.tricks = 0; }}
            }}
        "#
        );
        let (_, diags) = run(&src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Constructors for derived classes must contain a 'super' call.")),
            "expected a missing-super diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn read_before_super_rejected() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              private tricks: number;
              constructor(name: string) {{
                this.tricks = 0;
                super(name, "woof", "dog");
              }}
            }}
        "#
        );
        let (_, diags) = run(&src);
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'super' must be called before accessing 'this' in the constructor of a derived class.")),
            "expected a read-before-super diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn super_method_outside_subclass_rejected() {
        let src = r#"
            class Animal {
              name: string;
              constructor(name: string) { this.name = name; }
              speak(): string { return super.speak(); }
            }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("'super' can only be referenced in a derived class.")),
            "expected a super-outside-subclass diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn super_unknown_method_rejected() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              constructor(name: string) {{ super(name, "woof", "dog"); }}
              speak(): string {{ return super.nope(); }}
            }}
        "#
        );
        let (_, diags) = run(&src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Property 'nope' does not exist on type 'Animal'.")),
            "expected an unknown-super-method diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn new_constructs_instance_type() {
        let src = format!(
            r#"{ANIMAL}
            function make(): Animal {{
              return new Animal("rex", "woof", "dog");
            }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn subclass_instance_assignable_to_parent() {
        let src = format!(
            r#"{ANIMAL}
            class Dog extends Animal {{
              constructor(name: string) {{ super(name, "woof", "dog"); }}
            }}
            function adopt(): Animal {{ return new Dog("rex"); }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn class_implements_satisfied_interface() {
        let src = r#"
            interface Named { name(): string; }
            class Person implements Named {
              private who: string;
              constructor(who: string) { this.who = who; }
              name(): string { return this.who; }
            }
        "#;
        run_clean(src);
    }

    #[test]
    fn private_field_visible_within_declaring_module() {
        // Module-scoped privacy: a sibling function in the same module may read
        // a private field (single-file = single module).
        let src = format!(
            r#"{ANIMAL}
            function noise(a: Animal): string {{ return a.sound; }}
        "#
        );
        run_clean(&src);
    }

    #[test]
    fn readonly_write_outside_constructor_rejected() {
        let src = r#"
            class Box {
              readonly value: number;
              constructor(v: number) { this.value = v; }
              reset(): void { this.value = 0; }
            }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Cannot assign to 'value' because it is a read-only property.")),
            "expected a readonly diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn bad_override_rejected() {
        let src = r#"
            class Base { value(): number { return 1; } }
            class Sub extends Base { value(): string { return "x"; } }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d.message.contains("Property 'value' in type 'Sub' is not assignable to the same property in base type 'Base'.")),
            "expected an override diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn extends_cycle_rejected() {
        let src = r#"
            class A extends B { }
            class B extends A { }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("is referenced directly or indirectly in its own base expression.")),
            "expected a cycle diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn extends_non_class_rejected() {
        let src = r#"
            interface Shape { area(): number; }
            class Circle extends Shape { }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Cannot extend an interface 'Shape'. Did you mean 'implements'?")),
            "expected an extends-non-class diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn unresolved_parent_silences_dependent_diagnostics() {
        let src = r#"
            interface Named { name(): string; }
            class Base extends Nope implements Named { }
            class Sub extends Base {
              set(): void { this.count = 5; }
              call(): number { return this.inherited() + super.bump(); }
            }
            export function main(): string {
              const s = new Sub(1, 2);
              return Base.make() + s.label;
            }
        "#;
        let (_, diags) = run(src);
        assert_eq!(
            diags.len(),
            1,
            "only the `extends` clause itself should be reported, got: {diags:?}"
        );
        assert!(
            diags[0].message.contains("Cannot find name 'Nope'."),
            "got: {diags:?}"
        );
    }

    #[test]
    fn unresolved_parent_keeps_unrelated_diagnostics() {
        let src = r#"
            class Broken extends Nope {
              go(): number { const x: number = "oops"; return this.whatever(); }
            }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Type 'string' is not assignable to type 'number'.")),
            "an error unrelated to inheritance must survive, got: {diags:?}"
        );
        assert!(
            !diags.iter().any(|d| d.message.contains("whatever")),
            "the member miss is unknowable, not wrong, got: {diags:?}"
        );
    }

    #[test]
    fn unresolved_parent_leaves_no_error_typed_follow_on() {
        let src = r#"
            class Broken extends Nope {
              chain(): void { const x = this.a?.b; }
              coalesce(): number { return this.n ?? 1; }
            }
        "#;
        let (_, diags) = run(src);
        assert!(
            !diags.iter().any(|d| d.message.contains("<error>")),
            "silencing the miss must not leave a diagnostic naming the poisoned \
             type, got: {diags:?}"
        );
    }

    #[test]
    fn unresolved_parent_silences_implements_on_child_declared_first() {
        let src = r#"
            interface Named { name(): string; }
            class Sub extends Base implements Named { }
            class Base extends Nope { }
        "#;
        let (_, diags) = run(src);
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Cannot find name 'Nope'.",
                "Class 'Base' used before its declaration."
            ],
            "conformance is checked after every signature binds, so declaration \
             order must not resurrect the cascade"
        );
    }

    #[test]
    fn implements_still_rejected_when_a_later_parent_lacks_the_member() {
        let src = r#"
            interface Named { name(): string; }
            class Sub extends Base implements Named { }
            class Base { other(): number { return 1; } }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Class 'Sub' incorrectly implements interface 'Named'.")
                && d.help
                    .iter()
                    .any(|line| line.contains("missing member `name`"))),
            "deferring the check must not silence a genuinely unsatisfied \
             interface, got: {diags:?}"
        );
    }

    #[test]
    fn a_later_declared_parent_reports_only_the_order() {
        let src = r#"
            interface Named { name(): string; }
            class Sub extends Base implements Named { }
            class Base { name(): string { return "b"; } }
        "#;
        let (_, diags) = run(src);
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            ["Class 'Base' used before its declaration."],
            "only the order is wrong; the interface is satisfied"
        );
    }

    #[test]
    fn resolved_parent_still_reports_missing_members() {
        let src = r#"
            class Base { m(): number { return 1; } }
            class Sub extends Base { go(): number { return this.nope(); } }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Property 'nope' does not exist on type 'Sub'.")),
            "a known parent chain still knows what is missing, got: {diags:?}"
        );
    }

    #[test]
    fn unsatisfied_implements_rejected() {
        let src = r#"
            interface Named { name(): string; }
            class Anon implements Named { }
        "#;
        let (_, diags) = run(src);
        let diag = diags
            .iter()
            .find(|d| d.message.contains("incorrectly implements interface"))
            .unwrap_or_else(|| panic!("expected an implements diagnostic, got: {diags:?}"));
        assert!(
            diag.help
                .iter()
                .any(|h| h.contains("missing member `name`")),
            "expected the help to name the missing member, got: {:?}",
            diag.help
        );
        assert!(
            diag.help.iter().any(|h| h.contains("interface Named")),
            "expected the help to lift the interface shape, got: {:?}",
            diag.help
        );
    }

    #[test]
    fn implements_wrong_signature_rejected() {
        let src = r#"
            interface Named { name(): string; }
            class Bad implements Named {
              name(): number { return 1; }
            }
        "#;
        let (_, diags) = run(src);
        let diag = diags
            .iter()
            .find(|d| d.message.contains("incorrectly implements interface"))
            .unwrap_or_else(|| panic!("expected an implements diagnostic, got: {diags:?}"));
        assert!(
            diag.help
                .iter()
                .any(|h| h.contains("member `name` has an incompatible signature")),
            "expected the help to flag the incompatible member, got: {:?}",
            diag.help
        );
        assert!(
            diag.help.iter().any(|h| h.contains("Bad.name")),
            "expected the help to lift the class's actual signature, got: {:?}",
            diag.help
        );
    }

    #[test]
    fn implements_wrong_arity_rejected() {
        // A method may declare fewer parameters, as in TypeScript, but not more.
        let src = r#"
            interface Greeter { greet(n: number): number; }
            class Bad implements Greeter {
              greet(n: number, m: number): number { return n + m; }
            }
        "#;
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Class 'Bad' incorrectly implements interface 'Greeter'.")
                && d.help
                    .iter()
                    .any(|line| line.contains("`greet` has an incompatible signature"))),
            "expected a wrong-arity implements diagnostic, got: {diags:?}"
        );
    }
}

#[cfg(test)]
mod invariant_tests {
    use super::*;

    #[test]
    fn missing_class_metadata_stops_descriptor_and_export_construction() {
        super::super::test_support::with_inferer(|tc| {
            let name = Ident {
                name: "Missing".into(),
                span: Span::at(crate::FileId(0)),
            };
            assert!(matches!(
                sym_for_export(tc, &name),
                Err(CompilerFailure::Internal { .. })
            ));
            let ty = Type::class_ref(
                crate::Package("missing".into()),
                "Missing",
                crate::mangle::package_symbol("missing", "Missing"),
                Vec::new(),
            );
            assert!(matches!(
                tc.record_runtime_type_test(&ty),
                Err(CompilerFailure::Internal { .. })
            ));
            assert!(!tc.typed_ast.runtime_class_fields.contains_key(&ty));
        });
    }
}

#[cfg(test)]
mod review_regressions {
    use super::super::test_support::{run, with_source_inferer};
    use super::*;

    #[test]
    fn missing_guarded_field_stops_runtime_metadata_construction() {
        with_source_inferer("class C {}", |tc| {
            assert!(tc.signatures().unwrap());
            let symbol = tc.types.lookup_mut("C").unwrap();
            let mangled = symbol.mangled_name.clone();
            let TypeKind::Class {
                narrowing_checks, ..
            } = &mut symbol.kind
            else {
                panic!("class signature");
            };
            narrowing_checks.insert(
                "missing".into(),
                crate::FieldNarrowingCheck {
                    declaration: Some(mangled.clone()),
                    test: crate::FieldNarrowingTest::NonNull,
                    minimal_test_target: None,
                    message: "test guard".into(),
                },
            );
            let ty = Type::class_ref(
                crate::Package(tc.package_name.into()),
                "C",
                mangled,
                Vec::new(),
            );
            assert!(matches!(
                tc.record_runtime_type_test(&ty),
                Err(CompilerFailure::Internal { .. })
            ));
            assert!(!tc.typed_ast.runtime_field_guards.contains_key(&ty));
            assert!(!tc.typed_ast.runtime_class_fields.contains_key(&ty));
        });
    }

    #[test]
    fn duplicate_methods_and_inheritance_cycles_remain_source_errors() {
        for source in [
            "class C { value: number = 1; m(): number { return 1; } } class C {} function main(): number { return 0; }",
            "class C { value: number = 1; } interface C { x: number; } function main(): number { return 0; }",
            "class C { m(): number { return 1; } m(x: number): number { return x; } } function main(): number { return 0; }",
            "class C { static m(): number { return 1; } static m(x: number): number { return x; } } function main(): number { return 0; }",
            "class A extends B { constructor() { super(); } } class B extends A { constructor() { super(); } } function main(): number { const a = new A(); return 0; }",
        ] {
            let (_, diagnostics) = run(source);
            assert!(
                diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.severity == crate::Severity::Error)
            );
            assert!(
                !diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.message.contains("internal compiler failure")),
                "{diagnostics:?}"
            );
        }
    }

    #[test]
    fn missing_class_and_member_signatures_are_fatal_without_source_errors() {
        let source = "class C { value: number = 1; m(): number { return 1; } static s(): number { return 2; } }";
        for missing in ["class", "field", "method", "static", "parameter-property"] {
            let source = if missing == "parameter-property" {
                "class C { constructor(public value: number) {} }"
            } else {
                source
            };
            with_source_inferer(source, |tc| {
                assert!(tc.signatures().unwrap());
                assert!(tc.diagnostics.is_empty());
                if missing == "class" {
                    tc.types = super::super::TypeNamespace::new();
                } else {
                    let TypeKind::Class {
                        fields,
                        methods,
                        statics,
                        ..
                    } = &mut tc.types.lookup_mut("C").unwrap().kind
                    else {
                        panic!("class signature");
                    };
                    match missing {
                        "field" | "parameter-property" => fields.clear(),
                        "method" => methods.clear(),
                        "static" => statics.clear(),
                        _ => panic!("test case"),
                    }
                }
                assert!(
                    matches!(tc.infer_classes(), Err(CompilerFailure::Internal { .. })),
                    "{missing}"
                );
                assert!(
                    tc.typed_ast.types.is_empty(),
                    "failed class must not be published"
                );
            });
        }
    }

    #[test]
    fn diamond_under_active_cycle_memoizes_and_charges_work_budget() {
        let mut source = String::from(
            "interface S0 { leaf: Grow<number> | null }\n\
             type Grow<U> = { d: S30; next: Grow<U[]> | null };\n\
             class Parent { x: unknown = null; }\n\
             class Child extends Parent { x: Grow<number> | null = null; }\n",
        );
        for k in 1..=30 {
            let prev = k - 1;
            source.push_str(&format!(
                "interface T{k} {{ sub: S{prev} }}\ninterface S{k} {{ a: S{prev}; b: T{k} }}\n"
            ));
        }
        with_source_inferer(&source, |tc| {
            assert!(tc.signatures().unwrap());
            assert!(tc.diagnostics.is_empty(), "{:?}", tc.diagnostics);
            let child_mangled = tc.types.lookup("Child").unwrap().mangled_name.clone();
            let child_ty = Type::class_ref(
                crate::Package(tc.package_name.into()),
                "Child",
                child_mangled,
                Vec::new(),
            );
            tc.type_limits = TypeLimits::with_work_allowance(50_000);
            tc.record_runtime_type_test(&child_ty).unwrap();
        });
        with_source_inferer("", |tc| {
            let mut nested = Type::Number;
            for _ in 0..8 {
                nested = Type::Array(Box::new(nested));
            }
            tc.type_limits = TypeLimits::with_work_allowance(4);
            assert!(matches!(
                tc.record_runtime_type_test(&nested),
                Err(CompilerFailure::Limit { .. })
            ));
        });
    }

    #[test]
    fn generic_interface_diamond_chain_back_to_root_stays_linear() {
        let mut source = String::new();
        for k in 0..23 {
            let next = k + 1;
            source.push_str(&format!(
                "interface L{k}<T> {{ a: L{next}<T>; b: L{next}<T>; c: L0<T>; }}\n"
            ));
        }
        source.push_str("interface L23<T> { a: (x: T) => void; b: (x: T) => void; c: L0<T>; }\n");
        with_source_inferer(&source, |tc| {
            assert!(tc.signatures().unwrap());
            assert!(tc.diagnostics.is_empty(), "{:?}", tc.diagnostics);
            let l5_mangled = tc.types.lookup("L5").unwrap().mangled_name.clone();
            let l5_number = Type::InterfaceRef {
                package: crate::Package(tc.package_name.into()),
                mangled: l5_mangled,
                name: "L5".into(),
                args: vec![Type::Number],
            };
            tc.type_limits = TypeLimits::with_work_allowance(50_000);
            tc.record_runtime_type_test(&l5_number).unwrap();
        });
    }
}
