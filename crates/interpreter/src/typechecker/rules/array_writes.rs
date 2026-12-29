use super::body_walk::{self, Visitor};
use super::declarations::{Member as DeclaredMember, TypeDeclarations};
use crate::compiler_error::CompilerFailure;
use crate::typechecker::infer::message_and_help;
use crate::typescript_messages as ts;
use crate::{
    Diagnostic, ExprId, Ident, Member, PostfixTarget, Severity, Span, Type, TypedArrayElement,
    TypedAst, TypedChainPart, TypedExprKind, TypedStmt, TypedStmtKind,
};

/// Total type-node visits permitted per check, preventing exponential blowup on
/// diamond union/intersection/alias graphs.
const MAX_TYPE_STEPS: u32 = 1024;

pub(super) fn run(
    ast: &TypedAst,
    declarations: &TypeDeclarations<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), CompilerFailure> {
    body_walk::walk_program(
        ast,
        &mut ArrayWrites {
            ast,
            declarations,
            diagnostics,
        },
    )
}

pub(in crate::typechecker) fn rejects_named_write(ty: &Type, name: &str) -> bool {
    let mut budget = MAX_TYPE_STEPS;
    !is_allowed_array_property(name) && is_builtin_array(ty, None, &mut budget)
}

struct ArrayWrites<'a> {
    ast: &'a TypedAst,
    declarations: &'a TypeDeclarations<'a>,
    diagnostics: &'a mut Vec<Diagnostic>,
}

impl Visitor for ArrayWrites<'_> {
    fn visit_stmt(&mut self, stmt: &TypedStmt) -> Result<(), CompilerFailure> {
        match &stmt.kind {
            TypedStmtKind::AssignField { receiver, name, .. } => {
                self.check_field_write(*receiver, name)?;
            }
            TypedStmtKind::AssignIndex {
                receiver, index, ..
            } => {
                self.check_index_write(*receiver, *index)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn visit_expr(&mut self, id: ExprId, kind: &TypedExprKind) -> Result<(), CompilerFailure> {
        match kind {
            TypedExprKind::PostfixUnary {
                target: PostfixTarget::Field { receiver, name, .. },
                ..
            } => {
                self.check_field_write(*receiver, name)?;
            }
            TypedExprKind::PostfixUnary {
                target:
                    PostfixTarget::Index {
                        receiver, index, ..
                    },
                ..
            } => {
                self.check_index_write(*receiver, *index)?;
            }
            TypedExprKind::OptionalChain { parts, .. } => {
                for part in parts {
                    if let TypedChainPart::MethodCall {
                        iface,
                        member: Member::Named(name),
                        args,
                        span,
                        ..
                    } = part
                        && is_object_assign_member(iface, &name.name)
                        && let Some((target, rest)) = args.split_first()
                    {
                        self.check_object_assign(*span, *target, rest)?;
                    }
                }
            }
            _ => {
                if let Some((target, rest)) = object_assign_args(kind) {
                    let call_span = self
                        .ast
                        .try_expr(id)
                        .map_err(crate::typechecker::arena_failure)?
                        .span;
                    self.check_object_assign(call_span, target, &rest)?;
                }
            }
        }
        Ok(())
    }
}

impl ArrayWrites<'_> {
    fn check_field_write(&mut self, receiver: ExprId, name: &Ident) -> Result<(), CompilerFailure> {
        if is_allowed_array_property(&name.name) {
            return Ok(());
        }
        let ty = self
            .ast
            .source_type(receiver)
            .map_err(crate::typechecker::arena_failure)?;
        let mut budget = MAX_TYPE_STEPS;
        if is_builtin_array(ty, Some(self.declarations), &mut budget) {
            self.push_named_property_error(name.span, &name.name, ty);
        }
        Ok(())
    }

    fn check_index_write(
        &mut self,
        receiver: ExprId,
        index: ExprId,
    ) -> Result<(), CompilerFailure> {
        let index_expr = self
            .ast
            .try_expr(index)
            .map_err(crate::typechecker::arena_failure)?;
        let disallowed_key = match &index_expr.kind {
            TypedExprKind::String(key) | TypedExprKind::StringEnumMember { value: key, .. } => {
                (!is_allowed_array_property(key)).then(|| key.clone())
            }
            _ => {
                let index_ty = self
                    .ast
                    .source_type(index)
                    .map_err(crate::typechecker::arena_failure)?;
                self.declarations
                    .literal_string_keys(index_ty)
                    .into_iter()
                    .find(|key| !is_allowed_array_property(key))
            }
        };
        let Some(key) = disallowed_key else {
            return Ok(());
        };
        let receiver_ty = self
            .ast
            .source_type(receiver)
            .map_err(crate::typechecker::arena_failure)?;
        let mut budget = MAX_TYPE_STEPS;
        if is_builtin_array(receiver_ty, Some(self.declarations), &mut budget) {
            self.push_named_property_error(index_expr.span, &key, receiver_ty);
        }
        Ok(())
    }

    fn check_object_assign(
        &mut self,
        call_span: Span,
        target: ExprId,
        rest: &[ExprId],
    ) -> Result<(), CompilerFailure> {
        let target_ty = self
            .ast
            .source_type(target)
            .map_err(crate::typechecker::arena_failure)?;
        let mut budget = MAX_TYPE_STEPS;
        if !is_builtin_array(target_ty, Some(self.declarations), &mut budget) {
            return Ok(());
        }
        if let Some(authored) = self.ast.authored_call_arguments(call_span) {
            self.check_authored_assign_sources(authored)?;
            return Ok(());
        }
        if let [sources] = rest {
            self.check_packed_sources(*sources)?;
        } else {
            for &source in rest {
                self.check_source_expr(source)?;
            }
        }
        Ok(())
    }

    fn check_authored_assign_sources(
        &mut self,
        authored: &[TypedArrayElement],
    ) -> Result<(), CompilerFailure> {
        // Position 0 of `Object.assign(target, ...sources)` is the target;
        // every subsequent element (and any tuple element past position 0 of a
        // leading spread) is a source.
        let mut target_consumed = false;
        for element in authored {
            match element {
                TypedArrayElement::Value(id) => {
                    if target_consumed {
                        self.check_source_expr(*id)?;
                    } else {
                        target_consumed = true;
                    }
                }
                TypedArrayElement::Spread(id) => {
                    if target_consumed {
                        self.check_spread_sources(*id)?;
                    } else {
                        target_consumed = self.check_leading_spread_sources(*id)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Inspects a leading spread argument in `Object.assign(...spread, ...)`,
    /// checking any elements after slot 0 as sources. Returns whether the spread
    /// consumed the target slot (always `true` unless the spread is a proven
    /// empty tuple `[]`).
    fn check_leading_spread_sources(&mut self, spread: ExprId) -> Result<bool, CompilerFailure> {
        let ty = self
            .ast
            .source_type(spread)
            .map_err(crate::typechecker::arena_failure)?;
        let span = self
            .ast
            .try_expr(spread)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        let mut budget = MAX_TYPE_STEPS;
        let (consumed, named) =
            named_property_on_leading_spread(ty, self.declarations, &mut budget);
        if let Some(name) = named {
            self.push_object_assign_error(span, &name);
        }
        Ok(consumed)
    }

    fn check_packed_sources(&mut self, sources: ExprId) -> Result<(), CompilerFailure> {
        let expr = self
            .ast
            .try_expr(sources)
            .map_err(crate::typechecker::arena_failure)?;
        match &expr.kind {
            TypedExprKind::ArrayLiteral { elements, .. } => {
                for element in elements {
                    match element {
                        TypedArrayElement::Value(id) => self.check_source_expr(*id)?,
                        TypedArrayElement::Spread(id) => self.check_spread_sources(*id)?,
                    }
                }
            }
            TypedExprKind::TupleLiteral { elements, .. } => {
                for &id in elements {
                    self.check_source_expr(id)?;
                }
            }
            _ => {
                let ty = self
                    .ast
                    .source_type(sources)
                    .map_err(crate::typechecker::arena_failure)?;
                let mut budget = MAX_TYPE_STEPS;
                if is_builtin_array(ty, Some(self.declarations), &mut budget) {
                    self.check_spread_sources(sources)?;
                } else {
                    // Fallback for an unpacked single-source call in a synthetic tree.
                    self.check_source_expr(sources)?;
                }
            }
        }
        Ok(())
    }

    fn check_source_expr(&mut self, source: ExprId) -> Result<(), CompilerFailure> {
        let ty = self
            .ast
            .source_type(source)
            .map_err(crate::typechecker::arena_failure)?;
        let span = self
            .ast
            .try_expr(source)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        let mut budget = MAX_TYPE_STEPS;
        if let Some(name) = named_property_on_source(ty, self.declarations, &mut budget) {
            self.push_object_assign_error(span, &name);
        }
        Ok(())
    }

    fn check_spread_sources(&mut self, spread: ExprId) -> Result<(), CompilerFailure> {
        let ty = self
            .ast
            .source_type(spread)
            .map_err(crate::typechecker::arena_failure)?;
        let span = self
            .ast
            .try_expr(spread)
            .map_err(crate::typechecker::arena_failure)?
            .span;
        let mut budget = MAX_TYPE_STEPS;
        if let Some(name) = named_property_on_spread_source(ty, self.declarations, &mut budget) {
            self.push_object_assign_error(span, &name);
        }
        Ok(())
    }

    /// TypeScript reports a property the array lacks. It accepts a write to
    /// one the type declares, so that restriction is Submilli's own.
    fn push_named_property_error(&mut self, span: Span, name: &str, receiver_ty: &Type) {
        let restriction = format!("cannot assign to named property `{name}` on an array");
        let repair = "use a separate object to store named properties".to_string();
        let missing = self.declarations.array_declares(name) == Some(false)
            && self.declarations.member(receiver_ty, name) == DeclaredMember::Missing;
        let sentence = missing.then(|| ts::property_does_not_exist(name, receiver_ty));
        let (message, help) = message_and_help(sentence, restriction, vec![repair]);
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            span,
            message,
            help,
            notes: vec![],
        });
    }

    fn push_object_assign_error(&mut self, span: Span, name: &str) {
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            span,
            message: format!(
                "cannot assign named property `{name}` onto an array with `Object.assign`"
            ),
            help: vec!["use a separate object to store named properties".into()],
            notes: vec![],
        });
    }
}

fn consume_step(budget: &mut u32) -> Option<()> {
    *budget = budget.checked_sub(1)?;
    Some(())
}

fn is_allowed_array_property(name: &str) -> bool {
    name == "length" || is_canonical_array_index(name)
}

fn is_canonical_array_index(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return false;
    }
    let mut value: u32 = 0;
    for &byte in bytes {
        let Some(digit) = byte.checked_sub(b'0').filter(|digit| *digit <= 9) else {
            return false;
        };
        let Some(next) = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u32::from(digit)))
        else {
            return false;
        };
        value = next;
    }
    value < u32::MAX
}

fn is_builtin_array(
    ty: &Type,
    declarations: Option<&TypeDeclarations<'_>>,
    budget: &mut u32,
) -> bool {
    if consume_step(budget).is_none() {
        return false;
    }
    match ty {
        Type::Alias { ty, .. } | Type::Refined { ty, .. } | Type::Readonly(ty) => {
            is_builtin_array(ty, declarations, budget)
        }
        Type::Array(_) | Type::Tuple(_) => true,
        Type::Intersection(members) => members
            .iter()
            .any(|member| is_builtin_array(member, declarations, budget)),
        Type::Union(members) => {
            !members.is_empty()
                && members
                    .iter()
                    .all(|member| is_builtin_array(member, declarations, budget))
        }
        Type::AliasRef {
            mangled,
            name,
            args,
            ..
        } => declarations
            .and_then(|decls| decls.expand_alias(mangled, name, args))
            .is_some_and(|expanded| is_builtin_array(&expanded, declarations, budget)),
        _ => false,
    }
}

fn named_property_on_source(
    ty: &Type,
    declarations: &TypeDeclarations<'_>,
    budget: &mut u32,
) -> Option<String> {
    consume_step(budget)?;
    match ty.peel() {
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            if let Some(name) = fields.keys().find(|name| !is_allowed_array_property(name)) {
                return Some(name.clone());
            }
            for sig in index.iter().chain(more_indexes) {
                if let Some(name) = declarations
                    .literal_string_keys(&sig.key)
                    .into_iter()
                    .find(|name| !is_allowed_array_property(name))
                {
                    return Some(name);
                }
            }
            None
        }
        Type::Intersection(members) | Type::Union(members) => members
            .iter()
            .find_map(|member| named_property_on_source(member, declarations, budget)),
        Type::AliasRef {
            mangled,
            name,
            args,
            ..
        } => declarations
            .expand_alias(mangled, name, args)
            .and_then(|expanded| named_property_on_source(&expanded, declarations, budget)),
        Type::InterfaceRef { mangled, name, .. } => declarations
            .user_interface_property_names(mangled, name)
            .into_iter()
            .find(|prop| !is_allowed_array_property(prop)),
        Type::ClassRef { mangled, .. } => declarations
            .user_class_enumerable_field_names(mangled)
            .into_iter()
            .find(|field| !is_allowed_array_property(field)),
        _ => None,
    }
}

fn named_property_on_spread_source(
    ty: &Type,
    declarations: &TypeDeclarations<'_>,
    budget: &mut u32,
) -> Option<String> {
    consume_step(budget)?;
    if let Some(element) = spread_iterable_element(ty) {
        return named_property_on_source(element, declarations, budget);
    }
    match ty.peel() {
        Type::Tuple(tuple) => tuple
            .elements
            .iter()
            .find_map(|element| named_property_on_source(element, declarations, budget))
            .or_else(|| {
                tuple.variadic.as_ref().and_then(|variadic| {
                    named_property_on_source(&variadic.ty, declarations, budget)
                })
            }),
        Type::Union(members) | Type::Intersection(members) => members
            .iter()
            .find_map(|member| named_property_on_spread_source(member, declarations, budget)),
        Type::AliasRef {
            mangled,
            name,
            args,
            ..
        } => declarations
            .expand_alias(mangled, name, args)
            .and_then(|expanded| named_property_on_spread_source(&expanded, declarations, budget)),
        _ => None,
    }
}

fn named_property_on_leading_spread(
    ty: &Type,
    declarations: &TypeDeclarations<'_>,
    budget: &mut u32,
) -> (bool, Option<String>) {
    if consume_step(budget).is_none() {
        return (true, None);
    }
    if let Some(element) = spread_iterable_element(ty) {
        return (
            true,
            named_property_on_source(element, declarations, budget),
        );
    }
    match ty.peel() {
        Type::Tuple(tuple) => {
            if tuple.elements.is_empty() && tuple.variadic.is_none() {
                return (false, None);
            }
            let skip = usize::from(
                !tuple.elements.is_empty() && !tuple.variadic.as_ref().is_some_and(|v| v.at == 0),
            );
            let named = tuple
                .elements
                .iter()
                .skip(skip)
                .find_map(|element| named_property_on_source(element, declarations, budget))
                .or_else(|| {
                    tuple.variadic.as_ref().and_then(|variadic| {
                        named_property_on_source(&variadic.ty, declarations, budget)
                    })
                });
            (true, named)
        }
        Type::Union(members) | Type::Intersection(members) => {
            let mut consumed = false;
            for member in members {
                let (member_consumed, named) =
                    named_property_on_leading_spread(member, declarations, budget);
                consumed |= member_consumed;
                if let Some(name) = named {
                    return (true, Some(name));
                }
            }
            (consumed, None)
        }
        Type::AliasRef {
            mangled,
            name,
            args,
            ..
        } => declarations
            .expand_alias(mangled, name, args)
            .map_or((true, None), |expanded| {
                named_property_on_leading_spread(&expanded, declarations, budget)
            }),
        _ => (true, None),
    }
}

fn spread_iterable_element(ty: &Type) -> Option<&Type> {
    match ty.peel() {
        Type::Array(element) => Some(element),
        Type::ClassRef { mangled, args, .. } if *mangled == crate::mangle::prelude("Set") => {
            args.first()
        }
        Type::InterfaceRef { mangled, args, .. }
            if *mangled == crate::mangle::prelude("Iterable")
                || *mangled == crate::mangle::prelude("Iterator")
                || *mangled == crate::mangle::prelude("IterableIterator")
                || *mangled == crate::mangle::prelude("Generator") =>
        {
            args.first()
        }
        _ => None,
    }
}

fn is_object_assign_member(iface: &crate::MangledName, member: &str) -> bool {
    *iface == crate::mangle::prelude("ObjectConstructor") && member == "assign"
}

fn object_assign_args(kind: &TypedExprKind) -> Option<(ExprId, Vec<ExprId>)> {
    match kind {
        TypedExprKind::GenericMethodCall {
            iface,
            member: Member::Named(name),
            args,
            ..
        } if is_object_assign_member(iface, &name.name) => {
            let (target, rest) = args.split_first()?;
            Some((target.expr, rest.iter().map(|arg| arg.expr).collect()))
        }
        TypedExprKind::MethodCall {
            iface,
            member: Member::Named(name),
            args,
            ..
        } if is_object_assign_member(iface, &name.name) => {
            let (target, rest) = args.split_first()?;
            Some((*target, rest.to_vec()))
        }
        TypedExprKind::Call { mangled, args, .. }
            if *mangled
                == crate::mangle::extend(
                    &crate::mangle::prelude("ObjectConstructor"),
                    "assign",
                ) =>
        {
            let (target, rest) = args.split_first()?;
            Some((*target, rest.to_vec()))
        }
        TypedExprKind::GenericCall { mangled, args, .. }
            if *mangled
                == crate::mangle::extend(
                    &crate::mangle::prelude("ObjectConstructor"),
                    "assign",
                ) =>
        {
            let (target, rest) = args.split_first()?;
            Some((target.expr, rest.iter().map(|arg| arg.expr).collect()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::compile_messages;
    use super::*;

    #[test]
    fn canonical_array_index_boundaries() {
        assert!(is_canonical_array_index("0"));
        assert!(is_canonical_array_index("2"));
        assert!(is_canonical_array_index("4294967294"));
        assert!(!is_canonical_array_index(""));
        assert!(!is_canonical_array_index("00"));
        assert!(!is_canonical_array_index("01"));
        assert!(!is_canonical_array_index("-1"));
        assert!(!is_canonical_array_index("4294967295"));
        assert!(!is_canonical_array_index("4294967296"));
        assert!(!is_canonical_array_index("extra"));
    }

    #[test]
    fn object_assign_onto_array_rejects_named_properties_and_allows_indexes_and_length() {
        let cases_rejected = [
            (
                "function main(): void { const a: number[] = [1]; Object.assign(a, { extra: 3 }); }",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function main(): void { const a: number[] = [1]; Object.assign(a, { \"0\": 9, extra: 3 }); }",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function main(): void { const a: number[] = [1]; Object.assign(a, { \"01\": 9 }); }",
                "cannot assign named property `01` onto an array with `Object.assign`",
            ),
            (
                "function main(): void { const a: number[] = [1]; Object.assign(a, { \"4294967295\": 9 }); }",
                "cannot assign named property `4294967295` onto an array with `Object.assign`",
            ),
            (
                "function main(): void { const t: [number, number] = [1, 2]; Object.assign(t, { tag: \"x\" }); }",
                "cannot assign named property `tag` onto an array with `Object.assign`",
            ),
            (
                "interface Extra { extra: number; } function f(a: number[], e: Extra): void { Object.assign(a, e); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "interface Base { inherited: number; } interface Child extends Base {} function f(a: number[], c: Child): void { Object.assign(a, c); } function main(): void {}",
                "cannot assign named property `inherited` onto an array with `Object.assign`",
            ),
            (
                "interface LitIndex { [k: \"extra\"]: number; } function f(a: number[], x: LitIndex): void { Object.assign(a, x); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "class Box { private secret: number = 1; } function main(): void { const a: number[] = []; Object.assign(a, new Box()); }",
                "cannot assign named property `secret` onto an array with `Object.assign`",
            ),
            (
                "class SubError extends Error { code: number = 404; } function main(): void { const a: number[] = []; Object.assign(a, new SubError(\"x\")); }",
                "cannot assign named property `code` onto an array with `Object.assign`",
            ),
            (
                "function f(a: number[], s: { extra: number } | undefined): void { Object.assign(a, s); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function f(a: number[], s: { extra: number }[]): void { Object.assign(a, ...s); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function f(a: number[], s: Set<{ extra: number }>): void { Object.assign(a, ...s); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function f(a: number[], it: Iterable<{ extra: number }>): void { Object.assign(a, ...it); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "enum Keys { Zero = \"0\", Tag = \"tag\" } function f(a: number[], o: Record<Keys.Tag, number>): void { Object.assign(a, o); } function main(): void {}",
                "cannot assign named property `tag` onto an array with `Object.assign`",
            ),
            (
                "function f(args: [number[], { extra: number }]): void { Object.assign(...args); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function f(head: [number[]]): void { Object.assign(...head, { extra: 3 }); } function main(): void {}",
                "cannot assign named property `extra` onto an array with `Object.assign`",
            ),
            (
                "function f(a: number[] | string[]): void { Object.assign(a, { tag: 1 }); } function main(): void {}",
                "cannot assign named property `tag` onto an array with `Object.assign`",
            ),
            (
                "function main(): void { const a: number[] = []; const h = Object.assign(() => 1, { label: \"x\" }); Object.assign(a, h); }",
                "cannot assign named property `label` onto an array with `Object.assign`",
            ),
        ];
        for (source, expected) in cases_rejected {
            let messages = compile_messages(source);
            assert!(
                messages.iter().any(|msg| msg.contains(expected)),
                "source `{source}` expected `{expected}`, got {messages:?}"
            );
        }

        let multi = compile_messages(
            "function main(): void { const a: number[] = []; Object.assign(a, { first: 1 }, { second: 2 }); }",
        );
        assert!(
            multi.iter().any(|msg| msg.contains("`first`"))
                && multi.iter().any(|msg| msg.contains("`second`")),
            "expected diagnostics for both sources, got {multi:?}"
        );

        let cases_allowed = [
            "function main(): void { const a: number[] = [1, 2]; Object.assign(a, [9]); }",
            "function main(): void { const a: number[] = [1, 2]; Object.assign(a, { length: 1 }); }",
            "function main(): void { const a: number[] = [1, 2]; Object.assign(a, { \"0\": 9, length: 1 }); }",
            "function main(): void { const a: number[] = [1, 2]; Object.assign(a, {}); }",
            "function main(): void { const a: number[] = [1, 2]; const r: Record<string, number> = { \"2\": 4 }; Object.assign(a, r); }",
            "function main(): void { const a: unknown[] = []; const s: { extra: number }[] = [{ extra: 3 }]; Object.assign(a, s); }",
            "function main(): void { const a: number[] = []; Object.assign(a, new Error(\"msg\")); }",
            "class OnlyGetter { get extra(): number { return 1; } } function main(): void { const a: number[] = []; Object.assign(a, new OnlyGetter()); }",
            "function main(): void { const a: number[] = []; Object.assign(a, \"ab\"); }",
            "function f(a: number[], u: unknown): void { Object.assign(a, u); } function main(): void {}",
            "function f(bytes: Uint8Array): void { Object.assign(bytes, { extra: 1 }); } function main(): void {}",
            "enum Keys { Zero = \"0\", Len = \"length\", Tag = \"tag\" } function f(a: number[], o: Record<Keys.Zero, number>): void { Object.assign(a, o); } function main(): void {}",
            "enum Keys { Zero = \"0\", Len = \"length\", Tag = \"tag\" } function f(a: number[], o: Record<Keys.Len, number>): void { Object.assign(a, o); } function main(): void {}",
        ];
        for source in cases_allowed {
            let messages = compile_messages(source);
            assert!(
                messages.is_empty(),
                "source `{source}` should compile cleanly, got {messages:?}"
            );
        }
    }

    #[test]
    fn compound_and_postfix_array_named_writes_emit_single_diagnostic() {
        for (source, expected) in [
            (
                "function main(): void { const xs: number[] = [1]; xs.push += 1; }",
                "cannot assign to named property `push` on an array",
            ),
            (
                "function main(): void { const xs: number[] = [1]; xs.foo++; }",
                "Property 'foo' does not exist on type 'number[]'.",
            ),
        ] {
            let messages = compile_messages(source);
            assert_eq!(
                messages,
                vec![expected.to_string()],
                "expected single canonical diagnostic for `{source}`, got {messages:?}"
            );
        }
    }

    #[test]
    fn diamond_interface_hierarchy_terminates_without_exponential_blowup() {
        let mut source = String::from("interface I0 extends A1, B1, C1, D1 {}\n");
        for level in 1..15 {
            let next = level + 1;
            for prefix in ["A", "B", "C", "D"] {
                source.push_str(&format!(
                    "interface {prefix}{level} extends A{next}, B{next}, C{next}, D{next} {{}}\n"
                ));
            }
        }
        for prefix in ["A", "B", "C", "D"] {
            source.push_str(&format!("interface {prefix}15 {{}}\n"));
        }
        source.push_str("function f(a: number[], x: I0): void { Object.assign(a, x); }\n");
        source.push_str("function main(): void {}\n");
        let messages = compile_messages(&source);
        assert!(messages.is_empty(), "{messages:?}");
    }
}
