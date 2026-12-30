use crate::compiler_error::CompilerFailure;
use crate::did_you_mean;
use crate::lower_local_types::{display_type_name, written_type_args};
use crate::typescript_messages as ts;
use crate::{Package, Type, TypeAnnotation, TypeAnnotationKind, TypeKind, TypeSymbol};

use super::Inferer;
use super::format_definition;
use super::reserved::{is_reserved_object_field, override_field_signature};

/// An already-resolved class identity in type position: how the source spelled
/// it (`Box`, `ns.Box`) alongside the symbol it resolved to.
struct ClassName {
    display: String,
    package: Package,
    name: String,
    mangled: crate::MangledName,
}

/// `readonly` around a resolved array or tuple. A poisoned operand stays poisoned
/// rather than becoming a readonly wrapper around nothing.
fn readonly_of(operand: Type) -> Type {
    match operand {
        Type::Array(_) | Type::Tuple(_) => Type::Readonly(Box::new(operand)),
        other => other,
    }
}

/// TypeScript's sentence for a type reference with the wrong number of type
/// arguments. An interface or a class is named with its parameters
/// (`Map<K, V>`), a type alias without them.
pub(super) fn type_argument_arity_message(
    name: &str,
    generics: &crate::GenericParameters,
    required: usize,
    names_parameters: bool,
) -> String {
    let count = generics.len();
    if count == 0 {
        return ts::type_not_generic(name);
    }
    let shown = if names_parameters {
        let parameters: Vec<&str> = generics.iter().map(String::as_str).collect();
        format!("{name}<{}>", parameters.join(", "))
    } else {
        name.to_string()
    };
    if required == count {
        ts::type_arguments_required(shown, count)
    } else {
        ts::type_arguments_required_between(shown, required, count)
    }
}

impl<'a> Inferer<'a> {
    fn resolve_imported_alias_reference(
        &mut self,
        display_name: &str,
        type_name: &str,
        package: Package,
        sym: TypeSymbol,
        arg_annots: &[TypeAnnotation],
        span: crate::Span,
    ) -> Result<Type, CompilerFailure> {
        let TypeKind::Alias { generics, ty, .. } = sym.kind else {
            return Ok(Type::Error);
        };
        if arg_annots.len() != generics.len() {
            self.error(
                span,
                type_argument_arity_message(display_name, &generics, generics.len(), false),
            );
            return Ok(Type::Error);
        }

        let resolved_args: Vec<Type> = arg_annots
            .iter()
            .map(|a| self.resolve_type(a))
            .collect::<Result<_, _>>()?;
        let body = if generics.is_empty() {
            ty
        } else {
            let sub =
                crate::typechecker::type_param_substitution::TypeParamSubstitution::from_pairs(
                    &generics,
                    &resolved_args,
                );
            let body = sub
                .apply(&ty, &self.type_limits)
                .map_err(super::type_limit_at(span))?;
            self.normalize_at(&body, span)?
        };
        let alias = Type::alias_ty(
            package,
            type_name.to_string(),
            sym.mangled_name,
            resolved_args,
            Box::new(body),
        );
        // The alias keeps its arguments beside the substituted body, so even an
        // identity alias doubles the type it wraps.
        crate::type_size::check(&alias).map_err(super::type_limit_at(span))?;
        Ok(alias)
    }

    fn resolve_imported_type_symbol(
        &mut self,
        display_name: &str,
        package: Package,
        sym: TypeSymbol,
        args: &[TypeAnnotation],
        span: crate::Span,
    ) -> Result<Type, CompilerFailure> {
        let type_name = sym.name.clone();
        let mangled = sym.mangled_name.clone();
        Ok(match &sym.kind {
            TypeKind::NumberEnum { .. } => {
                if !args.is_empty() {
                    self.error(span, ts::type_not_generic(display_name));
                    return Ok(Type::Error);
                }
                Type::number_enum(package, type_name, mangled)
            }
            TypeKind::StringEnum { .. } => {
                if !args.is_empty() {
                    self.error(span, ts::type_not_generic(display_name));
                    return Ok(Type::Error);
                }
                Type::string_enum(package, type_name, mangled)
            }
            TypeKind::Interface { generics, .. } => {
                if args.len() != generics.len() {
                    let header = self.render_help(format_definition::format_interface_header(
                        display_name,
                        generics,
                    ));
                    self.error_with_help(
                        span,
                        type_argument_arity_message(display_name, generics, generics.len(), true),
                        vec![header],
                    );
                    return Ok(Type::Error);
                }
                let resolved_args: Vec<Type> = args
                    .iter()
                    .map(|a| self.resolve_type(a))
                    .collect::<Result<_, _>>()?;
                Type::interface_ref(package, type_name, mangled, resolved_args)
            }
            TypeKind::Class { generics, .. } => {
                let generics = generics.clone();
                self.resolve_class_reference(
                    ClassName {
                        display: display_name.to_string(),
                        package,
                        name: type_name,
                        mangled,
                    },
                    &generics,
                    args,
                    span,
                )?
            }
            TypeKind::Alias { .. } => self.resolve_imported_alias_reference(
                display_name,
                &type_name,
                package,
                sym,
                args,
                span,
            )?,
        })
    }

    /// A class name in type position: arity-check the type arguments against the
    /// class's generics and build the `ClassRef`. `void`/`never` are rejected as
    /// arguments — generics are erased to boxed value slots, and a void
    /// instantiation would give the same method two incompatible physical
    /// shapes (a `(): V` slot is value-returning; `(): void` is not).
    fn resolve_class_reference(
        &mut self,
        class: ClassName,
        generics: &crate::GenericParameters,
        args: &[TypeAnnotation],
        span: crate::Span,
    ) -> Result<Type, CompilerFailure> {
        let ClassName {
            display,
            package,
            name,
            mangled,
        } = class;
        let display_name = display.as_str();
        let required = super::generic::required_type_argument_count(generics);
        if args.len() < required || args.len() > generics.len() {
            if generics.is_empty() {
                self.error(span, ts::type_not_generic(display_name));
                return Ok(Type::Error);
            }
            let header = self.render_help(format_definition::format_class_header(
                display_name,
                generics,
            ));
            self.error_with_help(
                span,
                type_argument_arity_message(display_name, generics, required, true),
                vec![header],
            );
            return Ok(Type::Error);
        }
        let mut resolved_args: Vec<Type> = args
            .iter()
            .map(|a| self.resolve_type(a))
            .collect::<Result<_, _>>()?;
        for (annot, resolved) in args.iter().zip(&resolved_args) {
            // The argument itself needs a value slot, but an interface or
            // callback inside it may legitimately have void returns.
            if let Some(offender) = super::value_operand::valueless_within_type_argument(resolved) {
                self.error(
                    annot.span,
                    format!(
                        "`{offender}` cannot be used as a type argument to class \
                         `{display_name}` — use a value type"
                    ),
                );
                return Ok(Type::Error);
            }
        }
        let provided = resolved_args.len();
        if provided < generics.len() {
            let mut sub =
                crate::typechecker::type_param_substitution::TypeParamSubstitution::from_pairs(
                    &generics.names[..provided],
                    &resolved_args,
                );
            self.fill_default_type_arguments(generics, provided, &mut sub, span)?;
            for param_name in &generics.names[provided..] {
                let resolved = sub.get(param_name).cloned().ok_or_else(|| {
                    super::inference_failure("filled default type argument missing")
                })?;
                resolved_args.push(resolved);
            }
        }
        Ok(Type::class_ref(package, name, mangled, resolved_args))
    }

    /// Resolve an annotation that has already been resolved once, dropping the
    /// diagnostics that are replays of ones already recorded at the same span.
    ///
    /// The body pass needs the type in the body's generic scope (`T` as a
    /// `GenericParam` rather than a signature `TypeVar`), so it cannot reuse
    /// the stored one — and re-resolving replays every diagnostic the
    /// signature pass raised, including checks inside [`resolve_type`]'s
    /// composite arms. Drop only the replays: `bind_class`
    /// skips an accessor's annotation on a duplicate-member or
    /// duplicate-accessor error, and the body pass is then the *only* pass to
    /// resolve it, so discarding wholesale would lose a real diagnostic.
    pub(super) fn re_resolve_type(
        &mut self,
        annot: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        let before = self.diagnostics.len();
        let ty = self.resolve_type(annot)?;
        for replayed in self.diagnostics.split_off(before) {
            let already_reported = self
                .diagnostics
                .iter()
                .any(|d| d.span == replayed.span && d.message == replayed.message);
            if !already_reported {
                self.diagnostics.push(replayed);
            }
        }
        Ok(ty)
    }

    /// [`Self::resolve_type`] for an annotation resolved where it runs, a
    /// `let` or `const` declaration's, a cast's or a call's type argument,
    /// whose type queries take the narrowing in effect there, as in tsc.
    pub(super) fn resolve_type_in_flow(
        &mut self,
        annot: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        let outer = std::mem::replace(&mut self.type_queries_see_narrowing, true);
        let resolved = self.resolve_type(annot);
        self.type_queries_see_narrowing = outer;
        resolved
    }

    pub(super) fn resolve_type(&mut self, annot: &TypeAnnotation) -> Result<Type, CompilerFailure> {
        // Checks of the resolved type (index fields and callable signatures)
        // record limits they cannot return; report one met here at this
        // annotation, as `infer_expr` does for expressions.
        let limit_was_pending = self.type_limits.limit_reached();
        let resolved = self.resolve_and_check_type(annot)?;
        if !limit_was_pending {
            self.type_size_checkpoint(Some(annot.span))?;
        }
        Ok(resolved)
    }

    fn resolve_and_check_type(&mut self, annot: &TypeAnnotation) -> Result<Type, CompilerFailure> {
        let resolved = self.resolve_type_inner(annot)?;
        self.check_named_type_constraints(&resolved, annot.span)?;
        Ok(resolved)
    }

    pub(super) fn resolve_type_inner(
        &mut self,
        annot: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        if self.type_resolution_depth >= crate::compiler_limits::MAX_TYPE_RESOLUTION_DEPTH {
            // The outermost resolution attaches its annotation's span: the
            // innermost one is often an unrelated alias at the end of a chain.
            return Err(CompilerFailure::Limit {
                stage: crate::compiler_error::CompilerStage::Infer,
                span: None,
                message: format!(
                    "type resolution nests deeper than the compiler limit of {} levels",
                    crate::compiler_limits::MAX_TYPE_RESOLUTION_DEPTH
                ),
                help: vec![
                    "each alias reference adds a level, and so does each type constructor that \
                     wraps it in an alias body (object, array, tuple, union, function, generic \
                     type or `readonly`); shorten the alias chain or split nested annotations"
                        .into(),
                ],
            });
        }
        let outermost = self.type_resolution_depth == 0;
        self.type_resolution_depth += 1;
        let resolved = self.resolve_annotation(annot);
        self.type_resolution_depth -= 1;
        if outermost {
            // Alias references are bounded where they are instantiated; the
            // annotation around them may still nest them deeper.
            let checked = resolved.and_then(|ty| {
                crate::type_size::check(&ty).map_err(super::type_limit_at(annot.span))?;
                Ok(ty)
            });
            return checked.map_err(|failure| failure.with_span(annot.span));
        }
        resolved
    }

    fn resolve_annotation(&mut self, annot: &TypeAnnotation) -> Result<Type, CompilerFailure> {
        Ok(match &annot.kind {
            TypeAnnotationKind::Name { name, args } => {
                let text = name.name.as_str();
                // Body context checked first: `T` in a function body resolves to GenericParam, not the signature TypeVar.
                if let Some(gp) = self.lookup_body_gp(text) {
                    if !args.is_empty() {
                        self.error(annot.span, ts::type_not_generic(text));
                        return Ok(Type::Error);
                    }
                    return Ok(gp.clone());
                }
                if self.is_generic_in_scope(text) {
                    if !args.is_empty() {
                        self.error(annot.span, ts::type_not_generic(text));
                        return Ok(Type::Error);
                    }
                    return Ok(Type::TypeVar(text.to_string()));
                }
                let primitive = match text {
                    "number" => Some(Type::Number),
                    "bigint" => Some(Type::BigInt),
                    "string" => Some(Type::String),
                    "boolean" => Some(Type::Boolean),
                    "void" => Some(Type::Void),
                    "null" => Some(Type::Null),
                    "undefined" => Some(Type::Undefined),
                    // Resolves to Type::Uint8Array (not InterfaceRef) — the prelude interface exists for method dispatch only.
                    "Uint8Array" => Some(Type::Uint8Array),
                    "unknown" => Some(Type::Unknown),
                    "object" => Some(Type::NonPrimitive),
                    // `any` is rejected in the parser (spec §2.11); resolve to the
                    // poison type so a program that still reaches here doesn't
                    // cascade an "unknown type name `any`" on top of that error.
                    "any" => Some(Type::Error),
                    "never" => Some(Type::Never),
                    _ => None,
                };
                if let Some(prim) = primitive {
                    if !args.is_empty() {
                        self.error(annot.span, ts::type_not_generic(text));
                        return Ok(Type::Error);
                    }
                    return Ok(prim);
                }
                // `Array<T>` is the standard-library spelling of `T[]`; desugar to
                // the same internal `Type::Array` so the two are fully
                // interchangeable (indexing, assignability, method dispatch). The
                // prelude `Array` interface exists for method dispatch only, like
                // `Uint8Array`.
                if text == "Array" {
                    if args.len() != 1 {
                        self.error_with_help(
                            annot.span,
                            ts::type_arguments_required("Array<T>", 1),
                            vec!["write `Array<T>` or equivalently `T[]`".to_string()],
                        );
                        return Ok(Type::Error);
                    }
                    let elem_ty = self.resolve_type(&args[0])?;
                    return Ok(Type::Array(Box::new(elem_ty)));
                }
                // `ReadonlyArray<T>` is likewise the library spelling of `readonly T[]`.
                if text == "ReadonlyArray" {
                    if args.len() != 1 {
                        self.error_with_help(
                            annot.span,
                            ts::type_arguments_required("ReadonlyArray<T>", 1),
                            vec![
                                "write `ReadonlyArray<T>` or equivalently `readonly T[]`"
                                    .to_string(),
                            ],
                        );
                        return Ok(Type::Error);
                    }
                    let elem_ty = self.resolve_type(&args[0])?;
                    return Ok(readonly_of(Type::Array(Box::new(elem_ty))));
                }
                if let Some(sym) = self.lookup_named_type(text) {
                    let package = self.type_package(text);
                    // Identity = the declaring symbol's mangled name; no change
                    // needed here, `mangled_name` carries the public/internal form.
                    let mangled = sym.mangled_name.clone();
                    let shown = display_type_name(text);
                    return Ok(match &sym.kind {
                        TypeKind::NumberEnum { .. } => {
                            if !args.is_empty() {
                                self.error(annot.span, ts::type_not_generic(shown));
                                return Ok(Type::Error);
                            }
                            Type::number_enum(package, text.to_string(), mangled)
                        }
                        TypeKind::StringEnum { .. } => {
                            if !args.is_empty() {
                                self.error(annot.span, ts::type_not_generic(shown));
                                return Ok(Type::Error);
                            }
                            Type::string_enum(package, text.to_string(), mangled)
                        }
                        TypeKind::Interface { generics, .. } => {
                            if args.len() != generics.len() {
                                let written =
                                    generics.select_names(written_type_args(text, generics));
                                let header = self.render_help(
                                    format_definition::format_interface_header(shown, &written),
                                );
                                self.error_with_help(
                                    annot.span,
                                    type_argument_arity_message(
                                        shown,
                                        &written,
                                        written.len(),
                                        true,
                                    ),
                                    vec![header],
                                );
                                return Ok(Type::Error);
                            }
                            let resolved_args: Vec<Type> = args
                                .iter()
                                .map(|a| self.resolve_type(a))
                                .collect::<Result<_, _>>()?;
                            Type::interface_ref(package, text.to_string(), mangled, resolved_args)
                        }
                        TypeKind::Class { generics, .. } => {
                            let generics = generics.clone();
                            let name = text.to_string();
                            return self.resolve_class_reference(
                                ClassName {
                                    display: name.clone(),
                                    package,
                                    name,
                                    mangled,
                                },
                                &generics,
                                args,
                                annot.span,
                            );
                        }
                        // Type-alias use site. Resolution is on-demand (the
                        // body may not be resolved yet) and cycle-aware (a
                        // self / mutual reference mid-resolution yields a lazy
                        // `AliasRef`). That lives in `resolve_alias_reference`,
                        // which needs `&mut self`, so drop the `sym` borrow and
                        // the source-borrowed `text` first.
                        TypeKind::Alias { .. } => {
                            let name = text.to_string();
                            let arg_annots: Vec<TypeAnnotation> = args.clone();
                            let _ = sym;
                            return self.resolve_alias_reference(&name, &arg_annots, annot.span);
                        }
                    });
                }
                if text == "WeakMap" {
                    self.error_with_help(
                        annot.span,
                        ts::cannot_find_name("WeakMap"),
                        vec![
                            "`WeakMap` is not supported".to_string(),
                            "use `Map<K, V>` instead — Submilli has no weak references, so \
                             `WeakMap` would behave identically to `Map`"
                                .to_string(),
                        ],
                    );
                    return Ok(Type::Error);
                }
                if text == "WeakSet" {
                    self.error_with_help(
                        annot.span,
                        ts::cannot_find_name("WeakSet"),
                        vec![
                            "`WeakSet` is not supported".to_string(),
                            "use `Set<T>` instead — Submilli has no weak references, so \
                             `WeakSet` would behave identically to `Set`"
                                .to_string(),
                        ],
                    );
                    return Ok(Type::Error);
                }
                if text == "Date" {
                    self.error_with_help(
                        annot.span,
                        "`Date` is not supported".to_string(),
                        vec![
                            "use `Temporal.Now.instant()` for wall-clock time, or \
                             `Temporal.ZonedDateTime` / `Temporal.Instant` for time values. \
                             `Date` is intentionally out of scope — see Temporal for a \
                             correct, immutable, timezone-aware time API."
                                .to_string(),
                        ],
                    );
                    return Ok(Type::Error);
                }
                if text == "Promise" {
                    let rewrite = match (args.as_slice(), self.short_source(annot.span)) {
                        ([inner], Some(written)) => self
                            .short_source(inner.span)
                            .map(|inner| format!("write `{inner}` instead of `{written}`")),
                        _ => None,
                    };
                    self.error_with_help(
                        annot.span,
                        ts::cannot_find_name("Promise"),
                        vec![
                            "`Promise` is not supported".to_string(),
                            format!(
                                "calls return their value directly: {}",
                                rewrite.unwrap_or_else(
                                    || "write `T` instead of `Promise<T>`".to_string()
                                )
                            ),
                        ],
                    );
                    return Ok(Type::Error);
                }
                if text == "Record" {
                    return self.resolve_record(args, annot.span);
                }
                if let Some(member_ty) = self.enum_member_type(text, args, annot.span) {
                    return Ok(member_ty);
                }
                if self.names_a_value(text) {
                    self.error_with_help(
                        annot.span,
                        ts::value_used_as_type(text),
                        vec![format!("write `typeof {text}` for the type of `{text}`")],
                    );
                    return Ok(Type::Error);
                }
                let suggestion = self.closest_type_name(name);
                let mut help: Vec<String> = suggestion
                    .iter()
                    .map(|name| format!("did you mean `{name}`?"))
                    .collect();
                help.extend(self.package_type_import_help(text));
                let message = match did_you_mean::typescript_suggestion(text, suggestion.as_deref())
                {
                    Some(suggestion) => ts::cannot_find_name_did_you_mean(text, suggestion),
                    None => ts::cannot_find_name(text),
                };
                self.error_with_help(annot.span, message, help);
                Type::Error
            }
            TypeAnnotationKind::Qualified { path, args } => {
                let text: String = path
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<&str>>()
                    .join(".");
                if let Some(sym) = self.lookup_named_type(&text) {
                    let package = self.type_package(&text);
                    let mangled = sym.mangled_name.clone();
                    return Ok(match &sym.kind {
                        TypeKind::NumberEnum { .. } => {
                            if !args.is_empty() {
                                self.error(annot.span, ts::type_not_generic(&text));
                                return Ok(Type::Error);
                            }
                            Type::number_enum(package, text, mangled)
                        }
                        TypeKind::StringEnum { .. } => {
                            if !args.is_empty() {
                                self.error(annot.span, ts::type_not_generic(&text));
                                return Ok(Type::Error);
                            }
                            Type::string_enum(package, text, mangled)
                        }
                        TypeKind::Interface { generics, .. } => {
                            if args.len() != generics.len() {
                                let header = self.render_help(
                                    format_definition::format_interface_header(&text, generics),
                                );
                                self.error_with_help(
                                    annot.span,
                                    type_argument_arity_message(
                                        &text,
                                        generics,
                                        generics.len(),
                                        true,
                                    ),
                                    vec![header],
                                );
                                return Ok(Type::Error);
                            }
                            let resolved_args: Vec<Type> = args
                                .iter()
                                .map(|a| self.resolve_type(a))
                                .collect::<Result<_, _>>()?;
                            Type::interface_ref(package, text, mangled, resolved_args)
                        }
                        TypeKind::Class { generics, .. } => {
                            let generics = generics.clone();
                            return self.resolve_class_reference(
                                ClassName {
                                    display: text.clone(),
                                    package,
                                    name: text,
                                    mangled,
                                },
                                &generics,
                                args,
                                annot.span,
                            );
                        }
                        TypeKind::Alias { .. } => {
                            let arg_annots: Vec<TypeAnnotation> = args.clone();
                            let _ = sym;
                            return self.resolve_alias_reference(&text, &arg_annots, annot.span);
                        }
                    });
                }
                if let Some(member_ty) = self.enum_member_type(&text, args, annot.span) {
                    return Ok(member_ty);
                }
                let Some((root_name, rest)) = path.split_first() else {
                    return Err(
                        super::inference_failure("empty qualified type path").with_span(annot.span)
                    );
                };
                let root = root_name.name.as_str();
                if let Some(ns) = self.namespace_bindings.get(root) {
                    let package_name = ns.members.package_name().to_string();
                    let member_name = rest
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<&str>>()
                        .join(".");
                    if let Some(sym) = ns.members.type_symbol(&member_name).cloned() {
                        return self.resolve_imported_type_symbol(
                            &text,
                            Package(package_name),
                            sym,
                            args,
                            annot.span,
                        );
                    }
                    let help = ns.members.exports_help();
                    self.error_with_help(
                        annot.span,
                        ts::no_exported_namespace_member(
                            format!("\"{package_name}\""),
                            &member_name,
                        ),
                        help,
                    );
                    return Ok(Type::Error);
                }
                let message = if self.lookup_named_type(root).is_some() {
                    ts::type_used_as_namespace(root)
                } else {
                    ts::cannot_find_namespace(root)
                };
                self.error_with_help(annot.span, message, vec![format!("unknown type `{text}`")]);
                Type::Error
            }
            TypeAnnotationKind::Array(elem) => {
                let elem_ty = self.resolve_type(elem)?;
                Type::Array(Box::new(elem_ty))
            }
            TypeAnnotationKind::Tuple(elements) => {
                let resolved: Vec<Type> = elements
                    .iter()
                    .map(|e| self.resolve_type(e))
                    .collect::<Result<_, _>>()?;
                let optional = elements
                    .iter()
                    .rev()
                    .take_while(|e| matches!(e.kind, TypeAnnotationKind::Optional(_)))
                    .count();
                Type::Tuple(crate::types::TupleType {
                    elements: resolved,
                    optional,
                    variadic: None,
                })
            }
            TypeAnnotationKind::Optional(inner) => {
                Type::union(vec![self.resolve_type(inner)?, Type::Undefined])
            }
            TypeAnnotationKind::Readonly(operand) => readonly_of(self.resolve_type(operand)?),
            TypeAnnotationKind::Object { fields, indexes } => {
                let mut resolved: std::collections::BTreeMap<String, crate::ObjectField> =
                    std::collections::BTreeMap::new();
                for field in fields {
                    if is_reserved_object_field(&field.name.name) {
                        self.error(
                            field.name.span,
                            super::reserved::reserved_field_message(&field.name.name),
                        );
                        return Ok(Type::Error);
                    }
                    let ty = self.resolve_type(&field.ty)?;
                    if let Some(expected) = override_field_signature(&field.name.name)
                        && !super::assignable(&ty, &expected, self.resolver())
                    {
                        self.error(
                            field.name.span,
                            format!(
                                "field `{}` must have type `{}` (got `{}`)",
                                field.name.name, expected, ty,
                            ),
                        );
                        return Ok(Type::Error);
                    }
                    resolved
                        .entry(field.name.name.clone())
                        .or_insert(crate::ObjectField {
                            ty,
                            optional: field.optional,
                            readonly: field.readonly,
                            method: field.method,
                        });
                }
                let indexes = self.resolve_index_signatures(indexes)?;
                self.check_index_fields(&resolved, &indexes, annot.span)?;
                let (index, more_indexes) = crate::split_index_signatures(indexes);
                Type::Object {
                    more_indexes,
                    index,
                    fields: resolved,
                }
            }
            TypeAnnotationKind::Function {
                generics,
                params,
                return_type,
            } => {
                let own = self.push_function_type_generics(generics)?;
                let resolved = self.resolve_function_annotation(params, return_type);
                if own.is_some() {
                    self.pop_body_generics();
                }
                let mut resolved = resolved?;
                if let (Some(own), Type::Function { generics: slot, .. }) = (own, &mut resolved) {
                    *slot = own;
                }
                resolved
            }
            TypeAnnotationKind::Union(members) => {
                let resolved: Vec<Type> = members
                    .iter()
                    .map(|m| self.resolve_type(m))
                    .collect::<Result<_, _>>()?;
                Type::union(resolved)
            }
            TypeAnnotationKind::TemplateLiteral {
                parts,
                substitutions,
            } => {
                let mut holes = Vec::new();
                for annotation in substitutions {
                    let ty = self.resolve_type(annotation)?;
                    let ty = super::records::finite_string_keys(&ty, self.resolver())
                        .map_or(ty.clone(), |keys| {
                            Type::union(keys.into_iter().map(Type::StringLiteral).collect())
                        });
                    if !valid_template_hole(&ty) && !matches!(ty.peel(), Type::Error) {
                        self.error_with_help(
                            annotation.span,
                            ts::type_not_assignable(
                                &ty,
                                "string | number | bigint | boolean | null | undefined",
                            ),
                            vec![
                                "template substitution must be string, number, bigint, \
                                 boolean, null, or undefined"
                                    .to_string(),
                            ],
                        );
                    }
                    holes.push(ty);
                }
                let template = Type::TemplateLiteral {
                    parts: parts.clone(),
                    substitutions: holes,
                };
                crate::property_keys::normalize_template(template, &mut self.type_limits.budget())
                    .map_err(super::type_limit_at(annot.span))?
            }
            TypeAnnotationKind::StringLiteral(s) => Type::StringLiteral(s.clone()),
            TypeAnnotationKind::NumberLiteral(v) => Type::NumberLiteral(*v),
            TypeAnnotationKind::BigIntLiteral(digits) => crate::types::bigint_literal_type(digits),
            TypeAnnotationKind::BooleanLiteral(b) => Type::BooleanLiteral(*b),
            TypeAnnotationKind::KeyOf(operand) => self.resolve_keyof(operand)?,
            TypeAnnotationKind::IndexedAccess { object, index } => {
                self.resolve_indexed_access(object, index)?
            }
            TypeAnnotationKind::TypeOf { path } => self.resolve_typeof(path)?,
        })
    }

    /// A function type annotation's parameters and return type.
    fn resolve_function_annotation(
        &mut self,
        params: &[crate::TypeAnnotationField],
        return_type: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        self.report_duplicate_params(params.iter().map(|f| &f.name));
        // A function type is a signature, whose type queries take no
        // narrowing, as tsc gives each signature its own flow.
        let in_flow = std::mem::replace(&mut self.type_queries_see_narrowing, false);
        let resolved = params
            .iter()
            .map(|f| {
                self.resolve_type(&f.ty)
                    .map(|ty| crate::ObjectField::widen_optional(f.optional, ty))
            })
            .collect::<Result<Vec<Type>, _>>()
            // The return position is the one place `void` belongs.
            .and_then(|params| Ok((params, self.resolve_type(return_type)?)));
        self.type_queries_see_narrowing = in_flow;
        let (resolved_params, resolved_ret) = resolved?;
        let has_rest = params.last().is_some_and(|f| f.rest);
        let resolved_function = Type::Function {
            generics: Default::default(),
            params: resolved_params,
            ret: Box::new(resolved_ret),
            // Predicate types not supported in function-type annotations (only in function/arrow bodies).
            predicate: None,
            has_rest,
            optional: params
                .iter()
                .rev()
                .skip_while(|p| p.rest)
                .take_while(|p| p.optional)
                .count(),
        };
        Ok(resolved_function)
    }

    /// Brings a function type's own type parameters into scope for its
    /// parameters, return type and bounds, and returns them resolved; `None`
    /// when it has none. A name that shadows a type parameter already in
    /// scope is renamed, so the function type's `TypeVar`s differ from every
    /// type parameter around it (the `Type::Function` bound-name contract).
    /// Pop with [`Self::pop_body_generics`] when this returns `Some`.
    pub(super) fn push_function_type_generics(
        &mut self,
        annotations: &[crate::TypeParameterAnnotation],
    ) -> Result<Option<crate::GenericParameters>, CompilerFailure> {
        if annotations.is_empty() {
            return Ok(None);
        }
        let mut names = Vec::with_capacity(annotations.len());
        let mut frame = std::collections::BTreeMap::new();
        for annotation in annotations {
            let name = self.fresh_function_type_parameter(&annotation.name, &names);
            frame.insert(annotation.name.clone(), Type::TypeVar(name.clone()));
            names.push(name);
        }
        let mut parameters = crate::GenericParameters::unconstrained(names);
        self.generics_in_scope.push(parameters.clone());
        self.body_instantiations.push(frame);
        for (annotation, name) in annotations.iter().zip(parameters.names.clone()) {
            if let Some(constraint) = &annotation.constraint {
                match self.resolve_type(constraint) {
                    Ok(bound) => {
                        parameters.constraints.insert(name, bound);
                    }
                    Err(failure) => {
                        self.pop_body_generics();
                        return Err(failure);
                    }
                }
            }
        }
        if let Some(frame) = self.generics_in_scope.last_mut() {
            *frame = parameters.clone();
        }
        Ok(Some(parameters))
    }

    /// `typeof x` — the type of the value `x`, read from the value namespace.
    ///
    /// Locals shadow globals, as everywhere else. A dotted path walks object fields
    /// from the root value, which is what makes `typeof o.k` work.
    fn resolve_typeof(&mut self, path: &[crate::Ident]) -> Result<Type, CompilerFailure> {
        let (root_span, rest) = path
            .split_first()
            .ok_or_else(|| super::inference_failure("empty typeof path"))?;
        let name = root_span.name.clone();

        let Some(declared) = self.lookup_value_type(&name) else {
            return Ok(self.typeof_type_name(root_span, rest));
        };

        // Each step reads the narrowed type of the path so far, so a root
        // narrowed to one member of a union reads that member's field.
        let mut ty = self.narrowed_query_type(root_span, &[]).unwrap_or(declared);
        for (index, seg) in rest.iter().enumerate() {
            let field = seg.name.clone();
            let Some(next) = self.field_type_of(&ty, &field, seg.span)? else {
                self.error(seg.span, self.property_does_not_exist(&ty, &field));
                return Ok(Type::Error);
            };
            ty = self
                .narrowed_query_type(root_span, &rest[..=index])
                .unwrap_or(next);
        }
        Ok(ty)
    }

    /// The type a narrowing in scope gives `root.rest…`, which a type query
    /// takes as TypeScript does where it runs: `typeof x.p` under
    /// `x.p === "A"` is `"A"`. A signature's takes none, as its function may
    /// run elsewhere.
    fn narrowed_query_type(&self, root: &crate::Ident, rest: &[crate::Ident]) -> Option<Type> {
        if !self.type_queries_see_narrowing {
            return None;
        }
        let binding = match self.scopes.get(&root.name) {
            Some(entry) => super::narrowing::BindingId::Local {
                name: root.name.clone(),
                decl_scope: entry.decl_scope,
            },
            None => super::narrowing::BindingId::Global(
                self.top_symbols.get(&root.name)?.mangled_name.clone(),
            ),
        };
        let path = super::narrowing::ReferencePath {
            root: binding,
            chain: rest
                .iter()
                .map(|segment| super::narrowing::PathElem::Field(segment.name.clone()))
                .collect(),
        };
        self.narrowed_read(path).map(|(_, ty)| ty)
    }

    /// `typeof` whose root names no value. An enum member reads as its enum, as
    /// `E.A` does in an expression; a class or a whole enum is a type, not a
    /// value, so there is nothing for `typeof` to take.
    /// Whether `name` is a value here, bound yet or not.
    fn names_a_value(&self, name: &str) -> bool {
        self.lookup_value_type(name).is_some()
            || self.is_later_global(name)
            || self.ast.top_level.iter().any(|id| {
                matches!(
                    self.ast.try_stmt(*id).map(|stmt| &stmt.kind),
                    Ok(crate::StmtKind::Let { name: declared, .. }
                        | crate::StmtKind::Const { name: declared, .. }
                        | crate::StmtKind::Function { name: declared, .. })
                    if declared.name == name
                )
            })
    }

    /// The name `annot` is, when it names a value and no type.
    pub(super) fn value_only_name<'n>(&self, annot: &'n TypeAnnotation) -> Option<&'n str> {
        let TypeAnnotationKind::Name { name, .. } = &annot.kind else {
            return None;
        };
        let name = name.name.as_str();
        (name != "undefined" && self.lookup_named_type(name).is_none() && self.names_a_value(name))
            .then_some(name)
    }

    fn typeof_type_name(&mut self, root: &crate::Ident, rest: &[crate::Ident]) -> Type {
        let name = &root.name;
        let Some(sym) = self.lookup_named_type(name) else {
            // TypeScript also reads a value declared later, or inside its own
            // annotation.
            let sentence = (!self.names_a_value(name)).then(|| ts::cannot_find_name(name));
            self.error_with_fact(
                root.span,
                sentence,
                "`typeof` names a value declared before the annotation: a binding can't name its \
                 own type, nor a parameter its own signature's"
                    .to_string(),
                vec![],
            );
            return Type::Error;
        };
        let mangled = sym.mangled_name.clone();
        match (TypeofRoot::of(&sym.kind), rest) {
            (TypeofRoot::Enum { numeric, variants }, [member])
                if variants.contains(&member.name) =>
            {
                let package = self.type_package(name);
                if numeric {
                    Type::number_enum(package, name.clone(), mangled)
                } else {
                    Type::string_enum(package, name.clone(), mangled)
                }
            }
            (TypeofRoot::Enum { .. }, [member]) => {
                self.error_with_help(
                    member.span,
                    ts::property_does_not_exist(
                        &member.name,
                        format!("typeof {}", display_type_name(name)),
                    ),
                    vec![format!(
                        "no variant `{}` on enum `{}`",
                        member.name,
                        display_type_name(name)
                    )],
                );
                Type::Error
            }
            (TypeofRoot::Enum { .. }, [member, field, ..]) => {
                self.error_with_help(
                    field.span,
                    ts::property_does_not_exist(
                        &field.name,
                        format!("{}.{}", display_type_name(name), member.name),
                    ),
                    vec!["`typeof` of a path past an enum member is not supported".to_string()],
                );
                Type::Error
            }
            (root_kind, _) => {
                self.reject_typeof_of_type(root, &root_kind);
                Type::Error
            }
        }
    }

    /// `typeof` of a name that is only a type: a whole enum, a class, or another
    /// named type.
    fn reject_typeof_of_type(&mut self, root: &crate::Ident, kind: &TypeofRoot) {
        let name = display_type_name(&root.name);
        let (what, help) = match kind {
            TypeofRoot::Enum { .. } => (
                "an enum type",
                format!("write `{name}` for one of its values, or `typeof {name}.<variant>`"),
            ),
            TypeofRoot::Class => (
                "a class",
                format!("write `{name}` for an instance; a class has no constructor type"),
            ),
            TypeofRoot::OtherType => ("a type", format!("write `{name}` itself")),
        };
        self.error_with_help(
            root.span,
            format!("`{name}` is {what}, not a value, so `typeof` has no type to take"),
            vec![help],
        );
    }

    /// The declared type of a value, locals shadowing globals.
    pub(super) fn lookup_value_type(&self, name: &str) -> Option<Type> {
        if let Some(local) = self.scopes.get(name) {
            return Some(local.ty.clone());
        }
        // A later declaration is bound only once a function body uses it, so a
        // type query above it is unsupported (TypeScript accepts one).
        if self.is_later_global(name) {
            return None;
        }
        let Some(symbol) = self.top_symbols.get(name) else {
            return (name == "undefined").then_some(Type::Undefined);
        };
        Some(match &symbol.kind {
            crate::ValueKind::Let { ty, .. } | crate::ValueKind::Const { ty, .. } => ty.clone(),
            crate::ValueKind::Function { .. } => {
                let signatures = symbol
                    .kind
                    .function_signatures()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|sig| Type::Function {
                        generics: sig.generics,
                        params: sig
                            .params
                            .iter()
                            .map(super::expr::callable_parameter_type)
                            .collect(),
                        ret: Box::new(sig.ret),
                        predicate: sig.predicate.map(Box::new),
                        has_rest: sig.params.last().is_some_and(|p| p.rest),
                        optional: crate::package_declaration::optional_parameter_count(&sig.params),
                    })
                    .collect::<Vec<_>>();
                if signatures.len() == 1 {
                    signatures.into_iter().next().unwrap()
                } else {
                    Type::intersection(signatures)
                }
            }
        })
    }

    /// One field read for a `typeof a.b` path. Object types carry their fields
    /// directly; an interface's is instantiated with the type arguments `ty`
    /// gives it: `typeof x.p` on `x: I<"A">` is `"A"`.
    fn field_type_of(
        &self,
        ty: &Type,
        field: &str,
        span: crate::Span,
    ) -> Result<Option<Type>, CompilerFailure> {
        Ok(match ty.peel() {
            Type::Object { fields, .. } => fields
                .get(field)
                .map(crate::types::ObjectField::read_ty)
                .or_else(|| {
                    self.resolver()
                        .index_for_name(ty, field)
                        .map(|index| index.read_ty())
                }),
            Type::InterfaceRef { .. } => {
                let Some((sig, bindings, _, _)) = self.lookup_interface_property(ty, field) else {
                    return Ok(None);
                };
                let declared =
                    super::generic::substitute_typevars(&sig.ty, &bindings, &self.type_limits)
                        .map_err(super::type_limit_at(span))?;
                Some(crate::ObjectField::widen_optional(sig.optional, declared))
            }
            _ => None,
        })
    }

    /// `keyof T`: for a concrete `T` the union of its member names, as
    /// [`utility_types::keyof_type`](super::utility_types::keyof_type) reads
    /// them; over a type parameter the symbolic [`Type::KeyOf`], which
    /// instantiation evaluates.
    fn resolve_keyof(&mut self, operand: &TypeAnnotation) -> Result<Type, CompilerFailure> {
        let resolved = self.resolve_type(operand)?;
        // Over a type parameter the key set is unknown until instantiation,
        // and over a later declaration until its members are bound.
        if let Some(ty) = self.defer_if_pending(
            "keyof",
            std::slice::from_ref(&resolved),
            operand.span,
            || Type::KeyOf(Box::new(resolved.clone())),
        ) {
            return Ok(ty);
        }
        if super::utility_types::holds_type_parameter(&resolved) {
            return Ok(Type::KeyOf(Box::new(resolved)));
        }
        if let Some(keys) = super::utility_types::keyof_type(&resolved, self.resolver()) {
            return Ok(keys);
        }
        if !matches!(resolved.peel(), Type::Error) {
            self.error(
                operand.span,
                format!("`keyof` needs an object type or interface, got `{resolved}`"),
            );
        }
        Ok(Type::Error)
    }

    /// `T[K]`: the type of `T`'s property `K`, as tsc computes it. A type
    /// computation, not a read: `Record<string, V>[string]` is `V`.
    fn resolve_indexed_access(
        &mut self,
        object: &TypeAnnotation,
        index: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        let object_ty = self.resolve_type(object)?;
        let index_ty = self.resolve_type(index)?;
        let operands = [object_ty.clone(), index_ty.clone()];
        if let Some(ty) = self.defer_if_pending("T[K]", &operands, index.span, || {
            Type::indexed_access(object_ty.clone(), index_ty.clone())
        }) {
            return Ok(ty);
        }
        // Over a type parameter the property is unknown until instantiation.
        if super::utility_types::holds_type_parameter(&object_ty)
            || super::utility_types::holds_type_parameter(&index_ty)
        {
            // Its key is checked against `keyof T` with the other written
            // constraints (`check_named_type_constraints`).
            return Ok(Type::indexed_access(object_ty, index_ty));
        }
        let property =
            match super::utility_types::index_access_type(&object_ty, &index_ty, self.resolver()) {
                Ok(ty) => ty,
                Err(message) => {
                    self.error(index.span, message);
                    return Ok(Type::Error);
                }
            };
        self.settle_written_form(property, "T[K]", index.span)
    }

    /// A form's evaluation where it is written. One still naming a later
    /// declaration stays lazy and is checked once every declaration is bound;
    /// one naming the declaration being bound (`interface J { b: I["a"] }`
    /// with `I["a"]` being `J["b"]`) is a cycle; any other is evaluated to the
    /// end, reporting why it has none.
    pub(super) fn settle_written_form(
        &mut self,
        ty: Type,
        operator: &str,
        span: crate::Span,
    ) -> Result<Type, CompilerFailure> {
        let mut current = ty;
        let mut seen = Vec::new();
        loop {
            if let Some(ty) =
                self.defer_if_pending(operator, std::slice::from_ref(&current), span, || {
                    current.clone()
                })
            {
                return Ok(ty);
            }
            // Follow a chain of forms (`I["a"]` is `J["b"]`, which is
            // `K["c"]`) one step at a time, so one reaching the declaration
            // being bound is reported as the cycle it is.
            let Some(step) = super::utility_types::evaluate_step(&current, self.resolver()) else {
                return self.normalize_at(&current, span);
            };
            if seen.contains(&current) {
                self.error(span, super::utility_types::refers_to_itself(&current));
                return Ok(Type::Error);
            }
            seen.push(current);
            match step {
                Ok(next) => current = next,
                Err(reason) => {
                    self.error(span, reason);
                    return Ok(Type::Error);
                }
            }
        }
    }
}

impl Inferer<'_> {
    /// The member literal type a qualified type `E.A` names, when `E` is an
    /// enum: `Some(Type::Error)` after reporting a member `E` doesn't have.
    fn enum_member_type(
        &mut self,
        text: &str,
        args: &[TypeAnnotation],
        span: crate::Span,
    ) -> Option<Type> {
        let (enum_text, member) = text.rsplit_once('.')?;
        let sym = self.lookup_named_type(enum_text)?;
        let mangled = sym.mangled_name.clone();
        let package = self.type_package(enum_text);
        let enum_ty = match &sym.kind {
            TypeKind::NumberEnum { .. } => Type::number_enum(package, enum_text, mangled),
            TypeKind::StringEnum { .. } => Type::string_enum(package, enum_text, mangled),
            _ => return None,
        };
        let variants = super::comparable::enum_variant_values(&sym.kind)?;
        let shown = display_type_name(enum_text);
        if !args.is_empty() {
            self.error_with_help(
                span,
                ts::type_not_generic(member),
                vec![format!(
                    "enum member `{shown}.{member}` is not a generic type"
                )],
            );
            return Some(Type::Error);
        }
        let Some((_, value)) = variants.iter().find(|(name, _)| name == member) else {
            let help =
                super::expr::enum_variant_help(enum_text, variants.iter().map(|(name, _)| name));
            self.error_with_help(span, ts::no_exported_namespace_member(shown, member), help);
            return Some(Type::Error);
        };
        Some(enum_ty.with_enum_member(member, value.clone(), variants.len()))
    }
}

/// What a `typeof` root that names no value names instead.
enum TypeofRoot {
    Enum {
        numeric: bool,
        variants: Vec<String>,
    },
    Class,
    OtherType,
}

impl TypeofRoot {
    fn of(kind: &TypeKind) -> Self {
        match kind {
            TypeKind::NumberEnum { variants, .. } => TypeofRoot::Enum {
                numeric: true,
                variants: variants.iter().map(|(v, _)| v.clone()).collect(),
            },
            TypeKind::StringEnum { variants, .. } => TypeofRoot::Enum {
                numeric: false,
                variants: variants.iter().map(|(v, _)| v.clone()).collect(),
            },
            TypeKind::Class { .. } => TypeofRoot::Class,
            _ => TypeofRoot::OtherType,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::test_support::{run, run_with_packages};
    use crate::{
        Dispatch, PackageDeclaration, Param, Span, Type, TypeKind, TypeSymbol, ValueKind,
        ValueSymbol,
    };

    fn namespace_type_test_package() -> PackageDeclaration {
        let mut package = PackageDeclaration::with_package("test:ns");
        let search_result = TypeSymbol {
            name: "SearchResult".to_string(),
            mangled_name: crate::mangle::package_symbol("test:ns", "SearchResult"),
            declaration_span: Span::at(crate::FileId(0)),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                more_indexes: Vec::new(),
                index: None,
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            },
            type_only: false,
        };
        let box_type = TypeSymbol {
            name: "Box".to_string(),
            mangled_name: crate::mangle::package_symbol("test:ns", "Box"),
            declaration_span: Span::at(crate::FileId(0)),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                more_indexes: Vec::new(),
                index: None,
                generics: crate::GenericParameters::unconstrained(vec!["T".to_string()]),
                methods: BTreeMap::new(),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: None,
            },
            type_only: false,
        };
        let result_list = TypeSymbol {
            name: "ResultList".to_string(),
            mangled_name: crate::mangle::package_symbol("test:ns", "ResultList"),
            declaration_span: Span::at(crate::FileId(0)),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty: Type::Array(Box::new(Type::interface_ref(
                    crate::Package("test:ns".to_string()),
                    "SearchResult",
                    crate::mangle::package_symbol("test:ns", "SearchResult"),
                    Vec::new(),
                ))),
                doc: None,
            },
            type_only: false,
        };
        package
            .types
            .insert("SearchResult".to_string(), search_result.clone());
        package.types.insert("Box".to_string(), box_type);
        package.types.insert("ResultList".to_string(), result_list);
        package.values.insert(
            "searchJson".to_string(),
            ValueSymbol {
                name: "searchJson".to_string(),
                mangled_name: crate::mangle::package_symbol("test:ns", "searchJson"),
                declaration_span: Span::at(crate::FileId(0)),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: Default::default(),
                    params: vec![Param::new("query", Type::String)],
                    ret: Type::Array(Box::new(Type::interface_ref(
                        crate::Package("test:ns".to_string()),
                        "SearchResult",
                        search_result.mangled_name,
                        Vec::new(),
                    ))),
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        package
    }

    #[test]
    fn qualified_unknown_type_diagnoses() {
        let (_ta, diags) = run("function main(x: NoSuchNs.Foo): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Cannot find namespace 'NoSuchNs'.")),
            "expected unknown-type diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn qualified_three_level_unknown_diagnoses() {
        let (_ta, diags) = run("function main(x: Foo.Bar.Baz): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Cannot find namespace 'Foo'.")),
            "expected three-level unknown-type diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn namespace_imported_interface_type_resolves() {
        let package = namespace_type_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(): void {
                 const r: ns.SearchResult[] = ns.searchJson("hello");
               }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn namespace_imported_generic_interface_arity_diagnoses() {
        let package = namespace_type_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(x: ns.Box): void { }"#,
            &[&package],
        );
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Generic type 'ns.Box<T>' requires 1 type argument(s).")),
            "expected arity diagnostic, got: {diags:?}",
        );
        assert!(
            diags
                .iter()
                .flat_map(|d| d.help.iter())
                .any(|h| h.contains("interface ns.Box<T>")),
            "expected qualified interface header, got: {diags:?}",
        );
    }

    #[test]
    fn namespace_imported_alias_type_resolves() {
        let package = namespace_type_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(xs: ns.ResultList): void { }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn namespace_imported_missing_type_diagnoses_exports() {
        let package = namespace_type_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(x: ns.Missing): void { }"#,
            &[&package],
        );
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Namespace '\"test:ns\"' has no exported member 'Missing'.")),
            "expected namespace type diagnostic, got: {diags:?}",
        );
        assert!(
            diags
                .iter()
                .flat_map(|d| d.help.iter())
                .any(|h| h.contains("`SearchResult`") && h.contains("`searchJson`")),
            "expected mixed namespace export help, got: {diags:?}",
        );
    }

    #[test]
    fn named_imported_type_still_resolves() {
        let package = namespace_type_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import { SearchResult, searchJson } from "test:ns";
               function main(): void {
                 const r: SearchResult[] = searchJson("hello");
               }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn generic_interface_annotation_resolves_with_args() {
        let (ta, diags) = run("interface Foo<T> { x: T; } \
             function main(f: Foo<number>): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("main").unwrap().kind {
            ValueKind::Function { params, .. } => match &params[0].ty {
                Type::InterfaceRef { name, args, .. } => {
                    assert_eq!(name, "Foo");
                    assert_eq!(args, &[Type::Number]);
                }
                other => panic!("expected InterfaceRef, got {other:?}"),
            },
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn generic_interface_arity_too_few_diagnoses() {
        let (_ta, diags) = run("interface Foo<T, U> { x: T; y: U; } \
             function main(f: Foo<number>): void { }");
        let msg = &diags[0].message;
        assert!(
            msg.contains("Generic type 'Foo<T, U>' requires 2 type argument(s)."),
            "unexpected message: {msg}"
        );
        assert!(
            diags[0]
                .help
                .iter()
                .any(|h| h.contains("interface Foo<T, U>")),
            "expected help with interface header, got {:?}",
            diags[0].help
        );
    }

    #[test]
    fn generic_interface_arity_too_many_diagnoses() {
        let (_ta, diags) = run("interface Foo<T> { x: T; } \
             function main(f: Foo<number, string>): void { }");
        let msg = &diags[0].message;
        assert!(
            msg.contains("Generic type 'Foo<T>' requires 1 type argument(s)."),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn generic_interface_missing_args_diagnoses() {
        let (_ta, diags) = run("interface Foo<T> { x: T; } \
             function main(f: Foo): void { }");
        let msg = &diags[0].message;
        assert!(
            msg.contains("Generic type 'Foo<T>' requires 1 type argument(s)."),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn args_on_non_generic_interface_diagnoses() {
        let (_ta, diags) = run("interface Foo { } \
             function main(f: Foo<number>): void { }");
        let msg = &diags[0].message;
        assert!(
            msg.contains("Type 'Foo' is not generic."),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn args_on_primitive_diagnoses() {
        let (_ta, diags) = run("function main(x: number<string>): void { }");
        let msg = &diags[0].message;
        assert!(
            msg.contains("Type 'number' is not generic."),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn generic_interface_propagates_inner_unknown() {
        let (_ta, diags) = run("interface Foo<T> { x: T; } \
             function main(f: Foo<unknown_type>): void { }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Cannot find name 'unknown_type'.")),
            "expected unknown-type diagnostic, got: {diags:?}"
        );
    }

    #[test]
    fn generic_interface_nested_args_resolve() {
        let (ta, diags) = run("interface Foo<T> { x: T; } \
             function main(f: Foo<number[]>): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        if let ValueKind::Function { params, .. } = &reg.values.get("main").unwrap().kind {
            match &params[0].ty {
                Type::InterfaceRef { args, .. } => {
                    assert_eq!(args, &[Type::Array(Box::new(Type::Number))]);
                }
                other => panic!("expected InterfaceRef, got {other:?}"),
            }
        }
    }

    #[test]
    fn array_generic_spelling_desugars_to_array() {
        // `Array<number>` resolves to the identical internal type as `number[]`.
        let (_ta, diags) = run("function main(): void { const a: Array<number> = [1]; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn array_generic_spelling_param_resolves_to_array() {
        let (ta, diags) = run("function f(a: Array<number>): void { } function main(): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { params, .. } => {
                assert_eq!(params[0].ty, Type::Array(Box::new(Type::Number)));
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn array_generic_spelling_wrong_arity_diagnoses() {
        let (_ta, diags) = run("function main(): void { const a: Array<number, string> = []; }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Generic type 'Array<T>' requires 1 type argument(s).")),
            "expected arity diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn generic_interface_type_var_arg_resolves() {
        let (ta, diags) = run("interface Foo<T> { x: T; } \
             function f<T>(a: Foo<T>): void { } \
             function main(): void { }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { params, .. } => match &params[0].ty {
                Type::InterfaceRef { name, args, .. } => {
                    assert_eq!(name, "Foo");
                    assert_eq!(args.len(), 1);
                    assert!(
                        matches!(&args[0], Type::TypeVar(n) if n == "T"),
                        "expected TypeVar(T), got {:?}",
                        args[0],
                    );
                }
                other => panic!("expected InterfaceRef, got {other:?}"),
            },
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn unknown_type_in_param_diagnoses() {
        let (ta, diags) = run("function f(a: foo): void { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'foo'.");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { params, .. } => {
                assert_eq!(params, &[Param::new("a", Type::Error)]);
            }
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn unknown_type_in_return_diagnoses() {
        let (ta, diags) = run("function f(): foo { }");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'foo'.");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("f").unwrap().kind {
            ValueKind::Function { ret, .. } => assert_eq!(*ret, Type::Error),
            _ => panic!("expected Function"),
        }
    }

    #[test]
    fn unknown_type_in_let_diagnoses() {
        let (ta, diags) = run("let x: foo = 1;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'foo'.");
        let reg = PackageDeclaration::from_typed_ast(&ta);
        match &reg.values.get("x").unwrap().kind {
            ValueKind::Let { ty, .. } => assert_eq!(*ty, Type::Error),
            _ => panic!("expected Let"),
        }
    }

    // self-referential / forward / mutually-recursive types
    // resolve without an `unknown type` diagnostic, and the cycle
    // detector terminates (the test completing at all proves no hang).

    #[test]
    fn self_referential_interface_resolves() {
        let (_ta, diags) = run("interface Node { value: number; next: Node | null; } \
             function main(): void { const n: Node | null = null; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn keyof_interface_accepts_a_member_name() {
        let (_ta, diags) = run("interface P { a: number; b: number; } type K = keyof P; \
             function main(): void { const k: K = \"a\"; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// The point of `keyof`: a name that is not a member is rejected, so the type is
    /// genuinely narrowed rather than widened to `string`.
    #[test]
    fn keyof_interface_rejects_a_name_that_is_not_a_member() {
        let (_ta, diags) = run("interface P { a: number; b: number; } type K = keyof P; \
             function main(): void { const k: K = \"zzz\"; }");
        assert!(!diags.is_empty(), "`zzz` is not a key of `P`");
    }

    #[test]
    fn keyof_object_type_accepts_a_member_name() {
        let (_ta, diags) = run("type O = { x: number; y: string }; \
             function main(): void { const k: keyof O = \"y\"; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// TypeScript counts methods as members, and the two maps are kept separately.
    #[test]
    fn keyof_includes_method_names() {
        let (_ta, diags) = run("interface I { a: number; m(): void; } \
             function main(): void { const k: keyof I = \"m\"; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// `keyof` of a type with no members is `never`, as in TypeScript.
    #[test]
    fn keyof_of_an_empty_interface_is_never() {
        let (_ta, diags) = run("interface Empty {} \
             function main(): void { const k: keyof Empty = \"x\"; }");
        assert!(
            diags.iter().any(|d| d.message.contains("never")),
            "expected a `never` mismatch: {diags:?}"
        );
    }

    #[test]
    fn keyof_binds_tighter_than_array_suffix() {
        let (_ta, diags) = run("interface P { a: number; } type KS = (keyof P)[]; \
             function main(): void { const ks: KS = [\"a\"]; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn keyof_of_a_primitive_reads_its_interface() {
        // As in tsc, `keyof number` is the keys of `Number`, so `"x"` is
        // rejected and `"toFixed"` accepted.
        let (_ta, diags) = run("function main(): void { const k: keyof number = \"x\"; }");
        assert!(
            diags.iter().any(|d| d.message.contains("Type '\"x\"' is not assignable to type '\"toExponential\" | \"toFixed\" | \"toJson\" | \"toPrecision\" | \"toString\" | \"valueOf\"'.")),
            "expected `\"x\"` rejected: {diags:?}"
        );
        let (_ta, diags) = run("function main(): void { const k: keyof number = \"toFixed\"; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// `keyof` is contextual, not reserved — TypeScript allows it as an identifier.
    #[test]
    fn keyof_is_still_usable_as_an_identifier() {
        let (_ta, diags) = run("function main(): void { const keyof: number = 1; \
             const o = { keyof: 2 }; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn self_referential_type_alias_resolves() {
        let (_ta, diags) = run("type Node = { value: number; next: Node | null }; \
             function main(): void { const n: Node | null = null; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn forward_referenced_alias_resolves_regardless_of_order() {
        // `A` references `B` declared after it — order-independent now.
        let (_ta, diags) = run("type A = B[]; type B = number; \
             function main(): void { const a: A = [1, 2]; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn mutually_recursive_interfaces_resolve() {
        let (_ta, diags) = run("interface Branch { leaf: Leaf | null; } \
             interface Leaf { value: number; parent: Branch | null; } \
             function main(): void { const b: Branch | null = null; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn recursive_union_alias_resolves() {
        let (_ta, diags) = run("type Json = number | string | Json[]; \
             function main(): void { const j: Json[] = [1, \"x\"]; }");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn degenerate_self_cycle_terminates() {
        // `type A = A` is degenerate but must not hang the resolver.
        let (_ta, _diags) = run("type A = A; function main(): void { }");
    }

    /// A package exporting a generic class — the shape the built-in Map/Set
    /// flip produces, exercised here independently of user-class syntax.
    fn generic_class_test_package() -> PackageDeclaration {
        use crate::MethodSig;
        let mut package = PackageDeclaration::with_package("test:ns");
        let mangled = crate::mangle::package_symbol("test:ns", "Crate");
        let t = || Type::TypeVar("T".to_string());
        let mut methods = BTreeMap::new();
        methods.insert(
            "get".to_string(),
            MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: Vec::new(),
                ret: t(),
                predicate: None,
                doc: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            },
        );
        methods.insert(
            "put".to_string(),
            MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![Param::new("v", t())],
                ret: Type::Void,
                predicate: None,
                doc: None,
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            },
        );
        package.types.insert(
            "Crate".to_string(),
            TypeSymbol {
                name: "Crate".to_string(),
                mangled_name: mangled,
                declaration_span: Span::at(crate::FileId(0)),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: crate::GenericParameters::unconstrained(vec!["T".to_string()]),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods,
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: vec![Param::new("v", t())],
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
        package
    }

    #[test]
    fn package_generic_class_resolves_and_substitutes() {
        let package = generic_class_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import { Crate } from "test:ns";
               function main(): void {
                 const c = new Crate("x");
                 const s: string = c.get();
                 c.put(s + "!");
                 const explicit: Crate<number> = new Crate<number>(1);
                 const n: number = explicit.get() + 1;
               }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn package_generic_class_arity_diagnoses_with_header() {
        let package = generic_class_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(x: ns.Crate): void { }"#,
            &[&package],
        );
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Generic type 'ns.Crate<T>' requires 1 type argument(s).")),
            "expected arity diagnostic, got: {diags:?}",
        );
        assert!(
            diags
                .iter()
                .flat_map(|d| d.help.iter())
                .any(|h| h.contains("class ns.Crate<T>")),
            "expected class header help, got: {diags:?}",
        );
    }

    #[test]
    fn package_generic_class_instanceof_bare_name() {
        let package = generic_class_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import { Crate } from "test:ns";
               function main(u: unknown): void {
                 if (u instanceof Crate) {
                   const inner: unknown = u.get();
                 }
               }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn package_generic_class_void_type_arg_is_value_backed() {
        let package = generic_class_test_package();
        let (_ta, diags) = run_with_packages(
            r#"import { Crate } from "test:ns";
               function main(x: Crate<void> | null): void { }"#,
            &[&package],
        );
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }
}

#[cfg(test)]
mod invariant_tests {
    use super::*;
    #[test]
    fn empty_type_paths_are_internal_errors() {
        super::super::test_support::with_inferer(|tc| {
            assert!(matches!(
                tc.resolve_typeof(&[]),
                Err(CompilerFailure::Internal { .. })
            ));
            let annotation = crate::TypeAnnotation {
                kind: crate::TypeAnnotationKind::Qualified {
                    path: Vec::new(),
                    args: Vec::new(),
                },
                span: crate::Span::at(crate::FileId(0)),
            };
            assert!(matches!(
                tc.resolve_type_inner(&annotation),
                Err(CompilerFailure::Internal { .. })
            ));
        });
    }
}

/// Whether a form over a type parameter may fill a template hole, as tsc
/// decides from its constraint: a string mapping always (`on${Capitalize<K>}`),
/// a filter of a valid hole (`id_${Extract<keyof T, string>}`), and `T[K]` or
/// `ReturnType<F>` as leniently as a bare `T`. An object utility
/// (`Partial<T>`), a parameter list and a bare `keyof T`, which may hold a
/// `symbol`, may not.
fn valid_form_hole(form: &Type) -> bool {
    use super::utility_types::{Utility, deferred_application};
    match form {
        Type::KeyOf(_) => false,
        Type::IndexedAccess { .. } => true,
        _ => match deferred_application(form) {
            Some((utility, _)) if utility.is_string_mapping() => true,
            Some((Utility::Extract, [operand, filter])) => {
                valid_template_hole(filter) || valid_template_hole(operand)
            }
            Some((Utility::Exclude | Utility::NonNullable | Utility::NoInfer, [operand, ..])) => {
                valid_template_hole(operand)
            }
            Some((Utility::ReturnType, _)) => true,
            _ => false,
        },
    }
}

fn valid_template_hole(ty: &Type) -> bool {
    match ty.peel() {
        Type::String
        | Type::StringLiteral(_)
        | Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::Never => true,
        form if form.is_type_operator() => valid_form_hole(form),
        Type::TemplateLiteral { substitutions, .. } | Type::Union(substitutions) => {
            substitutions.iter().all(valid_template_hole)
        }
        _ => false,
    }
}
