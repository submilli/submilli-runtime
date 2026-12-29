use super::diagnostics::with_fact;
use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use crate::{
    MangledName, Span, Type, TypeSymbol, ValueKind, ValueSymbol,
    ast::{Ast, ExprId, ExprKind, Ident},
    typed_ast::TypedExprKind,
};

use super::Inferer;
use crate::did_you_mean;

/// Owned so callers can drop the `&NamespaceSymbol` borrow before doing `&mut self` work.
pub(super) enum ChainResolution {
    Namespace {
        mangled_prefix: MangledName,
    },
    Value {
        value: Box<ValueSymbol>,
        index: usize,
    },
    Type {
        type_sym: Box<TypeSymbol>,
        index: usize,
    },
    NotFound {
        index: usize,
        parent_exports: Vec<String>,
    },
}

pub(super) fn extract_chain(
    ast: &Ast,
    expr: ExprId,
) -> Result<Option<(Ident, Vec<Ident>)>, CompilerFailure> {
    let mut segments: Vec<Ident> = Vec::new();
    let mut current = expr;
    loop {
        match &ast.try_expr(current).map_err(super::arena_failure)?.kind {
            ExprKind::FieldAccess { receiver, name } => {
                segments.push(name.clone());
                current = *receiver;
            }
            // `Math["floor"]` names the same member as `Math.floor`.
            ExprKind::IndexAccess { receiver, index } => {
                segments.push(match super::expr::string_key_name(ast, *index)? {
                    Some(value) => value,
                    None => return Ok(None),
                });
                current = *receiver;
            }
            ExprKind::Identifier(ident) => {
                segments.reverse();
                return Ok(Some((ident.clone(), segments)));
            }
            _ => return Ok(None),
        }
    }
}

fn path_string(root: &Ident, segments: &[Ident]) -> String {
    let mut out = root.name.clone();
    for seg in segments {
        out.push('.');
        out.push_str(&seg.name);
    }
    out
}

impl<'a> Inferer<'a> {
    // Both namespace dispatchers check root membership before entering; resolution
    // only borrows self and cannot remove that root.
    fn resolve_namespace_chain(&self, root: &Ident, segments: &[Ident]) -> ChainResolution {
        let ns = self
            .namespace_symbols
            .get(&root.name)
            .cloned()
            .expect("namespace dispatch checked root membership");
        let mut current = ns;
        for (idx, seg) in segments.iter().enumerate() {
            if let Some(next) = current.child(&seg.name) {
                current = next;
                continue;
            }
            if let Some(value) = current.value(&seg.name) {
                return ChainResolution::Value {
                    value: Box::new(value.clone()),
                    index: idx,
                };
            }
            if let Some(type_sym) = current.type_symbol(&seg.name) {
                return ChainResolution::Type {
                    type_sym: Box::new(type_sym.clone()),
                    index: idx,
                };
            }
            return ChainResolution::NotFound {
                index: idx,
                parent_exports: current.exports(),
            };
        }
        ChainResolution::Namespace {
            mangled_prefix: current.mangled_prefix(),
        }
    }

    pub(super) fn infer_namespace_symbol_call(
        &mut self,
        root: Ident,
        segments: Vec<Ident>,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let method = segments
            .last()
            .expect("namespace call dispatch checked a nonempty path")
            .clone();
        let resolved = self.resolve_namespace_chain(&root, &segments);
        Ok(match resolved {
            ChainResolution::Value { value, index } => {
                let remaining = segments.len() - index - 1;
                if remaining == 0 {
                    self.dispatch_namespace_value_call(
                        &root, &segments, *value, type_args, args, expected, span,
                    )?
                } else if remaining == 1 {
                    self.dispatch_constructor_static_call(
                        &root, &segments, index, *value, method, type_args, args, expected, span,
                    )?
                } else {
                    let prefix = path_string(&root, &segments[..=index]);
                    self.error_with_help(
                        span,
                        ts::property_does_not_exist(
                            &segments[index + 1].name,
                            format!("typeof {prefix}"),
                        ),
                        vec![format!("`{prefix}` has no nested member access")],
                    );
                    error_call(value.mangled_name.clone())
                }
            }
            ChainResolution::Namespace { mangled_prefix } => {
                let full = path_string(&root, &segments);
                self.error_with_help(
                    span,
                    ts::not_callable(),
                    vec![format!("`{full}` is a namespace, not a callable")],
                );
                error_call(mangled_prefix)
            }
            ChainResolution::Type { type_sym, index } => {
                let prefix = path_string(&root, &segments[..=index]);
                self.error_with_help(
                    span,
                    ts::type_used_as_value(&prefix),
                    vec![
                        format!("`{prefix}` is a type, not a callable"),
                        format!(
                            "to construct or call a static method, use the matching \
                             constructor binding (e.g. `{}.from(…)`)",
                            prefix,
                        ),
                    ],
                );
                error_call(type_sym.mangled_name)
            }
            ChainResolution::NotFound {
                index,
                parent_exports,
            } => {
                let placeholder = self
                    .namespace_symbols
                    .get(&root.name)
                    .map(super::module_symbols::NamespaceSymbolSet::mangled_prefix)
                    // Resolution only borrows self; no callback or mutation ran.
                    .expect("namespace resolution preserves root membership");
                self.namespace_member_not_found_error(
                    &root,
                    &segments,
                    index,
                    parent_exports,
                    span,
                );
                error_call(placeholder)
            }
        })
    }

    pub(super) fn infer_namespace_symbol_field_access(
        &mut self,
        root: Ident,
        segments: Vec<Ident>,
        span: Span,
    ) -> (TypedExprKind, Type) {
        let member = segments
            .last()
            .expect("field dispatch appended its member to the path")
            .clone();
        let resolved = self.resolve_namespace_chain(&root, &segments);
        match resolved {
            ChainResolution::Value { value, index } => {
                let remaining = segments.len() - index - 1;
                if remaining == 0 {
                    match &value.kind {
                        ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. } => (
                            TypedExprKind::GlobalRef {
                                mangled: value.mangled_name.clone(),
                                name: member.clone(),
                            },
                            ty.clone(),
                        ),
                        ValueKind::Function { .. } => {
                            let full = path_string(&root, &segments);
                            self.error_with_help(
                                span,
                                format!(
                                    "namespace function `{full}` is only valid in call position",
                                ),
                                vec![format!("call it directly: `{}(…)`", full)],
                            );
                            error_local_ref(member.clone())
                        }
                    }
                } else if remaining == 1
                    && let Some(fn_ref) = self.namespace_method_as_value(&value, &segments)
                {
                    fn_ref
                } else {
                    let full = path_string(&root, &segments);
                    self.error_with_help(
                        span,
                        format!("namespaced method `{full}` is only valid in call position",),
                        vec![format!("call it directly: `{}(…)`", full)],
                    );
                    error_local_ref(member.clone())
                }
            }
            ChainResolution::Namespace { .. } => {
                let full = path_string(&root, &segments);
                self.error_with_help(
                    span,
                    format!("namespace `{full}` cannot be used as a value"),
                    vec![format!(
                        "access a member: `{}.<name>` (or call: `{}.<name>(…)`)",
                        full, full,
                    )],
                );
                error_local_ref(member.clone())
            }
            ChainResolution::Type { .. } => {
                let full = path_string(&root, &segments);
                self.error(span, ts::type_used_as_value(full));
                error_local_ref(member.clone())
            }
            ChainResolution::NotFound {
                index,
                parent_exports,
            } => {
                self.namespace_member_not_found_error(
                    &root,
                    &segments,
                    index,
                    parent_exports,
                    span,
                );
                error_local_ref(member.clone())
            }
        }
    }

    pub(super) fn reject_bare_namespace_symbol(
        &mut self,
        ident: Ident,
        span: Span,
    ) -> (TypedExprKind, Type) {
        self.error_with_help(
            span,
            format!("namespace `{}` cannot be used as a value", ident.name),
            vec![format!(
                "access a member via `{}.<name>` (or call: `{}.<name>(…)`)",
                ident.name, ident.name,
            )],
        );
        error_local_ref(ident)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_namespace_value_call(
        &mut self,
        root: &Ident,
        segments: &[Ident],
        value: ValueSymbol,
        _type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        _expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mangled = value.mangled_name.clone();
        let (params, ret) = match &value.kind {
            ValueKind::Function {
                generics,
                params,
                ret,
                ..
            } => {
                if !generics.is_empty() {
                    self.error(
                        span,
                        format!(
                            "generic namespace functions are not supported (`{}` is generic)",
                            path_string(root, segments),
                        ),
                    );
                    return Ok(error_call(mangled));
                }
                (params.clone(), ret.clone())
            }
            ValueKind::Let { .. } | ValueKind::Const { .. } => {
                self.error_with_help(
                    span,
                    ts::not_callable(),
                    vec![format!("`{}` is not callable", path_string(root, segments),)],
                );
                return Ok(error_call(mangled));
            }
        };
        let has_rest = params.last().is_some_and(|p| p.rest);
        let fixed_count = params.iter().take_while(|p| !p.rest).count();
        let max_args = if has_rest { usize::MAX } else { params.len() };
        let min_args = super::expr::required_parameter_count(&params);
        let arity_ok = args.len() >= min_args && args.len() <= max_args;
        if !arity_ok
            && !args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            let path = path_string(root, segments);
            let msg = super::diagnostics::argument_count_message(
                min_args,
                (!has_rest).then_some(max_args),
                args.len(),
            );
            self.error_with_help(span, msg, vec![format!("in the call to `{path}`")]);
        }
        let rest_elem_ty: Option<Type> = if has_rest {
            params.last().and_then(|p| p.ty.rest_element()).cloned()
        } else {
            None
        };
        let mut typed_args: Vec<ExprId> = Vec::with_capacity(args.len().max(params.len()));
        let mut spread_sources = Vec::with_capacity(args.len());
        let mut dynamic_tuple = false;
        let fixed_types = params
            .iter()
            .take(fixed_count)
            .map(super::expr::callable_parameter_type)
            .collect::<Vec<_>>();
        let mut invalid_spread = false;
        for arg in &args {
            let i = typed_args.len();
            if (i < fixed_count || !has_rest) && self.ast.call_spread_args.contains(arg) {
                let (source, source_ty) = self.infer_expr(*arg, None)?;
                if let Type::Tuple(tuple) = source_ty.peel()
                    && !tuple.is_variadic()
                {
                    spread_sources.push(crate::TypedArrayElement::Spread(source));
                    dynamic_tuple = true;
                    typed_args.extend(self.project_checked_tuple_call_spread(
                        source,
                        tuple,
                        &fixed_types,
                        rest_elem_ty.as_ref(),
                        i,
                        span,
                    )?);
                    continue;
                }
                self.error(span, ts::spread_argument_needs_tuple_or_rest());
                invalid_spread = true;
                spread_sources.push(crate::TypedArrayElement::Spread(source));
                typed_args.push(source);
                continue;
            }
            let hint_owned: Option<Type> = if has_rest && i >= fixed_count {
                rest_elem_ty.clone()
            } else {
                params.get(i).map(super::expr::callable_parameter_type)
            };
            let typed_arg =
                self.infer_call_argument(*arg, hint_owned.as_ref(), has_rest && i >= fixed_count)?;
            spread_sources.push(if self.ast.call_spread_args.contains(arg) {
                crate::TypedArrayElement::Spread(typed_arg)
            } else {
                crate::TypedArrayElement::Value(typed_arg)
            });
            typed_args.push(typed_arg);
        }
        let expanded_arity_ok = typed_args.len() >= min_args && typed_args.len() <= max_args;
        if !expanded_arity_ok
            && !invalid_spread
            && args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            self.error(
                span,
                super::diagnostics::argument_count_message(
                    min_args,
                    (!has_rest).then_some(max_args),
                    typed_args.len(),
                ),
            );
        }
        if expanded_arity_ok && !dynamic_tuple {
            self.fill_omitted_defaults(&params, typed_args.len(), span, &mut typed_args)?;
        }
        if expanded_arity_ok
            && !dynamic_tuple
            && let Some(elem_ty) = rest_elem_ty
        {
            self.pack_rest_tail(fixed_count, elem_ty, span, &mut typed_args)?;
        }
        if expanded_arity_ok && dynamic_tuple {
            let rest = params.get(fixed_count).and_then(|p| p.ty.rest_element());
            if fixed_types.is_empty() && rest.is_none() {
                let elements = self.materialize_call_elements(&spread_sources)?;
                self.typed_ast.record_authored_arguments(span, elements);
                typed_args.clear();
            } else {
                typed_args =
                    self.collect_call_arguments(&spread_sources, &fixed_types, rest, span)?;
            }
        }
        let type_predicate = match &value.kind {
            ValueKind::Function { type_predicate, .. } => type_predicate.clone().map(Box::new),
            _ => None,
        };
        // Namespace *symbols* are the always-in-scope prelude namespaces (`Math`,
        // `Temporal`) — never an `@mcp/<server>` package (those bind as namespace
        // *bindings* → `infer_namespace_call`), so this is always a plain `Call`.
        Ok((
            TypedExprKind::Call {
                mangled,
                args: typed_args,
                type_predicate,
            },
            ret,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_constructor_static_call(
        &mut self,
        root: &Ident,
        segments: &[Ident],
        ctor_index: usize,
        ctor_value: ValueSymbol,
        method: Ident,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let recv_ty = match &ctor_value.kind {
            ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. } => ty.clone(),
            ValueKind::Function { .. } => {
                let prefix = path_string(root, &segments[..=ctor_index]);
                self.error_with_help(
                    span,
                    ts::property_does_not_exist(&method.name, format!("typeof {prefix}")),
                    vec![format!(
                        "cannot call static method on function value `{prefix}`",
                    )],
                );
                return Ok(error_call(ctor_value.mangled_name));
            }
        };
        let Some((sig, interface_bindings, iface_mangled, _dispatch)) =
            self.find_method(&recv_ty, &method.name)
        else {
            let prefix = path_string(root, &segments[..=ctor_index]);
            let help = if method.name == "new" {
                vec![format!(
                    "`{prefix}.new` is not a member; construct with `new {prefix}(…)`"
                )]
            } else {
                Vec::new()
            };
            self.error_with_help(
                method.span,
                self.property_does_not_exist(&recv_ty, &method.name),
                with_fact(
                    format!("no static method `{}` on `{}`", method.name, prefix),
                    help,
                ),
            );
            return Ok(error_call(ctor_value.mangled_name));
        };
        let receiver_expr = self.synthetic_ctor_receiver(&ctor_value)?;
        Ok(
            if interface_bindings.is_empty() && sig.generics.is_empty() {
                self.infer_method_call(
                    receiver_expr,
                    iface_mangled,
                    crate::Member::Named(method),
                    sig,
                    type_args,
                    args,
                    span,
                )?
            } else {
                self.infer_generic_method_call(
                    receiver_expr,
                    iface_mangled,
                    crate::Member::Named(method),
                    sig,
                    interface_bindings,
                    type_args,
                    args,
                    expected,
                    span,
                )?
            },
        )
    }

    /// A namespace constructor static method referenced as a value, e.g.
    /// `Temporal.PlainDate.compare`. Materializes a first-class function value via
    /// the same `FunctionRef` → adapter path as a top-level function, but only when
    /// the member resolves to a non-generic `Static`-dispatch method: its wrapper
    /// takes exactly the declared params (the receiver is dropped), matching the
    /// adapter's call convention. Returns `None` for anything else (generic
    /// methods, instance/`VTable` dispatch, free functions) so the caller falls
    /// back to its error.
    fn namespace_method_as_value(
        &self,
        value: &ValueSymbol,
        segments: &[Ident],
    ) -> Option<(TypedExprKind, Type)> {
        let recv_ty = match &value.kind {
            ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. } => ty,
            ValueKind::Function { .. } => return None,
        };
        let method = segments.last()?;
        let (sig, bindings, iface_mangled, dispatch) = self.find_method(recv_ty, &method.name)?;
        if dispatch != crate::Dispatch::Static || !bindings.is_empty() || !sig.generics.is_empty() {
            return None;
        }
        let fn_ty = Type::Function {
            generics: Default::default(),
            params: sig
                .params
                .iter()
                .map(super::expr::callable_parameter_type)
                .collect(),
            ret: Box::new(sig.ret.clone()),
            predicate: sig.predicate.clone().map(Box::new),
            has_rest: sig.params.last().is_some_and(|p| p.rest),
            optional: crate::package_declaration::optional_parameter_count(&sig.params),
        };
        Some((
            TypedExprKind::FunctionRef {
                mangled: crate::mangle::extend(&iface_mangled, &method.name),
                name: method.clone(),
            },
            fn_ty,
        ))
    }

    fn synthetic_ctor_receiver(
        &mut self,
        value: &ValueSymbol,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let ty = match &value.kind {
            ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. } => ty.clone(),
            ValueKind::Function { .. } => Type::Error,
        };
        let kind = TypedExprKind::GlobalRef {
            mangled: value.mangled_name.clone(),
            name: Ident {
                name: value.name.clone(),
                span: value.declaration_span,
            },
        };
        self.typed_ast
            .try_push_expr(crate::typed_ast::TypedExpr {
                kind,
                ty,
                span: value.declaration_span,
            })
            .map_err(crate::typechecker::arena_failure)
    }

    fn namespace_member_not_found_error(
        &mut self,
        root: &Ident,
        segments: &[Ident],
        index: usize,
        parent_exports: Vec<String>,
        span: Span,
    ) {
        let parent_path = if index == 0 {
            root.name.clone()
        } else {
            path_string(root, &segments[..index])
        };
        let missing = &segments[index];
        let help = if parent_exports.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "exports: {}",
                parent_exports
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
            )]
        };
        let closest =
            did_you_mean::closest_match(&missing.name, parent_exports.iter().map(String::as_str));
        self.error_with_help(
            span,
            super::diagnostics::property_miss_message(
                &missing.name,
                format!("typeof {parent_path}"),
                closest,
            ),
            help,
        );
    }
}

fn error_call(mangled: MangledName) -> (TypedExprKind, Type) {
    (
        TypedExprKind::Call {
            mangled,
            args: Vec::new(),
            type_predicate: None,
        },
        Type::Error,
    )
}

fn error_local_ref(ident: Ident) -> (TypedExprKind, Type) {
    (
        TypedExprKind::LocalRef {
            ident,
            boxed: false,
        },
        Type::Error,
    )
}
