use super::{Flow, Place};
use crate::typechecker::ResolvedLocals;
use crate::typechecker::infer::narrowing::BindingId;
use crate::{
    BinOp, ClosureBody, ExprId, Ident, MangledName, StmtId, Type, TypedAst, TypedExpr,
    TypedExprKind, TypedStmtKind,
};
use std::collections::{HashMap, HashSet};

pub(super) fn connect(
    ast: &TypedAst,
    lowered: &mut TypedAst,
    dependencies: &[&crate::PackageDeclaration],
    locals: &ResolvedLocals,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let mut sources = HashMap::new();
    seed_dependencies(dependencies, flow);
    let escaping = escaping_functions(ast)?;
    // Whether a binding is boxed comes from `lowered`: `ast` was captured before
    // desugaring, which declares the variable of a `for…of` as a new `let`.
    connect_functions(lowered, &escaping, flow)?;
    connect_classes(lowered, flow)?;
    connect_statements(lowered, locals, &mut sources, flow)?;
    connect_closures(lowered, &mut sources, flow)?;
    connect_reads(ast, lowered, dependencies, locals, &sources, flow)?;
    Ok(())
}

fn seed_dependencies(dependencies: &[&crate::PackageDeclaration], flow: &mut Flow) {
    for dependency in dependencies {
        dependency.collect_static_value_bindings(&mut flow.static_value_bindings);
        for (name, ty) in &dependency.runtime_globals {
            if ty == &Type::Unknown {
                flow.widened.insert(Place::Global(name.clone()));
            }
        }
        for (name, signature) in &dependency.runtime_functions {
            if signature.ret == Type::Unknown {
                let name = crate::mangle::last_segment(name);
                if let Some(field) = name.strip_prefix("get ") {
                    flow.widened.insert(Place::Field(field.to_owned()));
                } else {
                    flow.widened.insert(Place::Method(name.into_owned()));
                }
            }
        }
        if !dependency.runtime_functions.is_empty() {
            for declaration in dependency
                .types
                .values()
                .chain(dependency.runtime_types.values())
            {
                if let crate::TypeKind::Class { fields, .. } = &declaration.kind {
                    for name in fields.keys() {
                        flow.widened.insert(Place::Field(name.clone()));
                    }
                }
            }
        }
    }
}

fn escaping_functions(
    ast: &TypedAst,
) -> Result<HashSet<MangledName>, crate::compiler_error::CompilerFailure> {
    // A test may call a function its package's own code never passes such a
    // value, so test exports escape too.
    let mut escaping_functions: HashSet<_> = ast
        .exports
        .iter()
        .chain(&ast.test_exports)
        .map(|export| export.target.clone())
        .collect();
    for index in ast.expr_ids().map_err(crate::codegen::arena_failure)? {
        if let TypedExprKind::FunctionRef { mangled, .. } = &ast
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .kind
        {
            escaping_functions.insert(mangled.clone());
        }
    }
    Ok(escaping_functions)
}

fn connect_functions(
    ast: &TypedAst,
    escaping_functions: &HashSet<MangledName>,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for function in &ast.functions {
        for param in &function.params {
            flow.binding_types
                .insert(param.name.clone(), (param.ty.clone(), param.boxed));
            if escaping_functions.contains(&function.mangled_name) {
                flow.widened.insert(Place::Local(param.name.clone()));
            }
        }
        connect_returns(ast, function.body, Place::Return(function.body), flow)?;
        if escaping_functions.contains(&function.mangled_name) {
            flow.edge(Place::Return(function.body), Place::Element);
            flow.edge(Place::Return(function.body), Place::CallbackReturn);
        }
    }
    Ok(())
}

fn connect_classes(
    ast: &TypedAst,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for item in crate::codegen::local_inherited_mutable_statics(ast) {
        flow.edge(
            Place::Global(item.parent_global),
            Place::Global(item.sub_global),
        );
    }
    for declaration in &ast.types {
        let crate::TypedTypeDecl::Class(class) = declaration else {
            continue;
        };
        for method in &class.methods {
            for param in &method.params {
                flow.binding_types
                    .insert(param.name.clone(), (param.ty.clone(), param.boxed));
                flow.widened.insert(Place::Local(param.name.clone()));
            }
            connect_returns(ast, method.body, Place::Return(method.body), flow)?;
            flow.edge(
                Place::Return(method.body),
                Place::Method(method.name.name.clone()),
            );
            flow.edge(
                Place::Method(method.name.name.clone()),
                Place::Return(method.body),
            );
        }
        for accessor in &class.accessors {
            if let crate::TypedClassAccessor::Getter { body, name, .. } = accessor {
                connect_returns(ast, *body, Place::Return(*body), flow)?;
                flow.edge(Place::Return(*body), Place::Field(name.name.clone()));
                flow.edge(Place::Field(name.name.clone()), Place::Return(*body));
            }
            if let crate::TypedClassAccessor::Setter { param, .. } = accessor {
                flow.widened.insert(Place::Local(param.name.clone()));
                flow.binding_types
                    .insert(param.name.clone(), (param.ty.clone(), param.boxed));
                flow.edge(
                    Place::Field(accessor.name().name.clone()),
                    Place::Local(param.name.clone()),
                );
            }
        }
        for param in class.effective_ctor_params() {
            flow.binding_types
                .insert(param.name.clone(), (param.ty.clone(), param.boxed));
            flow.widened.insert(Place::Local(param.name.clone()));
            if class
                .fields
                .iter()
                .any(|field| field.auto_assigned && field.name.name == param.name.name)
            {
                flow.edge(
                    Place::Local(param.name.clone()),
                    Place::Field(param.name.name.clone()),
                );
            }
        }
        for field in &class.fields {
            if let Some(value) = field.initializer {
                flow.value(value, Place::Field(field.name.name.clone()));
            }
        }
    }
    Ok(())
}

fn connect_statements(
    ast: &TypedAst,
    locals: &ResolvedLocals,
    sources: &mut HashMap<Ident, ExprId>,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for id in ast.stmt_ids().map_err(crate::codegen::arena_failure)? {
        match &ast
            .try_stmt(id)
            .map_err(crate::codegen::arena_failure)?
            .kind
        {
            TypedStmtKind::Let {
                name,
                ty,
                value,
                boxed,
                ..
            } => {
                flow.binding_types
                    .insert(name.clone(), (ty.clone(), *boxed));
                flow.value(*value, Place::Local(name.clone()));
            }
            TypedStmtKind::Const {
                name, ty, value, ..
            } => {
                flow.binding_types.insert(name.clone(), (ty.clone(), false));
                flow.value(*value, Place::Local(name.clone()));
            }
            TypedStmtKind::AssignLocal { value, .. } => {
                if let Some(name) = locals.writes.get(&id) {
                    flow.value(*value, Place::Local(name.clone()));
                }
            }
            TypedStmtKind::AssignGlobal { mangled, value, .. } => {
                // Only widen globals defined by this module; imported globals
                // keep the physical Wasm type exported by their producer.
                if ast
                    .globals
                    .iter()
                    .any(|global| &global.mangled_name == mangled)
                {
                    flow.value(*value, Place::Global(mangled.clone()));
                }
            }
            TypedStmtKind::AssignIndex { value, .. } => flow.value(*value, Place::Element),
            TypedStmtKind::AssignField { name, value, .. }
            | TypedStmtKind::SuperSet { name, value, .. } => {
                flow.value(*value, Place::Field(name.name.clone()));
            }
            TypedStmtKind::NarrowRegion {
                binding, source, ..
            } => {
                sources.insert(binding.clone(), *source);
            }
            _ => {}
        }
    }
    Ok(())
}

fn connect_closures(
    ast: &TypedAst,
    sources: &mut HashMap<Ident, ExprId>,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for id in ast.expr_ids().map_err(crate::codegen::arena_failure)? {
        // A placeholder can reuse the real closure's parameter identities.
        // Only the real body has reads and determines their cell storage.
        if ast.placeholder_closures.contains(&id) {
            continue;
        }
        match &ast
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .kind
        {
            TypedExprKind::Narrowed {
                binding, source, ..
            } => {
                sources.insert(binding.clone(), *source);
            }
            TypedExprKind::Closure { params, body, .. } => {
                flow.edge(Place::ClosureReturn(id), Place::Element);
                flow.edge(Place::ClosureReturn(id), Place::CallbackReturn);
                for param in params {
                    flow.binding_types
                        .insert(param.name.clone(), (param.ty.clone(), param.boxed));
                    flow.widened.insert(Place::Local(param.name.clone()));
                }
                match body {
                    ClosureBody::Expr(value) => flow.value(*value, Place::ClosureReturn(id)),
                    ClosureBody::Block(body) => {
                        connect_returns(ast, *body, Place::ClosureReturn(id), flow)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn connect_reads(
    ast: &TypedAst,
    lowered: &mut TypedAst,
    dependencies: &[&crate::PackageDeclaration],
    locals: &ResolvedLocals,
    sources: &HashMap<Ident, ExprId>,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    seed_imported_callbacks(ast, dependencies, flow)?;
    for id in ast.expr_ids().map_err(crate::codegen::arena_failure)? {
        connect_expression(ast, id, flow)?;
        seed_logical_storage(ast, id, flow)?;
        seed_imported_read(ast, dependencies, id, flow)?;
        seed_never_read(ast, id, flow)?;
        if let Some(name) = locals.reads.get(&id) {
            flow.edge(Place::Local(name.clone()), Place::Expr(id));
            if matches!(
                ast.try_expr(id)
                    .map_err(crate::codegen::arena_failure)?
                    .kind,
                TypedExprKind::PostfixUnary { .. }
            ) {
                flow.value(id, Place::Local(name.clone()));
            }
        }
        connect_live_narrow_read(ast, lowered, locals, sources, id, flow)?;
    }
    Ok(())
}

/// Keep both short-circuit outcomes when the authored type omits a value the
/// left operand can produce.
fn seed_logical_storage(
    ast: &TypedAst,
    id: ExprId,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let expr = ast.try_expr(id).map_err(crate::codegen::arena_failure)?;
    let TypedExprKind::Binary { op, lhs, rhs } = expr.kind else {
        return Ok(());
    };
    if !matches!(op, BinOp::And | BinOp::Or) {
        return Ok(());
    }
    let lhs_ty = &ast.try_expr(lhs).map_err(crate::codegen::arena_failure)?.ty;
    if lhs_ty.any_member(&|member| matches!(member, Type::InterfaceRef { .. })) {
        // A structural interface can hold a boxed falsy primitive.
        flow.widened.insert(Place::Expr(lhs));
    }
    if op == BinOp::And
        && expr.ty == ast.try_expr(rhs).map_err(crate::codegen::arena_failure)?.ty
        && generic_primitive_intersection_can_be_falsy(lhs_ty)
    {
        // An alternate front end can give `a && b` only the type of `b` even
        // when `a` is a narrowed parameter (`T & false`, `T & number`, etc.).
        flow.widened.insert(Place::Expr(id));
    }
    Ok(())
}

fn generic_primitive_intersection_can_be_falsy(ty: &Type) -> bool {
    use crate::typechecker::infer::narrowing::{TruthinessClass, truthiness_class};

    match ty.without_aliases() {
        Type::Union(members) => members
            .iter()
            .any(generic_primitive_intersection_can_be_falsy),
        Type::Intersection(members) => {
            !matches!(
                truthiness_class(ty),
                TruthinessClass::AlwaysTruthy | TruthinessClass::Dynamic
            ) && members
                .iter()
                .any(|member| matches!(member.peel(), Type::TypeVar(_) | Type::GenericParam { .. }))
        }
        _ => false,
    }
}

/// A read typed `never` still yields what its binding, field or element
/// holds: tsc types `[]` as `never[]`, which an alias can fill, and lets a
/// write store such an element anywhere. The read is wide, so what consumes it
/// takes the value as it is rather than trusting that no value exists.
fn seed_never_read(
    ast: &TypedAst,
    id: ExprId,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let expr = ast.try_expr(id).map_err(crate::codegen::arena_failure)?;
    let is_read = matches!(
        expr.kind,
        TypedExprKind::LocalRef { .. }
            | TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::FieldAccess { .. }
            | TypedExprKind::SuperGet { .. }
            | TypedExprKind::IndexAccess { .. }
    );
    if is_read && matches!(expr.ty, Type::Never) {
        flow.widened.insert(Place::Expr(id));
    }
    Ok(())
}

fn seed_imported_callbacks(
    ast: &TypedAst,
    dependencies: &[&crate::PackageDeclaration],
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for id in ast.expr_ids().map_err(crate::codegen::arena_failure)? {
        let TypedExprKind::FunctionRef { mangled, .. } = &ast
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .kind
        else {
            continue;
        };
        if dependencies
            .iter()
            .filter_map(|dependency| dependency.runtime_functions.get(mangled))
            .any(|signature| signature.ret == Type::Unknown)
        {
            flow.widened.insert(Place::Element);
            flow.widened.insert(Place::CallbackReturn);
            break;
        }
    }
    Ok(())
}

fn seed_imported_read(
    ast: &TypedAst,
    dependencies: &[&crate::PackageDeclaration],
    id: ExprId,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match &ast
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .kind
    {
        TypedExprKind::Call { mangled, .. } | TypedExprKind::GenericCall { mangled, .. } => {
            if dependencies
                .iter()
                .filter_map(|defs| defs.runtime_functions.get(mangled))
                .any(|signature| signature.ret == Type::Unknown)
            {
                flow.widened.insert(Place::Expr(id));
            }
        }
        TypedExprKind::GlobalRef { mangled, .. }
            if dependencies
                .iter()
                .any(|defs| defs.runtime_globals.get(mangled) == Some(&Type::Unknown)) =>
        {
            flow.widened.insert(Place::Expr(id));
        }
        _ => {}
    };
    Ok(())
}

fn connect_live_narrow_read(
    ast: &TypedAst,
    lowered: &mut TypedAst,
    locals: &ResolvedLocals,
    sources: &HashMap<Ident, ExprId>,
    id: ExprId,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let expr = ast.try_expr(id).map_err(crate::codegen::arena_failure)?;
    let TypedExprKind::LocalNarrowRef { path, .. } = &expr.kind else {
        return Ok(());
    };
    let Some(source) = live_source(ast, lowered, locals, sources, id, flow)? else {
        return Ok(());
    };
    flow.live_reads.insert(id, source);
    flow.value(source, Place::Expr(id));
    if let TypedExprKind::GlobalRef { mangled, .. } = &lowered
        .try_expr(source)
        .map_err(crate::codegen::arena_failure)?
        .kind
    {
        flow.edge(Place::Global(mangled.clone()), Place::Expr(source));
    }
    let unstable = !path.chain.is_empty()
        || matches!(path.root, BindingId::Global(_))
        || locals
            .reads
            .get(&id)
            .and_then(|name| flow.binding_types.get(name))
            .is_some_and(|(_, boxed)| *boxed);
    let _: () = if unstable
        && lowered
            .try_expr(source)
            .map_err(crate::codegen::arena_failure)?
            .ty
            != ast.try_expr(id).map_err(crate::codegen::arena_failure)?.ty
    {
        flow.widened.insert(Place::Expr(id));
    };
    Ok(())
}

fn live_source(
    ast: &TypedAst,
    lowered: &mut TypedAst,
    locals: &ResolvedLocals,
    sources: &HashMap<Ident, ExprId>,
    id: ExprId,
    flow: &mut Flow,
) -> Result<Option<ExprId>, crate::compiler_error::CompilerFailure> {
    let TypedExprKind::LocalNarrowRef { binding, path } = &ast
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .kind
    else {
        return Ok(None);
    };
    if !path.chain.is_empty() {
        return Ok(sources.get(binding).copied());
    }
    let span = ast
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .span;
    match &path.root {
        BindingId::Global(mangled) => {
            let expr = if let Some(global) = ast.globals.iter().find(|g| g.mangled_name == *mangled)
            {
                Some(TypedExpr {
                    kind: TypedExprKind::GlobalRef {
                        mangled: mangled.clone(),
                        name: global.name.clone(),
                    },
                    span,
                    ty: global.ty.clone(),
                })
            } else {
                let mut found = None;
                for candidate in ast.expr_ids().map_err(crate::codegen::arena_failure)? {
                    let expr = ast
                        .try_expr(candidate)
                        .map_err(crate::codegen::arena_failure)?;
                    if matches!(&expr.kind, TypedExprKind::GlobalRef { mangled: name, .. } if name == mangled)
                    {
                        found = Some(expr.clone());
                        break;
                    }
                }
                found
            };
            expr.map(|expr| {
                lowered
                    .try_push_expr(expr)
                    .map_err(crate::codegen::arena_failure)
            })
            .transpose()
        }
        BindingId::Local { .. } => {
            let Some(name) = locals.reads.get(&id) else {
                return Ok(None);
            };
            let Some((ty, boxed)) = flow.binding_types.get(name) else {
                return Ok(None);
            };
            let source = lowered
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::LocalRef {
                        ident: name.clone(),
                        boxed: *boxed,
                    },
                    span,
                    ty: ty.clone(),
                })
                .map_err(crate::codegen::arena_failure)?;
            flow.edge(Place::Local(name.clone()), Place::Expr(source));
            Ok(Some(source))
        }
        BindingId::This => Ok(sources.get(binding).copied()),
    }
}

fn connect_expression(
    ast: &TypedAst,
    id: ExprId,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let target = Place::Expr(id);
    let _: () = match &ast
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .kind
    {
        TypedExprKind::OptionalChain { base, parts } => {
            connect_optional_chain(ast, id, *base, parts, flow)?;
        }
        TypedExprKind::GlobalRef { mangled, .. } => {
            flow.edge(Place::Global(mangled.clone()), target);
        }
        TypedExprKind::PostfixUnary {
            target: postfix, ..
        } => match postfix {
            crate::PostfixTarget::Global {
                mangled, target_ty, ..
            } => {
                flow.edge(Place::Global(mangled.clone()), target.clone());
                if ast
                    .globals
                    .iter()
                    .any(|global| &global.mangled_name == mangled)
                {
                    flow.value(id, Place::Global(mangled.clone()));
                }
                if target_ty != &ast.try_expr(id).map_err(crate::codegen::arena_failure)?.ty {
                    flow.widened.insert(target);
                }
            }
            crate::PostfixTarget::Local { target_ty, .. } => {
                if target_ty != &ast.try_expr(id).map_err(crate::codegen::arena_failure)?.ty {
                    flow.widened.insert(target);
                }
            }
            crate::PostfixTarget::Field { name, .. } => {
                flow.widened.insert(target);
                flow.value(id, Place::Field(name.name.clone()));
            }
            crate::PostfixTarget::Index { receiver, .. }
                if ast
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?
                    .peel()
                    != &Type::Uint8Array =>
            {
                flow.widened.insert(target);
                flow.value(id, Place::Element);
            }
            crate::PostfixTarget::Index { .. } => {}
        },
        TypedExprKind::Binary {
            op:
                op @ (BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Rem
                | BinOp::Pow
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr
                | BinOp::UnsignedShr
                | BinOp::And
                | BinOp::Or),
            lhs,
            rhs,
        } => {
            if !matches!(op, BinOp::And | BinOp::Or)
                && crate::codegen::comparison::is_number(
                    &ast.try_expr(id).map_err(crate::codegen::arena_failure)?.ty,
                )
                && (may_hide_bigint(ast, *lhs)? || may_hide_bigint(ast, *rhs)?)
            {
                flow.widened.insert(target.clone());
            }
            flow.value(*lhs, target.clone());
            flow.value(*rhs, target);
        }
        TypedExprKind::Unary { op, operand } if !matches!(op, crate::UnOp::Not) => {
            if matches!(op, crate::UnOp::BitNot | crate::UnOp::Neg)
                && may_hide_bigint(ast, *operand)?
            {
                flow.widened.insert(target.clone());
            }
            flow.value(*operand, target);
        }
        TypedExprKind::Narrowed { inner, .. } => flow.value(*inner, target),
        TypedExprKind::NonNullAssert { value } => flow.value(*value, target),
        TypedExprKind::EffectThen { result, .. } | TypedExprKind::Sequence { result, .. } => {
            flow.value(*result, target);
        }
        TypedExprKind::Ternary { then_, else_, .. } => {
            flow.value(*then_, target.clone());
            flow.value(*else_, target);
        }
        TypedExprKind::NullishCoalesce { lhs, rhs } => {
            flow.value(*lhs, target.clone());
            flow.value(*rhs, target);
        }
        TypedExprKind::Call { mangled, args, .. } => {
            if let Some(function) = ast.functions.iter().find(|f| f.mangled_name == *mangled) {
                flow.edge(Place::Return(function.body), target);
                for (arg, param) in args.iter().zip(&function.params) {
                    flow.value(*arg, Place::Local(param.name.clone()));
                }
            }
            for declaration in &ast.types {
                if let crate::TypedTypeDecl::Class(class) = declaration
                    && *mangled == crate::mangle::extend(&class.mangled_name, "constructor")
                {
                    for (arg, param) in args.iter().zip(class.effective_ctor_params()) {
                        flow.value(*arg, Place::Local(param.name.clone()));
                    }
                }
            }
        }
        TypedExprKind::GenericCall { mangled, args, .. } => {
            if let Some(function) = ast.functions.iter().find(|f| f.mangled_name == *mangled) {
                flow.edge(Place::Return(function.body), target);
                for (arg, param) in args.iter().zip(&function.params) {
                    flow.value(arg.expr, Place::Local(param.name.clone()));
                }
            }
        }
        TypedExprKind::InterfacePropertyAccess {
            receiver,
            iface,
            name,
        } => {
            if super::deletable_match_metadata(iface, &name.name) {
                flow.widened.insert(target.clone());
            }
            if super::dynamic_member_interface(iface) {
                flow.value(*receiver, target);
            }
        }
        TypedExprKind::MethodCall {
            receiver,
            member,
            args,
            ..
        } => {
            flow.value(*receiver, target.clone());
            match member {
                crate::Member::Named(name) => method_call_flow(ast, flow, name, args, target),
                crate::Member::CallSignature(_) => {
                    if !flow.is_static_value_binding(ast, *receiver)? {
                        flow.widened.insert(target.clone());
                        flow.edge(Place::CallbackReturn, target);
                    }
                }
                crate::Member::ConstructSignature(_) => {}
            }
        }
        TypedExprKind::SuperMethodCall { name, args, .. } => {
            method_call_flow(ast, flow, name, args, target);
        }
        TypedExprKind::GenericMethodCall {
            receiver,
            member,
            args,
            return_cast,
            ..
        } => {
            flow.value(*receiver, target.clone());
            flow.value(*receiver, Place::Element);
            if let Some(name) = member.as_named() {
                flow.edge(Place::Method(name.name.clone()), target.clone());
            }
            if matches!(member, crate::Member::CallSignature(_))
                && !flow.is_static_value_binding(ast, *receiver)?
            {
                flow.widened.insert(target.clone());
                flow.edge(Place::CallbackReturn, target.clone());
            }
            if return_cast.is_some() {
                flow.widened.insert(target.clone());
                flow.edge(Place::Element, target);
            }
            for arg in args.iter().filter(|arg| arg.is_generic) {
                flow.value(arg.expr, Place::Element);
            }
        }
        TypedExprKind::CallClosure { .. } => {
            flow.widened.insert(target.clone());
            flow.edge(Place::CallbackReturn, target);
        }
        TypedExprKind::IntrinsicCall {
            kind: crate::Intrinsic::JsonStringify,
            ..
        } if ast.widened_missing_reads.contains_key(&id) => {
            // A held missing JSON text must stay wide through captured locals
            // and their narrowing regions, just as an indexed read does.
            flow.widened.insert(target);
        }
        TypedExprKind::IndexAccess { receiver, .. }
            if ast
                .source_type(*receiver)
                .map_err(crate::codegen::arena_failure)?
                .peel()
                != &Type::Uint8Array =>
        {
            flow.widened.insert(target.clone());
            flow.edge(Place::Element, target.clone());
            flow.value(*receiver, target);
        }
        TypedExprKind::DeleteField { name, .. } => {
            // A required field can disappear through an optional structural view.
            flow.widened.insert(Place::Field(name.name.clone()));
        }
        TypedExprKind::SuperGet { name, .. } => {
            flow.edge(Place::Field(name.name.clone()), target);
        }
        TypedExprKind::FieldAccess {
            receiver,
            name,
            private_name: _,
        } => {
            flow.widened.insert(target.clone());
            flow.edge(Place::Field(name.name.clone()), target.clone());
            flow.value(*receiver, target);
        }
        TypedExprKind::ArrayLiteral { elements, .. } => {
            for element in elements {
                flow.value(element.expr_id(), Place::Element);
            }
        }
        TypedExprKind::TupleLiteral { elements, .. } => {
            for element in elements {
                flow.value(*element, Place::Element);
            }
        }
        TypedExprKind::ObjectLiteral { fields, .. } => {
            for field in fields {
                if let Some(value) = field.source.literal_expr_id() {
                    flow.value(value, Place::Field(field.name.name.clone()));
                }
            }
        }
        _ => {}
    };
    Ok(())
}

/// A call of the method `name`: its result is what a method of that name
/// returns, and its arguments reach the parameters of each class method so
/// named.
fn method_call_flow(
    ast: &TypedAst,
    flow: &mut Flow,
    name: &crate::Ident,
    args: &[ExprId],
    target: Place,
) {
    flow.edge(Place::Method(name.name.clone()), target);
    for declaration in &ast.types {
        if let crate::TypedTypeDecl::Class(class) = declaration {
            for method in class
                .methods
                .iter()
                .filter(|method| method.name.name == name.name)
            {
                for (arg, param) in args.iter().zip(&method.params) {
                    flow.value(*arg, Place::Local(param.name.clone()));
                }
            }
        }
    }
}

fn connect_returns(
    ast: &TypedAst,
    body: StmtId,
    target: Place,
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match &ast
        .try_stmt(body)
        .map_err(crate::codegen::arena_failure)?
        .kind
    {
        TypedStmtKind::Return(Some(value)) => flow.value(*value, target),
        TypedStmtKind::Block(stmts) => {
            for stmt in stmts {
                connect_returns(ast, *stmt, target.clone(), flow)?;
            }
        }
        TypedStmtKind::If {
            then_block,
            else_block,
            ..
        } => {
            connect_returns(ast, *then_block, target.clone(), flow)?;
            if let Some(body) = else_block {
                connect_returns(ast, *body, target, flow)?;
            }
        }
        TypedStmtKind::While { body, .. }
        | TypedStmtKind::NarrowRegion { body, .. }
        | TypedStmtKind::For { body, .. }
        | TypedStmtKind::ForOf { body, .. }
        | TypedStmtKind::DoWhile { body, .. } => connect_returns(ast, *body, target, flow)?,
        TypedStmtKind::Switch { cases, default, .. } => {
            for case in cases {
                connect_returns(ast, case.body, target.clone(), flow)?;
            }
            if let Some(body) = default {
                connect_returns(ast, *body, target, flow)?;
            }
        }
        TypedStmtKind::Try {
            body,
            catches,
            finally,
        } => {
            connect_returns(ast, *body, target.clone(), flow)?;
            for clause in catches {
                connect_returns(ast, clause.body, target.clone(), flow)?;
            }
            if let Some(body) = finally {
                connect_returns(ast, *body, target, flow)?;
            }
        }
        _ => {}
    };
    Ok(())
}

/// Whether an operator may read a bigint from `operand` where its type doesn't
/// say so. TypeScript gives `-object`, `-T` and `T - T` a `number` result, but
/// conversion or generic instantiation can produce a bigint.
fn may_hide_bigint(
    ast: &TypedAst,
    operand: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let operand = ast
        .try_expr(operand)
        .map_err(crate::codegen::arena_failure)?;
    Ok(!matches!(
        operand.ty.primitive_behavior(),
        Type::Number
            | Type::NumberLiteral(_)
            | Type::BigInt
            | Type::String
            | Type::StringLiteral(_)
            | Type::Boolean
            | Type::BooleanLiteral(_)
    ))
}

fn connect_optional_chain(
    ast: &TypedAst,
    id: ExprId,
    base: ExprId,
    parts: &[crate::TypedChainPart],
    flow: &mut Flow,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let target = Place::Expr(id);
    let source_types = ast.runtime_chain_types.get(&id);
    let mut receiver_ty = ast
        .source_type(base)
        .map_err(crate::codegen::arena_failure)?;
    let mut receiver = Place::Expr(base);
    for (index, part) in parts.iter().enumerate() {
        let step = Place::Chain(id, index);
        match part {
            crate::TypedChainPart::Index { result_ty, .. } => {
                let receiver_type =
                    crate::typechecker::infer::narrowing::strip_nullish(receiver_ty);
                if receiver_type.peel() != &Type::Uint8Array {
                    flow.widened.insert(step.clone());
                    flow.edge(Place::Element, step.clone());
                    flow.edge(receiver.clone(), step.clone());
                }
                if let Type::Array(element) = receiver_type.peel()
                    && element.as_ref() != result_ty
                {
                    flow.widened.insert(step.clone());
                }
            }
            crate::TypedChainPart::Field { name, .. } => {
                flow.widened.insert(step.clone());
                flow.edge(Place::Field(name.name.clone()), step.clone());
                flow.edge(receiver.clone(), step.clone());
            }
            crate::TypedChainPart::InterfaceProperty { iface, name, .. } => {
                if super::deletable_match_metadata(iface, &name.name) {
                    flow.widened.insert(step.clone());
                }
                if super::dynamic_member_interface(iface) {
                    flow.edge(receiver.clone(), step.clone());
                }
            }
            crate::TypedChainPart::MethodCall { member, .. } => {
                flow.edge(receiver.clone(), step.clone());
                match member {
                    crate::Member::Named(name) => {
                        flow.edge(Place::Method(name.name.clone()), step.clone());
                    }
                    crate::Member::CallSignature(_) => {
                        flow.widened.insert(step.clone());
                        flow.edge(Place::CallbackReturn, step.clone());
                    }
                    crate::Member::ConstructSignature(_) => {}
                }
            }
            crate::TypedChainPart::Call { .. } => {
                flow.widened.insert(step.clone());
                flow.edge(Place::CallbackReturn, step.clone());
            }
            crate::TypedChainPart::NonNull { .. } | crate::TypedChainPart::Constraint { .. } => {
                flow.edge(receiver.clone(), step.clone());
            }
        }
        receiver = step.clone();
        if index + 1 == parts.len() {
            flow.edge(step, target.clone());
        }
        receiver_ty = source_types
            .and_then(|types| types.get(index + 1))
            .unwrap_or_else(|| part.result_ty());
    }
    Ok(())
}
