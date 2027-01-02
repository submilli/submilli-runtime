//! Recursive emitter for typed expressions.
//!
//! Walks a [`TypedExprKind`] tree and pushes Wasm instructions onto a
//! [`FunctionEmitter`]. Stateless — pure recursion over `&CodegenCtx` plus
//! mutation of the supplied emitter; both `_start`'s initializer code and
//! function bodies share this single dispatch.
//!
//! Missing emission metadata returns a compiler failure; the caller discards
//! the owned emitter and module before publishing Wasm.

use crate::codegen::CodegenCtx;
use crate::codegen::arithmetic::{Arithmetic, arithmetic_name};
use crate::codegen::bounds::receiver_name;
use crate::codegen::bounds::{
    emit_checked_index, emit_checked_index_with_length, stash_array_length, stash_index_operand,
};
use crate::codegen::comparison::{Comparison, is_number, relational_name};
use crate::codegen::field_names::{GET_FIELD, GET_REQUIRED_FIELD};
use crate::codegen::function_emitter::FunctionEmitter;
use crate::codegen::function_emitter::cast;
use crate::codegen::symbol_table::{MethodSlotAbi, may_hold_null};
use crate::runtime::prelude::index::IndexAccess;
use crate::typechecker::infer::narrowing::{
    BindingId, CastInfo, ReferencePath, cast_info_for, falsy_part, truthy_part,
};
use crate::{
    BinOp, ExprId, Ident, Intrinsic, Type, TypedExprKind, TypedObjectFieldSource,
    TypedObjectMember, UnOp,
};
use std::collections::HashMap;
use wasm_encoder::{BlockType, HeapType, Ieee64, Instruction, RefType, ValType};

/// Emit code for the expression at `id`, leaving its result on the Wasm
/// stack. Records the expression's source span against the emitter so the
/// DWARF wiring task can recover instruction-offset → source-position
/// mappings later.
pub fn emit_expr(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if let Some(flag) = take_present_flag_part(emitter, id) {
        return emit_value_setting_flag(emitter, ctx, id, flag);
    }
    // `Sub.hello()` reads `Sub` before it reaches `Base`'s static method.
    if let Some(class) = ctx.ta.inherited_static_receivers.get(&id) {
        crate::codegen::init_guard::emit_check(emitter, ctx, class);
    }
    let kind = &ctx
        .ta
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .kind;
    let call_boundary = matches!(
        kind,
        TypedExprKind::Call { .. }
            | TypedExprKind::CallClosure { .. }
            | TypedExprKind::VirtualCall { .. }
            | TypedExprKind::GenericCall { .. }
            | TypedExprKind::MethodCall { .. }
            | TypedExprKind::GenericMethodCall { .. }
            | TypedExprKind::IntrinsicCall { .. }
            | TypedExprKind::SuperCtorCall { .. }
            | TypedExprKind::SuperMethodCall { .. }
            | TypedExprKind::SuperGet { .. }
            | TypedExprKind::OptionalChain { .. }
    );
    let mark = call_boundary.then(|| emitter.single_evaluation_mark());
    let cache_tuple_source =
        ctx.ta.tuple_call_spread_sources.contains(&id) && emitter.evaluated_slot(id).is_none();
    emit_expr_value(emitter, ctx, id)?;
    if let Some(mark) = mark {
        emitter.end_single_evaluations(mark)?;
    }
    if cache_tuple_source {
        let ty = &ctx
            .ta
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        let slot = emitter.add_anonymous_local(ctx.symbols.value_type(ty)?)?;
        emitter.instruction(Instruction::LocalTee(slot));
        emitter.record_single_evaluation(id, slot)?;
    }
    // Preserve concrete field validators while the expression still carries
    // its class arguments, before a surrounding cast or slot erases them.
    crate::codegen::field_guards::attach(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    Ok(())
}

fn emit_receiver(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, id)?;
    let source = &ctx
        .ta
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    let target = ctx
        .ta
        .source_type(id)
        .map_err(crate::codegen::arena_failure)?;
    let _: () = if source != target {
        crate::codegen::cast_check::emit_operation_cast_on_stack(emitter, ctx, source, target)?;
    };
    Ok(())
}

fn emit_expr_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let expr = ctx.ta.try_expr(id).map_err(crate::codegen::arena_failure)?;
    emitter.record_span(expr.span);
    // A node the enclosing statement already evaluated into a local — see
    // `FunctionEmitter::single_evaluations`.
    if let Some(slot) = emitter.evaluated_slot(id) {
        emitter.instruction(Instruction::LocalGet(slot));
        return Ok(());
    }
    let _: () = match &expr.kind {
        TypedExprKind::Number(v) => {
            emitter.instruction(Instruction::F64Const(Ieee64::from(*v)));
        }
        TypedExprKind::BigInt(digits) => emit_bigint_literal(emitter, ctx, digits)?,
        TypedExprKind::Boolean(b) => {
            emitter.instruction(Instruction::I32Const(if *b { 1 } else { 0 }));
        }
        // String literals materialize via the prelude's vtable global +
        // `array.new_data` + `struct.new $string`, reading from the
        // per-literal passive data segment that StringPool assigned.
        TypedExprKind::String(_) => {
            let pool_idx = ctx.strings.locations.get(&id).copied().ok_or_else(|| {
                crate::codegen::internal_failure("a string literal was not interned")
            })?;
            super::emit_pooled_string(emitter, ctx, pool_idx)?;
        }
        TypedExprKind::Regex { source, flags } => {
            emit_regex_literal(emitter, ctx, source, flags)?;
        }
        TypedExprKind::TemplateObject { cooked, raw } => {
            crate::codegen::template_objects::emit(emitter, ctx, id, cooked, raw)?;
        }
        TypedExprKind::Sequence { stmts, result } => {
            for &stmt in stmts {
                super::stmt::emit_statement(emitter, ctx, stmt)?;
            }
            emit_expr(emitter, ctx, *result)?;
        }
        TypedExprKind::EffectThen { effect, result } => {
            emit_expr(emitter, ctx, *effect)?;
            emitter.instruction(Instruction::Drop);
            emit_expr(emitter, ctx, *result)?;
        }
        TypedExprKind::Binary { op, lhs, rhs } => {
            emit_binary(emitter, ctx, *op, *lhs, *rhs, &expr.ty)?;
        }
        TypedExprKind::Unary { op, operand } => {
            emit_unary(emitter, ctx, *op, *operand, &expr.ty)?;
        }
        TypedExprKind::LocalRef { ident, boxed } => {
            if ctx.ta.parameter_inputs.contains(&id) {
                let (slot, source) = emitter
                    .parameter_input_slots
                    .get(&ident.name)
                    .cloned()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("parameter input slot is missing")
                    })?;
                emitter.instruction(Instruction::LocalGet(slot));
                cast::emit_coerce_to_slot(emitter, ctx, &source, &expr.ty)?;
                return Ok(());
            }
            // Function-scope binding (parameter, function-local
            // `let`/`const`, or captured-by-closure — captures are
            // materialized as ordinary locals at the closure
            // prologue, see `emit_closure_function`). Boxed reads
            // load the `(ref $box_T)` slot, `struct.get` the value
            // field, then recover the declared type from the cell's
            // erased payload. Non-boxed reads are a plain `local.get`.
            let slot = emitter.require_local_slot(&ident.name)?;
            // A local holding a read that may have found no value is stored,
            // and boxed, as `T | undefined`.
            let maybe_missing = emitter.maybe_missing_slots.get(&slot).cloned();
            let stored_ty = maybe_missing
                .as_ref()
                .map_or(&expr.ty, |local| &local.storage);
            if *boxed {
                let box_idx = ctx.symbols.box_type_idx(stored_ty)?.ok_or_else(|| {
                    crate::codegen::internal_failure("box type registered for every boxed LocalRef")
                })?;
                super::binding_cells::read(emitter, ctx, slot, box_idx)?;
                cast::emit_unerase(emitter, ctx, stored_ty)?;
            } else {
                emitter.instruction(Instruction::LocalGet(slot));
            }
            if let Some(local) = maybe_missing.as_ref() {
                // A use the typechecker left at `T` tests the value: a missing
                // one throws here. A check takes it as it is, at
                // `T | undefined`, which the typechecker records. A use typed
                // with room for `undefined` also takes it as it is when the
                // local has no present flag: a local declared `T | undefined`
                // may hold a real `undefined` (never assigned, `v = undefined`),
                // which only a flag could tell from a missing read. A local
                // with a flag decides by the record alone: its narrowed type
                // `T & ({} | undefined)` holds `undefined` too.
                let checked = ctx.ta.widened_missing_reads.contains_key(&id)
                    || (local.present_flag.is_none()
                        && ctx
                            .ta
                            .source_type(id)
                            .map_err(crate::codegen::arena_failure)?
                            .holds_undefined());
                if checked {
                    cast::emit_coerce_to_slot(emitter, ctx, &local.storage, &expr.ty)?;
                } else {
                    let stack = ctx.symbols.value_type(stored_ty)?;
                    emit_missing_local_check(emitter, ctx, slot, stack)?;
                    cast::emit_cast_to(emitter, ctx, &expr.ty)?;
                }
            }
        }
        // A guard that rules out every value leaves no shadow to read, and
        // no value ever reaches the read.
        TypedExprKind::LocalNarrowRef { .. } if inferred_never(ctx, id)? => {
            emitter.instruction(Instruction::Unreachable);
        }
        TypedExprKind::LocalNarrowRef { binding, path, .. } => {
            emit_local_narrow_ref(emitter, ctx, binding, path, &expr.ty)?;
        }
        TypedExprKind::GlobalRef { mangled, .. } => {
            emit_global_ref(emitter, ctx, mangled, &expr.ty)?;
        }
        TypedExprKind::FunctionRef { mangled, .. } => {
            crate::codegen::init_guard::emit_check(emitter, ctx, mangled);
            emit_function_ref(emitter, ctx, mangled, &expr.ty)?;
        }
        TypedExprKind::ClassValue { class } => {
            // Reading the class before its declaration has run throws, as
            // JavaScript's does.
            crate::codegen::init_guard::emit_check(emitter, ctx, class);
            emit_class_value(emitter, ctx, class, &expr.ty)?;
        }
        TypedExprKind::PrivateStaticDefined { mangled } => {
            crate::codegen::init_guard::emit_is_defined(emitter, ctx, mangled)?;
        }
        TypedExprKind::Call { mangled, args, .. } => {
            crate::codegen::init_guard::emit_check(emitter, ctx, mangled);
            if args.is_empty() {
                emit_discarded_call_arguments(emitter, ctx, expr.span)?;
            }
            emit_symbol_call(emitter, ctx, mangled, args, &expr.ty, expr.span)?;
        }
        TypedExprKind::SuperCtorCall { parent, args } => {
            // Direct call of the parent's constructor *init* fn on the current
            // `this` (self-first ABI), initializing the parent-declared fields.
            // A generic parent's declared ctor params erase to boxed slots.
            let this = emitter.this_local().ok_or_else(|| {
                crate::codegen::internal_failure("super(...) only inside a constructor body")
            })?;
            emitter.instruction(Instruction::LocalGet(this));
            let ctor_abi = ctx.symbols.class_ctor_abi(parent).map(<[ValType]>::to_vec);
            let ctor_param_tys = ctx.symbols.class_ctor_param_types(parent);
            let init = ctx
                .symbols
                .class_ctor_init_func_idx(parent)
                .ok_or_else(|| crate::codegen::internal_failure("parent ctor init fn allocated"))?;
            // A host parent's declared defaults replace an `undefined` argument.
            let defaults = ctx.symbols.host_call_defaults(init, args.len()).to_vec();
            if args.is_empty() {
                emit_discarded_call_arguments(emitter, ctx, expr.span)?;
            }
            emit_args_into_slots_with_defaults(
                emitter,
                ctx,
                args,
                ctor_abi.as_deref(),
                |i| {
                    ctor_param_tys
                        .get(i)
                        .is_some_and(crate::codegen::closure_coercions::is_rest_function)
                },
                &defaults,
            )?;
            emitter.instruction(Instruction::Call(init));
            if emitter.in_loop() {
                emit_super_called_once_check(emitter, ctx)?;
            }
            // Own field initializers / parameter-property copies run right after
            // the parent is initialized, before the rest of the constructor body.
            if let Some(mangled) = emitter.ctor_class().cloned() {
                emit_class_field_setup(emitter, ctx, &mangled)?;
            }
            emit_undefined(emitter, ctx)?;
        }
        TypedExprKind::SuperMethodCall {
            owner,
            name,
            args,
            type_args,
        } => {
            // Direct call of the parent body that declares the method (skips
            // vtable dispatch, which would re-resolve to the override). The
            // owner's physical sig is the slot sig — same erasure handling as
            // the vtable path.
            let this = emitter.this_local().ok_or_else(|| {
                crate::codegen::internal_failure("super.method() only inside a method body")
            })?;
            if let Some(func) = ctx.symbols.class_method_func_idx(owner, &name.name) {
                emitter.instruction(Instruction::LocalGet(this));
                let abi = ctx.symbols.class_method_abi(owner, &name.name).cloned();
                if args.is_empty() {
                    emit_discarded_call_arguments(emitter, ctx, expr.span)?;
                }
                emit_args_into_slots(
                    emitter,
                    ctx,
                    args,
                    abi.as_ref().map(|a| a.params.as_slice()),
                )?;
                // A generic slot takes the method's own type arguments after its
                // parameters; a call without any (a parent body that is a plain
                // override) passes null, which a generic body binds as poisoned.
                if abi.as_ref().is_some_and(|abi| abi.types) {
                    if type_args.is_empty() {
                        crate::codegen::generic_binding::emit_no_types(emitter, ctx)?;
                    } else {
                        crate::codegen::runtime_descriptors::environment(emitter, ctx, type_args)?;
                    }
                }
                emitter.instruction(Instruction::Call(func));
                emit_slot_return_cast(emitter, ctx, &expr.ty, abi.as_ref())?;
            } else if name.name == "toString" {
                emit_super_prototype_to_string(
                    emitter, ctx, this, owner, args, expr.span, &expr.ty,
                )?;
            } else {
                return Err(crate::codegen::internal_failure(
                    "parent method body fn allocated",
                ));
            }
        }
        TypedExprKind::SuperGet { owner, name } => {
            // Direct call of `owner`'s synthetic getter body (`get <name>`),
            // skipping vtable dispatch so an override in the class itself or
            // below is not called.
            let this = emitter.this_local().ok_or_else(|| {
                crate::codegen::internal_failure("super.x only inside a class member body")
            })?;
            let getter = crate::codegen::classes::accessor_getter_name(&name.name);
            let abi = ctx.symbols.class_method_abi(owner, &getter).cloned();
            let func = ctx
                .symbols
                .class_method_func_idx(owner, &getter)
                .ok_or_else(|| {
                    crate::codegen::internal_failure("parent getter body fn allocated")
                })?;
            emitter.instruction(Instruction::LocalGet(this));
            if abi.as_ref().is_some_and(|abi| abi.types) {
                crate::codegen::generic_binding::emit_no_types(emitter, ctx)?;
            }
            emitter.instruction(Instruction::Call(func));
            emit_slot_return_cast(emitter, ctx, &expr.ty, abi.as_ref())?;
        }
        TypedExprKind::VirtualCall { target, tool, args } => {
            // No per-tool import: serialize the args to JSON, dispatch the package's
            // single host fn, which returns guest objects as `unknown`. Known-return
            // tools are wrapped in a normal `Cast` by typecheck.
            if args.is_empty() {
                emit_discarded_call_arguments(emitter, ctx, expr.span)?;
            }
            super::virtual_call::emit_virtual_call(emitter, ctx, target, tool, args)?;
        }
        TypedExprKind::CallClosure {
            receiver,
            type_args,
            callee,
            args,
        } => {
            let callee_ty = ctx
                .ta
                .source_type(*callee)
                .map_err(crate::codegen::arena_failure)?;
            emitter.call_receiver = if let Some(receiver) = receiver {
                emit_expr(emitter, ctx, *callee)?;
                let slot = emit_boxed_local(emitter, ctx, *receiver)?;
                crate::codegen::this_binding::preserve_explicit_null(emitter, ctx, slot)?;
                Some(slot)
            } else {
                emit_callee(emitter, ctx, *callee)?
            };
            emit_indirect_closure_call_with_receiver_on_stack(
                emitter,
                ctx,
                callee_ty,
                args,
                type_args,
                &expr.ty,
                Some(expr.span),
            )?;
        }
        TypedExprKind::GenericCall {
            mangled,
            type_args,
            args,
            return_cast,
            type_predicate: _,
        } => {
            crate::codegen::init_guard::emit_check(emitter, ctx, mangled);
            if args.is_empty() {
                emit_discarded_call_arguments(emitter, ctx, expr.span)?;
            }
            emit_generic_call(emitter, ctx, expr, mangled, type_args, args, return_cast)?;
        }
        TypedExprKind::IntrinsicCall { kind, args } => {
            let source_ty = ctx
                .ta
                .source_type(id)
                .map_err(crate::codegen::arena_failure)?;
            if args.is_empty() {
                emit_discarded_call_arguments(emitter, ctx, expr.span)?;
            }
            emit_intrinsic_call(emitter, ctx, *kind, args, &expr.ty, source_ty)?;
        }
        TypedExprKind::MethodCall {
            receiver,
            iface,
            member,
            args,
            type_predicate: _,
            private_name: _,
        } => {
            let authored_ret = ctx
                .ta
                .source_type(id)
                .map_err(crate::codegen::arena_failure)?;
            emit_method_call_at(
                emitter,
                ctx,
                *receiver,
                iface,
                member.key(),
                args,
                None,
                &[],
                None,
                &expr.ty,
                authored_ret,
                Some(expr.span),
            )?;
        }
        TypedExprKind::GenericMethodCall {
            receiver,
            iface,
            member,
            type_args,
            args,
            return_cast,
            type_predicate: _,
            private_name: _,
        } => {
            let plain_args: Vec<ExprId> = args.iter().map(|a| a.expr).collect();
            let authored_ret = ctx
                .ta
                .source_type(id)
                .map_err(crate::codegen::arena_failure)?;
            emit_method_call_at(
                emitter,
                ctx,
                *receiver,
                iface,
                member.key(),
                &plain_args,
                Some(args),
                type_args,
                return_cast.as_ref(),
                &expr.ty,
                authored_ret,
                Some(expr.span),
            )?;
        }
        TypedExprKind::ObjectLiteral { members, fields } => {
            emit_object_literal(emitter, ctx, &expr.ty, members, fields)?;
        }
        TypedExprKind::DeleteField { receiver, name } => {
            emit_receiver(emitter, ctx, *receiver)?;
            let ty = ctx
                .ta
                .try_expr(*receiver)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            cast::emit_box(emitter, ctx, &ty)?;
            let name = ctx
                .symbols
                .field_name_string_global_idx(&name.name)
                .ok_or_else(|| crate::codegen::internal_failure("delete field name collected"))?;
            let delete = ctx
                .symbols
                .prelude_member_idx("ObjectConstructor", "#deleteField")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("delete field host function collected")
                })?;
            emitter.instruction(Instruction::GlobalGet(name));
            emitter.instruction(Instruction::Call(delete));
        }
        TypedExprKind::FieldAccess {
            receiver,
            name,
            private_name: _,
        } => {
            emit_field_access(emitter, ctx, id, &expr.ty, receiver, name)?;
        }
        TypedExprKind::InterfacePropertyAccess {
            receiver,
            iface,
            name,
        } => emit_interface_property(emitter, ctx, receiver, iface, name, &expr.ty)?,
        TypedExprKind::ArrayLiteral { elements, .. } => {
            emit_array_literal(emitter, ctx, elements)?;
        }
        TypedExprKind::TupleLiteral { elements, .. } => {
            emit_tuple_literal(emitter, ctx, elements)?;
        }
        TypedExprKind::IndexAccess { receiver, index } => {
            emit_index_access(emitter, ctx, id, receiver, index, &expr.ty)?;
        }
        TypedExprKind::Undefined => emit_undefined(emitter, ctx)?,
        TypedExprKind::Null => {
            // Plan 75.8: `null` lowers to `ref.null none`.
            // The `none` heap type is the bottom of the GC reference
            // hierarchy, so the resulting `(ref null none)` is
            // assignable to any nullable struct ref — `(ref null
            // $Object)`, `(ref null $ObjectShape)`, `(ref null
            // $string)`, etc. Using a specific heap type would only
            // work when the surrounding slot is exactly that type;
            // made `Type::Object | null` lower to `(ref null
            // $ObjectShape)` rather than `(ref null $Object)`, so a
            // hard-coded `$Object` null no longer flows.
            let _ = ctx; // intrinsics unused after the heap-type switch
            emitter.instruction(Instruction::RefNull(HeapType::Abstract {
                shared: false,
                ty: wasm_encoder::AbstractHeapType::None,
            }));
        }
        TypedExprKind::This => {
            let slot = emitter.this_local().ok_or_else(|| {
                crate::codegen::internal_failure("`this` has a local receiver or captured binding")
            })?;
            if emitter.dynamic_this {
                emitter.instruction(Instruction::LocalGet(slot));
                emitter.instruction(Instruction::RefIsNull);
                emitter.emit_if(BlockType::Empty);
                crate::codegen::throw::emit_type_error_throw(
                    emitter,
                    ctx,
                    "Unbound function has no this receiver",
                );
                emitter.emit_end();
                crate::codegen::this_binding::read_bound_receiver(emitter, ctx, slot)?;
                crate::codegen::cast_check::emit_operation_cast_on_stack(
                    emitter,
                    ctx,
                    &Type::Unknown,
                    &expr.ty,
                )?;
            } else {
                emitter.instruction(Instruction::LocalGet(slot));
            }
        }
        TypedExprKind::NumberEnumMember { value, .. } => {
            // Numeric enum values are full `$Object` subtypes — same
            // Wasm shape as boxed `Number`. Materialize a fresh
            // `$BoxedNumber` here: vtable in slot 0, f64 value in
            // slot 1. Mirror of the `Type::Number` arm in
            // `cast::emit_box`, but inline because the f64 is a
            // compile-time constant.
            let boxed_idx = ctx
                .symbols
                .boxed_number_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("boxed_number type registered"))?;
            let vtable_global = ctx
                .symbols
                .prelude_global_idx("boxed_number_vtable")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("boxed_number_vtable imported from prelude")
                })?;
            emitter.instruction(Instruction::GlobalGet(vtable_global));
            emitter.instruction(Instruction::F64Const(Ieee64::from(*value)));
            emitter.instruction(Instruction::StructNew(boxed_idx));
        }
        TypedExprKind::StringEnumMember { .. } => {
            // String enum values share the `$string` representation.
            // The StringPool collector records each `StringEnumMember`
            // by `ExprId` (see string_pool.rs), so the materialisation
            // path is identical to a regular string literal.
            let pool_idx = ctx.strings.locations.get(&id).copied().ok_or_else(|| {
                crate::codegen::internal_failure("a string enum value was not interned")
            })?;
            super::emit_pooled_string(emitter, ctx, pool_idx)?;
        }
        TypedExprKind::TypeofTag { value, tag } => {
            emit_typeof_tag(emitter, ctx, *value, *tag)?;
        }
        TypedExprKind::InstanceOf { value, class } => match class.lowered() {
            Type::ClassRef { mangled, .. } => {
                let vtable_global =
                    ctx.symbols
                        .class_vtable_global_idx(mangled)
                        .ok_or_else(|| {
                            crate::codegen::internal_failure("class vtable global recorded")
                        })?;
                emit_expr(emitter, ctx, *value)?;
                crate::codegen::init_guard::emit_check(emitter, ctx, mangled);
                cast::emit_nominal_instance_test(emitter, ctx, vtable_global)?;
            }
            // Not a class, so there is no vtable to walk. `$Uint8Array` is
            // canonically unique, which makes the structural test the same
            // answer the nominal walk would give.
            Type::Uint8Array => {
                let idx = ctx.symbols.uint8_array_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure("$Uint8Array intrinsic registered")
                })?;
                emit_expr(emitter, ctx, *value)?;
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(idx)));
            }
            _ => {
                return Err(crate::codegen::internal_failure(format!(
                    "instanceof codegen with a non-class RHS: {class:?}"
                )));
            }
        },
        TypedExprKind::Narrowed {
            path,
            source,
            binding,
            cast_info,
            inner,
        } => {
            // Expression-scoped narrowing mirrors `NarrowRegion`: stable root
            // bindings snapshot once, while field/index paths register their
            // source for checked live reads. This scope lasts only for `inner`.
            emitter.push_scope();
            if !path.chain.is_empty() {
                emitter.register_narrow_source(&binding.name, *source)?;
            } else if !reads_maybe_missing_local(emitter, ctx, *source)? {
                let shadow_val = ctx.symbols.value_type(&cast_info.to_ty)?;
                let shadow = emitter.define_local(binding, shadow_val)?;
                emit_narrowed_source(emitter, ctx, *source, cast_info)?;
                emitter.instruction(Instruction::LocalSet(shadow));
            }
            emit_expr(emitter, ctx, *inner)?;
            emitter.pop_scope()?;
        }
        TypedExprKind::Closure {
            generics,
            params,
            captured,
            runtime_generics,
            ..
        } => {
            emit_closure_value(
                emitter,
                ctx,
                id,
                &expr.ty,
                params,
                captured,
                runtime_generics,
                !generics.is_empty(),
            )?;
        }
        // `cond ? then_: else_`. Wasm `if`-with-result lifts
        // the branch values onto the parent stack. Each branch's value
        // is coerced to the chain's result Wasm slot so both arms
        // agree on the stack type, including erased void completions.
        TypedExprKind::Ternary { cond, then_, else_ } => {
            let result_ty = expr.ty.clone();
            let block_ty = conditional_block_type(ctx, &result_ty)?;
            let cond_ty = ctx
                .ta
                .try_expr(*cond)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            emit_expr(emitter, ctx, *cond)?;
            crate::codegen::function_emitter::cast::emit_condition_to_i32(emitter, ctx, &cond_ty)?;
            emitter.emit_if(block_ty);
            emit_conditional_operand(emitter, ctx, *then_, &result_ty)?;
            emitter.emit_else();
            emit_conditional_operand(emitter, ctx, *else_, &result_ty)?;
            emitter.emit_end();
        }
        // `a ?? b` evaluates its left side once and selects the right side for
        // null or undefined. Unboxed scalar slots cannot be nullish.
        TypedExprKind::NullishCoalesce { lhs, rhs } => {
            emit_nullish_coalesce(emitter, ctx, lhs, rhs, &expr.ty)?;
        }
        // optional chain. Each `?.` step opens a fresh
        // `if`-with-result that short-circuits to undefined on a nullish
        // receiver and recurses into the rest of the chain otherwise.
        // Per-part access codegen is factored into
        // `emit_chain_access` (Field + Index for v1; Call/MethodCall/
        // InterfaceProperty land alongside their non-chain siblings'
        // refactor).
        TypedExprKind::OptionalChain { base, parts } => {
            let present_flag = take_present_flag(emitter, id);
            if let Some(flag) = present_flag {
                set_present_flag(emitter, flag, true);
            }
            let result_ty = expr.ty.clone();
            let base_ty = ctx
                .ta
                .try_expr(*base)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            let receiver = match parts.first() {
                Some(crate::TypedChainPart::Call { .. }) => emit_callee(emitter, ctx, *base)?,
                Some(crate::TypedChainPart::MethodCall { member, .. })
                    if member.is_call_signature() =>
                {
                    emit_callee(emitter, ctx, *base)?
                }
                _ => {
                    emit_expr(emitter, ctx, *base)?;
                    None
                }
            };
            emitter.call_receiver = receiver;
            emit_chain_parts(
                emitter,
                ctx,
                *base,
                parts,
                0,
                &base_ty,
                &result_ty,
                ctx.ta.runtime_chain_types.get(&id).map(Vec::as_slice),
                present_flag,
            )?;
        }
        TypedExprKind::PostfixUnary { op, target } => {
            if let crate::PostfixTarget::Index {
                receiver, index, ..
            } = target
                && ctx
                    .ta
                    .source_type(*receiver)
                    .map_err(crate::codegen::arena_failure)?
                    .indexes_by_name()
            {
                emit_object_index_postfix(
                    emitter,
                    ctx,
                    *receiver,
                    *index,
                    *op,
                    ctx.ta
                        .source_type(id)
                        .map_err(crate::codegen::arena_failure)?,
                )?;
                cast::emit_coerce_to_slot(emitter, ctx, &Type::Unknown, &expr.ty)?;
            } else {
                let check_ty = ctx
                    .ta
                    .source_type(id)
                    .map_err(crate::codegen::arena_failure)?;
                emit_postfix_unary(emitter, ctx, *op, target, &expr.ty, check_ty)?;
            }
        }
        TypedExprKind::NonNullAssert { value } => {
            crate::codegen::cast_check::emit_non_null_assert(emitter, ctx, *value, &expr.ty)?;
        }
        TypedExprKind::InstantiateFunction { value, type_args } => {
            crate::codegen::generic_binding::emit_instantiation(
                emitter, ctx, id, *value, type_args,
            )?;
        }
        TypedExprKind::Cast {
            value,
            target_ty,
            check,
        } => {
            crate::codegen::cast_check::emit_cast(
                emitter,
                ctx,
                *value,
                target_ty,
                check.as_deref(),
                expr.span,
            )?;
        }
    };
    // A `never` expression doesn't complete, so what an enclosing expression
    // would do with its value is unreachable: `"a" + fail()` never concatenates.
    // A read does complete: a `never[]` an alias filled holds elements, as
    // TypeScript's types allow, so reading one yields what it holds.
    if matches!(expr.ty, Type::Never) && !completes_when_never(&expr.kind) {
        emitter.instruction(Instruction::Unreachable);
    }
    Ok(())
}

/// Whether a `never`-typed `kind` still yields a value or settles its own
/// reachability. A field or element read yields what the object or array
/// holds; a narrowed reference emits its own `unreachable` when it is `never`.
/// A `never` binding stays unreachable: its initializer or the call that bound
/// it diverged.
fn completes_when_never(kind: &TypedExprKind) -> bool {
    matches!(
        kind,
        TypedExprKind::LocalNarrowRef { .. }
            | TypedExprKind::FieldAccess { .. }
            | TypedExprKind::IndexAccess { .. }
    )
}

/// Materialize the store's canonical undefined value, including synthetic omissions.
pub(crate) fn emit_undefined(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let global = ctx
        .symbols
        .prelude_global_idx(crate::runtime::prelude::undefined::GLOBAL_NAME)
        .ok_or_else(|| crate::codegen::internal_failure("undefined global was not imported"))?;
    emitter.instruction(Instruction::GlobalGet(global));
    Ok(())
}

/// Consume an erased reference and test both language nullish values.
pub(crate) fn emit_is_nullish(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsic = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("undefined intrinsic was not declared"))?;
    let value = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsic.object),
    }))?;
    emitter.instruction(Instruction::LocalSet(value));
    emitter.instructions(crate::codegen::nullish::is_nullish(
        &[Instruction::LocalGet(value)],
        intrinsic,
    ));
    Ok(())
}

pub(crate) fn emit_is_undefined(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsic = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("undefined intrinsic was not declared"))?;
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsic.undefined,
    )));
    Ok(())
}

fn emit_global_ref(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Read a top-level `let` / `const` binding. The typed AST
    // split means we no longer dispatch on
    // ValueKind here — `FunctionRef` handles the
    // function-as-value path separately.
    //
    // Static-interface bindings (`Number`, `TextEncoder`, `Temporal.Instant`) have
    // no global behind them (see `PackageDeclaration::static_interface_of`). As
    // a value, one reads as the host object that prints like the binding;
    // a user global typed at a static-dispatch interface reads its own global.
    if let Some(tag) = ctx.symbols.static_binding_tag(mangled) {
        emit_static_value(emitter, ctx, tag)?;
        if let ValType::Ref(RefType {
            nullable: false, ..
        }) = ctx.symbols.value_type(result_ty)?
        {
            emitter.instruction(Instruction::RefAsNonNull);
        }
        return Ok(());
    }
    let read_ty = emit_global_value_read(emitter, ctx, mangled)?;
    cast::emit_coerce_to_slot(emitter, ctx, &read_ty, result_ty)?;

    Ok(())
}

/// Read a global's live value onto the stack, returning its stored type.
/// For an inherited mutable static slot (`Sub#static#x`), walks the subclass
/// chain iteratively and emits a flat block that reads the nearest written
/// subclass slot (`own_flag != 0`) or falls through to the defining ancestor.
fn emit_global_value_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
) -> Result<Type, crate::compiler_error::CompilerFailure> {
    struct InheritedLevel {
        mangled: crate::MangledName,
        own_flag: u32,
        idx: u32,
        ty: Type,
        val_ty: ValType,
    }

    let mut inherited: Vec<InheritedLevel> = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut current = mangled.clone();
    let (base_mangled, base_idx, base_ty, base_val_ty) = loop {
        if !visited.insert(current.clone()) {
            return Err(crate::codegen::internal_failure(
                "inherited static chain is cyclic",
            ));
        }
        let idx = ctx.symbols.global_idx(&current).ok_or_else(|| {
            crate::codegen::internal_failure("top-level let/const recorded during codegen")
        })?;
        let ty = ctx
            .symbols
            .global_type(&current)
            .cloned()
            .ok_or_else(|| crate::codegen::internal_failure("typed global type recorded"))?;
        let val_ty = ctx.symbols.value_type(&ty)?;
        let Some((own_flag, parent_mangled)) = ctx.symbols.inherited_static(&current) else {
            break (current, idx, ty, val_ty);
        };
        let parent_mangled = parent_mangled.clone();
        inherited.push(InheritedLevel {
            mangled: current,
            own_flag,
            idx,
            ty,
            val_ty,
        });
        current = parent_mangled;
    };

    let Some(top) = inherited.first() else {
        crate::codegen::init_guard::emit_check(emitter, ctx, &base_mangled);
        emit_global_slot_get(emitter, base_idx, base_val_ty);
        return Ok(base_ty);
    };
    let top_ty = top.ty.clone();
    let top_val_ty = top.val_ty;
    emitter.emit_block(BlockType::Result(top_val_ty));
    for level in &inherited {
        crate::codegen::init_guard::emit_check(emitter, ctx, &level.mangled);
        emitter.instruction(Instruction::GlobalGet(level.own_flag));
        emitter.emit_if(BlockType::Empty);
        emit_global_slot_get(emitter, level.idx, level.val_ty);
        cast::emit_coerce_to_slot(emitter, ctx, &level.ty, &top_ty)?;
        emitter.instruction(Instruction::Br(1));
        emitter.emit_end();
    }
    crate::codegen::init_guard::emit_check(emitter, ctx, &base_mangled);
    emit_global_slot_get(emitter, base_idx, base_val_ty);
    cast::emit_coerce_to_slot(emitter, ctx, &base_ty, &top_ty)?;
    emitter.emit_end();
    Ok(top_ty)
}

fn emit_global_slot_get(emitter: &mut FunctionEmitter, idx: u32, val_ty: ValType) {
    emitter.instruction(Instruction::GlobalGet(idx));
    if let ValType::Ref(RefType {
        nullable: false, ..
    }) = val_ty
    {
        emitter.instruction(Instruction::RefAsNonNull);
    }
}

fn emit_static_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    tag: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_inline_string_literal(emitter, ctx, tag)?;
    let helper = ctx
        .symbols
        .prelude_member_idx("ObjectConstructor", "#staticValue")
        .ok_or_else(|| crate::codegen::internal_failure("the static value helper is imported"))?;
    emitter.instruction(Instruction::Call(helper));
    Ok(())
}

/// A class read as a value: the run's one constructor value for the class
/// (`ObjectConstructor##classValue`), which carries a closure adapting the
/// class's constructor, so `new` through the value constructs it.
fn emit_class_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    class: &crate::MangledName,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let constructor = crate::mangle::extend(class, "constructor");
    super::emit_inline_string_literal(emitter, ctx, class.as_str())?;
    emit_adapter_closure(emitter, ctx, &constructor)?;
    let helper = ctx
        .symbols
        .prelude_member_idx("ObjectConstructor", "#classValue")
        .ok_or_else(|| crate::codegen::internal_failure("the class value helper is imported"))?;
    emitter.instruction(Instruction::Call(helper));
    let object = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?
        .object;
    // The contract types a class value `unknown` or as an interface, both
    // an `$Object`; the value is a closure of the host's own type, which no
    // other type the front end could give it describes.
    match ctx.symbols.value_type(result_ty)? {
        ValType::Ref(RefType {
            heap_type: HeapType::Concrete(idx),
            nullable,
        }) if idx == object => {
            if !nullable {
                emitter.instruction(Instruction::RefAsNonNull);
            }
            Ok(())
        }
        _ => Err(crate::codegen::internal_failure(format!(
            "the class `{class}` read as a value is typed `unknown` or as an interface"
        ))),
    }
}

fn emit_function_ref(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // For an overloaded function, the adapter matches the merged Wasm import
    // or implementation ABI while `result_ty` may be the overload intersection
    // (lowered to `$Object`) or a single narrowed `Type::Function` signature.
    let adapter = emit_adapter_closure(emitter, ctx, mangled)?;
    if let Type::Function { has_rest, .. } = result_ty.lowered() {
        let target_sig = crate::codegen::closures::classify(result_ty)?;
        if target_sig != adapter.closure || adapter.has_rest != *has_rest {
            crate::codegen::closure_coercions::emit_erased_cast(
                emitter, ctx, target_sig, *has_rest,
            )?;
        }
        return Ok(());
    }
    let object = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?
        .object;
    match ctx.symbols.value_type(result_ty)? {
        ValType::Ref(RefType {
            heap_type: HeapType::Concrete(idx),
            ..
        }) if idx == object => Ok(()),
        _ => Err(crate::codegen::internal_failure(format!(
            "function reference `{mangled}` requires a function or erased object type"
        ))),
    }
}

/// Builds (once, cached in a global) and loads the non-null closure struct
/// adapting `mangled`, leaving `(ref $closure_<adapter>)` on the stack.
fn emit_adapter_closure(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
) -> Result<crate::codegen::symbol_table::FunctionAdapter, crate::compiler_error::CompilerFailure> {
    // Top-level function or class constructor used as a value. Wrap it in a
    // closure struct whose funcref points at a per-function adapter (slot 0 =
    // vtable, slot 1 = adapter funcref, slot 2 = env sentinel). The shared
    // closure vtable reuses for the env slot — adapter bodies ignore it, and
    // the slot just needs a non-null `(ref any)`. The closure is built once
    // and cached in a global, so every read is the same value.
    let adapter = ctx.symbols.adapter(mangled).ok_or_else(|| {
        crate::codegen::internal_failure("adapter recorded for every function-as-value")
    })?;
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(adapter.closure)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure struct type registered for every function-as-value",
            )
        })?;
    let closure_global_idx = ctx
        .symbols
        .adapter_closure_global_idx(mangled)
        .ok_or_else(|| {
            crate::codegen::internal_failure("closure global recorded for every function-as-value")
        })?;
    let vtable_idx = ctx.symbols.closure_vtable_global_idx().ok_or_else(|| {
        crate::codegen::internal_failure(
            "closure vtable global emitted whenever closures or adapters exist",
        )
    })?;
    emitter.instruction(Instruction::GlobalGet(closure_global_idx));
    emitter.instruction(Instruction::RefIsNull);
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::GlobalGet(vtable_idx));
    emitter.instruction(Instruction::RefFunc(adapter.func_idx));
    emitter.instruction(Instruction::GlobalGet(vtable_idx));
    if ctx.symbols.runtime_generic_functions.contains(mangled) {
        crate::codegen::generic_binding::emit_creation_wrapper(emitter, ctx)?;
    }
    if let Some(metadata) = ctx.symbols.function_argument_metadata.get(mangled) {
        crate::codegen::call_arguments::wrap(emitter, ctx, metadata)?;
    }
    crate::codegen::closures::emit_property_state(emitter, ctx)?;
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::StructNew(closure_struct_idx));
    emitter.instruction(Instruction::GlobalSet(closure_global_idx));
    emitter.emit_end();
    emitter.instruction(Instruction::GlobalGet(closure_global_idx));
    if ctx.symbols.is_shared_closure_global(mangled) {
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            closure_struct_idx,
        )));
    } else {
        emitter.instruction(Instruction::RefAsNonNull);
    }
    Ok(adapter)
}

fn emit_symbol_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    args: &[ExprId],
    result_ty: &Type,
    span: crate::Span,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Static dispatch — the typechecker already resolved this to
    // a known top-level symbol (`mangled`), so it must be in the
    // top-level fn registry. Imported (prelude / host) and local
    // user functions take slightly different emission paths.
    // No call-boundary box/cast logic here — generic calls route
    // through [`GenericCall`](TypedExprKind::GenericCall) instead.
    //
    // note: variadic callees see one synthesized
    // `ArrayLiteral` in the rest slot — the typechecker
    // pre-packs the trailing args. The arguments of an overloaded
    // function follow the selected overload, and
    // `emit_fitted_arguments` fits them to the implementation.
    let target = ctx.symbols.top_level_fn(mangled).ok_or_else(|| {
        crate::codegen::internal_failure(format!(
            "Call references unknown top-level fn `{}`",
            mangled.as_str()
        ))
    })?;
    if crate::codegen::field_guards::guarded_constructor(ctx, mangled, result_ty)? {
        let Type::ClassRef { mangled: class, .. } = result_ty.lowered() else {
            return Err(crate::codegen::internal_failure("constructor class"));
        };
        emit_args_into_slots_with_defaults(
            emitter,
            ctx,
            args,
            ctx.symbols.class_ctor_abi(class),
            |i| {
                target
                    .params
                    .get(i)
                    .is_some_and(crate::codegen::closure_coercions::is_rest_function)
            },
            &[],
        )?;
        crate::codegen::field_guards::constructor_argument(emitter, ctx, result_ty, &[])?;
        emitter.instruction(Instruction::Call(target.wasm_idx));
    } else {
        let lowered = args.iter().copied();
        if let Some(fitted) = fit_to_implementation(ctx, mangled, target, lowered, span)? {
            emit_fitted_arguments(emitter, ctx, target, &fitted)?;
            emitter.instruction(Instruction::Call(target.wasm_idx));
        } else {
            emit_direct_call(
                emitter,
                ctx,
                target.is_host,
                target.wasm_idx,
                &target.params,
                &target.ret,
                args,
            )?;
        }
        // A declaration may type the result by a bare reference to one of its
        // aliases, which returns in the reference's slot, where the call's own
        // type is the alias body. An overloaded function may also return a
        // wider Wasm slot than the selected overload's return type.
        cast::emit_alias_reference_to(emitter, ctx, &target.ret, result_ty)?;
        if !result_ty.is_void()
            && !target.ret.is_void()
            && cast::alias_reference_body(ctx, &target.ret)?.is_none()
        {
            cast::emit_coerce_to_slot(emitter, ctx, &target.ret, result_ty)?;
        }
    }
    if result_ty.is_void() {
        cast::emit_box(emitter, ctx, &target.ret)?;
    }

    Ok(())
}

/// Evaluates and drops authored arguments of a zero-parameter call, such as an
/// empty-tuple spread `zero(...mkEmpty())` whose expanded ABI slot list is empty.
fn emit_discarded_call_arguments(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    span: crate::Span,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some(elements) = ctx.ta.authored_call_arguments(span) else {
        return Ok(());
    };
    for element in elements {
        emit_expr(emitter, ctx, element.expr_id())?;
        emitter.instruction(Instruction::Drop);
    }
    Ok(())
}

fn emit_interface_property(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: &ExprId,
    iface: &crate::MangledName,
    name: &Ident,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // property dispatch. The typechecker resolved this
    // to an interface property at infer time and stamped the
    // interface's mangled name on the node, so codegen looks
    // up the getter under `<iface>#<name>` directly. The exception is
    // a wrapper interface (`Number`, `String`, …) read through a value
    // that may hold a structural object, which resolves the member live.
    // Static-interface properties (`Number.EPSILON`) import as
    // constant globals, with no getter call. A computed receiver
    // (`nums().EPSILON`) still runs, for its effects, and is dropped.
    if ctx.symbols.iface_dispatch(iface) == Some(crate::Dispatch::Static) {
        if !is_static_binding_read(ctx, *receiver)? {
            emit_receiver(emitter, ctx, *receiver)?;
            emitter.instruction(Instruction::Drop);
        }
        return emit_static_property_global(emitter, ctx, iface, &name.name);
    }
    let recv_ty = ctx
        .ta
        .source_type(*receiver)
        .map_err(crate::codegen::arena_failure)?;
    if crate::codegen::runtime_values::is_wrapper_interface_receiver(recv_ty, iface) {
        emit_receiver(emitter, ctx, *receiver)?;
        cast::emit_box(emitter, ctx, recv_ty)?;
        emit_live_property(emitter, ctx, iface, &name.name)?;
        return cast::emit_cast_to(emitter, ctx, result_ty);
    }
    if let Some(struct_idx) = inline_length_struct_idx(ctx, iface, &name.name)? {
        emit_receiver(emitter, ctx, *receiver)?;
        cast::emit_alias_reference_as_body(emitter, ctx, recv_ty)?;
        emit_inline_length(emitter, ctx, struct_idx);
        return Ok(());
    }
    let key = crate::mangle::extend(iface, &name.name);
    let func_idx = ctx.symbols.func_idx(&key).ok_or_else(|| {
        crate::codegen::internal_failure(
            "interface property getter recorded during the dependency-import pass",
        )
    })?;
    emit_receiver(emitter, ctx, *receiver)?;
    let recv_ty = cast::emit_alias_reference_as_body(emitter, ctx, recv_ty)?;
    emit_direct_receiver(emitter, ctx, &recv_ty, iface)?;
    emitter.instruction(Instruction::Call(func_idx));

    Ok(())
}

/// A static-interface property (`Number.EPSILON`), which imports as a constant
/// global.
fn emit_static_property_global(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let key = crate::mangle::extend(iface, name);
    let global_idx = ctx.symbols.global_idx(&key).ok_or_else(|| {
        crate::codegen::internal_failure("static interface property recorded as a global import")
    })?;
    emitter.instruction(Instruction::GlobalGet(global_idx));
    Ok(())
}

/// Whether `receiver` reads a built-in static binding (`Number`, `RegExp`),
/// which has no effect to evaluate.
fn is_static_binding_read(
    ctx: &CodegenCtx,
    receiver: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let expr = ctx
        .ta
        .try_expr(receiver)
        .map_err(crate::codegen::arena_failure)?;
    Ok(
        matches!(&expr.kind, TypedExprKind::GlobalRef { mangled, .. }
        if ctx.symbols.static_binding_tag(mangled).is_some()),
    )
}

/// Convert the receiver on the stack to what a direct getter or method wrapper
/// of `iface` takes. A receiver whose type erases its value, such as
/// `T & unknown[]`, is held as `(ref null $Object)`: a number, an array or bytes
/// is converted to its own representation, and any other object only has to be
/// non-null. Strings, booleans and bigints arrive in their own representation,
/// since an erased one is dispatched on its value instead.
fn emit_direct_receiver(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    recv_ty: &Type,
    iface: &crate::MangledName,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let stored = ctx.symbols.value_type(recv_ty)?;
    let native = if *iface == crate::mangle::prelude("Number") {
        Some(Type::Number)
    } else if *iface == crate::mangle::prelude("Array") {
        Some(Type::Array(Box::new(Type::Unknown)))
    } else if *iface == crate::mangle::prelude("Uint8Array") {
        Some(Type::Uint8Array)
    } else {
        None
    };
    if let Some(native) = native {
        if stored != ctx.symbols.value_type(&native)? {
            cast::emit_cast_to(emitter, ctx, &native)?;
        }
    } else if matches!(stored, ValType::Ref(reference) if reference.nullable) {
        emitter.instruction(Instruction::RefAsNonNull);
    }
    Ok(())
}

fn emit_index_access(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
    receiver: &ExprId,
    index: &ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Uint8Array uses a different storage shape than
    // Array (packed i8 vs boxed anyref slots), so the index
    // recipe forks on the static receiver type. Tuples lower
    // to `$Array` and fall through to the default arm.
    //
    // Only an array or record read sets a present flag (see
    // `emit_value_setting_flag`); a string or `Uint8Array` element is
    // never `undefined`, so its value tells. Taken before anything nested is
    // emitted, so no nested read can take it.
    let mut present_flag = take_present_flag(emitter, id);
    let missing_reads_undefined = ctx.ta.missing_reads_undefined.contains(&id);
    // Such a read always finds a value (see `checked_ty` below): a local
    // holding it is present.
    if missing_reads_undefined && let Some(flag) = present_flag.take() {
        set_present_flag(emitter, flag, true);
    }
    let recv_ty = ctx
        .ta
        .source_type(*receiver)
        .map_err(crate::codegen::arena_failure)?
        .clone();
    // The typechecker's type for the read, which a wide slot may have
    // erased from `result_ty`: a read typed with room for `undefined` gives
    // it for a missing element, and any other throws. A generic read whose
    // missing key reads `undefined` is checked as one typed `T[K] |
    // undefined`.
    let source_ty = ctx
        .ta
        .source_type(id)
        .map_err(crate::codegen::arena_failure)?;
    let checked_ty = if missing_reads_undefined {
        Type::union(vec![source_ty.clone(), Type::Undefined])
    } else {
        source_ty.clone()
    };
    let missing_gives_undefined = checked_ty.holds_undefined();
    if recv_ty.indexes_by_name() {
        emit_expr(emitter, ctx, *receiver)?;
        cast::emit_box(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(*receiver)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?;
        let probe = stash_probed_record(emitter, ctx, &checked_ty, present_flag)?;
        emit_expr(emitter, ctx, *index)?;
        crate::codegen::cast_check::emit_operation_cast_on_stack(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(*index)
                .map_err(crate::codegen::arena_failure)?
                .ty,
            &Type::String,
        )?;
        let key = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::String)?)?;
        emitter.instruction(Instruction::LocalTee(key));
        let Some(symbol) = ctx.require(
            ctx.symbols
                .prelude_member_idx("ObjectConstructor", GET_FIELD),
            "dynamic read imported",
        ) else {
            return Ok(());
        };
        emitter.instruction(Instruction::Call(symbol));
        emit_checked_record_read(
            emitter,
            ctx,
            &checked_ty,
            KeyOperand::Local(key),
            probe,
            &receiver_name(ctx.ta, ctx.held_values, *receiver)?,
        )?;
        cast::emit_coerce_to_slot(emitter, ctx, &checked_ty, result_ty)?;
    } else if recv_ty.lowered() == &Type::Uint8Array {
        emit_expr(emitter, ctx, *receiver)?;
        emit_uint8_index_with_receiver_on_stack(
            emitter,
            ctx,
            *index,
            missing_gives_undefined.then_some(result_ty),
            &receiver_name(ctx.ta, ctx.held_values, *receiver)?,
        )?;
        if let Some(flag) = present_flag {
            set_present_flag_from_value(emitter, ctx, flag, result_ty)?;
        }
    } else if recv_ty.is_string_shaped() {
        emit_expr(emitter, ctx, *receiver)?;
        emit_string_index_with_receiver_on_stack(
            emitter,
            ctx,
            *index,
            missing_gives_undefined.then_some(result_ty),
            &receiver_name(ctx.ta, ctx.held_values, *receiver)?,
        )?;
        if let Some(flag) = present_flag {
            set_present_flag_from_value(emitter, ctx, flag, result_ty)?;
        }
    } else {
        emit_expr(emitter, ctx, *receiver)?;
        emit_bounds_checked_index_with_receiver_on_stack(
            emitter,
            ctx,
            *index,
            result_ty,
            MissingElement {
                gives_undefined: ctx.ta.call_spread_index_reads.contains(&id)
                    || missing_gives_undefined
                    || is_optional_tuple_position(ctx, &recv_ty, *index)?,
                throws_on_absent_group: recv_ty.is_regexp_match_array() && !missing_gives_undefined,
                present_flag,
            },
            &receiver_name(ctx.ta, ctx.held_values, *receiver)?,
        )?;
    }

    Ok(())
}

/// `s[index]`, with `s` on the stack: the host helper reads the code unit,
/// throwing `MissingValueError` out of range as an array read does. With
/// `undefined_into`, the read was typed with room for `undefined`, and an
/// index out of range gives it in that slot instead.
fn emit_string_index_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    index: ExprId,
    undefined_into: Option<&Type>,
    receiver_name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if let Some(result_ty) = undefined_into {
        return emit_string_index_or_undefined(emitter, ctx, index, result_ty, receiver_name);
    }
    let Some(helper) = ctx.require(
        ctx.symbols.prelude_func_idx("string_index"),
        "string index helper imported",
    ) else {
        return Ok(());
    };
    // A chain step's receiver may sit on the stack in a wider slot, such as
    // `string | undefined`'s, so it is cast to `$string` after the index runs.
    let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(receiver));
    // Put the label and index below the receiver argument. This keeps the
    // receiver cast after index evaluation without an index temporary, so the
    // pooled label adds no work to an in-range read.
    let label = ctx
        .symbols
        .field_name_string_global_idx(receiver_name)
        .ok_or_else(|| crate::codegen::internal_failure("string index label global collected"))?;
    emitter.instruction(Instruction::GlobalGet(label));
    emit_expr(emitter, ctx, index)?;
    emit_index_number(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    emitter.instruction(Instruction::LocalGet(receiver));
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        &Type::String,
    )?;
    emitter.instruction(Instruction::Call(helper));
    Ok(())
}

/// [`emit_string_index_with_receiver_on_stack`] for a read whose index may be
/// out of range, which gives `undefined`.
fn emit_string_index_or_undefined(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    index: ExprId,
    result_ty: &Type,
    receiver_name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some(helper) = ctx.require(
        ctx.symbols.prelude_func_idx("string_index"),
        "string index helper imported",
    ) else {
        return Ok(());
    };
    let string_idx = ctx.symbols.string_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("the $string intrinsic is not registered")
    })?;
    let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(receiver));
    emit_expr(emitter, ctx, index)?;
    emit_index_number(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    let idx_f64_local = stash_index_operand(emitter)?;
    emitter.instruction(Instruction::LocalGet(receiver));
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        &Type::String,
    )?;
    let string = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::String)?)?;
    emitter.instruction(Instruction::LocalTee(string));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(string_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: string_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::ArrayLen);
    let length = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::LocalSet(length));
    crate::codegen::bounds::emit_index_in_range(emitter, length, idx_f64_local);
    emitter.emit_if(BlockType::Result(ctx.symbols.value_type(result_ty)?));
    let label = ctx
        .symbols
        .field_name_string_global_idx(receiver_name)
        .ok_or_else(|| crate::codegen::internal_failure("string index label global collected"))?;
    emitter.instruction(Instruction::GlobalGet(label));
    emitter.instruction(Instruction::LocalGet(idx_f64_local));
    emitter.instruction(Instruction::LocalGet(string));
    emitter.instruction(Instruction::Call(helper));
    cast::emit_coerce_to_slot(emitter, ctx, &Type::String, result_ty)?;
    emitter.emit_else();
    emit_undefined(emitter, ctx)?;
    cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, result_ty)?;
    emitter.emit_end();
    Ok(())
}

/// Where a record read pushes its key again for a missing-key message.
#[derive(Clone, Copy)]
enum KeyOperand {
    Local(u32),
    Global(u32),
}

/// With a record read's `getField` result (`unknown`) on the stack, leaves it
/// checked against `read_ty`, the type the read was given.
///
/// `getField` answers `undefined` for a key the record does not have. Where
/// `read_ty` has no room for `undefined`, that throws `MissingValueError`
/// naming the key. Where the typechecker gave the read room for it (a check,
/// or a place that holds `undefined`), `undefined` passes, and only a
/// present value is checked, against `read_ty` without `undefined`: a
/// representation test alone would let any object through a
/// `number | undefined` slot. With `record`, the record kept by
/// `stash_probed_record`, an `undefined` answer is a missing key only if
/// `hasField` says the record has no such key.
fn emit_checked_record_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    read_ty: &Type,
    key: KeyOperand,
    probe: RecordProbe,
    receiver_label: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let present_ty = crate::typechecker::infer::narrowing::strip_undefined(read_ty);
    let value = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalTee(value));
    emit_is_undefined(emitter, ctx)?;
    if read_ty.holds_undefined() && !present_ty.holds_undefined() {
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(read_ty)?));
        // A present flag says whether the key exists, which `undefined`
        // alone doesn't for a type parameter's value.
        if let Some(flag) = probe.present_flag {
            match probe.record {
                Some(record) => {
                    let Some(has_field) = ctx.require(
                        ctx.symbols
                            .prelude_member_idx("ObjectConstructor", "#hasField"),
                        "record key probe imported",
                    ) else {
                        return Ok(());
                    };
                    emitter.instruction(Instruction::LocalGet(record));
                    push_record_key(emitter, key);
                    emitter.instruction(Instruction::Call(has_field));
                    emitter.instruction(Instruction::LocalSet(flag));
                }
                None => set_present_flag(emitter, flag, false),
            }
        }
        emit_undefined(emitter, ctx)?;
        cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, read_ty)?;
        emitter.emit_else();
        if let Some(flag) = probe.present_flag {
            set_present_flag(emitter, flag, true);
        }
        emitter.instruction(Instruction::LocalGet(value));
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            &present_ty,
        )?;
        cast::emit_coerce_to_slot(emitter, ctx, &present_ty, read_ty)?;
        emitter.emit_end();
        return Ok(());
    }
    // Only a read typed with room for `undefined` is absorbed, so here the
    // value, when there is one, is present.
    if let Some(flag) = probe.present_flag {
        set_present_flag(emitter, flag, true);
    }
    emitter.emit_if(BlockType::Empty);
    if !read_ty.holds_undefined() && !matches!(read_ty.peel(), Type::Error | Type::Never) {
        let Some(helper) = ctx.require(
            ctx.symbols.prelude_func_idx("missing_key_error"),
            "missing key helper imported",
        ) else {
            return Ok(());
        };
        // A type parameter's instantiation may hold `undefined`: only a key
        // the record doesn't have is missing there.
        if let Some(record) = probe.record {
            let Some(has_field) = ctx.require(
                ctx.symbols
                    .prelude_member_idx("ObjectConstructor", "#hasField"),
                "record key probe imported",
            ) else {
                return Ok(());
            };
            emitter.instruction(Instruction::LocalGet(record));
            push_record_key(emitter, key);
            emitter.instruction(Instruction::Call(has_field));
            emitter.instruction(Instruction::I32Eqz);
            emitter.emit_if(BlockType::Empty);
        }
        push_record_key(emitter, key);
        // A label the analysis didn't pool falls back to the unnamed message.
        let label = if ctx.strings.lookup_text(receiver_label).is_some() {
            receiver_label
        } else {
            ""
        };
        crate::codegen::function_emitter::emit_const_string_by_text(emitter, ctx, label)?;
        emitter.instruction(Instruction::Call(helper));
        emitter.instruction(Instruction::Unreachable);
        if probe.record.is_some() {
            emitter.emit_end();
        }
    }
    emitter.emit_end();
    if matches!(read_ty.peel(), Type::Never) {
        // A missing key of a `never` record (`Record<string, never>`, an
        // empty object) reads `undefined`, as in JavaScript; only a value the
        // record holds is checked, and no value is a `never`.
        emitter.instruction(Instruction::LocalGet(value));
        emit_is_undefined(emitter, ctx)?;
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(read_ty)?));
        emitter.instruction(Instruction::LocalGet(value));
        cast::emit_cast_to(emitter, ctx, read_ty)?;
        emitter.emit_else();
        emitter.instruction(Instruction::LocalGet(value));
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            read_ty,
        )?;
        emitter.emit_end();
        return Ok(());
    }
    emitter.instruction(Instruction::LocalGet(value));
    crate::codegen::cast_check::emit_checked_cast_on_stack(emitter, ctx, &Type::Unknown, read_ty)?;
    Ok(())
}

/// Pushes a record read's key again.
fn push_record_key(emitter: &mut FunctionEmitter, key: KeyOperand) {
    match key {
        KeyOperand::Local(local) => emitter.instruction(Instruction::LocalGet(local)),
        KeyOperand::Global(global) => emitter.instruction(Instruction::GlobalGet(global)),
    }
}

/// How a record read at a type parameter tells a missing key from a present
/// `undefined` value (see `emit_checked_record_read`).
#[derive(Clone, Copy)]
struct RecordProbe {
    /// The record, kept so a `getField` answer of `undefined` can be probed
    /// with `hasField`.
    record: Option<u32>,
    /// The present flag the read sets, for a local holding it.
    present_flag: Option<u32>,
}

/// With a record on the stack about to be read at `read_ty`: keeps the
/// record in a local when that type is a type parameter with no room for
/// `undefined` of its own, or when the read sets `present_flag`.
fn stash_probed_record(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    read_ty: &Type,
    present_flag: Option<u32>,
) -> Result<RecordProbe, crate::compiler_error::CompilerFailure> {
    // A read that sets a present flag probes its key even where its type has
    // room for `undefined`.
    if !read_ty.has_type_parameter_member() || (read_ty.holds_undefined() && present_flag.is_none())
    {
        return Ok(RecordProbe {
            record: None,
            present_flag,
        });
    }
    let record = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalTee(record));
    Ok(RecordProbe {
        record: Some(record),
        present_flag,
    })
}

fn emit_nullish_coalesce(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: &ExprId,
    rhs: &ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let result_ty = result_ty.clone();

    let result_val = ctx.symbols.value_type(&result_ty)?;
    let lhs_ty = ctx
        .ta
        .try_expr(*lhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    let lhs_val = ctx.symbols.value_type(&lhs_ty)?;
    let lhs_is_ref = matches!(lhs_val, ValType::Ref(_));
    if lhs_is_ref {
        let tmp = emitter.add_anonymous_local(lhs_val)?;
        emit_expr(emitter, ctx, *lhs)?;
        emitter.instruction(Instruction::LocalTee(tmp));
        emit_is_nullish(emitter, ctx)?;
        emitter.emit_if(BlockType::Result(result_val));
        emit_conditional_operand(emitter, ctx, *rhs, &result_ty)?;
        emitter.emit_else();
        emitter.instruction(Instruction::LocalGet(tmp));
        // The else branch knows the value isn't null; cast
        // from `lhs_ty`'s Wasm form to the result slot. For a
        // mixed-typed union (`string | null` → `(ref null
        // $Object)`) this is a ref-cast down to the result's
        // concrete heap type, which traps if the value's
        // runtime tag disagrees (it shouldn't — infer
        // enforced assignability). `emit_cast_to` handles
        // both the `ref.as_non_null` lift and the per-type
        // narrowing cast.
        crate::codegen::function_emitter::cast::emit_cast_to(emitter, ctx, &result_ty)?;
        emitter.emit_end();
    } else {
        // Non-nullable, primitive-typed lhs — just emit it.
        emit_expr(emitter, ctx, *lhs)?;
        crate::codegen::function_emitter::cast::emit_coerce_to_slot(
            emitter, ctx, &lhs_ty, &result_ty,
        )?;
    }

    Ok(())
}

/// The Wasm block type of a `?:` or `??` typed `result_ty`: none when the
/// expression is `void`, else the result's value slot.
fn conditional_block_type(
    ctx: &CodegenCtx,
    result_ty: &Type,
) -> Result<BlockType, crate::compiler_error::CompilerFailure> {
    Ok(BlockType::Result(ctx.symbols.value_type(result_ty)?))
}

/// Emits one operand of a `?:` or `??` typed `result_ty`, leaving what the
/// enclosing block expects: the operand coerced to the result slot, or nothing
/// when the expression is `void`.
fn emit_conditional_operand(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    operand: ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let operand_ty = ctx
        .ta
        .try_expr(operand)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    emit_expr(emitter, ctx, operand)?;
    cast::emit_coerce_to_slot(emitter, ctx, &operand_ty, result_ty)
}

/// Read a refinement that the runtime-value pass proved representation-stable.
/// Mutable global, captured, and property reads whose values can outlive their
/// refinements have already been replaced with boxed reads. Remaining shadows
/// bridge assignment and branch-local narrowing slots to their inferred types.
// Keep allocation and member lowering out of the recursive expression dispatcher
// so unrelated branches do not enlarge every debug-build recursion frame.
fn emit_generic_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    call: &crate::TypedExpr,
    mangled: &crate::MangledName,
    type_args: &[Type],
    args: &[crate::GenericArgument],
    return_cast: &Option<Type>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let result_ty = &call.ty;
    // Direct call to a user-declared top-level generic
    // function. Args whose unsubstituted slot is a bare
    // `Type::TypeVar` (`is_generic == true`) box at the
    // call boundary; ref-typed values and concrete-typed
    // args pass through unchanged. If `return_cast` is
    // `Some`, the callee returns `(ref $Object)` and we
    // emit `cast::emit_cast_to` to materialize the
    // call-site return type.
    //
    // note: variadic generic callees have their
    // trailing args pre-packed by the typechecker into a
    // synthesized `ArrayLiteral` filling the rest slot,
    // marked `is_generic: false` (the array's outer type is
    // concrete).
    let target = ctx
        .symbols
        .top_level_fn(mangled)
        .ok_or_else(|| crate::codegen::internal_failure("generic call target is not registered"))?;
    let lowered = args.iter().map(|arg| arg.expr);
    if let Some(fitted) = fit_to_implementation(ctx, mangled, target, lowered, call.span)? {
        emit_fitted_arguments(emitter, ctx, target, &fitted)?;
    } else {
        emit_generic_arguments(emitter, ctx, target, args)?;
    }
    if crate::codegen::field_guards::guarded_constructor(ctx, mangled, result_ty)? {
        crate::codegen::field_guards::constructor_argument(emitter, ctx, result_ty, &[])?;
    }
    if ctx.symbols.runtime_generic_functions.contains(mangled) {
        crate::codegen::runtime_descriptors::require_direct_schema(ctx, mangled, type_args)?;
        crate::codegen::runtime_descriptors::environment(emitter, ctx, type_args)?;
    }
    emitter.instruction(Instruction::Call(target.wasm_idx));
    if ctx.symbols.resultless_functions.contains(&target.wasm_idx) {
        emit_undefined(emitter, ctx)?;
    }
    if let Some(ty) = return_cast {
        cast::emit_cast_to(emitter, ctx, ty)?;
    } else {
        cast::emit_coerce_to_slot(emitter, ctx, &target.ret, result_ty)?;
    }

    Ok(())
}

/// Emits the arguments of a generic call, one per parameter of `target`.
fn emit_generic_arguments(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    target: &crate::codegen::symbol_table::TopLevelFn,
    args: &[crate::GenericArgument],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if args.len() != target.params.len() {
        return Err(crate::codegen::internal_failure(
            "generic call argument count mismatch",
        ));
    }
    for (arg, param) in args.iter().zip(&target.params) {
        emit_expr(emitter, ctx, arg.expr)?;
        let ty = &ctx
            .ta
            .try_expr(arg.expr)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        if arg.is_generic {
            cast::emit_box(emitter, ctx, ty)?;
        } else {
            // A non-generic arg can still land in a wider erased slot
            // (`count: number | null`, a `T | null` param): coerce a
            // primitive into the ref-typed param exactly like the
            // plain-call path. No-op when the Wasm types line up.
            cast::emit_coerce_to_slot(emitter, ctx, ty, param)?;
        }
    }
    Ok(())
}

fn emit_object_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    result_ty: &Type,
    members: &[TypedObjectMember],
    fields: &[crate::TypedObjectFieldOrigin],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if members
        .iter()
        .any(|member| matches!(member, TypedObjectMember::Computed { .. }))
    {
        emit_computed_object(emitter, ctx, members)?;
        return Ok(());
    }
    if !matches!(result_ty, Type::Object { .. } | Type::InterfaceRef { .. }) {
        return Err(crate::codegen::internal_failure(
            "object literal requires an object representation",
        ));
    }
    let structural_ty = crate::typed_ast::object_literal_layout(result_ty, fields);
    if members
        .iter()
        .any(|member| matches!(member, TypedObjectMember::Spread { .. }))
    {
        emit_object_spread(emitter, ctx, members, &structural_ty)?;
        return Ok(());
    }
    let vtable_idx = ctx
        .symbols
        .vtable_global_idx(&structural_ty)
        .ok_or_else(|| {
            crate::codegen::internal_failure("vtable global recorded during object-emission pass")
        })?;
    let object_shape_idx = ctx
        .symbols
        .object_subtype_idx(&structural_ty)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "object shape type recorded during object-emission pass",
            )
        })?;
    let Type::Object {
        fields: declared_fields,
        ..
    } = &structural_ty
    else {
        return Err(crate::codegen::internal_failure(
            "object literal has no structural representation",
        ));
    };
    let shape_key: Vec<_> = declared_fields
        .iter()
        .map(|(name, field)| crate::codegen::field_names::FieldName {
            name: name.clone(),
            optional: field.optional,
            is_accessor: false,
            is_method: false,
            privacy: crate::codegen::field_names::Privacy::Public,
        })
        .collect();
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;

    // Plain literals still evaluate overwritten values in source order.
    let evaluated = evaluate_object_members(emitter, ctx, members)?;

    emitter.instruction(Instruction::GlobalGet(vtable_idx));
    crate::codegen::field_names::emit_instance_names(emitter, ctx, &shape_key, |name| {
        fields.iter().any(|field| {
            field.name.name == name && !matches!(field.source, TypedObjectFieldSource::Absent(_))
        })
    })?;

    // Walk the declared shape's field set in BTreeMap order
    // and emit one value per slot. The typed-AST `fields`
    // list is already in the same BTreeMap order — pair them
    // by name to stay robust against ordering drift.
    let by_name: std::collections::BTreeMap<&str, &crate::TypedObjectFieldOrigin> =
        fields.iter().map(|f| (f.name.name.as_str(), f)).collect();
    for (name, field) in declared_fields {
        if let Some(origin) = by_name.get(name.as_str()) {
            let (TypedObjectFieldSource::Literal(value) | TypedObjectFieldSource::Absent(value)) =
                &origin.source
            else {
                return Err(crate::codegen::internal_failure(
                    "spread field reached plain object lowering",
                ));
            };
            emitter.instruction(Instruction::LocalGet(*evaluated.get(value).ok_or_else(
                || crate::codegen::internal_failure("object field value was not evaluated"),
            )?));
        } else {
            if !field.optional {
                return Err(crate::codegen::internal_failure(
                    "required object field is missing from the literal",
                ));
            }
            emit_undefined(emitter, ctx)?;
        }
    }
    emitter.instruction(Instruction::ArrayNewFixed {
        array_type_index: intrinsics.object_fields,
        array_size: crate::codegen::wasm_u32(declared_fields.len())?,
    });
    emitter.instruction(Instruction::RefNull(HeapType::ANY));
    emitter.instruction(Instruction::StructNew(object_shape_idx));

    Ok(())
}

fn emit_field_access(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
    result_ty: &Type,
    receiver: &ExprId,
    name: &Ident,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let receiver_ty = ctx
        .ta
        .source_type(*receiver)
        .map_err(crate::codegen::arena_failure)?
        .clone();
    if ctx.ta.has_string_index(&receiver_ty) {
        // See `emit_index_access`.
        let present_flag = take_present_flag(emitter, id);
        emit_expr(emitter, ctx, *receiver)?;
        cast::emit_box(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(*receiver)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?;
        let checked_ty = ctx
            .ta
            .source_type(id)
            .map_err(crate::codegen::arena_failure)?;
        let probe = stash_probed_record(emitter, ctx, checked_ty, present_flag)?;
        let Some(symbol) = ctx.require(
            ctx.symbols.field_name_string_global_idx(&name.name),
            "property name collected",
        ) else {
            return Ok(());
        };
        emitter.instruction(Instruction::GlobalGet(symbol));
        let key = KeyOperand::Global(symbol);
        let Some(symbol) = ctx.require(
            ctx.symbols
                .prelude_member_idx("ObjectConstructor", GET_FIELD),
            "record read imported",
        ) else {
            return Ok(());
        };
        emitter.instruction(Instruction::Call(symbol));
        emit_checked_record_read(
            emitter,
            ctx,
            checked_ty,
            key,
            probe,
            &receiver_name(ctx.ta, ctx.held_values, *receiver)?,
        )?;
        cast::emit_coerce_to_slot(emitter, ctx, checked_ty, result_ty)?;
        return Ok(());
    }
    let physical_receiver = &ctx
        .ta
        .try_expr(*receiver)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    if physical_receiver == &Type::Unknown
        && !matches!(receiver_ty.lowered(), Type::ClassRef { .. })
        && !interface_property_may_be_absent_on_closure(ctx.ta, &receiver_ty, &name.name)
    {
        emit_expr(emitter, ctx, *receiver)?;
        let getter = property_getter(
            ctx.ta
                .source_type(id)
                .map_err(crate::codegen::arena_failure)?,
        );
        return emit_dynamic_property_read(emitter, ctx, &name.name, result_ty, getter);
    }
    // Class instance: nominal receiver, array-backed object payload.
    if let Type::ClassRef { mangled, args, .. } = receiver_ty.lowered() {
        let field_ty = ctx
            .ta
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .ty
            .clone();
        let check_ty = ctx
            .ta
            .source_type(id)
            .map_err(crate::codegen::arena_failure)?;
        let Some(slot) = direct_class_field_slot(ctx, mangled, &name.name) else {
            emit_receiver(emitter, ctx, *receiver)?;
            emit_class_property_read(emitter, ctx, &receiver_ty, &name.name, &field_ty, check_ty)?;
            return Ok(());
        };
        let struct_idx = ctx.symbols.class_struct_type_idx(mangled).ok_or_else(|| {
            crate::codegen::internal_failure("class struct type recorded in classes::emit")
        })?;
        let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
            crate::codegen::internal_failure("intrinsics declared by codegen entry")
        })?;
        emit_receiver(emitter, ctx, *receiver)?;
        let object = emitter.add_anonymous_local(ctx.symbols.value_type(&receiver_ty)?)?;
        emitter.instruction(Instruction::LocalTee(object));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: struct_idx,
            field_index: 2,
        });
        emitter.instruction(Instruction::I32Const(slot as i32));
        emitter.instruction(Instruction::ArrayGet(intrinsics.object_fields));
        emit_nominal_property_slot_cast_as(
            emitter,
            ctx,
            object,
            NominalClass { mangled, args },
            &name.name,
            &field_ty,
            check_ty,
        )?;
        return Ok(());
    }
    // Use the expression's physical type so a field read preserves
    // unexpected values after its source refinement becomes stale.
    let field_ty = ctx
        .ta
        .try_expr(id)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    // Stashed so we can re-push it (as the call's self argument) and
    // then read its slot 2 to get the getter funcref.
    emit_receiver(emitter, ctx, *receiver)?;
    emit_receiver_property_read_as(
        emitter,
        ctx,
        &receiver_ty,
        &name.name,
        &field_ty,
        ctx.ta
            .source_type(id)
            .map_err(crate::codegen::arena_failure)?,
    )?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_closure_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    id: ExprId,
    result_ty: &Type,
    params: &[crate::TypedParam],
    captured: &[crate::CapturedVar],
    runtime_generics: &[String],
    generic: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // emit the closure value at the creation site.
    // `$closure_<sig>` is `(sub $Object (struct (ref $VTable)
    // (ref $fn_<sig>) (ref any)))` — three fields, consumed
    // by `struct.new` in source order:
    //
    //   global.get $closure_vtable   ;; field 0: (ref $VTable)
    //   ref.func <closure_body>      ;; field 1: (ref $fn_<sig>)
    //   <captured-value loads>       ;; → env-field types
    //   struct.new $env_N            ;; field 2: (ref $env_N) →
    //                                 ;;   subtypes (ref any)
    //   struct.new $closure_<sig>
    //
    // Per-signature `$closure_<sig>` is registered from the
    // closure expression's `result_ty` (a `Type::Function`);
    // per-arrow `$env_N` and the body's func index are keyed
    // on `id` (the closure's `ExprId`). The closure vtable
    // global is shared across every closure.
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(crate::codegen::closures::classify(result_ty)?)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure struct type registered for every closure-typed expression",
            )
        })?;
    let env_type_idx = ctx.symbols.env_type_idx(id).ok_or_else(|| {
        crate::codegen::internal_failure("env type registered for every closure expression")
    })?;
    let closure_func_idx = ctx
        .symbols
        .closure_func_idx(id)
        .ok_or_else(|| crate::codegen::internal_failure("closure body function index allocated"))?;
    let closure_vtable_idx = ctx.symbols.closure_vtable_global_idx().ok_or_else(|| {
        crate::codegen::internal_failure("closure vtable global emitted whenever closures exist")
    })?;

    // Field 0: shared closure vtable (inherited from $Object).
    emitter.instruction(Instruction::GlobalGet(closure_vtable_idx));

    // Field 1: typed funcref to the closure body.
    emitter.instruction(Instruction::RefFunc(closure_func_idx));

    // Field 2: env. Build it inline by pushing each captured
    // value in order, then `struct.new`.
    for c in captured {
        emit_captured_load(emitter, ctx, c)?;
    }
    if !runtime_generics.is_empty() {
        let types: Vec<_> = runtime_generics
            .iter()
            .cloned()
            .map(Type::TypeVar)
            .collect();
        crate::codegen::runtime_descriptors::environment(emitter, ctx, &types)?;
    }
    let self_environment = if ctx.ta.closure_names.contains_key(&id) {
        emitter.instruction(Instruction::RefNull(HeapType::Concrete(
            ctx.symbols
                .intrinsic_type_indices()
                .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?
                .object,
        )));
        Some(emitter.add_anonymous_local(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(env_type_idx),
        }))?)
    } else {
        None
    };
    emitter.instruction(Instruction::StructNew(env_type_idx));
    if let Some(local) = self_environment {
        emitter.instruction(Instruction::LocalTee(local));
    }
    if generic {
        crate::codegen::generic_binding::emit_creation_wrapper(emitter, ctx)?;
    }
    let closure_sig = ctx
        .ta
        .source_type(id)
        .map_err(crate::codegen::arena_failure)?;
    if let Some(metadata) = crate::codegen::call_arguments::closure_metadata(
        params,
        closure_sig,
        ctx.symbols.authored_closure_param_types(id),
        Some(ctx.validator_bodies),
    )? {
        crate::codegen::call_arguments::wrap(emitter, ctx, &metadata)?;
    }

    if ctx.ta.closure_this.contains_key(&id) {
        crate::codegen::this_binding::wrap(emitter, ctx)?;
    }
    // Stack: vtable, funcref, env — `(ref $env_N)` subtypes
    // `(ref any)` so the env flows into field 2 implicitly.
    // Closure struct allocation consumes the callable, property state and identity fields.
    crate::codegen::closures::emit_property_state(emitter, ctx)?;
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::StructNew(closure_struct_idx));
    if let Some(environment) = self_environment {
        let closure = emitter.add_anonymous_local(ctx.symbols.value_type(result_ty)?)?;
        emitter.instruction(Instruction::LocalSet(closure));
        emitter.instruction(Instruction::LocalGet(environment));
        emitter.instruction(Instruction::LocalGet(closure));
        emitter.instruction(Instruction::StructSet {
            struct_type_index: env_type_idx,
            field_index: crate::codegen::wasm_u32(
                captured
                    .len()
                    .checked_add(usize::from(!runtime_generics.is_empty()))
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("closure capture count overflow")
                    })?,
            )?,
        });
        emitter.instruction(Instruction::LocalGet(closure));
    }

    Ok(())
}

/// Whether inference typed `id` as `never`. Runtime-value lowering may widen
/// an expression's type afterwards, so `expr.ty` alone can't tell.
fn inferred_never(
    ctx: &CodegenCtx,
    id: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let ty = ctx
        .ta
        .source_type(id)
        .map_err(crate::codegen::arena_failure)?;
    Ok(matches!(ty, Type::Never))
}

/// Emits `value`, stored next in a local holding a maybe-missing read, and
/// with `present_flag`, that local's present flag, sets the flag. The flag
/// changes only once the whole value is there, which may read the local itself.
pub(super) fn emit_value_with_present_flag(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
    present_flag: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some(flag) = present_flag else {
        return emit_expr(emitter, ctx, value);
    };
    let found = emitter.add_anonymous_local(ValType::I32)?;
    emit_value_setting_flag(emitter, ctx, value, found)?;
    emitter.instruction(Instruction::LocalGet(found));
    emitter.instruction(Instruction::LocalSet(flag));
    Ok(())
}

/// Emits `value` and sets `flag` to whether it was found. A value the front
/// end let hold a missing read (`widened_missing_reads`) sets it as the part
/// that gives the value finds: an array or record read reports it, another
/// local's flag is copied, and anything else is present unless it is
/// `undefined`. Any other value is present, even an `undefined` one.
#[inline(never)]
fn emit_value_setting_flag(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
    flag: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let expr = ctx
        .ta
        .try_expr(value)
        .map_err(crate::codegen::arena_failure)?;
    if !ctx.ta.widened_missing_reads.contains_key(&value) {
        emit_expr(emitter, ctx, value)?;
        set_present_flag(emitter, flag, true);
        return Ok(());
    }
    match &expr.kind {
        TypedExprKind::LocalRef { ident, .. } => {
            let source = emitter
                .local_slot(&ident.name)
                .and_then(|slot| emitter.present_flag(slot));
            emit_expr(emitter, ctx, value)?;
            match source {
                Some(source) => {
                    emitter.instruction(Instruction::LocalGet(source));
                    emitter.instruction(Instruction::LocalSet(flag));
                }
                // A local without a flag has a type with no room for a
                // present `undefined`.
                None => set_present_flag_from_value(emitter, ctx, flag, &expr.ty)?,
            }
        }
        TypedExprKind::IndexAccess { .. }
        | TypedExprKind::FieldAccess { .. }
        | TypedExprKind::OptionalChain { .. } => {
            emitter.present_flag_request = Some((value, flag));
            emit_expr(emitter, ctx, value)?;
            // No read known to reach here leaves the request (string and
            // `Uint8Array` reads take it); if one did, its value would tell,
            // as for a local without a flag.
            if emitter.present_flag_request.take().is_some() {
                set_present_flag_from_value(emitter, ctx, flag, &expr.ty)?;
            }
        }
        kind => {
            let parts = value_giving_parts(kind);
            if parts.is_empty() {
                emit_expr(emitter, ctx, value)?;
                return set_present_flag_from_value(emitter, ctx, flag, &expr.ty);
            }
            // A `??`'s or `||`'s left operand, kept, is a value that is there.
            set_present_flag(emitter, flag, true);
            emitter
                .present_flag_parts
                .extend(parts.iter().map(|part| (*part, flag)));
            emit_expr(emitter, ctx, value)?;
            // A part the operator never evaluates stays requested.
            for part in &parts {
                emitter.present_flag_parts.remove(part);
            }
        }
    }
    Ok(())
}

/// The parts of `kind` whose value its own may be, a missing one included:
/// both branches of a conditional, the right operand of `??` and `||`, both of
/// `&&` (its left one's falsy value), the result of a sequence, and a cast's
/// value.
fn value_giving_parts(kind: &TypedExprKind) -> Vec<ExprId> {
    match kind {
        TypedExprKind::Ternary { then_, else_, .. } => vec![*then_, *else_],
        TypedExprKind::NullishCoalesce { rhs, .. }
        | TypedExprKind::Binary {
            op: BinOp::Or, rhs, ..
        } => vec![*rhs],
        TypedExprKind::Binary {
            op: BinOp::And,
            lhs,
            rhs,
        } => vec![*lhs, *rhs],
        TypedExprKind::Sequence { result, .. } | TypedExprKind::EffectThen { result, .. } => {
            vec![*result]
        }
        TypedExprKind::Cast { value, .. } => vec![*value],
        _ => Vec::new(),
    }
}

/// The flag that the enclosing [`emit_value_setting_flag`] asked its part `id`
/// to set, taken so that the part is emitted once with it.
fn take_present_flag_part(emitter: &mut FunctionEmitter, id: ExprId) -> Option<u32> {
    emitter.present_flag_parts.remove(&id)
}

/// The present flag `emit_value_setting_flag` asked the read `id` to
/// set, taken so no read nested inside it sets it.
fn take_present_flag(emitter: &mut FunctionEmitter, id: ExprId) -> Option<u32> {
    match emitter.present_flag_request {
        Some((owner, flag)) if owner == id => {
            emitter.present_flag_request = None;
            Some(flag)
        }
        _ => None,
    }
}

fn set_present_flag(emitter: &mut FunctionEmitter, flag: u32, found: bool) {
    emitter.instruction(Instruction::I32Const(i32::from(found)));
    emitter.instruction(Instruction::LocalSet(flag));
}

/// With a value of type `ty` on the stack, whose type has no room for a
/// present `undefined`: sets `flag` to whether the value isn't `undefined`.
fn set_present_flag_from_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    flag: u32,
    ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let value_ty = ctx.symbols.value_type(ty)?;
    if !matches!(value_ty, ValType::Ref(_)) {
        set_present_flag(emitter, flag, true);
        return Ok(());
    }
    let value = emitter.add_anonymous_local(value_ty)?;
    emitter.instruction(Instruction::LocalTee(value));
    emit_is_undefined(emitter, ctx)?;
    emitter.instruction(Instruction::I32Eqz);
    emitter.instruction(Instruction::LocalSet(flag));
    emitter.instruction(Instruction::LocalGet(value));
    Ok(())
}

/// Whether a narrowing's `source` reads a local that may hold a missing read.
/// Such a narrowing takes no shadow: a narrowing never proves the value
/// present, so the typechecker reads the local itself at the narrowed type,
/// checking it, and a narrowed read with no shadow falls back to the local
/// (`emit_local_narrow_ref`).
pub(super) fn reads_maybe_missing_local(
    emitter: &FunctionEmitter,
    ctx: &CodegenCtx,
    source: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let expr = ctx
        .ta
        .try_expr(source)
        .map_err(crate::codegen::arena_failure)?;
    let TypedExprKind::LocalRef { ident, .. } = &expr.kind else {
        return Ok(false);
    };
    Ok(emitter
        .local_slot(&ident.name)
        .is_some_and(|slot| emitter.maybe_missing_slots.contains_key(&slot)))
}

/// With the value of the local in `slot` on the stack as a `stack`: when the
/// local holds a read that may have found no value, throws
/// `MissingValueError` with its message if it found none, by the local's
/// present flag when it has one, else by the value being `undefined`. Leaves
/// the value on the stack, and emits nothing for any other local.
fn emit_missing_local_check(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    slot: u32,
    stack: ValType,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some((message, present_flag)) = emitter
        .maybe_missing_slots
        .get(&slot)
        .map(|local| (local.message.clone(), local.present_flag))
    else {
        return Ok(());
    };
    // A local typed with a type parameter keeps a present flag: its value
    // may be a present `undefined`.
    if let Some(flag) = present_flag {
        emitter.instruction(Instruction::LocalGet(flag));
        emitter.instruction(Instruction::I32Eqz);
        emitter.emit_if(BlockType::Empty);
        crate::codegen::throw::emit_missing_value_error_throw(emitter, ctx, &message);
        emitter.emit_end();
        return Ok(());
    }
    let value = emitter.add_anonymous_local(stack)?;
    emitter.instruction(Instruction::LocalTee(value));
    emit_is_undefined(emitter, ctx)?;
    emitter.emit_if(BlockType::Empty);
    crate::codegen::throw::emit_missing_value_error_throw(emitter, ctx, &message);
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(value));
    Ok(())
}

/// Push the value of a narrowing's `source`, cast to the narrowed type.
///
/// A value typed by a bare alias reference sits in the reference's slot, while
/// `cast_info` may start from the alias's body, whose slot can differ. The cast
/// then starts from the value's own type.
pub(super) fn emit_narrowed_source(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    source: ExprId,
    cast_info: &CastInfo,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, source)?;
    let source_ty = &ctx
        .ta
        .try_expr(source)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    if ctx.symbols.value_type(source_ty)? == ctx.symbols.value_type(&cast_info.from_ty)? {
        return cast::emit_narrowing_cast(emitter, ctx, cast_info);
    }
    let from_source = cast_info_for(source_ty.clone(), cast_info.to_ty.clone());
    cast::emit_narrowing_cast(emitter, ctx, &from_source)
}

fn emit_local_narrow_ref(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    binding: &Ident,
    path: &ReferencePath,
    narrowed_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if !path.chain.is_empty()
        && let Some(source) = emitter.narrow_source(&binding.name)
    {
        // Calls preserve this typecheck-time fact but may mutate the referenced
        // slot, so re-read and validate every use instead of caching a snapshot.
        emit_expr(emitter, ctx, source)?;
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(source)
                .map_err(crate::codegen::arena_failure)?
                .ty,
            narrowed_ty,
        )?;
        return Ok(());
    }
    let Some((slot, slot_ty)) = emitter.narrowed_read_slot(&binding.name) else {
        // A rematerialized root view can outlive the synthetic shadow named by
        // its source (for example, an identifier narrowing carried into a
        // nested block across a call). Read the real binding that the path
        // identifies instead of recursively trying to emit the closed shadow.
        if let BindingId::Local { name, .. } = &path.root
            && let Some((slot, slot_ty)) = emitter.narrowed_read_slot(name)
        {
            emitter.instruction(Instruction::LocalGet(slot));
            let stack_ty = unbox_if_boxed(emitter, ctx, slot_ty)?;
            // The binding may hold a read that found no value; a narrowing
            // never proves one present (see `missing_reads`).
            emit_missing_local_check(emitter, ctx, slot, stack_ty)?;
            if stack_ty != ctx.symbols.value_type(narrowed_ty)? {
                cast::emit_cast_to(emitter, ctx, narrowed_ty)?;
            }
            return Ok(());
        }
        if let BindingId::Global(mangled) = &path.root {
            let source_ty = emit_global_value_read(emitter, ctx, mangled)?;
            crate::codegen::cast_check::emit_checked_cast_on_stack(
                emitter,
                ctx,
                &source_ty,
                narrowed_ty,
            )?;
            return Ok(());
        }
        if let Some(source) = emitter.narrow_source(&binding.name) {
            emit_expr(emitter, ctx, source)?;
            let source_ty = &ctx
                .ta
                .try_expr(source)
                .map_err(crate::codegen::arena_failure)?
                .ty;
            let cast_info = cast_info_for(source_ty.clone(), narrowed_ty.clone());
            cast::emit_narrowing_cast(emitter, ctx, &cast_info)?;
            return Ok(());
        }
        return Err(crate::codegen::internal_failure(format!(
            "narrow binding `{}` (path {path:?}) not registered in codegen scope — \
             the region's source names a shadow from a scope that already closed",
            binding.name,
        )));
    };
    emitter.instruction(Instruction::LocalGet(slot));
    let stack_ty = unbox_if_boxed(emitter, ctx, slot_ty)?;
    let _: () = if stack_ty != ctx.symbols.value_type(narrowed_ty)? {
        // A narrowed type kept as a bare alias reference is read from a boxed
        // slot, while the shadow holds the alias's own number or boolean.
        match stack_ty {
            ValType::F64 => cast::emit_box(emitter, ctx, &Type::Number)?,
            ValType::I32 => cast::emit_box(emitter, ctx, &Type::Boolean)?,
            _ => cast::emit_cast_to(emitter, ctx, narrowed_ty)?,
        }
    };
    Ok(())
}

/// If `slot_ty` is a `(ref $box)` over a registered box struct, emit the
/// `struct.get` that reads its payload; return the type now on the stack.
///
/// Post-`if` join narrowing rebinds to the *original* ident. When that binding
/// is a captured-and-mutated `let` (e.g. a nullable `let` assigned inside a
/// `for` body — the loop body is a capture frame), its slot holds the
/// `(ref $box)`, not the value, and a cast applied to the box would trap.
fn unbox_if_boxed(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    slot_ty: ValType,
) -> Result<ValType, crate::compiler_error::CompilerFailure> {
    let ValType::Ref(RefType {
        heap_type: HeapType::Concrete(idx),
        ..
    }) = slot_ty
    else {
        return Ok(slot_ty);
    };
    let Some(payload) = ctx.symbols.box_payload_type(idx) else {
        return Ok(slot_ty);
    };
    let local = emitter.add_anonymous_local(slot_ty)?;
    emitter.instruction(Instruction::LocalSet(local));
    super::binding_cells::read(emitter, ctx, local, idx)?;
    Ok(payload)
}

// Keep literal construction outside the recursive expression dispatcher's
// debug stack frame, including its fallible lookup/conversion temporaries.
fn emit_array_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    elements: &[crate::TypedArrayElement],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // two codegen paths depending on whether any
    // element is a spread. With no spreads, the fast path
    // mirrors the original recipe:
    //   global.get $array_vtable
    //   <each element pushed + emit_box(elem.ty)>
    //   array.new_fixed $rawArray N
    //   struct.new $Array
    // With spreads, mirror the `Array#concat` two-pass
    // shape inline: measure total length across fixed + spread
    // sources, allocate via `array.new_default`, then walk in
    // order copying spread chunks with `array.copy` and
    // setting fixed elements with `array.set`.
    //
    // Box per *each element's actual type*, not the container's
    // `element_ty`. When the literal flows into a generic-arg
    // position with hint `T[]`, `element_ty` is `Type::Var("T")`
    // (the unresolved hint propagated through
    // `infer_array_literal`); each element is still a concrete
    // primitive on the stack — boxing has to happen by the
    // actual type or the slot type mismatch trips the validator.
    let array_idx = ctx.symbols.array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let raw_array_idx = ctx.symbols.raw_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let array_vtable_global = ctx
        .symbols
        .prelude_global_idx("array_vtable")
        .ok_or_else(|| crate::codegen::internal_failure("array_vtable imported from prelude"))?;

    let has_spread = elements
        .iter()
        .any(|e| matches!(e, crate::TypedArrayElement::Spread(_)));

    if has_spread {
        emit_spread_array_literal(emitter, ctx, elements)?;
    } else {
        emitter.instruction(Instruction::GlobalGet(array_vtable_global));
        for el in elements {
            let elem_id = el.expr_id();
            emit_expr(emitter, ctx, elem_id)?;
            let elem_ty = ctx
                .ta
                .try_expr(elem_id)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            crate::codegen::function_emitter::cast::emit_box(emitter, ctx, &elem_ty)?;
        }
        emitter.instruction(Instruction::ArrayNewFixed {
            array_type_index: raw_array_idx,
            array_size: crate::codegen::wasm_u32(elements.len())?,
        });
        emitter.instruction(Instruction::I32Const(
            i32::try_from(elements.len())
                .map_err(|_| crate::codegen::internal_failure("array literal too large"))?,
        ));
        emitter.instruction(Instruction::StructNew(array_idx));
    }
    Ok(())
}

fn emit_tuple_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    elements: &[ExprId],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Tuple storage is erased, so box the value actually on the stack.
    let array_idx = ctx.symbols.array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let raw_array_idx = ctx.symbols.raw_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let array_vtable_global = ctx
        .symbols
        .prelude_global_idx("array_vtable")
        .ok_or_else(|| crate::codegen::internal_failure("array_vtable imported from prelude"))?;
    emitter.instruction(Instruction::GlobalGet(array_vtable_global));
    for &elem_id in elements {
        emit_expr(emitter, ctx, elem_id)?;
        crate::codegen::function_emitter::cast::emit_box(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(elem_id)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?;
    }
    emitter.instruction(Instruction::ArrayNewFixed {
        array_type_index: raw_array_idx,
        array_size: crate::codegen::wasm_u32(elements.len())?,
    });
    emitter.instruction(Instruction::I32Const(
        i32::try_from(elements.len())
            .map_err(|_| crate::codegen::internal_failure("array literal too large"))?,
    ));
    emitter.instruction(Instruction::StructNew(array_idx));
    Ok(())
}

fn emit_spread_array_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    elements: &[crate::TypedArrayElement],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let array = ctx
        .symbols
        .array_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("Array declared"))?;
    let raw = ctx
        .symbols
        .raw_array_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("raw Array declared"))?;
    let raw_type = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(raw),
    });
    let total = emitter.add_anonymous_local(ValType::I32)?;
    let offset = emitter.add_anonymous_local(ValType::I32)?;
    let destination = emitter.add_anonymous_local(raw_type)?;
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(total));
    // Snapshot every chunk in source order before later expressions can mutate
    // a spread's backing storage. A plain element is a one-element chunk.
    let mut chunks = Vec::with_capacity(elements.len());
    for element in elements {
        emit_literal_chunk(emitter, ctx, element, array, raw)?;
        let chunk = emitter.add_anonymous_local(raw_type)?;
        emitter.instruction(Instruction::LocalTee(chunk));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::LocalGet(total));
        emitter.instruction(Instruction::I32Add);
        emitter.instruction(Instruction::LocalSet(total));
        chunks.push(chunk);
    }
    emitter.instruction(Instruction::LocalGet(total));
    emitter.instruction(Instruction::ArrayNewDefault(raw));
    emitter.instruction(Instruction::LocalSet(destination));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(offset));
    for chunk in chunks {
        emitter.instruction(Instruction::LocalGet(destination));
        emitter.instruction(Instruction::LocalGet(offset));
        emitter.instruction(Instruction::LocalGet(chunk));
        emitter.instruction(Instruction::I32Const(0));
        emitter.instruction(Instruction::LocalGet(chunk));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::ArrayCopy {
            array_type_index_dst: raw,
            array_type_index_src: raw,
        });
        emitter.instruction(Instruction::LocalGet(offset));
        emitter.instruction(Instruction::LocalGet(chunk));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::I32Add);
        emitter.instruction(Instruction::LocalSet(offset));
    }
    emitter.instruction(Instruction::GlobalGet(
        ctx.symbols
            .prelude_global_idx("array_vtable")
            .ok_or_else(|| crate::codegen::internal_failure("array vtable declared"))?,
    ));
    emitter.instruction(Instruction::LocalGet(destination));
    emitter.instruction(Instruction::LocalGet(total));
    emitter.instruction(Instruction::StructNew(array));
    Ok(())
}

fn emit_literal_chunk(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    element: &crate::TypedArrayElement,
    array: u32,
    raw: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if let crate::TypedArrayElement::Value(value) = element {
        emit_expr(emitter, ctx, *value)?;
        cast::emit_box(
            emitter,
            ctx,
            &ctx.ta
                .try_expr(*value)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?;
        emitter.instruction(Instruction::ArrayNewFixed {
            array_type_index: raw,
            array_size: 1,
        });
        return Ok(());
    }
    // A source `runtime_values` widened may no longer hold the array its
    // narrowed type said; `emit_receiver` checks it as a field read's receiver.
    emit_receiver(emitter, ctx, element.expr_id())?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array)));

    let raw_type = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(raw),
    });
    let source = emitter.add_anonymous_local(raw_type)?;
    let snapshot = emitter.add_anonymous_local(raw_type)?;
    let length = stash_array_length(emitter, array)?;
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(source));
    emitter.instruction(Instruction::LocalGet(length));
    emitter.instruction(Instruction::ArrayNewDefault(raw));
    emitter.instruction(Instruction::LocalTee(snapshot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalGet(source));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalGet(length));
    emitter.instruction(Instruction::ArrayCopy {
        array_type_index_dst: raw,
        array_type_index_src: raw,
    });
    emitter.instruction(Instruction::LocalGet(snapshot));
    Ok(())
}

/// Read the original value, write its increment/decrement, and return the
/// original. Binding operands are read at the narrowed result type but written
/// back through their declared slot, including nullable and captured bindings.
fn emit_postfix_unary(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    op: crate::PostfixOp,
    target: &crate::PostfixTarget,
    result_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match target {
        crate::PostfixTarget::Local {
            ident,
            boxed,
            target_ty,
        } => {
            // A read-modify-write, so the write decides the slot.
            let slot = emitter.write_slot(&ident.name)?;
            let old = emitter.add_anonymous_local(ctx.symbols.value_type(result_ty)?)?;
            let box_idx = if *boxed {
                Some(ctx.symbols.box_type_idx(target_ty)?.ok_or_else(|| {
                    crate::codegen::internal_failure("box type registered for postfix operand")
                })?)
            } else {
                None
            };
            if let Some(box_idx) = box_idx {
                super::binding_cells::read(emitter, ctx, slot, box_idx)?;
            } else {
                emitter.instruction(Instruction::LocalGet(slot));
            }
            // `v++` reads `v`: a missing value throws.
            let stack = ctx.symbols.value_type(target_ty)?;
            emit_missing_local_check(emitter, ctx, slot, stack)?;
            let cast_info = cast_info_for(target_ty.clone(), result_ty.clone());
            cast::emit_narrowing_cast(emitter, ctx, &cast_info)?;
            emit_postfix_numeric(emitter, ctx, result_ty);
            emitter.instruction(Instruction::LocalSet(old));
            if box_idx.is_some() {
                emitter.instruction(Instruction::LocalGet(slot));
            }
            emitter.instruction(Instruction::LocalGet(old));
            emit_postfix_delta(emitter, ctx, op, result_ty);
            cast::emit_coerce_to_slot(emitter, ctx, result_ty, target_ty)?;
            if let Some(box_idx) = box_idx {
                emitter.instruction(Instruction::StructSet {
                    struct_type_index: box_idx,
                    field_index: 0,
                });
            } else {
                emitter.instruction(Instruction::LocalSet(slot));
            }
            emitter.instruction(Instruction::LocalGet(old));
        }
        crate::PostfixTarget::Global {
            mangled, target_ty, ..
        } => {
            let idx = ctx.symbols.global_idx(mangled).ok_or_else(|| {
                crate::codegen::internal_failure("Inferer guarantees the binding exists")
            })?;
            let old = emitter.add_anonymous_local(ctx.symbols.value_type(result_ty)?)?;
            let read_ty = emit_global_value_read(emitter, ctx, mangled)?;
            cast::emit_coerce_to_slot(emitter, ctx, &read_ty, target_ty)?;
            let cast_info = cast_info_for(target_ty.clone(), result_ty.clone());
            cast::emit_narrowing_cast(emitter, ctx, &cast_info)?;
            emit_postfix_numeric(emitter, ctx, result_ty);
            emitter.instruction(Instruction::LocalSet(old));
            emitter.instruction(Instruction::LocalGet(old));
            emit_postfix_delta(emitter, ctx, op, result_ty);
            cast::emit_coerce_to_slot(emitter, ctx, result_ty, target_ty)?;
            emitter.instruction(Instruction::GlobalSet(idx));
            if let Some((own_flag, _)) = ctx.symbols.inherited_static(mangled) {
                emitter.instruction(Instruction::I32Const(1));
                emitter.instruction(Instruction::GlobalSet(own_flag));
            }
            emitter.instruction(Instruction::LocalGet(old));
        }
        crate::PostfixTarget::Field {
            receiver,
            name,
            target_ty,
            private_name: _,
        } => {
            // A class instance resolves its payload slot statically, like every
            // other class field path. The by-name scan below would be wrong here:
            // a subclass that redeclares a parent field has two entries of that
            // name in the field-names array, and the scan finds the parent's.
            let receiver_ty = ctx
                .ta
                .source_type(*receiver)
                .map_err(crate::codegen::arena_failure)?
                .clone();
            if let Type::ClassRef { mangled, args, .. } = receiver_ty.lowered()
                && direct_class_field_slot(ctx, mangled, &name.name).is_some()
            {
                emit_class_field_postfix(
                    emitter,
                    ctx,
                    *receiver,
                    NominalClass { mangled, args },
                    &name.name,
                    op,
                    target_ty,
                    check_ty,
                )?;
                return Ok(());
            }
            let getter = crate::codegen::classes::accessor_getter_name(&name.name);
            let setter = crate::codegen::classes::accessor_setter_name(&name.name);
            if let Type::ClassRef { mangled: class, .. } = receiver_ty.lowered()
                && is_host_class_accessor(ctx, class, &setter)
                && is_host_class_accessor(ctx, class, &getter)
            {
                // `re.lastIndex++`: the built-in class's getter and setter slots.
                let struct_idx = ctx.symbols.class_struct_type_idx(class).ok_or_else(|| {
                    crate::codegen::internal_failure("host class struct type recorded")
                })?;
                emit_receiver(emitter, ctx, *receiver)?;
                emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(struct_idx)));
                let instance = emitter.add_anonymous_local(ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(struct_idx),
                }))?;
                emitter.instruction(Instruction::LocalSet(instance));
                emit_accessor_slot_call(emitter, ctx, class, &getter, instance, None, target_ty)?;
                let old = emitter.add_anonymous_local(ctx.symbols.value_type(target_ty)?)?;
                emitter.instruction(Instruction::LocalSet(old));
                emitter.instruction(Instruction::LocalGet(old));
                emit_postfix_delta(emitter, ctx, op, target_ty);
                let updated = emitter.add_anonymous_local(ctx.symbols.value_type(target_ty)?)?;
                emitter.instruction(Instruction::LocalSet(updated));
                emit_accessor_slot_call(
                    emitter,
                    ctx,
                    class,
                    &setter,
                    instance,
                    Some((updated, target_ty)),
                    &Type::Void,
                )?;
                emitter.instruction(Instruction::Drop);
                emitter.instruction(Instruction::LocalGet(old));
                return Ok(());
            }
            if let Some((getter, setter)) = host_property_accessors(ctx, &receiver_ty, name)? {
                emit_host_property_postfix(
                    emitter,
                    ctx,
                    *receiver,
                    &receiver_ty,
                    (getter, setter),
                    op,
                    target_ty,
                )?;
                return Ok(());
            }
            if ctx.ta.has_string_index(&receiver_ty)
                || crate::codegen::may_hold_builtin_value(&receiver_ty)
            {
                emit_expr(emitter, ctx, *receiver)?;
                cast::emit_box(emitter, ctx, &receiver_ty)?;
                let object =
                    emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
                emitter.instruction(Instruction::LocalSet(object));
                super::emit_const_string_by_text(emitter, ctx, &name.name)?;
                // A record's read reports a missing key itself.
                let getter = if ctx.ta.has_string_index(&receiver_ty) {
                    GET_FIELD
                } else {
                    property_getter(check_ty)
                };
                emit_record_postfix_on_stack(
                    emitter, ctx, *receiver, object, op, target_ty, getter,
                )?;
                cast::emit_cast_to(emitter, ctx, result_ty)?;
                return Ok(());
            }
            // Mirror AssignField + FieldAccess's vtable-dispatched calls.
            let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
                crate::codegen::internal_failure("intrinsics declared by codegen entry")
            })?;
            let tmp = emitter.add_anonymous_local(ctx.symbols.value_type(target_ty)?)?;
            emit_receiver(emitter, ctx, *receiver)?;
            let rcv_local =
                stash_receiver_as_object_shape(emitter, &receiver_ty, intrinsics.object_shape)?;
            emit_object_property_read_as(
                emitter,
                ctx,
                rcv_local,
                &name.name,
                target_ty,
                check_ty,
                nominal_class(&receiver_ty),
            )?;
            emit_postfix_numeric(emitter, ctx, target_ty);
            emitter.instruction(Instruction::LocalSet(tmp));
            emitter.instruction(Instruction::LocalGet(tmp));
            emit_postfix_delta(emitter, ctx, op, target_ty);
            let updated = emitter.add_anonymous_local(ctx.symbols.value_type(target_ty)?)?;
            emitter.instruction(Instruction::LocalSet(updated));
            emit_object_property_write_value(
                emitter,
                ctx,
                rcv_local,
                name,
                &ShapeArgument::Local {
                    slot: updated,
                    ty: target_ty.clone(),
                },
            )?;
            emitter.instruction(Instruction::LocalGet(tmp));
        }
        crate::PostfixTarget::Index {
            receiver, index, ..
        } => {
            emit_index_postfix(emitter, ctx, *receiver, *index, op)?;
        }
    };
    Ok(())
}

/// How a writable prelude property with a host setter is read.
enum HostPropertyGetter {
    Func(u32),
    /// `Array#length`, read inline from the array struct.
    InlineLength(u32),
}

/// The getter and setter of a writable prelude interface property backed by
/// host functions (`RegExp.lastIndex`, `Array.length`).
fn host_property_accessors(
    ctx: &CodegenCtx,
    receiver_ty: &Type,
    name: &Ident,
) -> Result<Option<(HostPropertyGetter, u32)>, crate::compiler_error::CompilerFailure> {
    let Some(iface) = crate::codegen::host_property_iface(receiver_ty) else {
        return Ok(None);
    };
    let setter_key = crate::mangle::extend(&iface, &crate::mangle::property_setter(&name.name));
    let Some(setter) = ctx.symbols.func_idx(&setter_key) else {
        return Ok(None);
    };
    if let Some(struct_idx) = inline_length_struct_idx(ctx, &iface, &name.name)? {
        return Ok(Some((HostPropertyGetter::InlineLength(struct_idx), setter)));
    }
    let getter = ctx
        .symbols
        .func_idx(&crate::mangle::extend(&iface, &name.name))
        .ok_or_else(|| {
            crate::codegen::internal_failure("host property getter recorded beside its setter")
        })?;
    Ok(Some((HostPropertyGetter::Func(getter), setter)))
}

fn emit_host_property_postfix(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
    receiver_ty: &Type,
    (getter, setter): (HostPropertyGetter, u32),
    op: crate::PostfixOp,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // The host accessors trade `f64`; a widened target boxes the old value.
    let recv = emitter.add_anonymous_local(ctx.symbols.value_type(receiver_ty)?)?;
    let old = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Number)?)?;
    emit_receiver(emitter, ctx, receiver)?;
    emitter.instruction(Instruction::LocalSet(recv));
    // Setter receiver first, then the updated value computed from the getter.
    emitter.instruction(Instruction::LocalGet(recv));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalGet(recv));
    emitter.instruction(Instruction::RefAsNonNull);
    match getter {
        HostPropertyGetter::Func(getter) => {
            emitter.instruction(Instruction::Call(getter));
        }
        HostPropertyGetter::InlineLength(struct_idx) => {
            emit_inline_length(emitter, ctx, struct_idx);
        }
    }
    emitter.instruction(Instruction::LocalTee(old));
    emit_postfix_delta(emitter, ctx, op, &Type::Number);
    emitter.instruction(Instruction::Call(setter));
    emitter.instruction(Instruction::LocalGet(old));
    if target_ty != &Type::Number {
        cast::emit_box(emitter, ctx, &Type::Number)?;
    }
    Ok(())
}

fn emit_index_postfix(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
    index: ExprId,
    op: crate::PostfixOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let is_uint8 = ctx
        .ta
        .source_type(receiver)
        .map_err(crate::codegen::arena_failure)?
        .lowered()
        == &Type::Uint8Array;
    let result_ty = if is_uint8 {
        Type::Number
    } else {
        Type::Unknown
    };
    emit_expr(emitter, ctx, receiver)?;
    cast::emit_box(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(receiver)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    let receiver_local = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(receiver_local));
    emit_expr(emitter, ctx, index)?;
    let key = emitter.add_anonymous_local(
        ctx.symbols.value_type(
            &ctx.ta
                .try_expr(index)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?,
    )?;
    emitter.instruction(Instruction::LocalSet(key));
    let (backing, position, raw_type) = emit_index_location(
        emitter,
        ctx,
        receiver_local,
        key,
        &ctx.ta
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .ty,
        is_uint8,
        &receiver_name(ctx.ta, ctx.held_values, receiver)?,
        IndexAccess::Read,
    )?;
    emitter.instruction(Instruction::LocalGet(backing));
    emitter.instruction(Instruction::LocalGet(position));
    if is_uint8 {
        emitter.instruction(Instruction::ArrayGetU(raw_type));
        emitter.instruction(Instruction::F64ConvertI32U);
    } else {
        emitter.instruction(Instruction::ArrayGet(raw_type));
    }
    emit_postfix_numeric(emitter, ctx, &result_ty);
    let old = emitter.add_anonymous_local(ctx.symbols.value_type(&result_ty)?)?;
    emitter.instruction(Instruction::LocalTee(old));
    emit_postfix_delta(emitter, ctx, op, &result_ty);
    let updated = emitter.add_anonymous_local(ctx.symbols.value_type(&result_ty)?)?;
    emitter.instruction(Instruction::LocalSet(updated));
    if !is_uint8 {
        crate::codegen::template_objects::emit_write_guard(emitter, ctx, receiver_local)?;
    }
    // GetValue and PutValue each convert the original property key. Conversion
    // can mutate the array, so reload the backing storage for the write.
    let key_ty = &ctx
        .ta
        .try_expr(index)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    if is_uint8 {
        let uint8_idx = ctx
            .symbols
            .uint8_array_type_idx()
            .ok_or_else(|| crate::codegen::internal_failure("Uint8Array declared"))?;
        emitter.instruction(Instruction::LocalGet(receiver_local));
        crate::codegen::cast_check::emit_operation_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            &Type::Uint8Array,
        )?;
        emitter.instruction(Instruction::StructGet {
            struct_type_index: uint8_idx,
            field_index: 1,
        });
        let put_backing = emitter.add_anonymous_local(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(raw_type),
        }))?;
        emitter.instruction(Instruction::LocalSet(put_backing));
        emitter.instruction(Instruction::LocalGet(key));
        emit_index_number(emitter, ctx, key_ty)?;
        let operand = stash_index_operand(emitter)?;
        let len_local = emitter.add_anonymous_local(ValType::I32)?;
        emitter.instruction(Instruction::LocalGet(put_backing));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::LocalSet(len_local));
        crate::codegen::bounds::emit_index_in_range(emitter, len_local, operand);
        emitter.emit_if(BlockType::Empty);
        emitter.instruction(Instruction::LocalGet(put_backing));
        emitter.instruction(Instruction::LocalGet(operand));
        emitter.instruction(Instruction::I32TruncSatF64U);
        emitter.instruction(Instruction::LocalGet(updated));
        emitter.instruction(Instruction::I32TruncSatF64S);
        emitter.instruction(Instruction::ArraySet(raw_type));
        emitter.emit_end();
    } else {
        let (backing, position, _) = emit_index_location(
            emitter,
            ctx,
            receiver_local,
            key,
            key_ty,
            false,
            &receiver_name(ctx.ta, ctx.held_values, receiver)?,
            IndexAccess::Write,
        )?;
        emitter.instruction(Instruction::LocalGet(backing));
        emitter.instruction(Instruction::LocalGet(position));
        emitter.instruction(Instruction::LocalGet(updated));
        emitter.instruction(Instruction::ArraySet(raw_type));
    }
    emitter.instruction(Instruction::LocalGet(old));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_index_location(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: u32,
    key: u32,
    key_ty: &Type,
    is_uint8: bool,
    receiver_name: &str,
    access: IndexAccess,
) -> Result<(u32, u32, u32), crate::compiler_error::CompilerFailure> {
    let (container, raw, ty) = if is_uint8 {
        (
            ctx.symbols
                .uint8_array_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("Uint8Array declared"))?,
            ctx.symbols
                .raw_uint8_array_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("raw Uint8Array declared"))?,
            Type::Uint8Array,
        )
    } else {
        (
            ctx.symbols
                .array_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("Array declared"))?,
            ctx.symbols
                .raw_array_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("raw Array declared"))?,
            Type::Array(Box::new(Type::Unknown)),
        )
    };
    emitter.instruction(Instruction::LocalGet(receiver));
    crate::codegen::cast_check::emit_operation_cast_on_stack(emitter, ctx, &Type::Unknown, &ty)?;
    emitter.instruction(Instruction::LocalGet(key));
    emit_index_number(emitter, ctx, key_ty)?;
    let operand = stash_index_operand(emitter)?;
    let length = (!is_uint8)
        .then(|| stash_array_length(emitter, container))
        .transpose()?;
    emitter.instruction(Instruction::StructGet {
        struct_type_index: container,
        field_index: 1,
    });
    let backing = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(raw),
    }))?;
    emitter.instruction(Instruction::LocalSet(backing));
    let position = match length {
        Some(length) => {
            emit_checked_index_with_length(emitter, ctx, length, operand, receiver_name, access)?
        }
        None => emit_checked_index(emitter, ctx, backing, operand, receiver_name, access)?,
    };
    Ok((backing, position, raw))
}

fn emit_postfix_numeric(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, ty: &Type) {
    ctx.latch(emit_postfix_numeric_checked(emitter, ctx, ty));
}

fn emit_postfix_numeric_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if matches!(ty, Type::Unknown) {
        let function = ctx
            .symbols
            .prelude_func_idx("__value_numeric")
            .ok_or_else(|| crate::codegen::internal_failure("dynamic update helper collected"))?;
        emitter.instruction(Instruction::Call(function));
    }

    Ok(())
}

fn emit_postfix_delta(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    op: crate::PostfixOp,
    ty: &Type,
) {
    ctx.latch(emit_postfix_delta_checked(emitter, ctx, op, ty));
}

fn emit_postfix_delta_checked(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    op: crate::PostfixOp,
    ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if matches!(ty, Type::Unknown) {
        let name = if matches!(op, crate::PostfixOp::Inc) {
            "inc"
        } else {
            "dec"
        };
        let function = ctx
            .symbols
            .prelude_func_idx(&format!("__value_{name}"))
            .ok_or_else(|| crate::codegen::internal_failure("dynamic update helper collected"))?;
        emitter.instruction(Instruction::Call(function));
        return Ok(());
    }
    if ty.is_bigint() {
        emit_bigint_pm_one(emitter, ctx, op);
        return Ok(());
    }
    emitter.instruction(Instruction::F64Const(Ieee64::from(1.0)));
    emitter.instruction(match op {
        crate::PostfixOp::Inc => Instruction::F64Add,
        crate::PostfixOp::Dec => Instruction::F64Sub,
        crate::PostfixOp::NonNullAssert => {
            return Err(crate::codegen::internal_failure(
                "non-null assertion is not PostfixUnary",
            ));
        }
    });

    Ok(())
}

/// `receiver.field++` on a class instance, leaving the *old* value on the stack.
/// Reads and writes the statically resolved payload slot, the same slot
/// `FieldAccess` and `AssignField` use. Accessor properties never reach here —
/// the typechecker rejects postfix on them, so there is no setter to dispatch.
#[allow(clippy::too_many_arguments)]
fn emit_class_field_postfix(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    receiver: ExprId,
    class: NominalClass<'_>,
    field: &str,
    op: crate::PostfixOp,
    target_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let struct_idx = ctx
        .symbols
        .class_struct_type_idx(class.mangled)
        .ok_or_else(|| {
            crate::codegen::internal_failure("class struct type recorded in classes::emit")
        })?;
    // A property with no slot is an accessor, which has no payload to
    // read-modify-write; `class_postfix_target` rejects those before codegen.
    let slot = ctx
        .symbols
        .class_field_slot(class.mangled, field)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "data-field slot recorded in classes::emit — accessors are rejected in infer",
            )
        })?;
    let fields_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object_fields),
    }))?;
    let old = emitter.add_anonymous_local(ctx.symbols.value_type(target_ty)?)?;
    let object = emitter.add_anonymous_local(
        ctx.symbols.value_type(
            ctx.ta
                .source_type(receiver)
                .map_err(crate::codegen::arena_failure)?,
        )?,
    )?;
    emit_receiver(emitter, ctx, receiver)?;
    emitter.instruction(Instruction::LocalTee(object));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: struct_idx,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(fields_local));
    emitter.instruction(Instruction::LocalGet(fields_local));
    emitter.instruction(Instruction::I32Const(slot as i32));
    emitter.instruction(Instruction::ArrayGet(intrinsics.object_fields));
    emit_nominal_property_slot_cast_as(emitter, ctx, object, class, field, target_ty, check_ty)?;
    emit_postfix_numeric(emitter, ctx, target_ty);
    emitter.instruction(Instruction::LocalSet(old));
    emitter.instruction(Instruction::LocalGet(fields_local));
    emitter.instruction(Instruction::I32Const(slot as i32));
    emitter.instruction(Instruction::LocalGet(old));
    emit_postfix_delta(emitter, ctx, op, target_ty);
    crate::codegen::function_emitter::cast::emit_box(emitter, ctx, target_ty)?;
    emitter.instruction(Instruction::ArraySet(intrinsics.object_fields));
    let index = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::I32Const(slot as i32));
    emitter.instruction(Instruction::LocalSet(index));
    crate::codegen::field_names::emit_mark_present(emitter, ctx, object, index)?;
    emitter.instruction(Instruction::LocalGet(old));
    Ok(())
}

/// walk the typed `parts` list from `idx` to the end, with
/// the current receiver value already on the stack and `receiver_ty`
/// describing its static type. Each `optional: true` step opens an
/// `if (result … T | null)` that emits `null` on the short-circuit
/// branch and recurses on the non-null branch. The final receiver is
/// cast to `result_ty` so the chain's result Wasm type lines up at
/// the outer expression's slot.
#[allow(clippy::too_many_arguments)]
fn emit_chain_parts(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    base: ExprId,
    parts: &[crate::TypedChainPart],
    idx: usize,
    receiver_ty: &Type,
    result_ty: &Type,
    source_types: Option<&[Type]>,
    present_flag: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if source_types.is_some_and(|types| parts.len().checked_add(1) != Some(types.len())) {
        return Err(crate::codegen::internal_failure(
            "optional-chain source type count mismatch",
        ));
    }
    if idx == parts.len() {
        // Receiver IS the chain's tail value; widen / box / re-cast
        // to the chain's outer `result_ty` slot. `emit_coerce_to_slot`
        // handles both directions (primitive → boxed for the widen
        // case, ref → ref for the same-shape case).
        crate::codegen::function_emitter::cast::emit_coerce_to_slot(
            emitter,
            ctx,
            receiver_ty,
            result_ty,
        )?;
        return Ok(());
    }
    let part = parts.get(idx).ok_or_else(|| {
        crate::codegen::internal_failure("optional-chain part index is out of bounds")
    })?;
    let receiver_name = if matches!(part, crate::TypedChainPart::Index { .. }) {
        crate::codegen::bounds::chain_receiver_name(ctx.ta, ctx.held_values, base, &parts[..idx])?
    } else {
        String::new()
    };
    let next = idx
        .checked_add(1)
        .ok_or_else(|| crate::codegen::internal_failure("optional-chain index overflow"))?;
    let source_ty = source_types.and_then(|types| types.get(idx));
    let check_ty = source_types.and_then(|types| types.get(next));
    let saved_receiver = if matches!(
        part,
        crate::TypedChainPart::Field { .. }
            | crate::TypedChainPart::Index { .. }
            | crate::TypedChainPart::InterfaceProperty { .. }
    ) {
        let slot = emitter.add_anonymous_local(ctx.symbols.value_type(receiver_ty)?)?;
        emitter.instruction(Instruction::LocalTee(slot));
        Some(slot)
    } else if matches!(
        part,
        crate::TypedChainPart::NonNull { .. } | crate::TypedChainPart::Constraint { .. }
    ) {
        emitter.call_receiver
    } else {
        None
    };
    let part_result_ty = part.result_ty().clone();
    // Only an optional step needs the receiver's slot, so don't ask for a
    // lowering a straight-line step never uses.
    //
    // A `?.` that checks a base which may be missing (SUB-2148) and that no
    // check around the chain reached has a receiver that can't be nullish:
    // the base throws when missing, so this step is straight-line too.
    // A method's `?.()` keeps its test: the typechecker keeps it only where
    // the method may be absent although its type isn't nullish.
    let receiver_may_be_nullish = {
        let ty = source_ty.unwrap_or(receiver_ty);
        receiver_ty == &Type::Unknown
            || crate::codegen::symbol_table::may_hold_null(ty)
            || ty.holds_undefined()
            || matches!(part, crate::TypedChainPart::Call { .. })
    };
    let recv_val = (part.is_optional() && receiver_may_be_nullish)
        .then(|| ctx.symbols.value_type(receiver_ty))
        .transpose()?;
    // A receiver in a primitive slot cannot hold null, and `ref.is_null` does
    // not accept an f64/i32, so a `?.` on a non-nullable `number`/`boolean`
    // lowers as the straight-line access. The redundant-`?.` warning does not
    // gate this: it only fires on the chain's base, so the same shape mid-chain
    // arrives here undiagnosed.
    let _: () = if let Some(recv_val @ ValType::Ref(_)) = recv_val {
        let block_ty = BlockType::Result(ctx.symbols.value_type(result_ty)?);
        let tmp = emitter.add_anonymous_local(recv_val)?;
        emitter.instruction(Instruction::LocalTee(tmp));
        emit_is_nullish(emitter, ctx)?;
        emitter.emit_if(block_ty);
        if let Some(flag) = present_flag {
            set_present_flag(emitter, flag, false);
        }
        emit_undefined_for_chain_result(emitter, ctx, result_ty)?;
        emitter.emit_else();
        emitter.instruction(Instruction::LocalGet(tmp));
        emitter.instruction(Instruction::RefAsNonNull);
        emit_chain_operation(
            emitter,
            ctx,
            part,
            receiver_ty,
            source_ty,
            check_ty,
            &receiver_name,
            present_flag.filter(|_| next == parts.len()),
        )?;
        emitter.call_receiver = saved_receiver;
        emit_chain_parts(
            emitter,
            ctx,
            base,
            parts,
            next,
            &part_result_ty,
            result_ty,
            source_types,
            present_flag,
        )?;
        emitter.emit_end();
    } else {
        emit_chain_operation(
            emitter,
            ctx,
            part,
            receiver_ty,
            source_ty,
            check_ty,
            &receiver_name,
            present_flag.filter(|_| next == parts.len()),
        )?;
        emitter.call_receiver = saved_receiver;
        emit_chain_parts(
            emitter,
            ctx,
            base,
            parts,
            next,
            &part_result_ty,
            result_ty,
            source_types,
            present_flag,
        )?;
    };
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_chain_operation(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    part: &crate::TypedChainPart,
    receiver_ty: &Type,
    source_ty: Option<&Type>,
    check_ty: Option<&Type>,
    receiver_name: &str,
    present_flag: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if let crate::TypedChainPart::Constraint { result_ty, .. } = part {
        return cast::emit_coerce_to_slot(emitter, ctx, receiver_ty, result_ty);
    }
    if let crate::TypedChainPart::MethodCall {
        iface,
        member: crate::Member::Named(name),
        type_args,
        result_ty,
        span,
        ..
    } = part
        && !crate::codegen::is_host_package(iface.as_str())
        && let Some(args) = ctx.ta.authored_call_arguments(*span)
    {
        cast::emit_box(emitter, ctx, receiver_ty)?;
        emit_live_method_call(
            emitter,
            ctx,
            iface,
            &name.name,
            CallArguments::Authored(args),
            type_args,
            Some(*span),
        )?;
        emit_live_member_return_cast(emitter, ctx, result_ty)?;
        return Ok(());
    }
    if receiver_ty == &Type::Unknown {
        match part {
            crate::TypedChainPart::MethodCall {
                iface,
                member: crate::Member::Named(name),
                type_args,
                args,
                result_ty,
                span,
                ..
            } if crate::codegen::runtime_values::dynamic_member_interface(iface) => {
                let args = ctx
                    .ta
                    .authored_call_arguments(*span)
                    .map_or(CallArguments::Typed(args), CallArguments::Authored);
                emit_live_method_call(
                    emitter,
                    ctx,
                    iface,
                    &name.name,
                    args,
                    type_args,
                    Some(*span),
                )?;
                let authored_ret = check_ty.unwrap_or(result_ty);
                if let Some(checked) = predicate_return_check_shape(
                    iface,
                    crate::MemberKey::Named(&name.name),
                    source_ty.unwrap_or(receiver_ty),
                    authored_ret,
                ) {
                    crate::codegen::cast_check::emit_shape_cast_on_stack_as(
                        emitter,
                        ctx,
                        result_ty,
                        authored_ret,
                        &checked,
                    )?;
                } else {
                    emit_live_member_return_cast(emitter, ctx, result_ty)?;
                }
                return Ok(());
            }
            crate::TypedChainPart::Field {
                name, result_ty, ..
            } if source_ty.is_none_or(|ty| !matches!(ty.lowered(), Type::ClassRef { .. }))
                && !source_ty.is_some_and(|ty| ctx.ta.has_string_index(ty))
                && !source_ty.is_some_and(|ty| {
                    interface_property_may_be_absent_on_closure(ctx.ta, ty, &name.name)
                }) =>
            {
                let getter = property_getter(check_ty.unwrap_or(result_ty));
                return emit_dynamic_property_read(emitter, ctx, &name.name, result_ty, getter);
            }
            crate::TypedChainPart::InterfaceProperty {
                iface,
                name,
                result_ty,
                ..
            } if crate::codegen::runtime_values::dynamic_member_interface(iface) => {
                emit_live_property(emitter, ctx, iface, &name.name)?;
                return cast::emit_cast_to(emitter, ctx, result_ty);
            }
            _ => {}
        }
    }
    let operation_ty =
        crate::typechecker::infer::narrowing::strip_nullish(source_ty.unwrap_or(receiver_ty));
    if !matches!(
        part,
        crate::TypedChainPart::Index { .. }
            | crate::TypedChainPart::Call { .. }
            | crate::TypedChainPart::NonNull { .. }
    ) {
        let receiver_slot = ctx.symbols.value_type(receiver_ty)?;
        let stripped_receiver = crate::typechecker::infer::narrowing::strip_nullish(receiver_ty);
        if stripped_receiver == operation_ty
            && receiver_slot == ctx.symbols.value_type(&operation_ty)?
        {
            if matches!(receiver_slot, ValType::Ref(_)) {
                cast::emit_cast_to(emitter, ctx, &operation_ty)?;
            }
        } else {
            crate::codegen::cast_check::emit_operation_cast_on_stack(
                emitter,
                ctx,
                receiver_ty,
                &operation_ty,
            )?;
        }
    }
    emit_chain_access(
        emitter,
        ctx,
        part,
        &operation_ty,
        check_ty.unwrap_or(part.result_ty()),
        receiver_name,
        present_flag,
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum CallArguments<'a> {
    Authored(&'a [crate::TypedArrayElement]),
    Typed(&'a [ExprId]),
}

impl<'a> CallArguments<'a> {
    fn len(self) -> usize {
        match self {
            Self::Authored(elements) => elements.len(),
            Self::Typed(exprs) => exprs.len(),
        }
    }

    fn try_for_each_expr(
        self,
        mut f: impl FnMut(ExprId) -> Result<(), crate::compiler_error::CompilerFailure>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        match self {
            Self::Authored(elements) => elements.iter().try_for_each(|e| f(e.expr_id())),
            Self::Typed(exprs) => exprs.iter().copied().try_for_each(f),
        }
    }
}

struct CallSignatureSite<'a> {
    receiver_ty: &'a Type,
    iface: &'a crate::MangledName,
    args: CallArguments<'a>,
    type_args: &'a [Type],
    call_receiver: Option<u32>,
    result_ty: &'a Type,
    span: Option<crate::Span>,
}

fn emit_call_signature_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    site: CallSignatureSite<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    cast::emit_box(emitter, ctx, site.receiver_ty)?;
    emit_live_call_signature(
        emitter,
        ctx,
        site.iface,
        site.args,
        site.type_args,
        site.call_receiver,
        site.span,
    )?;
    emit_live_member_return_cast(emitter, ctx, site.result_ty)
}

fn emit_live_member_return_cast(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if result_ty.is_void() || matches!(result_ty.lowered(), Type::Unknown) {
        return Ok(());
    }
    crate::codegen::cast_check::emit_checked_cast_on_stack(emitter, ctx, &Type::Unknown, result_ty)
}

/// Reads the property `name` of the live value on the stack, as the host
/// resolves it on the value (`__value_property`).
fn emit_live_property(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_const_string_by_text(emitter, ctx, name)?;
    super::emit_const_string_by_text(emitter, ctx, iface.as_str())?;
    emit_live_helper_call(emitter, ctx, "__value_property")
}

/// Calls the live value on the stack through `member`: a named method or a
/// signature.
fn emit_live_member_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    member: crate::MemberKey<'_>,
    args: CallArguments<'_>,
    type_args: &[Type],
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match member {
        crate::MemberKey::Named(name) => {
            emit_live_method_call(emitter, ctx, iface, name, args, type_args, call_span)
        }
        crate::MemberKey::Call => {
            emit_live_call_signature(emitter, ctx, iface, args, type_args, None, call_span)
        }
        crate::MemberKey::Construct => {
            emit_live_construct_signature(emitter, ctx, iface, args, call_span)
        }
    }
}

/// Calls the method `name` of the live value on the stack, as the host
/// resolves it on the value (`__value_member`).
fn emit_live_method_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    name: &str,
    args: CallArguments<'_>,
    type_args: &[Type],
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_const_string_by_text(emitter, ctx, name)?;
    super::emit_const_string_by_text(emitter, ctx, iface.as_str())?;
    emit_live_helper_call(emitter, ctx, "__value_member")?;
    if !type_args.is_empty() {
        crate::codegen::generic_binding::emit_rebind_member_token(emitter, ctx, type_args)?;
    }
    emit_live_invoke(emitter, ctx, args, call_span)
}

/// Calls the live value on the stack through its call signature
/// (`__value_call`), passing `call_receiver`, the `this` a closure runs with.
fn emit_live_call_signature(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    args: CallArguments<'_>,
    type_args: &[Type],
    call_receiver: Option<u32>,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_const_string_by_text(emitter, ctx, iface.as_str())?;
    if let Some(slot) = call_receiver {
        emitter.instruction(Instruction::LocalGet(slot));
        match emitter.local_type(slot)? {
            ValType::F64 => cast::emit_box(emitter, ctx, &Type::Number)?,
            ValType::I32 => cast::emit_box(emitter, ctx, &Type::Boolean)?,
            ValType::Ref(_) => {}
            other => {
                return Err(crate::codegen::internal_failure(format!(
                    "unexpected call receiver local type {other:?}"
                )));
            }
        }
    } else {
        let intr = ctx
            .symbols
            .intrinsic_type_indices()
            .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
        emitter.instruction(Instruction::RefNull(HeapType::Concrete(intr.object)));
    }
    emit_live_helper_call(emitter, ctx, "__value_call")?;
    if !type_args.is_empty() {
        crate::codegen::generic_binding::emit_rebind_member_token(emitter, ctx, type_args)?;
    }
    emit_live_invoke(emitter, ctx, args, call_span)
}

/// Constructs through the construct signature of the live value on the stack
/// (`__value_construct`).
fn emit_live_construct_signature(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    iface: &crate::MangledName,
    args: CallArguments<'_>,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_const_string_by_text(emitter, ctx, iface.as_str())?;
    emit_live_helper_call(emitter, ctx, "__value_construct")?;
    emit_live_invoke(emitter, ctx, args, call_span)
}

fn emit_live_helper_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    helper: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::Call(
        ctx.symbols
            .prelude_func_idx(helper)
            .ok_or_else(|| crate::codegen::internal_failure("live member helper collected"))?,
    ));
    Ok(())
}

/// Invokes the call token on the stack with `args`, packed into an array.
fn emit_live_invoke(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: CallArguments<'_>,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    if let CallArguments::Authored(elements) = args
        && elements
            .iter()
            .any(|element| matches!(element, crate::TypedArrayElement::Spread(_)))
    {
        emit_spread_array_literal(emitter, ctx, elements)?;
    } else {
        emitter.instruction(Instruction::GlobalGet(
            ctx.symbols
                .prelude_global_idx("array_vtable")
                .ok_or_else(|| crate::codegen::internal_failure("array vtable"))?,
        ));
        let len = args.len();
        args.try_for_each_expr(|arg| {
            emit_expr(emitter, ctx, arg)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(arg)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )
        })?;
        emitter.instruction(Instruction::ArrayNewFixed {
            array_type_index: intr.raw_array,
            array_size: crate::codegen::wasm_u32(len)?,
        });
        emitter.instruction(Instruction::I32Const(i32::try_from(len).map_err(|_| {
            crate::codegen::internal_failure("argument array too large")
        })?));
        emitter.instruction(Instruction::StructNew(intr.array));
    }
    // The arguments recorded their own positions; an error the call throws is
    // at the call.
    if let Some(span) = call_span {
        emitter.record_span(span);
    }
    emit_live_helper_call(emitter, ctx, "__value_invoke")
}

/// Intrinsic length properties have no host getter. Arrays store their logical
/// length; strings derive it from their packed code-unit backing.
fn inline_length_struct_idx(
    ctx: &CodegenCtx<'_>,
    iface: &crate::MangledName,
    prop: &str,
) -> Result<Option<u32>, crate::compiler_error::CompilerFailure> {
    let key = crate::mangle::extend(iface, prop);
    if !ctx.symbols.is_intrinsic_member(&key) {
        return Ok(None);
    }
    let index = if *iface == crate::mangle::prelude("String") && prop == "length" {
        ctx.symbols.string_type_idx()
    } else if *iface == crate::mangle::prelude("Array") && prop == "length" {
        ctx.symbols.array_type_idx()
    } else {
        return Err(crate::codegen::internal_failure(format!(
            "no inline lowering for intrinsic member `{}`",
            key.as_str()
        )));
    };
    index
        .map(Some)
        .ok_or_else(|| crate::codegen::internal_failure("length receiver intrinsic missing"))
}

/// Receiver (concrete `$string`/`$Array`) on stack → its element count as f64.
fn emit_inline_length(emitter: &mut FunctionEmitter<'_>, ctx: &CodegenCtx<'_>, struct_idx: u32) {
    let is_array = ctx.symbols.array_type_idx() == Some(struct_idx);
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(struct_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: struct_idx,
        field_index: if is_array { 2 } else { 1 },
    });
    if !is_array {
        emitter.instruction(Instruction::ArrayLen);
    }
    emitter.instruction(Instruction::F64ConvertI32U);
}

/// Emit the undefined completion of a short-circuited optional chain.
fn emit_undefined_for_chain_result(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_undefined(emitter, ctx)?;
    cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, result_ty)
}

fn emit_object_spread(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    sources: &[TypedObjectMember],
    shape: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let merge = ctx
        .symbols
        .prelude_member_idx("ObjectConstructor", "#spread")
        .ok_or_else(|| crate::codegen::internal_failure("spread helper collected"))?;
    let null_object = Instruction::RefNull(HeapType::Concrete(intrinsics.object));
    emitter.instruction(null_object.clone());
    for (index, source) in sources.iter().enumerate() {
        let final_shape = (index + 1 == sources.len()).then_some(shape);
        // A source `runtime_values` widened may no longer hold what its
        // narrowed type said; `emit_receiver` checks it against that type.
        emit_receiver(emitter, ctx, source.expr_id())?;
        let narrowed_ty = ctx
            .ta
            .source_type(source.expr_id())
            .map_err(crate::codegen::arena_failure)?;
        // `#spread` accepts any boxed `$Object` (or null): object shapes copy
        // their own enumerable properties, strings and arrays copy their
        // indices, and nullish or primitive values copy nothing while still
        // applying the final shape.
        cast::emit_box(emitter, ctx, narrowed_ty)?;
        emit_spread_shape_argument(emitter, ctx, final_shape, &null_object);
        if let Some(omitted) = ctx
            .ta
            .spread_omitted_fields
            .get(&source.expr_id())
            .filter(|omitted| !omitted.is_empty())
        {
            emit_spread_mask(emitter, ctx, omitted, shape)?;
        } else {
            emitter.instruction(null_object.clone());
        }
        emitter.instruction(Instruction::Call(merge));
        // The spread helper always constructs an object shape, even though its
        // public structural result now occupies a universal object slot.
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.object_shape,
        )));
    }
    Ok(())
}

/// The merge's shape argument: the result shape on the last merge, which
/// restores its optional markers, and null before it.
fn emit_spread_shape_argument(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    final_shape: Option<&Type>,
    null_object: &Instruction<'static>,
) {
    match final_shape {
        Some(shape) => emit_spread_shape(emitter, ctx, shape),
        None => emitter.instruction(null_object.clone()),
    }
}

/// Build the spread-omission mask for an object rest (`const { a, ...rest } = o`).
/// Spread copies every other own enumerable property of the runtime value,
/// matching JavaScript, rather than dropping fields whose value disagrees with a
/// static union view.
fn emit_spread_mask(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    omitted: &std::collections::BTreeSet<String>,
    shape: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let vtable = ctx
        .symbols
        .vtable_global_idx(shape)
        .ok_or_else(|| crate::codegen::internal_failure("spread shape vtable collected"))?;
    emitter.instruction(Instruction::GlobalGet(vtable));
    for name in omitted {
        let global = ctx
            .symbols
            .field_name_string_global_idx(name)
            .ok_or_else(|| crate::codegen::internal_failure("spread name collected"))?;
        emitter.instruction(Instruction::GlobalGet(global));
    }
    emitter.instruction(Instruction::ArrayNewFixed {
        array_type_index: intrinsics.field_names,
        array_size: crate::codegen::wasm_u32(omitted.len())?,
    });
    for name in omitted {
        let global = ctx
            .symbols
            .field_name_string_global_idx(name)
            .ok_or_else(|| crate::codegen::internal_failure("spread name collected"))?;
        emitter.instruction(Instruction::GlobalGet(global));
    }
    emitter.instruction(Instruction::ArrayNewFixed {
        array_type_index: intrinsics.object_fields,
        array_size: crate::codegen::wasm_u32(omitted.len())?,
    });
    emitter.instruction(Instruction::RefNull(HeapType::ANY));
    emitter.instruction(Instruction::StructNew(intrinsics.object_shape));
    Ok(())
}

/// The final merge restores optional markers and writable absent slots from
/// the inferred result shape, while retaining unnamed runtime fields.
fn emit_spread_shape(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, shape: &Type) {
    ctx.latch(emit_spread_shape_checked(emitter, ctx, shape));
}

fn emit_spread_shape_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    shape: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Type::Object { fields, .. } = shape else {
        return Err(crate::codegen::internal_failure("structural spread shape"));
    };
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let names: Vec<_> = fields
        .iter()
        .map(|(name, field)| crate::codegen::field_names::FieldName {
            name: name.clone(),
            optional: field.optional,
            is_accessor: false,
            is_method: false,
            privacy: crate::codegen::field_names::Privacy::Public,
        })
        .collect();
    let names_global = ctx
        .symbols
        .field_names_global_idx(&names)
        .ok_or_else(|| crate::codegen::internal_failure("spread shape names collected"))?;
    let vtable = ctx
        .symbols
        .vtable_global_idx(shape)
        .ok_or_else(|| crate::codegen::internal_failure("spread shape vtable collected"))?;
    emitter.instruction(Instruction::GlobalGet(vtable));
    emitter.instruction(Instruction::GlobalGet(names_global));
    emitter.instruction(Instruction::I32Const(
        crate::codegen::wasm_u32(fields.len())? as i32,
    ));
    emitter.instruction(Instruction::ArrayNewDefault(intrinsics.object_fields));
    emitter.instruction(Instruction::RefNull(HeapType::ANY));
    emitter.instruction(Instruction::StructNew(intrinsics.object_shape));

    Ok(())
}

/// Store a receiver whose object-shape carrier has been established by dispatch.
/// Structural object and interface slots use the universal object representation;
/// class slots already carry an object-shape subtype. The name-scan helpers require
/// a concrete, non-null shape and reuse this local across reads and writes.
pub(super) fn stash_receiver_as_object_shape(
    emitter: &mut FunctionEmitter<'_>,
    receiver_ty: &Type,
    object_shape: u32,
) -> Result<u32, crate::compiler_error::CompilerFailure> {
    coerce_field_receiver_to_object_shape(emitter, receiver_ty, object_shape);
    let rcv_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(object_shape),
    }))?;
    emitter.instruction(Instruction::LocalSet(rcv_local));
    Ok(rcv_local)
}

fn coerce_field_receiver_to_object_shape(
    emitter: &mut FunctionEmitter<'_>,
    receiver_ty: &Type,
    object_shape: u32,
) {
    if crate::codegen::may_hold_builtin_value(receiver_ty) {
        emitter.instruction(Instruction::RefAsNonNull);
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            object_shape,
        )));
    }
}

/// Emit one chain step's access on a receiver already on the stack.
/// Mirrors the non-chain `TypedExprKind::FieldAccess` / `IndexAccess`
/// codegen at lines 391-457 / 560+ above, with the leading
/// `emit_expr(receiver)` elided. After this returns, the part's
/// result is on the stack with `part.result_ty`'s Wasm shape.
fn emit_chain_access(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    part: &crate::TypedChainPart,
    receiver_ty: &Type,
    check_ty: &Type,
    receiver_name: &str,
    present_flag: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match part {
        crate::TypedChainPart::Constraint { result_ty, .. } => {
            cast::emit_coerce_to_slot(emitter, ctx, receiver_ty, result_ty)?;
        }
        crate::TypedChainPart::Field {
            name, result_ty, ..
        } => {
            if ctx.ta.has_string_index(receiver_ty) {
                let probe = stash_probed_record(emitter, ctx, check_ty, present_flag)?;
                let Some(symbol) = ctx.require(
                    ctx.symbols.field_name_string_global_idx(&name.name),
                    "property name collected",
                ) else {
                    return Ok(());
                };
                emitter.instruction(Instruction::GlobalGet(symbol));
                let key = KeyOperand::Global(symbol);
                let Some(symbol) = ctx.require(
                    ctx.symbols
                        .prelude_member_idx("ObjectConstructor", GET_FIELD),
                    "record read imported",
                ) else {
                    return Ok(());
                };
                emitter.instruction(Instruction::Call(symbol));
                emit_checked_record_read(emitter, ctx, check_ty, key, probe, receiver_name)?;
                cast::emit_coerce_to_slot(emitter, ctx, check_ty, result_ty)?;
                return Ok(());
            }
            let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
                crate::codegen::internal_failure("intrinsics declared by codegen entry")
            })?;
            // Class receiver: direct concrete slots bypass the name scan;
            // accessors, methods, `over_prototype` fields, and unimplemented
            // abstract properties dispatch via `emit_class_property_read`.
            if let Type::ClassRef { mangled, args, .. } = receiver_ty.lowered() {
                let Some(slot) = direct_class_field_slot(ctx, mangled, &name.name) else {
                    emit_class_property_read(
                        emitter,
                        ctx,
                        receiver_ty,
                        &name.name,
                        result_ty,
                        check_ty,
                    )?;
                    return Ok(());
                };
                let struct_idx = ctx.symbols.class_struct_type_idx(mangled).ok_or_else(|| {
                    crate::codegen::internal_failure("class struct type recorded in classes::emit")
                })?;
                let object = emitter.add_anonymous_local(ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(struct_idx),
                }))?;
                emitter.instruction(Instruction::LocalTee(object));
                emitter.instruction(Instruction::StructGet {
                    struct_type_index: struct_idx,
                    field_index: 2,
                });
                emitter.instruction(Instruction::I32Const(slot as i32));
                emitter.instruction(Instruction::ArrayGet(intrinsics.object_fields));
                emit_nominal_property_slot_cast_as(
                    emitter,
                    ctx,
                    object,
                    NominalClass { mangled, args },
                    &name.name,
                    result_ty,
                    check_ty,
                )?;
                return Ok(());
            }
            emit_receiver_property_read_as(
                emitter,
                ctx,
                receiver_ty,
                &name.name,
                result_ty,
                check_ty,
            )?;
        }
        crate::TypedChainPart::Index { idx, result_ty, .. } => {
            if receiver_ty.indexes_by_name() {
                let probe = stash_probed_record(emitter, ctx, check_ty, present_flag)?;
                emit_expr(emitter, ctx, *idx)?;
                crate::codegen::cast_check::emit_operation_cast_on_stack(
                    emitter,
                    ctx,
                    &ctx.ta
                        .try_expr(*idx)
                        .map_err(crate::codegen::arena_failure)?
                        .ty,
                    &Type::String,
                )?;
                let key = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::String)?)?;
                emitter.instruction(Instruction::LocalTee(key));
                let Some(symbol) = ctx.require(
                    ctx.symbols
                        .prelude_member_idx("ObjectConstructor", GET_FIELD),
                    "record read imported",
                ) else {
                    return Ok(());
                };
                emitter.instruction(Instruction::Call(symbol));
                emit_checked_record_read(
                    emitter,
                    ctx,
                    check_ty,
                    KeyOperand::Local(key),
                    probe,
                    receiver_name,
                )?;
                cast::emit_coerce_to_slot(emitter, ctx, check_ty, result_ty)?;
            } else if receiver_ty.lowered() == &Type::Uint8Array {
                emit_uint8_index_with_receiver_on_stack(
                    emitter,
                    ctx,
                    *idx,
                    check_ty.holds_undefined().then_some(result_ty),
                    receiver_name,
                )?;
                if let Some(flag) = present_flag {
                    set_present_flag_from_value(emitter, ctx, flag, result_ty)?;
                }
            } else if receiver_ty.is_string_shaped() {
                emit_string_index_with_receiver_on_stack(
                    emitter,
                    ctx,
                    *idx,
                    check_ty.holds_undefined().then_some(result_ty),
                    receiver_name,
                )?;
                if let Some(flag) = present_flag {
                    set_present_flag_from_value(emitter, ctx, flag, result_ty)?;
                }
            } else {
                let source_ty = match receiver_ty.lowered() {
                    Type::Array(element) => element.as_ref(),
                    Type::Tuple(elements) => match &ctx
                        .ta
                        .try_expr(*idx)
                        .map_err(crate::codegen::arena_failure)?
                        .kind
                    {
                        TypedExprKind::Number(index)
                            if index.is_finite() && index.fract() == 0.0 && *index >= 0.0 =>
                        {
                            elements.fixed_element(*index as usize).unwrap_or(check_ty)
                        }
                        _ => check_ty,
                    },
                    _ => check_ty,
                };
                // A step the typechecker gave room for `undefined` reads a
                // missing element as `undefined`; `check_ty` is its type
                // before any wide slot erased it.
                let missing_gives_undefined =
                    check_ty.holds_undefined() && !source_ty.holds_undefined();
                let source_ty = if missing_gives_undefined {
                    result_ty
                } else {
                    source_ty
                };
                emit_bounds_checked_index_with_receiver_on_stack(
                    emitter,
                    ctx,
                    *idx,
                    source_ty,
                    MissingElement {
                        gives_undefined: missing_gives_undefined
                            || source_ty.holds_undefined()
                            || is_optional_tuple_position(ctx, receiver_ty, *idx)?,
                        // The receiver of a `?.` step may still be typed nullable.
                        throws_on_absent_group: crate::typechecker::infer::narrowing::strip_nullish(
                            receiver_ty,
                        )
                        .is_regexp_match_array()
                            && !check_ty.holds_undefined(),
                        present_flag,
                    },
                    receiver_name,
                )?;
                if source_ty != result_ty {
                    crate::codegen::cast_check::emit_checked_cast_on_stack(
                        emitter, ctx, source_ty, result_ty,
                    )?;
                }
            }
        }
        crate::TypedChainPart::InterfaceProperty {
            iface,
            name,
            result_ty,
            ..
        } => {
            // A static property (`Number.EPSILON`) ignores the receiver the
            // chain already evaluated.
            if ctx.symbols.iface_dispatch(iface) == Some(crate::Dispatch::Static) {
                emitter.instruction(Instruction::Drop);
                return emit_static_property_global(emitter, ctx, iface, &name.name);
            }
            // same lookup the non-chain
            // `InterfacePropertyAccess` arm uses. The chain has the
            // receiver on stack already.
            //
            // The getter returns the property's declared type, which is
            // exactly this part's `result_ty` — `?.` adds `| null` once,
            // to the whole chain, never to a step's own result. So the
            // value already sits in the slot the next step expects.
            if crate::codegen::runtime_values::is_wrapper_interface_receiver(receiver_ty, iface)
                || crate::codegen::runtime_values::deletable_match_metadata(iface, &name.name)
            {
                cast::emit_box(emitter, ctx, receiver_ty)?;
                emit_live_property(emitter, ctx, iface, &name.name)?;
                return cast::emit_cast_to(emitter, ctx, result_ty);
            }
            if let Some(struct_idx) = inline_length_struct_idx(ctx, iface, &name.name)? {
                cast::emit_alias_reference_as_body(emitter, ctx, receiver_ty)?;
                emit_inline_length(emitter, ctx, struct_idx);
                return Ok(());
            }
            let key = crate::mangle::extend(iface, &name.name);
            let func_idx = ctx.symbols.func_idx(&key).ok_or_else(|| {
                crate::codegen::internal_failure(
                    "interface property getter recorded during the dependency-import pass",
                )
            })?;
            let receiver_ty = cast::emit_alias_reference_as_body(emitter, ctx, receiver_ty)?;
            emit_direct_receiver(emitter, ctx, &receiver_ty, iface)?;
            emitter.instruction(Instruction::Call(func_idx));
        }
        crate::TypedChainPart::Call {
            args,
            union_signature,
            span,
            ..
        } => {
            // receiver on stack is the closure value
            // (`(ref $closure_N)` after `emit_chain_parts`'s
            // strip-null cast). Helper extracts env + funcref and
            // call_refs, unboxing the erased return to the function's
            // declared `ret` — which is this part's `result_ty`, so the
            // value already sits in the slot the next step expects.
            if let Some(signature) = union_signature
                && crate::codegen::closure_coercions::is_union_call_cast(receiver_ty, signature)
            {
                crate::codegen::closure_coercions::emit_union_call_cast(emitter, ctx, signature)?;
            }
            emit_indirect_closure_call_with_receiver_on_stack(
                emitter,
                ctx,
                union_signature.as_ref().unwrap_or(receiver_ty),
                args,
                &[],
                part.result_ty(),
                Some(*span),
            )?;
        }
        crate::TypedChainPart::MethodCall {
            iface,
            member,
            args,
            type_args,
            result_ty,
            span,
            ..
        } => {
            if member.is_call_signature() {
                let call_receiver = emitter.call_receiver.take();
                let args = ctx
                    .ta
                    .authored_call_arguments(*span)
                    .map_or(CallArguments::Typed(args), CallArguments::Authored);
                return emit_call_signature_on_stack(
                    emitter,
                    ctx,
                    CallSignatureSite {
                        receiver_ty,
                        iface,
                        args,
                        type_args,
                        call_receiver,
                        result_ty,
                        span: Some(*span),
                    },
                );
            }
            // dispatch through the same three paths the
            // non-chain `emit_method_call` uses (Direct/Static wrapper,
            // built-in vtable slot, shape-based fallback) — the helper
            // assumes the receiver is on the stack. `result_ty` is the
            // method's substituted return type, not the chain's
            // short-circuit union (`infer_optional_chain` adds `| null`
            // once, to the whole chain), so it is `call_ret_ty` verbatim:
            // a nullable `T | null` from `at` is the wrapper's real
            // return and must reach the next step still nullable.
            let receiver_ty = cast::emit_alias_reference_as_body(emitter, ctx, receiver_ty)?;
            emit_method_call_with_receiver_on_stack(
                emitter,
                ctx,
                &receiver_ty,
                iface,
                member.key(),
                args,
                None,
                type_args,
                (!type_args.is_empty()).then_some(result_ty),
                result_ty,
                check_ty,
                Some(*span),
            )?;
        }
        crate::TypedChainPart::NonNull { result_ty, .. } => {
            crate::codegen::cast_check::emit_non_null_assert_on_stack(
                emitter,
                ctx,
                receiver_ty,
                result_ty,
            )?;
        }
    };
    Ok(())
}

/// Emit the load for one captured-binding value at the closure-creation
/// site. The captured slot in the *outer* scope already has the right
/// representation for the env field — boxed captures store
/// `(ref $box_T)`, unboxed (`const`) captures store `T` — so we just
/// `local.get` the slot.
///
/// Transitive captures (the outer scope is itself a closure body)
/// work uniformly: the outer closure's prologue copied its captures
/// into ordinary Wasm locals, so the lookup here resolves to a
/// FunctionLocal slot with the right type either way.
fn emit_captured_load(
    emitter: &mut FunctionEmitter,
    _ctx: &CodegenCtx,
    c: &crate::CapturedVar,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let slot = emitter.local_slot(&c.name.name).ok_or_else(|| {
        crate::codegen::internal_failure("captured binding is missing from the outer scope")
    })?;
    emitter.instruction(Instruction::LocalGet(slot));
    Ok(())
}

fn emit_binary(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
    lhs: ExprId,
    rhs: ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let admits_never_operand = matches!(
        op,
        BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::Pow
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::Le
            | BinOp::Ge
    );
    if admits_never_operand && try_emit_unreachable_for_never_operand(emitter, ctx, &[lhs, rhs])? {
        return Ok(());
    }
    let _: () = match op {
        BinOp::BitAnd
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::Shl
        | BinOp::Shr
        | BinOp::UnsignedShr => {
            if has_numeric_operands(ctx, &[lhs, rhs], result_ty)? {
                emit_number_bitwise(emitter, ctx, op, lhs, rhs)?;
            } else {
                let name = op.bitwise_name().ok_or_else(|| {
                    crate::codegen::internal_failure("missing bitwise host operation")
                })?;
                emit_value_operator_host(emitter, ctx, name, &[lhs, rhs], result_ty)?;
            }
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow => {
            emit_arithmetic(emitter, ctx, op, lhs, rhs, result_ty)?;
        }
        BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
            let comparison = Comparison::of(&operand_type(ctx, lhs)?, &operand_type(ctx, rhs)?);
            match comparison {
                Comparison::Numbers => {
                    emit_primitive_operand(emitter, ctx, lhs)?;
                    emit_primitive_operand(emitter, ctx, rhs)?;
                    emitter.instruction(match op {
                        BinOp::Lt => Instruction::F64Lt,
                        BinOp::Gt => Instruction::F64Gt,
                        BinOp::Le => Instruction::F64Le,
                        BinOp::Ge => Instruction::F64Ge,
                        _ => {
                            return Err(crate::codegen::internal_failure(
                                "invalid compiler emission dispatch",
                            ));
                        }
                    });
                }
                Comparison::Strings => {
                    emit_primitive_operand(emitter, ctx, lhs)?;
                    emit_primitive_operand(emitter, ctx, rhs)?;
                    let idx = ctx.symbols.prelude_func_idx("string_cmp").ok_or_else(|| {
                        crate::codegen::internal_failure("string_cmp imported from prelude")
                    })?;
                    emitter.instruction(Instruction::Call(idx));
                    emit_difference_against_zero(emitter, op)?;
                }
                Comparison::BigInts => {
                    emit_bigint_cmp_call(emitter, ctx, lhs, rhs)?;
                    emit_difference_against_zero(emitter, op)?;
                }
                Comparison::Values => {
                    let name = relational_name(op).ok_or_else(|| {
                        crate::codegen::internal_failure("invalid compiler emission dispatch")
                    })?;
                    emit_value_operator_call(emitter, ctx, name, &[lhs, rhs])?;
                }
            }
        }
        BinOp::Eq | BinOp::NotEq => emit_equality(emitter, ctx, op, lhs, rhs)?,
        BinOp::And | BinOp::Or => emit_logical(emitter, ctx, op, lhs, rhs, result_ty)?,
        BinOp::In => emit_in_operator(emitter, ctx, lhs, rhs)?,
        // infer lifts `Binary { op: NullishCoalesce,.. }`
        // into the dedicated `TypedExprKind::NullishCoalesce` node, so
        // this arm is unreachable in well-typed input.
        BinOp::NullishCoalesce => {
            return Err(crate::codegen::internal_failure(
                "BinOp::NullishCoalesce should be lifted into TypedExprKind::NullishCoalesce by infer",
            ));
        }
    };
    Ok(())
}

fn emit_arithmetic(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
    lhs: ExprId,
    rhs: ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let arithmetic = Arithmetic::of(
        result_ty,
        &operand_type(ctx, lhs)?,
        &operand_type(ctx, rhs)?,
    )
    .ok_or_else(|| {
        crate::codegen::internal_failure(format!("typechecker rejects {op:?} for {result_ty:?}"))
    })?;
    let name = arithmetic_name(op)
        .ok_or_else(|| crate::codegen::internal_failure("invalid compiler emission dispatch"))?;
    match arithmetic {
        Arithmetic::Numbers => {
            emit_primitive_operand(emitter, ctx, lhs)?;
            emit_primitive_operand(emitter, ctx, rhs)?;
            emit_number_arithmetic(emitter, ctx, op)
        }
        Arithmetic::Strings => {
            emit_primitive_operand(emitter, ctx, lhs)?;
            emit_primitive_operand(emitter, ctx, rhs)?;
            let idx = ctx
                .symbols
                .prelude_func_idx("string_concat")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("string_concat imported from prelude")
                })?;
            emitter.instruction(Instruction::Call(idx));
            Ok(())
        }
        Arithmetic::BigInts => {
            let host_name = if op == BinOp::Rem { "mod" } else { name };
            emit_bigint_binop_inline(emitter, ctx, lhs, rhs, host_name)
        }
        Arithmetic::Values => emit_value_operator_host(emitter, ctx, name, &[lhs, rhs], result_ty),
    }
}

/// `op` on the two `f64`s on the stack.
fn emit_number_arithmetic(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let instruction = match op {
        BinOp::Add => Instruction::F64Add,
        BinOp::Sub => Instruction::F64Sub,
        BinOp::Mul => Instruction::F64Mul,
        BinOp::Div => Instruction::F64Div,
        BinOp::Rem => {
            Instruction::Call(ctx.symbols.number_remainder_function.ok_or_else(|| {
                crate::codegen::internal_failure("numeric remainder helper registered")
            })?)
        }
        BinOp::Pow => Instruction::Call(
            ctx.symbols
                .func_idx(&crate::runtime::prelude::math::math_key("pow"))
                .ok_or_else(|| crate::codegen::internal_failure("Math#pow host import recorded"))?,
        ),
        _ => {
            return Err(crate::codegen::internal_failure(
                "invalid compiler emission dispatch",
            ));
        }
    };
    emitter.instruction(instruction);
    Ok(())
}

// Substantial recursive arms live outside the dispatcher so their temporaries
// do not enlarge every arithmetic expression's stack frame.
fn emit_equality(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
    lhs: ExprId,
    rhs: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Plan 75.8: when either operand is the `null` literal,
    // emit the non-null side followed by `ref.is_null`
    // (negated for `NotEq`). This covers `x === null` /
    // `x !== null` against any nullable value, the primary
    // null-narrowing predicate. Both-null collapses to a
    // constant.
    let lhs_is_null_lit = matches!(
        ctx.ta
            .try_expr(lhs)
            .map_err(crate::codegen::arena_failure)?
            .kind,
        TypedExprKind::Null
    );
    let rhs_is_null_lit = matches!(
        ctx.ta
            .try_expr(rhs)
            .map_err(crate::codegen::arena_failure)?
            .kind,
        TypedExprKind::Null
    );
    if lhs_is_null_lit && rhs_is_null_lit {
        let v: i32 = if matches!(op, BinOp::Eq) { 1 } else { 0 };
        emitter.instruction(Instruction::I32Const(v));
        return Ok(());
    }
    if lhs_is_null_lit || rhs_is_null_lit {
        let non_null_side = if lhs_is_null_lit { rhs } else { lhs };
        let non_null_ty = ctx
            .ta
            .try_expr(non_null_side)
            .map_err(crate::codegen::arena_failure)?
            .ty
            .clone();
        let non_null_val = ctx.symbols.value_type(&non_null_ty)?;
        // Plan 75.10 PR 2: when the non-null side has a
        // primitive Wasm type (f64 / i32 — e.g., a
        // narrowed-to-`Number` after assignment), `ref.is_null`
        // would be a validation error. The answer is
        // statically known — a primitive can never be null —
        // so emit the operand for side effects, drop, then
        // push the constant result.
        if matches!(non_null_val, ValType::F64 | ValType::I32) {
            emit_expr(emitter, ctx, non_null_side)?;
            emitter.instruction(Instruction::Drop);
            let v: i32 = if matches!(op, BinOp::NotEq) { 1 } else { 0 };
            emitter.instruction(Instruction::I32Const(v));
            return Ok(());
        }
        emit_expr(emitter, ctx, non_null_side)?;
        emitter.instruction(Instruction::RefIsNull);
        if matches!(op, BinOp::NotEq) {
            emitter.instruction(Instruction::I32Eqz);
        }
        return Ok(());
    }
    let lhs_ty = ctx
        .ta
        .try_expr(lhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    let rhs_ty = ctx
        .ta
        .try_expr(rhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    let operand_val = ctx.symbols.value_type(lhs_ty.primitive_behavior())?;
    // The typed dispatch below needs both operands in one Wasm shape. One that
    // admits null is a `(ref null $Object)` beside the other's f64 or
    // `(ref $string)`, and comparable operands need not share a representation
    // at all (`t === 1` with `t: T`, `n === e` with `e: {}`). Those pairs box both
    // sides to `(ref [null] $Object)` and dispatch through `vtable.equals`.
    if may_hold_null(&lhs_ty)
        || may_hold_null(&rhs_ty)
        || operand_val != ctx.symbols.value_type(rhs_ty.primitive_behavior())?
    {
        emit_boxed_eq(emitter, ctx, lhs, rhs, op)?;
        return Ok(());
    }
    // bigint equality short-circuits to a direct
    // `submilli:bigint.cmp == 0` call — a faster path than the
    // generic `ValType::Ref(_)` arm's vtable `equals` dispatch.
    if lhs_ty.is_bigint() {
        emit_bigint_cmp_eq_inline(emitter, ctx, lhs, rhs, op)?;
        return Ok(());
    }
    let string_idx = ctx.symbols.string_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("string type registered with intrinsics")
    })?;
    // Operands that share a Wasm `value_type` dispatch off it. The language
    // `Type` might be a literal-refined primitive or a literal-only union; at
    // the Wasm level those collapse to the same compare path as their base
    // primitive (equality is value-level; the literal refinement is a
    // typecheck-time restriction, not a runtime distinction).
    match operand_val {
        ValType::F64 => {
            emit_primitive_operand(emitter, ctx, lhs)?;
            emit_primitive_operand(emitter, ctx, rhs)?;
            emitter.instruction(if matches!(op, BinOp::Eq) {
                Instruction::F64Eq
            } else {
                Instruction::F64Ne
            });
        }
        ValType::I32 => {
            emit_expr(emitter, ctx, lhs)?;
            emit_expr(emitter, ctx, rhs)?;
            emitter.instruction(if matches!(op, BinOp::Eq) {
                Instruction::I32Eq
            } else {
                Instruction::I32Ne
            });
        }
        ValType::Ref(RefType {
            heap_type: HeapType::Concrete(idx),
            ..
        }) if idx == string_idx => {
            emit_expr(emitter, ctx, lhs)?;
            emit_expr(emitter, ctx, rhs)?;
            let func = ctx.symbols.prelude_func_idx("string_eq").ok_or_else(|| {
                crate::codegen::internal_failure("string_eq imported from prelude")
            })?;
            emitter.instruction(Instruction::Call(func));
            if matches!(op, BinOp::NotEq) {
                emitter.instruction(Instruction::I32Eqz);
            }
        }
        ValType::Ref(_) => {
            // Object / array / closure / generic-erased (all
            // subtypes of `$Object`): load lhs.vtable.equals
            // and call it. Each subtype's body runs the
            // structural compare for its own shape; nested
            // objects / arrays recurse through their own
            // vtable.equals slots.
            //
            // Enum values fall here too — they share the
            // `$BoxedNumber` / `$string` shapes whose
            // vtable `equals` slot is wired by the prelude.
            emit_expr(emitter, ctx, lhs)?;
            cast::emit_box(emitter, ctx, &lhs_ty)?;
            emit_expr(emitter, ctx, rhs)?;
            cast::emit_box(emitter, ctx, &rhs_ty)?;
            emit_vtable_equality(emitter, ctx, op);
        }
        other => {
            return Err(crate::codegen::internal_failure(format!(
                "typechecker rejects equality on Wasm value-type `{other:?}`"
            )));
        }
    }
    Ok(())
}

fn emit_logical(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
    lhs: ExprId,
    rhs: ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // JS value-returning short-circuit, mirroring the `??` lowering:
    // stash the LHS in an anonymous local, truthiness-test the teed
    // copy, then either evaluate the RHS or replay the kept LHS —
    // each branch coerced into the result union's slot. `&&` keeps
    // the LHS when falsy, `||` when truthy.
    let result_val = ctx.symbols.value_type(result_ty)?;
    let lhs_ty = ctx
        .ta
        .try_expr(lhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    let lhs_val = ctx.symbols.value_type(&lhs_ty)?;
    let lhs_is_ref = matches!(lhs_val, ValType::Ref(_));
    let tmp = emitter.add_anonymous_local(lhs_val)?;
    emit_expr(emitter, ctx, lhs)?;
    emitter.instruction(Instruction::LocalTee(tmp));
    crate::codegen::function_emitter::cast::emit_condition_to_i32(emitter, ctx, &lhs_ty)?;
    let emit_rhs_branch =
        |emitter: &mut FunctionEmitter| -> Result<(), crate::compiler_error::CompilerFailure> {
            let rhs_ty = ctx
                .ta
                .try_expr(rhs)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            emit_expr(emitter, ctx, rhs)?;
            crate::codegen::function_emitter::cast::emit_coerce_to_slot(
                emitter, ctx, &rhs_ty, result_ty,
            )?;
            Ok(())
        };
    // An LHS narrowed to always-truthy (`&&`) or always-falsy (`||`)
    // is never the result, and the result slot has no room for it:
    // `c && n()` under `c === true` is a bare f64.
    let kept_lhs_ty = match op {
        BinOp::And => falsy_part(&lhs_ty),
        _ => truthy_part(&lhs_ty),
    };
    let lhs_is_never_kept = matches!(kept_lhs_ty.lowered(), Type::Never);
    let emit_kept_lhs_branch = |emitter: &mut FunctionEmitter| {
        if lhs_is_never_kept {
            emitter.instruction(Instruction::Unreachable);
            return Ok(());
        }
        emitter.instruction(Instruction::LocalGet(tmp));
        if lhs_is_ref {
            // Ref-repr LHS: cast into the result slot's form —
            // `ref.as_non_null` lift, downcast, or unbox as needed
            // (same contract as the `??` kept branch).
            crate::codegen::function_emitter::cast::emit_cast_to(emitter, ctx, result_ty)?;
        } else {
            crate::codegen::function_emitter::cast::emit_coerce_to_slot(
                emitter, ctx, &lhs_ty, result_ty,
            )?;
        }
        Ok::<(), crate::compiler_error::CompilerFailure>(())
    };
    emitter.emit_if(BlockType::Result(result_val));
    match op {
        BinOp::And => emit_rhs_branch(emitter)?,
        _ => emit_kept_lhs_branch(emitter)?,
    }
    emitter.emit_else();
    match op {
        BinOp::And => emit_kept_lhs_branch(emitter)?,
        _ => emit_rhs_branch(emitter)?,
    }
    emitter.emit_end();
    Ok(())
}

/// Evaluates `operands` in order and ends in `unreachable` when any of them is
/// `never`, returning whether it did. The typechecker accepts arithmetic on a
/// `never` operand because no value of it exists, but that operand's slot is a
/// reference no numeric instruction takes, so the operator itself isn't emitted.
fn try_emit_unreachable_for_never_operand(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    operands: &[ExprId],
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let mut has_never_operand = false;
    for &operand in operands {
        let ty = &ctx
            .ta
            .try_expr(operand)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        has_never_operand |= matches!(ty.lowered(), Type::Never);
    }
    if !has_never_operand {
        return Ok(false);
    }
    for &operand in operands {
        emit_expr(emitter, ctx, operand)?;
        emitter.instruction(Instruction::Drop);
    }
    emitter.instruction(Instruction::Unreachable);
    Ok(true)
}

fn emit_primitive_operand(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    expr: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, expr)?;
    let ty = &ctx
        .ta
        .try_expr(expr)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    let ty = &super::cast::emit_alias_reference_as_body(emitter, ctx, ty)?;
    let _: () = if matches!(ty.primitive_behavior(), Type::Number)
        && ctx.symbols.value_type(ty)? != ValType::F64
    {
        super::cast::emit_cast_to(emitter, ctx, &Type::Number)?;
    };
    Ok(())
}

/// An operand's type as its operator reads it: a value kept as a bare alias
/// reference reads as its alias body, which [`emit_primitive_operand`]
/// converts it to.
fn operand_type(
    ctx: &CodegenCtx,
    expr: ExprId,
) -> Result<Type, crate::compiler_error::CompilerFailure> {
    let ty = &ctx
        .ta
        .try_expr(expr)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    Ok(super::cast::alias_reference_body(ctx, ty)?.unwrap_or_else(|| ty.clone()))
}

/// `"field" in obj` codegen. Walks the receiver's
/// `$ObjectShape.field_names` array twice — once with `ref.eq` (the
/// same-module fast path, sharing the per-name string global) and
/// once with the prelude `$string_eq` (the cross-module slow path).
/// Returns an i32 boolean (0/1) on the stack.
///
/// Presence uses the same slot scan as reads, without invoking accessors.
fn emit_in_operator(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: ExprId,
    rhs: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, lhs)?;
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(lhs)
            .map_err(crate::codegen::arena_failure)?
            .ty,
        &Type::String,
    )?;
    let key = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::String)?)?;
    emitter.instruction(Instruction::LocalSet(key));
    emit_expr(emitter, ctx, rhs)?;
    cast::emit_box(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(rhs)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    emitter.instruction(Instruction::LocalGet(key));
    let Some(symbol) = ctx.require(
        ctx.symbols
            .prelude_member_idx("ObjectConstructor", "#hasField"),
        "presence helper imported",
    ) else {
        return Ok(());
    };
    emitter.instruction(Instruction::Call(symbol));
    Ok(())
}

/// After the parent constructor has returned to a `super(...)` in a loop, throw
/// if an earlier pass already ran it. JavaScript throws here too: the second
/// call runs the parent constructor, and then finds `this` bound.
fn emit_super_called_once_check(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let called = emitter.super_called_local()?;
    emitter.instruction(Instruction::LocalGet(called));
    emitter.emit_if(BlockType::Empty);
    crate::codegen::throw::emit_builtin_error_throw(
        emitter,
        ctx,
        "ReferenceError",
        crate::codegen::throw::SUPER_CALLED_AGAIN_MESSAGE,
    );
    emitter.emit_end();
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::LocalSet(called));
    Ok(())
}

/// Emit the constructor field-setup sequence for `mangled`: each own-field
/// initializer (and, later, parameter-property copy) as `this.field = value`
/// into the object-fields payload, in recorded order. Runs after `super(...)`
/// (or at the top of a base class's init fn), so `this`/parent fields are live.
pub(crate) fn emit_class_field_setup(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_class_field_setup_phase(emitter, ctx, mangled, FieldSetupPhase::All)
}

#[derive(Clone, Copy)]
pub(crate) enum FieldSetupPhase {
    All,
    Initializers,
    ParameterProperties,
}

pub(crate) fn emit_class_field_setup_phase(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    phase: FieldSetupPhase,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    use crate::codegen::symbol_table::FieldSetup;
    let setup: Vec<FieldSetup> = match ctx.symbols.class_field_setup(mangled) {
        Some(s) if !s.is_empty() => s.to_vec(),
        _ => return Ok(()),
    };
    let struct_idx = ctx.symbols.class_struct_type_idx(mangled).ok_or_else(|| {
        crate::codegen::internal_failure("class struct type recorded in classes::emit")
    })?;
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let this = emitter.this_local().ok_or_else(|| {
        crate::codegen::internal_failure("field setup runs inside a constructor init fn")
    })?;
    for step in &setup {
        let parameter_property = matches!(step, FieldSetup::ParamCopy { .. });
        if matches!(phase, FieldSetupPhase::Initializers) && parameter_property
            || matches!(phase, FieldSetupPhase::ParameterProperties) && !parameter_property
        {
            continue;
        }
        let field = match step {
            FieldSetup::Init { field, .. }
            | FieldSetup::ParamCopy { field, .. }
            | FieldSetup::Reset { field } => field,
        };
        let slot = ctx
            .symbols
            .class_field_slot(mangled, field)
            .ok_or_else(|| {
                crate::codegen::internal_failure("class field slot recorded in classes::emit")
            })?;
        match step {
            FieldSetup::Init { value, .. } => {
                let value_ty = ctx
                    .ta
                    .try_expr(*value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty
                    .clone();
                emit_expr(emitter, ctx, *value)?;
                crate::codegen::function_emitter::cast::emit_box(emitter, ctx, &value_ty)?;
            }
            FieldSetup::ParamCopy { param, .. } => {
                let local = emitter.require_local_slot(&param.name.name)?;
                if param.boxed {
                    let box_type = ctx.symbols.box_type_idx(&param.ty)?.ok_or_else(|| {
                        crate::codegen::internal_failure(
                            "constructor parameter cell is not registered",
                        )
                    })?;
                    super::binding_cells::read(emitter, ctx, local, box_type)?;
                    cast::emit_unerase(emitter, ctx, &param.ty)?;
                } else {
                    emitter.instruction(Instruction::LocalGet(local));
                }
                cast::emit_box(emitter, ctx, &param.ty)?;
            }
            FieldSetup::Reset { .. } => {
                emit_undefined(emitter, ctx)?;
            }
        }
        let stored = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
        emitter.instruction(Instruction::LocalSet(stored));
        emitter.instruction(Instruction::LocalGet(this));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: struct_idx,
            field_index: 2,
        });
        emitter.instruction(Instruction::I32Const(slot as i32));
        emitter.instruction(Instruction::LocalGet(stored));
        emitter.instruction(Instruction::ArraySet(intrinsics.object_fields));
        let index = emitter.add_anonymous_local(ValType::I32)?;
        emitter.instruction(Instruction::I32Const(slot as i32));
        emitter.instruction(Instruction::LocalSet(index));
        crate::codegen::field_names::emit_mark_present(emitter, ctx, this, index)?;
    }
    Ok(())
}

/// Push the payload slot at `index_local` from an `$ObjectShape`-typed
/// receiver. Slot 2 of the shape header is the fields array; the caller owns
/// proving the index is in range.
pub(crate) fn emit_field_slot_get(
    emitter: &mut FunctionEmitter,
    intrinsics: crate::codegen::intrinsics::IntrinsicTypeIndices,
    object_local: u32,
    index_local: u32,
) {
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object_shape,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::ArrayGet(intrinsics.object_fields));
}

pub(crate) fn emit_object_field_read_by_name(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
) {
    ctx.latch(emit_object_field_read_by_name_checked(
        emitter,
        ctx,
        object_local,
        name_global,
        AbsentRead::Undefined,
    ));
}

/// What a property read gives when the object has no such property.
#[derive(Clone, Copy)]
enum AbsentRead {
    Undefined,
    /// `undefined`, or `MissingValueError` where a spread's type promises the
    /// property ([`GET_REQUIRED_FIELD`]).
    Required,
}

/// A class instance never holds a promised property, and a type with
/// `undefined` in it takes the missing value.
fn absent_read(nominal_class: Option<NominalClass<'_>>, check_ty: &Type) -> AbsentRead {
    if nominal_class.is_some() || check_ty.holds_undefined() {
        AbsentRead::Undefined
    } else {
        AbsentRead::Required
    }
}

/// Push what reading the absent property `name_global` of `object_local` gives.
fn emit_absent_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
    absent: AbsentRead,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match absent {
        AbsentRead::Undefined => emit_undefined(emitter, ctx),
        AbsentRead::Required => {
            let getter = ctx
                .symbols
                .prelude_member_idx("ObjectConstructor", GET_REQUIRED_FIELD)
                .ok_or_else(|| crate::codegen::internal_failure("required getter collected"))?;
            emitter.instruction(Instruction::LocalGet(object_local));
            emitter.instruction(Instruction::GlobalGet(name_global));
            emitter.instruction(Instruction::Call(getter));
            Ok(())
        }
    }
}

fn emit_object_field_read_by_name_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
    absent: AbsentRead,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let Some(index_local) = ctx.latch(emitter.add_anonymous_local(ValType::I32)) else {
        return Ok(());
    };
    emit_object_field_index_by_name(emitter, ctx, object_local, name_global);
    emitter.instruction(Instruction::LocalSet(index_local));
    emitter.emit_block(BlockType::Result(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    })));
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32LtS);
    emitter.emit_if(BlockType::Empty);
    emit_absent_value(emitter, ctx, object_local, name_global, absent)?;
    emitter.instruction(Instruction::Br(1));
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object_shape,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::ArrayGet(intrinsics.object_fields));
    emitter.emit_end();

    Ok(())
}

pub(crate) fn emit_object_field_write_by_name(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let value_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    }))?;
    let index_local = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::LocalSet(value_local));
    emit_field_lookup(
        emitter,
        ctx,
        object_local,
        name_global,
        crate::codegen::field_lookup::LOOKUP_WRITABLE_DATA,
    );
    emitter.instruction(Instruction::LocalTee(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object_shape,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::ArraySet(intrinsics.object_fields));
    crate::codegen::field_names::emit_mark_present(emitter, ctx, object_local, index_local)?;
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::GlobalGet(name_global));
    emitter.instruction(Instruction::LocalGet(value_local));
    let insert = ctx
        .symbols
        .prelude_member_idx("ObjectConstructor", "#insertField")
        .ok_or_else(|| {
            crate::codegen::internal_failure("field insertion helper is not imported")
        })?;
    emitter.instruction(Instruction::Call(insert));
    emitter.emit_end();
    Ok(())
}

/// Whether a shaped property read may emit its accessor branch, which scans for
/// `getter_name` and so needs its `$string` global. Always true today —
/// `analysis::note_shaped_property_access` interns the name for every access it
/// classifies as shaped, which is exactly the set reaching here. It stays as a
/// fail-soft guard against an unclassified receiver, which would otherwise panic
/// on the missing lookup.
pub(crate) fn accessor_branch_emittable(ctx: &CodegenCtx, getter_name: &str) -> bool {
    ctx.symbols
        .field_name_string_global_idx(getter_name)
        .is_some()
}

/// Pushes i32 1 if `object_local` is backed by the accessor `accessor_name`, 0
/// otherwise: the name scan finds a slot, the receiver's vtable is a
/// `$ClassVTable` (only a class declares accessors), and that slot holds a
/// closure of the accessor's shape. Callers must have checked the name has a
/// string global.
///
/// All three, because `get <prop>` is an ordinary string and a value can carry a
/// *data* field spelled exactly that — `JSON.parse('{"get x": 5}') as Foo` is
/// enough, and an object literal can even store a matching closure under it —
/// while the branch this gates goes straight on to `ref.cast` the slot to the
/// accessor's closure type. Anything else falls through to the data / absent
/// arms.
///
/// Returns the local holding the accessor slot's index, valid on the branch
/// where this pushed 1 — so the dispatch that follows can read the slot directly
/// instead of scanning the same name a second time.
pub(crate) fn emit_is_accessor_backed(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    accessor_name: &str,
    kind: crate::AccessorKind,
) -> Result<u32, crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let accessor_global = ctx
        .symbols
        .field_name_string_global_idx(accessor_name)
        .ok_or_else(|| {
            crate::codegen::internal_failure("caller checked the accessor name has a string global")
        })?;
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(crate::codegen::classes::accessor_closure_sig(kind))
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "accessor closure struct collected by analysis::note_shaped_property_access",
            )
        })?;
    let index_local = emitter.add_anonymous_local(ValType::I32)?;
    emit_field_lookup(
        emitter,
        ctx,
        object_local,
        accessor_global,
        crate::codegen::field_lookup::LOOKUP_ACCESSOR,
    );
    emitter.instruction(Instruction::LocalTee(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object,
        field_index: 0,
    });
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.class_vtable,
    )));
    emitter.instruction(Instruction::I32And);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object_shape,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::ArrayGet(intrinsics.field_names));
    crate::codegen::field_names::emit_name_is_accessor(emitter, ctx)?;
    emit_field_slot_get(emitter, intrinsics, object_local, index_local);
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        closure_struct_idx,
    )));
    emitter.instruction(Instruction::I32And);
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(index_local)
}

/// Read a property from the live carrier. Constructor closures expose their
/// static members; callable shapes read their stored properties.
fn emit_receiver_property_read_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver_ty: &Type,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let allows_builtin = crate::codegen::may_hold_builtin_value(receiver_ty);
    if allows_builtin {
        let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(receiver_ty)?)?;
        emitter.instruction(Instruction::LocalTee(receiver));
        emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
            intrinsics.object_shape,
        )));
        emitter.instruction(Instruction::I32Eqz);
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(field_ty)?));
        emitter.instruction(Instruction::LocalGet(receiver));
        emit_dynamic_property_read(emitter, ctx, prop_name, field_ty, property_getter(check_ty))?;
        emitter.emit_else();
        emitter.instruction(Instruction::LocalGet(receiver));
    }
    let allows_closure =
        interface_property_may_be_absent_on_closure(ctx.ta, receiver_ty, prop_name);
    if allows_closure {
        let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(receiver_ty)?)?;
        emitter.instruction(Instruction::LocalTee(receiver));
        emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
            intrinsics.closure,
        )));
        if prop_name == "length" {
            emit_hybrid_has_no_length(emitter, ctx, receiver)?;
            emitter.instruction(Instruction::I32Or);
        }
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(field_ty)?));
        if prop_name == "length" {
            let getter = ctx
                .symbols
                .func_idx(&crate::mangle::extend(
                    &crate::mangle::prelude("Function"),
                    "length",
                ))
                .ok_or_else(|| {
                    crate::codegen::internal_failure("function length getter collected")
                })?;
            emitter.instruction(Instruction::LocalGet(receiver));
            emitter.instruction(Instruction::Call(getter));
            cast::emit_coerce_to_slot(emitter, ctx, &Type::Number, field_ty)?;
        } else {
            emit_undefined(emitter, ctx)?;
            cast::emit_cast_to(emitter, ctx, field_ty)?;
        }
        emitter.emit_else();
        emitter.instruction(Instruction::LocalGet(receiver));
    }
    let receiver = stash_receiver_as_object_shape(emitter, receiver_ty, intrinsics.object_shape)?;
    emit_object_property_read_as(
        emitter,
        ctx,
        receiver,
        prop_name,
        field_ty,
        check_ty,
        nominal_class(receiver_ty),
    )?;
    if allows_closure {
        emitter.emit_end();
    }
    if allows_builtin {
        emitter.emit_end();
    }
    Ok(())
}

/// Callable shapes copy ordinary properties in Object.assign. Without an own
/// length slot, they retain the arity of the function stored in their header.
fn emit_hybrid_has_no_length(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    emitter.instruction(Instruction::LocalGet(receiver));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.callable_shape,
    )));
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(receiver));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intrinsics.object_shape,
    )));
    let shape = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object_shape),
    }))?;
    emitter.instruction(Instruction::LocalSet(shape));
    let name = ctx
        .symbols
        .field_name_string_global_idx("length")
        .ok_or_else(|| crate::codegen::internal_failure("length property name collected"))?;
    emit_object_field_index_by_name(emitter, ctx, shape, name);
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32LtS);
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

/// The helper that reads a property of type `ty`.
fn property_getter(ty: &Type) -> &'static str {
    match absent_read(None, ty) {
        AbsentRead::Undefined => GET_FIELD,
        AbsentRead::Required => GET_REQUIRED_FIELD,
    }
}

/// Read the live receiver with `getter`, without requiring the shape its static type names.
/// The host keeps accessor and class-field guards and rejects nullish values.
fn emit_dynamic_property_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    name: &str,
    result_ty: &Type,
    getter: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let name = ctx
        .symbols
        .field_name_string_global_idx(name)
        .ok_or_else(|| crate::codegen::internal_failure("property name collected"))?;
    let getter = ctx
        .symbols
        .prelude_member_idx("ObjectConstructor", getter)
        .ok_or_else(|| crate::codegen::internal_failure("dynamic property getter collected"))?;
    emitter.instruction(Instruction::GlobalGet(name));
    emitter.instruction(Instruction::Call(getter));
    cast::emit_cast_to(emitter, ctx, result_ty)
}

fn interface_property_may_be_absent_on_closure(
    ast: &crate::TypedAst,
    ty: &Type,
    property: &str,
) -> bool {
    if let Type::Union(members) = ty.peel() {
        return members
            .iter()
            .any(|member| interface_property_may_be_absent_on_closure(ast, member, property));
    }
    let Some(crate::FieldNarrowingTest::Interface(test)) = ast.runtime_type_tests.get(ty.peel())
    else {
        return false;
    };
    test.members
        .get(property)
        .is_some_and(|field| field.optional)
        && test.non_shape_carriers.iter().any(|carrier| {
            matches!(
                carrier,
                crate::InterfaceCarrier::Function(_) | crate::InterfaceCarrier::FunctionAny
            )
        })
}

#[derive(Clone, Copy)]
struct NominalClass<'a> {
    mangled: &'a crate::MangledName,
    args: &'a [Type],
}

/// Read property `prop_name` from an `$ObjectShape`-typed receiver, accessor-aware:
/// a data field reads its payload slot; an accessor property invokes its
/// `get <prop>` method closure; a property with neither slot is absent and reads
/// as [`AbsentRead`] says. The choice is made at runtime, since an interface or abstract
/// class property may be backed by a field on one impl, an accessor on another,
/// and nothing at all on a third that reached the type through an optional or
/// uninitialized abstract member. Leaves the value on the stack at `field_ty`'s
/// value type.
fn emit_object_property_read_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
    nominal_class: Option<NominalClass<'_>>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let getter = crate::codegen::classes::accessor_getter_name(prop_name);
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(prop_name)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "per-name string global recorded during field-name-strings emission",
            )
        })?;
    let accessor_emittable = accessor_branch_emittable(ctx, &getter);
    let has_structural_narrowing = nominal_class.is_none()
        && ctx
            .symbols
            .class_field_narrowing_checks(prop_name)
            .next()
            .is_some();
    if !accessor_emittable && !has_structural_narrowing {
        emit_object_field_read_by_name_checked(
            emitter,
            ctx,
            object_local,
            name_global,
            absent_read(nominal_class, check_ty),
        )?;
        emit_property_slot_cast_as(
            emitter,
            ctx,
            object_local,
            prop_name,
            field_ty,
            check_ty,
            nominal_class,
        )?;
        return Ok(());
    }
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let result_vt = ctx.symbols.value_type(field_ty)?;
    let index_local = emitter.add_anonymous_local(ValType::I32)?;
    emit_object_field_index_by_name(emitter, ctx, object_local, name_global);
    emitter.instruction(Instruction::LocalSet(index_local));
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Result(result_vt));
    // data or prototype-method slot (`LOOKUP_DATA_OR_METHOD` already returns -1
    // for absent slots, so every non-negative index is present).
    emit_field_slot_get(emitter, intrinsics, object_local, index_local);
    emit_property_slot_cast_as(
        emitter,
        ctx,
        object_local,
        prop_name,
        field_ty,
        check_ty,
        nominal_class,
    )?;
    emitter.emit_else();
    if accessor_emittable {
        let getter_slot_local = emit_is_accessor_backed(
            emitter,
            ctx,
            object_local,
            &getter,
            crate::AccessorKind::Get,
        )?;
        emitter.emit_if(BlockType::Result(result_vt));
        // accessor slot
        emitter.instruction(Instruction::LocalGet(object_local));
        emit_interface_method_via_shape_with_receiver_on_stack(
            emitter,
            ctx,
            &getter,
            &[],
            field_ty,
            Some(getter_slot_local),
        )?;
        emitter.emit_else();
        emit_absent_property_read(
            emitter,
            ctx,
            object_local,
            prop_name,
            field_ty,
            check_ty,
            nominal_class,
        )?;
        emitter.emit_end();
    } else {
        emit_absent_property_read(
            emitter,
            ctx,
            object_local,
            prop_name,
            field_ty,
            check_ty,
            nominal_class,
        )?;
    }
    emitter.emit_end();
    Ok(())
}

/// Emit an absent property read ([`emit_absent_value`]): nominal class receivers go
/// through `emit_nominal_property_slot_cast_as` (enforcing any narrowing check
/// or non-widened carrier check, matching the fast path); structural receivers
/// skip descendant narrowing checks on absent optional properties and enforce
/// only any non-widened carrier check.
fn emit_absent_property_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
    nominal_class: Option<NominalClass<'_>>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(prop_name)
        .ok_or_else(|| crate::codegen::internal_failure("property name collected"))?;
    emit_absent_value(
        emitter,
        ctx,
        object_local,
        name_global,
        absent_read(nominal_class, check_ty),
    )?;
    if let Some(class) = nominal_class {
        emit_nominal_property_slot_cast_as(
            emitter,
            ctx,
            object_local,
            class,
            prop_name,
            field_ty,
            check_ty,
        )?;
    } else {
        emit_unknown_slot_carrier_cast(emitter, ctx, field_ty)?;
    }
    Ok(())
}

/// Cast a raw property value (from a data slot or absent `undefined`): a
/// nominal class receiver (e.g. an abstract or `over_prototype` property read)
/// enforces only that class's own instance guard and narrowing check, while a
/// structural receiver checks every narrowed subclass by vtable.
fn emit_property_slot_cast_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
    nominal_class: Option<NominalClass<'_>>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match nominal_class {
        Some(class) => emit_nominal_property_slot_cast_as(
            emitter,
            ctx,
            object_local,
            class,
            prop_name,
            field_ty,
            check_ty,
        ),
        None => emit_dynamic_narrowed_property_read(
            emitter,
            ctx,
            object_local,
            prop_name,
            field_ty,
            check_ty,
        ),
    }
}

/// Cast a raw class field payload value (already on the stack) for a nominal
/// receiver: fields carrying a [`crate::FieldNarrowingCheck`] run their
/// instance guard and narrowing check against the class's declared (substituted)
/// field type rather than a tighter flow-narrowed expression type (provided the
/// result slot is widened to `unknown`); unnarrowed fields validate non-widened
/// carrier slots via `emit_operation_cast_on_stack`.
fn emit_nominal_property_slot_cast_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    class: NominalClass<'_>,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match ctx
        .symbols
        .class_field_narrowing_check(class.mangled, prop_name)
    {
        Some(check) => {
            crate::codegen::field_guards::check(
                emitter,
                ctx,
                object_local,
                class.mangled,
                prop_name,
            )?;
            let guard_ty = if matches!(field_ty.lowered(), Type::Unknown) {
                ctx.symbols
                    .class_field_declared_type(class.mangled, class.args, prop_name)?
                    .filter(|ty| declared_type_is_testable_for_check(ctx, check, ty))
                    .unwrap_or_else(|| check_ty.clone())
            } else {
                check_ty.clone()
            };
            crate::codegen::cast_check::emit_narrowed_field_read_as(
                emitter, ctx, check, field_ty, &guard_ty,
            )
        }
        None => emit_unknown_slot_carrier_cast(emitter, ctx, field_ty),
    }
}

/// Whether `declared_ty` has a complete runtime test for `check`: for a
/// `FieldNarrowingTest::Substituted` check, a missing `runtime_type_tests`
/// entry would fall back to a bare representation test (which rejects
/// unboxed primitives and skips structural member checks on objects).
fn declared_type_is_testable_for_check(
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    declared_ty: &Type,
) -> bool {
    !matches!(check.test, crate::FieldNarrowingTest::Substituted)
        || ctx.ta.runtime_type_tests.contains_key(declared_ty.peel())
}

fn nominal_class(ty: &Type) -> Option<NominalClass<'_>> {
    match ty.lowered() {
        Type::ClassRef { mangled, args, .. } => Some(NominalClass {
            mangled,
            args: args.as_slice(),
        }),
        _ => None,
    }
}

fn emit_dynamic_narrowed_property_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop_name: &str,
    field_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let mut checks = Vec::new();
    for (class, check) in ctx.symbols.class_field_narrowing_checks(prop_name) {
        let Some(vtable) = ctx.symbols.class_vtable_global_idx(class) else {
            continue;
        };
        let depth = ctx
            .symbols
            .recorded_class_guard_layout(class)?
            .inheritance_depth;
        checks.push((class, depth, vtable, check));
    }
    if checks.is_empty() {
        return emit_unknown_slot_carrier_cast(emitter, ctx, field_ty);
    }
    // Dispatch most-derived classes before their ancestors so a subclass's
    // narrower guard is never intercepted by a wider superclass `instanceof`.
    checks.sort_by(|(a_class, a_depth, _, _), (b_class, b_depth, _, _)| {
        b_depth.cmp(a_depth).then_with(|| a_class.cmp(b_class))
    });

    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let raw = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    }))?;
    emitter.instruction(Instruction::LocalSet(raw));
    let result_vt = ctx.symbols.value_type(field_ty)?;
    emitter.emit_block(BlockType::Result(result_vt));
    for (class, _, vtable, check) in checks {
        emitter.instruction(Instruction::LocalGet(object_local));
        crate::codegen::function_emitter::cast::emit_nominal_instance_test(emitter, ctx, vtable)?;
        emitter.emit_if(BlockType::Empty);
        emitter.instruction(Instruction::LocalGet(raw));
        let declared = if matches!(field_ty.lowered(), Type::Unknown) {
            ctx.symbols
                .class_field_declared_type(class, &[], prop_name)?
                .filter(|ty| {
                    crate::type_size::free_type_vars(ty).is_empty()
                        && declared_type_is_testable_for_check(ctx, check, ty)
                })
        } else {
            None
        };
        if let Some(declared_ty) = declared {
            crate::codegen::cast_check::emit_narrowed_field_read_as_either(
                emitter,
                ctx,
                check,
                field_ty,
                &declared_ty,
                check_ty,
            )?;
        } else {
            crate::codegen::cast_check::emit_narrowed_field_read_as(
                emitter, ctx, check, field_ty, check_ty,
            )?;
        }
        emitter.instruction(Instruction::Br(1));
        emitter.emit_end();
    }
    emitter.instruction(Instruction::LocalGet(raw));
    emit_unknown_slot_carrier_cast(emitter, ctx, field_ty)?;
    emitter.emit_end();
    Ok(())
}

/// Checked carrier cast from an erased (`unknown`) property slot into `target_ty`,
/// skipped when `target_ty` is `void` or already widened to `unknown`.
fn emit_unknown_slot_carrier_cast(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if !target_ty.is_void() && !matches!(target_ty.lowered(), Type::Unknown) {
        crate::codegen::cast_check::emit_operation_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            target_ty,
        )?;
    }
    Ok(())
}

/// Write `value` to property `prop` on an `$ObjectShape`-typed receiver,
/// accessor-aware: a data field writes its payload slot; an accessor property
/// invokes its `set <prop>` method closure; a property backed by a getter with no
/// setter throws, since the target exists but is read-only; a property with none
/// of the three gets a new data slot. `value` is evaluated exactly once.
pub(crate) fn emit_object_property_write(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop: &Ident,
    value: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_object_property_write_value(
        emitter,
        ctx,
        object_local,
        prop,
        &ShapeArgument::Expression(value),
    )?;
    Ok(())
}

fn emit_object_property_write_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    prop: &Ident,
    value: &ShapeArgument,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let prop_name = prop.name.as_str();
    let setter = crate::codegen::classes::accessor_setter_name(prop_name);
    let getter = crate::codegen::classes::accessor_getter_name(prop_name);
    let has_setter_name = ctx.symbols.field_name_string_global_idx(&setter).is_some();
    let has_getter_name = ctx.symbols.field_name_string_global_idx(&getter).is_some();
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(prop_name)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "per-name string global recorded during field-name-strings emission",
            )
        })?;
    // Fail-soft twin of [`accessor_branch_emittable`], asked of both halves:
    // reaching here means analysis classified the access, which interns both
    // accessor names — so neither name can actually be missing.
    if !has_setter_name && !has_getter_name {
        let value_ty = value.ty(ctx)?;
        value.emit(emitter, ctx)?;
        cast::emit_box(emitter, ctx, &value_ty)?;
        emit_object_field_write_by_name(emitter, ctx, object_local, name_global)?;
        return Ok(());
    }
    let index_local = emitter.add_anonymous_local(ValType::I32)?;
    // Only a *present* own data property beats an inherited accessor. An absent
    // slot (such as an uninitialized `over_prototype` field) or a prototype
    // method falls through to the accessor check, then writes or inserts.
    emit_field_lookup(
        emitter,
        ctx,
        object_local,
        name_global,
        crate::codegen::field_lookup::LOOKUP_OWN_DATA,
    );
    emitter.instruction(Instruction::LocalSet(index_local));
    emitter.instruction(Instruction::LocalGet(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Empty);
    // Evaluate the RHS before loading the payload: it may insert another
    // field and replace the receiver's backing arrays.
    let value_ty = value.ty(ctx)?;
    value.emit(emitter, ctx)?;
    cast::emit_box(emitter, ctx, &value_ty)?;
    emit_object_field_write_by_name(emitter, ctx, object_local, name_global)?;
    emitter.emit_else();
    // One nested `if` per accessor the program declares, innermost `else` being
    // the absent case — so the arm list *is* the nesting depth. An accessor the
    // program never declares is skipped: its name has no string global to scan
    // for, and no value can be backed by it.
    let arms: Vec<(&str, AccessorWrite)> = [
        has_setter_name.then_some((setter.as_str(), AccessorWrite::Setter)),
        has_getter_name.then_some((getter.as_str(), AccessorWrite::ReadOnly)),
    ]
    .into_iter()
    .flatten()
    .collect();
    for (accessor, arm) in &arms {
        let slot_index_local =
            emit_is_accessor_backed(emitter, ctx, object_local, accessor, arm.scanned_kind())?;
        emitter.emit_if(BlockType::Empty);
        match arm {
            AccessorWrite::Setter => {
                emitter.instruction(Instruction::LocalGet(object_local));
                emit_shape_method_with_arguments(
                    emitter,
                    ctx,
                    accessor,
                    std::slice::from_ref(value),
                    &Type::Void,
                    Some(slot_index_local),
                )?;
                emitter.instruction(Instruction::Drop);
            }
            // A getter with no setter: the property is there and is read-only.
            // Discarding the write here would lose it silently.
            AccessorWrite::ReadOnly => {
                value.emit(emitter, ctx)?;
                emitter.instruction(Instruction::Drop);
                // The value's own span was recorded last; point the backtrace at
                // the property instead, which is what the write failed on.
                emitter.record_span(prop.span);
                crate::codegen::throw::emit_type_error_throw(
                    emitter,
                    ctx,
                    crate::codegen::throw::READ_ONLY_PROPERTY_MESSAGE,
                );
            }
        }
        emitter.emit_else();
    }
    let value_ty = value.ty(ctx)?;
    value.emit(emitter, ctx)?;
    cast::emit_box(emitter, ctx, &value_ty)?;
    emit_object_field_write_by_name(emitter, ctx, object_local, name_global)?;
    for _ in &arms {
        emitter.emit_end();
    }
    emitter.emit_end();
    Ok(())
}

/// What an array read does when the element is missing.
#[derive(Clone, Copy)]
struct MissingElement {
    /// It gives `undefined`, where the read was typed with room for it.
    gives_undefined: bool,
    /// The receiver is a regex match read at a type with no room for
    /// `undefined`, so a group that did not take part throws too.
    throws_on_absent_group: bool,
    /// A present flag to set: 1 when the element is found.
    present_flag: Option<u32>,
}

/// `<receiver>[idx]` with the `(ref $Array)` receiver already on the stack:
///
/// ```text
///   struct.get $Array 1; local.set $raw
///   <idx>; i32.trunc_sat_f64_u; local.set $i
///   bounds-check $i against len($raw)   ;; throws MissingValueError on a miss
///   local.get $raw; local.get $i; array.get $rawArray
///   emit_cast_to(result_ty)             ;; unboxes if primitive
/// ```
///
/// Shared by the plain `IndexAccess` lowering and the optional chain's `Index`
/// step, which differ only in how the receiver gets onto the stack. Uint8Array
/// has its own packed-storage path and does not come through here.
fn emit_bounds_checked_index_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    idx: ExprId,
    result_ty: &Type,
    missing: MissingElement,
    receiver_name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let MissingElement {
        gives_undefined: allow_missing,
        throws_on_absent_group: match_groups,
        present_flag,
    } = missing;
    let array_idx = ctx.symbols.array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let raw_array_idx = ctx.symbols.raw_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let raw_arr_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(raw_array_idx),
    }))?;
    let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(receiver));
    emit_expr(emitter, ctx, idx)?;
    let key = emitter.add_anonymous_local(
        ctx.symbols.value_type(
            &ctx.ta
                .try_expr(idx)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?,
    )?;
    emitter.instruction(Instruction::LocalSet(key));
    emitter.instruction(Instruction::LocalGet(receiver));
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        &Type::Array(Box::new(Type::Unknown)),
    )?;
    emitter.instruction(Instruction::LocalGet(key));
    emit_index_number(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(idx)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    let idx_f64_local = stash_index_operand(emitter)?;
    let length = stash_array_length(emitter, array_idx)?;
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(raw_arr_local));
    // A read whose type has room for `undefined` gives it for an index that
    // finds no element: negative, fractional and `NaN` indices included, as
    // in JavaScript.
    if allow_missing {
        crate::codegen::bounds::emit_index_in_range(emitter, length, idx_f64_local);
        emitter.instruction(Instruction::I32Eqz);
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(result_ty)?));
        if let Some(flag) = present_flag {
            set_present_flag(emitter, flag, false);
        }
        emit_undefined(emitter, ctx)?;
        cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, result_ty)?;
        emitter.emit_else();
    }
    if let Some(flag) = present_flag {
        set_present_flag(emitter, flag, true);
    }
    let idx_local = emit_checked_index_with_length(
        emitter,
        ctx,
        length,
        idx_f64_local,
        receiver_name,
        IndexAccess::Read,
    )?;
    emitter.instruction(Instruction::LocalGet(raw_arr_local));
    emitter.instruction(Instruction::LocalGet(idx_local));
    emitter.instruction(Instruction::ArrayGet(raw_array_idx));
    // A regex group that did not take part holds `undefined`; a read typed
    // without room for it finds no value there.
    if match_groups {
        crate::codegen::bounds::emit_group_participation_check(
            emitter,
            ctx,
            length,
            idx_f64_local,
            receiver_name,
        )?;
    }
    cast::emit_cast_to(emitter, ctx, result_ty)?;
    if allow_missing {
        emitter.emit_end();
    }
    Ok(())
}

fn is_optional_tuple_position(
    ctx: &CodegenCtx<'_>,
    receiver: &Type,
    index: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    let expression = ctx
        .ta
        .try_expr(index)
        .map_err(crate::codegen::arena_failure)?;
    let TypedExprKind::Number(index) = expression.kind else {
        return Ok(false);
    };
    Ok(index.fract() == 0.0 && tuple_permits_missing_index(receiver, index))
}

/// Whether a read at `index` may find no element: an optional position, or,
/// in a union a destructuring pattern reads, one past a shorter tuple's end.
/// Inference rejects any other read past a tuple's end.
fn tuple_permits_missing_index(receiver: &Type, index: f64) -> bool {
    match receiver.lowered() {
        Type::Tuple(elements) => match &elements.variadic {
            Some(_) => {
                index >= elements.required_prefix_len() as f64
                    && index < elements.fixed_prefix_len() as f64
            }
            None => index >= elements.required_len() as f64,
        },
        Type::Union(members) => members
            .iter()
            .any(|member| tuple_permits_missing_index(member, index)),
        _ => false,
    }
}

fn emit_uint8_index_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    index: ExprId,
    undefined_into: Option<&Type>,
    receiver_name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let uint8_idx = ctx.symbols.uint8_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Uint8Array requires intrinsic types declared")
    })?;
    let raw_uint8_idx = ctx.symbols.raw_uint8_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Uint8Array requires intrinsic types declared")
    })?;
    let raw_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(raw_uint8_idx),
    }))?;
    let receiver = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(receiver));
    emit_expr(emitter, ctx, index)?;
    let key = emitter.add_anonymous_local(
        ctx.symbols.value_type(
            &ctx.ta
                .try_expr(index)
                .map_err(crate::codegen::arena_failure)?
                .ty,
        )?,
    )?;
    emitter.instruction(Instruction::LocalSet(key));
    emitter.instruction(Instruction::LocalGet(receiver));
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        &Type::Uint8Array,
    )?;
    emitter.instruction(Instruction::LocalGet(key));
    emit_index_number(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    let idx_f64_local = stash_index_operand(emitter)?;
    emitter.instruction(Instruction::StructGet {
        struct_type_index: uint8_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(raw_local));
    // A read typed with room for `undefined` gives it out of range.
    if let Some(result_ty) = undefined_into {
        let length = emitter.add_anonymous_local(ValType::I32)?;
        emitter.instruction(Instruction::LocalGet(raw_local));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::LocalSet(length));
        crate::codegen::bounds::emit_index_in_range(emitter, length, idx_f64_local);
        emitter.instruction(Instruction::I32Eqz);
        emitter.emit_if(BlockType::Result(ctx.symbols.value_type(result_ty)?));
        emit_undefined(emitter, ctx)?;
        cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, result_ty)?;
        emitter.emit_else();
    }
    let idx_local = emit_checked_index(
        emitter,
        ctx,
        raw_local,
        idx_f64_local,
        receiver_name,
        IndexAccess::Read,
    )?;
    emitter.instruction(Instruction::LocalGet(raw_local));
    emitter.instruction(Instruction::LocalGet(idx_local));
    emitter.instruction(Instruction::ArrayGetU(raw_uint8_idx));
    emitter.instruction(Instruction::F64ConvertI32U);
    if let Some(result_ty) = undefined_into {
        cast::emit_coerce_to_slot(emitter, ctx, &Type::Number, result_ty)?;
        emitter.emit_end();
    }
    Ok(())
}

/// Which accessor a write dispatches to when the data slot is missing.
#[derive(Clone, Copy)]
enum AccessorWrite {
    Setter,
    ReadOnly,
}

impl AccessorWrite {
    /// Which accessor slot this arm scans for. The read-only arm has no setter
    /// to find, so it scans the *getter* as proof the property is there at all.
    fn scanned_kind(self) -> crate::AccessorKind {
        match self {
            AccessorWrite::Setter => crate::AccessorKind::Set,
            AccessorWrite::ReadOnly => crate::AccessorKind::Get,
        }
    }
}

pub(crate) fn emit_object_field_index_by_name(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
) {
    emit_field_lookup(
        emitter,
        ctx,
        object_local,
        name_global,
        crate::codegen::field_lookup::LOOKUP_DATA_OR_METHOD,
    );
}

fn emit_field_lookup(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
    mode: i32,
) {
    ctx.latch(emit_field_lookup_checked(
        emitter,
        ctx,
        object_local,
        name_global,
        mode,
    ));
}

fn emit_field_lookup_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object_local: u32,
    name_global: u32,
    mode: i32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::LocalGet(object_local));
    emitter.instruction(Instruction::GlobalGet(name_global));
    emitter.instruction(Instruction::I32Const(mode));
    emitter.instruction(Instruction::Call(
        ctx.symbols
            .field_lookup_function
            .ok_or_else(|| crate::codegen::internal_failure("field lookup allocated"))?,
    ));

    Ok(())
}

/// The arguments of a call by name of an overloaded function whose selected
/// overload doesn't line up with the implementation's parameters.
struct FittedArguments {
    /// The arguments the call wrote, in source order.
    args: Vec<ExprId>,
    /// The implementation's rest parameter, which collects the arguments from
    /// its position on.
    rest: Option<usize>,
}

/// What of `args`, the arguments the front end lowered for the selected
/// overload, goes to the implementation `target`. `None` when it has no
/// overloads, or they already line up one to one with its parameters. An overload may have fewer or more parameters than the
/// implementation, and only one of the two may have a rest parameter.
fn fit_to_implementation(
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    target: &crate::codegen::symbol_table::TopLevelFn,
    args: impl ExactSizeIterator<Item = ExprId>,
    span: crate::Span,
) -> Result<Option<FittedArguments>, crate::compiler_error::CompilerFailure> {
    if !ctx.symbols.overloaded_functions.contains(mangled) {
        return Ok(None);
    }
    let params = ctx
        .symbols
        .function_argument_metadata
        .get(mangled)
        .map(|metadata| crate::codegen::call_arguments::parse_metadata(metadata))
        .transpose()?
        .unwrap_or_default();
    let rest = params.iter().position(|param| param.rest);
    let packed = ctx.ta.is_rest_packed_call(span);
    if args.len() == target.params.len() && packed == rest.is_some() {
        return Ok(None);
    }
    let mismatch = || {
        crate::codegen::internal_failure(format!(
            "the arguments of a call don't fit the parameters of `{}`",
            mangled.as_str()
        ))
    };
    let mut args: Vec<_> = args.collect();
    if packed {
        // The front end packed the arguments of the overload's rest parameter,
        // which isn't where the implementation has its own.
        let tail = args.pop().ok_or_else(mismatch)?;
        args.extend(packed_arguments(ctx, tail)?.ok_or_else(mismatch)?);
    }
    if rest.is_some() {
        // An `undefined` in place of an argument the call leaves out is not
        // one the rest parameter collects.
        if let Some(authored) = ctx.ta.authored_call_arguments(span) {
            args.truncate(argument_count(ctx, authored)?.ok_or_else(mismatch)?);
        }
    }
    let fixed = rest.unwrap_or(target.params.len());
    let omittable = |index: usize| {
        params
            .get(index)
            .is_some_and(|param| param.default.is_some() || param.accepts_undefined)
    };
    if !(args.len()..fixed).all(omittable) {
        return Err(mismatch());
    }
    Ok(Some(FittedArguments { args, rest }))
}

/// The arguments the front end packed into the array `tail`, or `None` when a
/// spread is among them.
fn packed_arguments(
    ctx: &CodegenCtx,
    tail: ExprId,
) -> Result<Option<Vec<ExprId>>, crate::compiler_error::CompilerFailure> {
    let tail = ctx
        .ta
        .try_expr(tail)
        .map_err(crate::codegen::arena_failure)?;
    let TypedExprKind::ArrayLiteral { elements, .. } = &tail.kind else {
        return Ok(None);
    };
    Ok(elements
        .iter()
        .map(|element| match element {
            crate::TypedArrayElement::Value(element) => Some(*element),
            crate::TypedArrayElement::Spread(_) => None,
        })
        .collect())
}

/// How many arguments `authored` passes, or `None` when a spread of unknown
/// length is among them.
fn argument_count(
    ctx: &CodegenCtx,
    authored: &[crate::TypedArrayElement],
) -> Result<Option<usize>, crate::compiler_error::CompilerFailure> {
    let mut count = 0usize;
    for element in authored {
        count += match element {
            crate::TypedArrayElement::Value(_) => 1,
            crate::TypedArrayElement::Spread(source) => {
                let source = ctx
                    .ta
                    .try_expr(*source)
                    .map_err(crate::codegen::arena_failure)?;
                match source.ty.peel() {
                    Type::Tuple(tuple) if tuple.optional == 0 && !tuple.is_variadic() => {
                        tuple.elements.len()
                    }
                    _ => return Ok(None),
                }
            }
        };
    }
    Ok(Some(count))
}

/// Emits `fitted` into the slots of `target`: an argument the call leaves out
/// is `undefined`, and one the implementation doesn't declare is evaluated and
/// ignored.
fn emit_fitted_arguments(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    target: &crate::codegen::symbol_table::TopLevelFn,
    fitted: &FittedArguments,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let locals = emit_args_into_locals(emitter, ctx, &fitted.args)?;
    for (index, param) in target.params.iter().enumerate() {
        if fitted.rest == Some(index) {
            emit_packed_rest(emitter, ctx, locals.get(index..).unwrap_or_default())?;
        } else if let Some((local, ty)) = locals.get(index) {
            emitter.instruction(Instruction::LocalGet(*local));
            cast::emit_coerce_to_slot(emitter, ctx, ty, param)?;
        } else {
            emit_undefined(emitter, ctx)?;
            cast::emit_coerce_to_slot(emitter, ctx, &Type::Undefined, param)?;
        }
    }
    Ok(())
}

/// Emit a direct call to an imported function. Host imports get the
/// raw-string round-trip applied around the call (extract `(ref
/// $rawString)` on `Type::String` args, wrap on a `Type::String`
/// return). Non-host imports (prelude `string_concat`, etc.) skip
/// both conversions.
fn emit_direct_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    is_host: bool,
    wasm_idx: u32,
    params: &[Type],
    ret: &Type,
    args: &[ExprId],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if params.len() != args.len() {
        return Err(crate::codegen::internal_failure(
            "direct-call argument count mismatch",
        ));
    }
    let string_type_idx = ctx.symbols.string_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("$string type registered before call codegen")
    })?;
    let raw_string_type_idx = ctx.symbols.raw_string_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("$rawString type registered before call codegen")
    })?;
    let mut evaluated = Vec::with_capacity(args.len());
    for &arg in args {
        emit_expr(emitter, ctx, arg)?;
        let slot = emitter.add_anonymous_local(
            ctx.symbols.value_type(
                &ctx.ta
                    .try_expr(arg)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?,
        )?;
        emitter.instruction(Instruction::LocalSet(slot));
        evaluated.push(slot);
    }
    for (i, (&arg_id, local)) in args.iter().zip(evaluated).enumerate() {
        emitter.instruction(Instruction::LocalGet(local));
        // Plan 75.8: coerce a primitive arg into a wider ref-typed
        // param slot (e.g., calling `f(x: number | null)` with `5`
        // requires boxing the f64 before the call). No-op when the
        // value's Wasm type already satisfies the param slot via
        // subtyping.
        if let Some(param_ty) = params.get(i) {
            let arg_ty = ctx
                .ta
                .try_expr(arg_id)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            let default = ctx
                .symbols
                .host_call_defaults(wasm_idx, args.len())
                .get(i)
                .and_then(Option::as_ref);
            crate::codegen::argument_defaults::emit_argument(
                emitter,
                ctx,
                &arg_ty,
                ctx.symbols.value_type(param_ty)?,
                crate::codegen::closure_coercions::is_rest_function(param_ty),
                default,
            )?;
        }
        // follow-up: peel param / return so aliased strings
        // (`type S = string`) still trigger the raw-string unwrap/
        // rewrap that matches the host import's `$rawString`
        // signature.
        if is_host
            && params
                .get(i)
                .is_some_and(|p| matches!(p.lowered(), Type::String))
        {
            emitter.instruction(Instruction::StructGet {
                struct_type_index: string_type_idx,
                field_index: 1,
            });
        }
    }
    emitter.instruction(Instruction::Call(wasm_idx));
    if ctx.symbols.resultless_functions.contains(&wasm_idx) {
        emit_undefined(emitter, ctx)?;
    }
    let _: () = if is_host && matches!(ret.lowered(), Type::String) {
        let scratch = emitter.add_anonymous_local(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(raw_string_type_idx),
        }))?;
        emitter.instruction(Instruction::LocalSet(scratch));
        let vtable_global = ctx
            .symbols
            .prelude_global_idx("string_vtable")
            .ok_or_else(|| {
                crate::codegen::internal_failure("string_vtable imported from prelude")
            })?;
        emitter.instruction(Instruction::GlobalGet(vtable_global));
        emitter.instruction(Instruction::LocalGet(scratch));
        emitter.instruction(Instruction::I64Const(0));
        emitter.instruction(Instruction::StructNew(string_type_idx));
    };
    Ok(())
}

/// Preserve a property reference until invocation without evaluating its object twice.
fn emit_callee(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    callee: ExprId,
) -> Result<Option<u32>, crate::compiler_error::CompilerFailure> {
    let reference = reference_expression(ctx.ta, callee)?;
    let ref_kind = &ctx
        .ta
        .try_expr(reference)
        .map_err(crate::codegen::arena_failure)?
        .kind;
    let receiver = match ref_kind {
        TypedExprKind::FieldAccess { receiver, .. }
        | TypedExprKind::IndexAccess { receiver, .. }
        | TypedExprKind::InterfacePropertyAccess { receiver, .. } => Some(*receiver),
        _ => None,
    };
    let mark = emitter.single_evaluation_mark();
    let slot = receiver
        .map(|receiver| {
            emit_expr(emitter, ctx, receiver)?;
            let slot = emitter.add_anonymous_local(
                ctx.symbols.value_type(
                    &ctx.ta
                        .try_expr(receiver)
                        .map_err(crate::codegen::arena_failure)?
                        .ty,
                )?,
            )?;
            emitter.instruction(Instruction::LocalSet(slot));
            emitter.record_single_evaluation(receiver, slot)?;
            Ok::<_, crate::compiler_error::CompilerFailure>(slot)
        })
        .transpose()?;
    emit_expr(emitter, ctx, callee)?;
    emitter.end_single_evaluations(mark)?;
    Ok(match ref_kind {
        TypedExprKind::OptionalChain { .. } => emitter.call_receiver.take(),
        TypedExprKind::SuperGet { .. } => emitter.this_local(),
        _ => slot,
    })
}

fn reference_expression(
    ast: &crate::TypedAst,
    mut id: ExprId,
) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
    loop {
        match ast
            .try_expr(id)
            .map_err(crate::codegen::arena_failure)?
            .kind
        {
            TypedExprKind::Cast { value, .. }
            | TypedExprKind::NonNullAssert { value }
            | TypedExprKind::InstantiateFunction { value, .. } => {
                id = value;
            }
            _ => return Ok(id),
        }
    }
}

fn emit_boxed_local(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
) -> Result<u32, crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, value)?;
    let ty = &ctx
        .ta
        .try_expr(value)
        .map_err(crate::codegen::arena_failure)?
        .ty;
    cast::emit_box(emitter, ctx, ty)?;
    let slot = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(slot));
    Ok(slot)
}

/// Save the closure from the stack and its receiver before evaluating the arguments.
fn emit_indirect_closure_call_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    callee_ty: &Type,
    args: &[ExprId],
    type_args: &[Type],
    result_ty: &Type,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let receiver = emitter.call_receiver.take();
    let callee = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(callee));
    if args.is_empty()
        && let Some(span) = call_span
    {
        emit_discarded_call_arguments(emitter, ctx, span)?;
    }
    let mut arguments = Vec::with_capacity(args.len());
    for &arg in args {
        arguments.push(emit_boxed_local(emitter, ctx, arg)?);
    }
    emitter.instruction(Instruction::LocalGet(callee));
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        callee_ty,
    )?;
    // chain receivers can arrive aliased
    // (`type NumberFn = (x: number) => number; let f: NumberFn | null`
    // → after `strip_null`, the type is the alias, not the underlying
    // function). `classify` panics on non-Function inputs, so peel.
    let callee_ty = callee_ty.lowered();
    let closure_sig = crate::codegen::closures::classify(callee_ty)?;
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure struct type registered for every closure-typed callee",
            )
        })?;
    let fn_type_idx = ctx
        .symbols
        .closure_func_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure funcref type registered for every closure-typed callee",
            )
        })?;
    let closure_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(closure_struct_idx),
    }))?;
    emitter.instruction(Instruction::LocalTee(closure_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 2,
    });
    if let Some(receiver) = receiver {
        crate::codegen::this_binding::bind(emitter, ctx, receiver)?;
    }
    if !type_args.is_empty() {
        crate::codegen::generic_binding::emit_rebind(emitter, ctx, type_args)?;
    }
    // note: variadic closures arrive with their trailing args
    // already packed into a synthesized `ArrayLiteral` filling the
    // rest slot, so `args.len()` matches the closure's funcref
    // signature arity. The per-arg `emit_box` below is still correct
    // — the synthesized array's static type is a concrete
    // `Type::Array(_)`, so `emit_box` upcasts it to `(ref $Object)`
    // via the same ref-extension that any array arg uses.
    for argument in arguments {
        emitter.instruction(Instruction::LocalGet(argument));
    }
    emitter.instruction(Instruction::LocalGet(closure_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::CallRef(fn_type_idx));
    // Unbox the erased return to the language-level type. Void keeps the erased
    // completion; primitives unwrap and references cast to their declared type.
    let Type::Function { ret, .. } = callee_ty.lowered() else {
        return Err(crate::codegen::internal_failure(
            "indirect call requires a function type",
        ));
    };
    let _: () = if !ret.is_void() {
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            result_ty,
        )?;
    };
    Ok(())
}

/// Classify the current boxed value rather than folding the retained static
/// refinement. Closures use the intrinsic closure supertype regardless of arity.
fn emit_typeof_tag(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
    tag: crate::TypeofTagKind,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match tag {
        crate::TypeofTagKind::BigInt => {
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            let intrinsic = ctx
                .symbols
                .bigint_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("bigint intrinsic missing"))?;
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(intrinsic)));
        }
        crate::TypeofTagKind::Undefined => {
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emit_is_undefined(emitter, ctx)?;
        }
        crate::TypeofTagKind::Number => {
            // `typeof x === "number"` lowers directly to
            // TypeofTag(Number). `ref.test (ref $BoxedNumber)` —
            // returns 1 iff the value is a `$BoxedNumber`. Handles
            // nullable LHS (returns 0 for null) without an explicit
            // null check.
            let boxed = ctx.symbols.boxed_number_type_idx().ok_or_else(|| {
                crate::codegen::internal_failure("$BoxedNumber intrinsic type registered")
            })?;
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(boxed)));
        }
        crate::TypeofTagKind::String => {
            let string = ctx.symbols.string_type_idx().ok_or_else(|| {
                crate::codegen::internal_failure("$string intrinsic type registered")
            })?;
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(string)));
        }
        crate::TypeofTagKind::Boolean => {
            let boxed = ctx.symbols.boxed_boolean_type_idx().ok_or_else(|| {
                crate::codegen::internal_failure("$BoxedBoolean intrinsic type registered")
            })?;
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(boxed)));
        }
        crate::TypeofTagKind::Function => {
            let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
                crate::codegen::internal_failure("intrinsics declared by codegen entry")
            })?;
            let scratch = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            // A closure, or a hybrid that holds one.
            emitter.instruction(Instruction::LocalTee(scratch));
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
                intrinsics.closure,
            )));
            emitter.instruction(Instruction::LocalGet(scratch));
            emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
                intrinsics.callable_shape,
            )));
            emitter.instruction(Instruction::I32Or);
        }
        crate::TypeofTagKind::Object => {
            let scratch_ty = ctx.symbols.value_type(&Type::Unknown)?;
            let nullable = matches!(scratch_ty, ValType::Ref(rt) if rt.nullable);
            let scratch = emitter.add_anonymous_local(scratch_ty)?;
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emitter.instruction(Instruction::LocalSet(scratch));
            emit_is_non_primitive(emitter, ctx, scratch, Closures::AreNotObjects)?;
            if nullable {
                // JS quirk: `typeof null === "object"`. Only OR in
                // the null check when the source's Wasm type admits
                // null — `ref.is_null` is a validator error on a
                // non-nullable ref.
                emitter.instruction(Instruction::LocalGet(scratch));
                emitter.instruction(Instruction::RefIsNull);
                emitter.instruction(Instruction::I32Or);
            }
        }
    };
    Ok(())
}

/// Whether a closure passes [`emit_is_non_primitive`]: it does for the
/// `object` type, but `typeof` tags it `"function"`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closures {
    AreObjects,
    AreNotObjects,
}

/// Test whether the value in `local` is an object rather than `null`,
/// `undefined` or a primitive, leaving an `i32` on the stack.
///
/// Stated as the complement of the primitive tags rather than a list of
/// object-like types: every runtime value is an `$Object` subtype, so a
/// positive list silently answers "not an object" for any struct nobody
/// remembered to add. The exclusions below are exhaustive by construction —
/// they are the `$Object` subtypes that carry a primitive tag of their own.
pub(crate) fn emit_is_non_primitive(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    local: u32,
    closures: Closures,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    emitter.instruction(Instruction::LocalGet(local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.object,
    )));
    let mut excluded = vec![
        intrinsics.string,
        intrinsics.boxed_number,
        intrinsics.boxed_boolean,
        intrinsics.bigint,
        intrinsics.undefined,
    ];
    if closures == Closures::AreNotObjects {
        excluded.push(intrinsics.closure);
        excluded.push(intrinsics.callable_shape);
    }
    for primitive in excluded {
        emitter.instruction(Instruction::LocalGet(local));
        emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(primitive)));
        emitter.instruction(Instruction::I32Eqz);
        emitter.instruction(Instruction::I32And);
    }
    Ok(())
}

/// Whether a bitwise operation is between plain numbers, so it can run on
/// `i32` values inline instead of through the dynamic host operation.
fn has_numeric_operands(
    ctx: &CodegenCtx,
    operands: &[ExprId],
    result_ty: &Type,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    if !matches!(result_ty.lowered(), Type::Number | Type::NumberLiteral(_)) {
        return Ok(false);
    }
    for &operand in operands {
        if !is_number(&operand_type(ctx, operand)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn emit_number_bitwise(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
    lhs: ExprId,
    rhs: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_primitive_operand(emitter, ctx, lhs)?;
    emit_to_int32(emitter, ctx)?;
    emit_primitive_operand(emitter, ctx, rhs)?;
    emit_to_int32(emitter, ctx)?;
    // Wasm shifts already take the count modulo 32, as JavaScript does.
    let (instruction, unsigned) = match op {
        BinOp::BitAnd => (Instruction::I32And, false),
        BinOp::BitOr => (Instruction::I32Or, false),
        BinOp::BitXor => (Instruction::I32Xor, false),
        BinOp::Shl => (Instruction::I32Shl, false),
        BinOp::Shr => (Instruction::I32ShrS, false),
        BinOp::UnsignedShr => (Instruction::I32ShrU, true),
        _ => {
            return Err(crate::codegen::internal_failure(
                "a numeric bitwise operation has a bitwise operator",
            ));
        }
    };
    emitter.instruction(instruction);
    emitter.instruction(if unsigned {
        Instruction::F64ConvertI32U
    } else {
        Instruction::F64ConvertI32S
    });
    Ok(())
}

/// JavaScript's ToInt32 of the `f64` on the stack. A finite value below 2^63
/// truncates exactly in `i64`, whose low 32 bits are the answer; anything else
/// (huge, infinite, NaN) takes the host's `x | 0`.
fn emit_to_int32(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let value = emitter.add_anonymous_local(ValType::F64)?;
    emitter.instruction(Instruction::LocalTee(value));
    emitter.instruction(Instruction::F64Abs);
    emitter.instruction(Instruction::F64Const(Ieee64::from(
        9_223_372_036_854_775_808.0,
    )));
    emitter.instruction(Instruction::F64Lt);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(value));
    emitter.instruction(Instruction::I64TruncSatF64S);
    emitter.instruction(Instruction::I32WrapI64);
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(value));
    cast::emit_box(emitter, ctx, &Type::Number)?;
    emitter.instruction(Instruction::F64Const(Ieee64::from(0.0)));
    cast::emit_box(emitter, ctx, &Type::Number)?;
    let host = ctx
        .symbols
        .func_idx(&crate::mangle::prelude("__value_bitor"))
        .ok_or_else(|| crate::codegen::internal_failure("missing bitwise host import: bitor"))?;
    emitter.instruction(Instruction::Call(host));
    cast::emit_cast_to(emitter, ctx, &Type::Number)?;
    emitter.instruction(Instruction::I32TruncF64S);
    emitter.emit_end();
    Ok(())
}

/// [`emit_value_operator_call`], with its result cast to `result_ty`.
fn emit_value_operator_host(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    name: &str,
    operands: &[ExprId],
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_value_operator_call(emitter, ctx, name, operands)?;
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &Type::Unknown,
        result_ty,
    )
}

/// Calls `__value_{name}` on the boxed operands and leaves its own result: a
/// value for arithmetic, and an `i32` boolean for a comparison.
fn emit_value_operator_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    name: &str,
    operands: &[ExprId],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for &operand in operands {
        emit_expr(emitter, ctx, operand)?;
        let ty = &ctx
            .ta
            .try_expr(operand)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        cast::emit_box(emitter, ctx, ty)?;
    }
    let mangled = crate::mangle::prelude(&format!("__value_{name}"));
    let host = ctx.symbols.func_idx(&mangled).ok_or_else(|| {
        crate::codegen::internal_failure(format!("missing value operator host import: {name}"))
    })?;
    emitter.instruction(Instruction::Call(host));
    Ok(())
}

fn emit_unary(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: UnOp,
    operand: ExprId,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if matches!(op, UnOp::Neg | UnOp::Pos)
        && try_emit_unreachable_for_never_operand(emitter, ctx, &[operand])?
    {
        return Ok(());
    }
    let _: () = match op {
        UnOp::BitNot if has_numeric_operands(ctx, &[operand], result_ty)? => {
            emit_primitive_operand(emitter, ctx, operand)?;
            emit_to_int32(emitter, ctx)?;
            emitter.instruction(Instruction::I32Const(-1));
            emitter.instruction(Instruction::I32Xor);
            emitter.instruction(Instruction::F64ConvertI32S);
        }
        UnOp::BitNot => emit_value_operator_host(emitter, ctx, "bitnot", &[operand], result_ty)?,
        UnOp::Neg => {
            // bigint negation routes to inline host call.
            if operand_type(ctx, operand)?.is_bigint() {
                emit_primitive_operand(emitter, ctx, operand)?;
                emit_bigint_extract_to_stack(emitter, ctx);
                let host_idx = ctx
                    .symbols
                    .func_idx(&crate::mangle::host(
                        crate::runtime::BIGINT_MODULE_NAME,
                        "neg",
                    ))
                    .ok_or_else(|| {
                        crate::codegen::internal_failure(
                            "submilli:bigint.neg import recorded by codegen bootstrap",
                        )
                    })?;
                emit_bigint_wrap_host_result(emitter, ctx, host_idx);
                return Ok(());
            }
            if has_numeric_operands(ctx, &[operand], result_ty)? {
                emit_primitive_operand(emitter, ctx, operand)?;
                emitter.instruction(Instruction::F64Neg);
            } else {
                emit_value_operator_host(emitter, ctx, "neg", &[operand], result_ty)?;
            }
        }
        UnOp::Pos => {
            if has_numeric_operands(ctx, &[operand], result_ty)? {
                emit_primitive_operand(emitter, ctx, operand)?;
            } else {
                emit_value_operator_host(emitter, ctx, "pos", &[operand], result_ty)?;
            }
        }
        UnOp::Not => {
            // `!x` on a boolean is `i32.eqz` — 0 → 1, anything else → 0.
            // Plan 75.9: the inferer also accepts nullable
            // operands (e.g., `!s` with `s: string | null`); for those
            // we first coerce to the i32 truthiness convention
            // (`ref.is_null; i32.eqz`) before negating.
            let operand_ty = ctx
                .ta
                .try_expr(operand)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            emit_expr(emitter, ctx, operand)?;
            crate::codegen::function_emitter::cast::emit_condition_to_i32(
                emitter,
                ctx,
                &operand_ty,
            )?;
            emitter.instruction(Instruction::I32Eqz);
        }
    };
    Ok(())
}

/// Dispatch a method through its native wrapper, class or universal vtable,
/// or structural interface closure. Missing dispatch metadata is a compiler
/// failure, with the source span supplied by the enclosing expression emitter.
#[allow(clippy::too_many_arguments)]
fn emit_method_call_at(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
    iface: &crate::MangledName,
    member: crate::MemberKey<'_>,
    args: &[ExprId],
    generic_args: Option<&[crate::GenericArgument]>,
    type_args: &[Type],
    return_cast: Option<&Type>,
    call_ret_ty: &Type,
    authored_ret: &Type,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if member == crate::MemberKey::Construct
        && *iface == crate::mangle::prelude("Object")
        && is_static_binding_read(ctx, receiver)?
    {
        return Err(crate::codegen::internal_failure(
            "a static constructor binding requires its declared construct interface",
        ));
    }
    let mut recv_ty = ctx
        .ta
        .source_type(receiver)
        .map_err(crate::codegen::arena_failure)?
        .clone();
    let static_receiver = ctx.symbols.iface_dispatch(iface) == Some(crate::Dispatch::Static)
        && emit_dropped_static_receiver(emitter, ctx, receiver)?;
    if !static_receiver {
        if member == crate::MemberKey::Call {
            let call_receiver = emit_callee(emitter, ctx, receiver)?;
            let actual_recv_ty = &ctx
                .ta
                .try_expr(receiver)
                .map_err(crate::codegen::arena_failure)?
                .ty;
            if actual_recv_ty != &recv_ty {
                crate::codegen::cast_check::emit_operation_cast_on_stack(
                    emitter,
                    ctx,
                    actual_recv_ty,
                    &recv_ty,
                )?;
            }
            let args = call_span
                .and_then(|span| ctx.ta.authored_call_arguments(span))
                .map_or(CallArguments::Typed(args), CallArguments::Authored);
            return emit_call_signature_on_stack(
                emitter,
                ctx,
                CallSignatureSite {
                    receiver_ty: &recv_ty,
                    iface,
                    args,
                    type_args,
                    call_receiver,
                    result_ty: call_ret_ty,
                    span: call_span,
                },
            );
        }
        emit_receiver(emitter, ctx, receiver)?;
        if crate::codegen::runtime_values::constructs_live(iface, member) {
            let args = call_span
                .and_then(|span| ctx.ta.authored_call_arguments(span))
                .map_or(CallArguments::Typed(args), CallArguments::Authored);
            cast::emit_box(emitter, ctx, &recv_ty)?;
            emit_live_construct_signature(emitter, ctx, iface, args, call_span)?;
            return emit_live_member_return_cast(emitter, ctx, call_ret_ty);
        }
        // A string's or a number's method takes the receiver in its own
        // representation, not as the reference a bare alias reference keeps.
        recv_ty = super::cast::emit_alias_reference_as_body(emitter, ctx, &recv_ty)?;
    }
    emit_method_call_with_receiver_on_stack(
        emitter,
        ctx,
        &recv_ty,
        iface,
        member,
        args,
        generic_args,
        type_args,
        return_cast,
        call_ret_ty,
        authored_ret,
        call_span,
    )?;
    Ok(())
}

/// A static-dispatch method drops its receiver, so a read of the binding it
/// is called on needn't build the object the binding stands for: push a
/// typed null in its place. Returns whether it did.
fn emit_dropped_static_receiver(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    if !is_static_binding_read(ctx, receiver)? {
        return Ok(false);
    }
    let expr = ctx
        .ta
        .try_expr(receiver)
        .map_err(crate::codegen::arena_failure)?;
    match ctx.symbols.value_type(&expr.ty)? {
        ValType::Ref(RefType { heap_type, .. }) => {
            emitter.instruction(Instruction::RefNull(heap_type));
        }
        other => {
            return Err(crate::codegen::internal_failure(format!(
                "static-interface binding lowered to {other:?}"
            )));
        }
    }
    Ok(true)
}

/// Same as [`emit_method_call`], but assumes the receiver has
/// already been evaluated onto the stack at its
/// strip-null-then-`ref.cast` non-null Wasm shape (the contract
/// `emit_chain_parts` establishes before calling
/// [`emit_chain_access`]). Used optional-chain
/// `MethodCall` arm; the same three dispatch paths apply.
#[allow(clippy::too_many_arguments)]
fn emit_method_call_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    recv_ty: &Type,
    iface: &crate::MangledName,
    member: crate::MemberKey<'_>,
    args: &[ExprId],
    generic_args: Option<&[crate::GenericArgument]>,
    type_args: &[Type],
    return_cast: Option<&Type>,
    call_ret_ty: &Type,
    authored_ret: &Type,
    call_span: Option<crate::Span>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let concrete_receiver = crate::typechecker::infer::narrowing::strip_nullish(recv_ty);
    if crate::codegen::runtime_values::method_dispatches_live(recv_ty, iface) {
        // Authored arguments (spreads included) are evaluated once, by the
        // live call itself, so they skip the discarded-argument pass below.
        let live_args = call_span
            .and_then(|span| ctx.ta.authored_call_arguments(span))
            .map_or(CallArguments::Typed(args), CallArguments::Authored);
        cast::emit_box(emitter, ctx, recv_ty)?;
        emit_live_member_call(emitter, ctx, iface, member, live_args, type_args, call_span)?;
        if let Some(checked) = predicate_return_check_shape(iface, member, recv_ty, authored_ret) {
            return crate::codegen::cast_check::emit_shape_cast_on_stack_as(
                emitter,
                ctx,
                call_ret_ty,
                authored_ret,
                &checked,
            );
        }
        return cast::emit_cast_to(emitter, ctx, call_ret_ty);
    }
    let direct_key = member.symbol(iface);
    // A class's entry constructor is recorded in `top_level_fns` under
    // `<class>#constructor`. Don't let that direct lookup hijack an instance
    // method named `constructor` (from a computed `["constructor"]()` method),
    // which dispatches through the class's method slot below.
    let is_class_instance_method = matches!(
        member,
        crate::MemberKey::Named(method) if ctx.symbols.class_method_slot(iface, method).is_some()
    );
    let direct_function = (!is_class_instance_method)
        .then(|| ctx.symbols.func_idx(&direct_key))
        .flatten();
    // The live signature fallback evaluates the authored arguments itself.
    if args.is_empty()
        && (direct_function.is_some() || matches!(member, crate::MemberKey::Named(_)))
        && let Some(span) = call_span
    {
        emit_discarded_call_arguments(emitter, ctx, span)?;
    }
    crate::codegen::field_guards::attach(emitter, ctx, &concrete_receiver)?;
    if let Some(func_idx) = direct_function {
        // The receiver is on the stack; adjust it per the interface's dispatch
        // kind:
        // - `Dispatch::Direct` — convert it to what the wrapper takes.
        // - `Dispatch::Static` (Uint8ArrayConstructor) —
        //   drop it; the wrapper sees only the user args.
        // - `Dispatch::VTable` / unrecorded — keep it as-is.
        match ctx.symbols.iface_dispatch(iface) {
            Some(crate::Dispatch::Direct) => {
                emit_direct_receiver(emitter, ctx, recv_ty, iface)?;
            }
            Some(crate::Dispatch::Static) => {
                emitter.instruction(Instruction::Drop);
            }
            // Defensive: a registered direct-call wrapper without a
            // recorded dispatch means the imports loop didn't tag the
            // interface. Treat as Direct (the common case before this
            // refactor) so existing behaviour is preserved.
            None | Some(crate::Dispatch::VTable) => {}
        }
        // Variadic calls routed through a rest overload arrive pre-packed in
        // `rest_packed_calls`; calls matching a fixed-arity overload of a rest
        // host import (such as `Object.assign(target, source)`) arrive unpacked
        // and pack their tail into the trailing `$Array` slot here. Alternate
        // front ends may also omit trailing defaulted arguments, which we
        // materialize from the host import's declared defaults.
        //
        // An optional-chain `MethodCall` reaches codegen with the signature
        // already substituted to concrete types, so the ABI is its only
        // surviving record of which slots the interface's generics erased.
        let abi = wrapper_abi_for_call(
            ctx,
            &direct_key,
            args,
            generic_args,
            return_cast,
            call_ret_ty,
        )?;
        let defaults = ctx.symbols.host_call_defaults(func_idx, abi.params.len());
        let already_rest_packed = call_span.is_some_and(|span| ctx.ta.is_rest_packed_call(span));
        let needs_rest_pack = abi.has_rest
            && !already_rest_packed
            && (abi.has_non_rest_overload || args.len() != abi.params.len());
        if needs_rest_pack {
            emit_args_packing_rest_slot(
                emitter,
                ctx,
                args,
                &abi.params,
                |i| abi.param_is_rest_function(i),
                defaults,
            )?;
        } else if !abi.has_rest && args.len() < abi.params.len() {
            emit_args_into_slots_with_omitted_defaults(
                emitter,
                ctx,
                args,
                &abi.params,
                |i| abi.param_is_rest_function(i),
                defaults,
            )?;
        } else {
            emit_args_into_slots_with_defaults(
                emitter,
                ctx,
                args,
                Some(&abi.params),
                |i| abi.param_is_rest_function(i),
                defaults,
            )?;
        }
        // A runtime-generic host method (`Response#json<T>`) takes its type
        // arguments' descriptors after the declared arguments, as a generic
        // function does.
        if ctx.symbols.runtime_generic_functions.contains(&direct_key) {
            crate::codegen::runtime_descriptors::environment(emitter, ctx, type_args)?;
        }
        emitter.instruction(Instruction::Call(func_idx));
        let predicate_shape = predicate_return_check_shape(iface, member, recv_ty, authored_ret);
        emit_slot_return_cast_checked(
            emitter,
            ctx,
            call_ret_ty,
            Some(&abi),
            predicate_shape
                .as_ref()
                .map(|check_shape| ReturnShapeCheck {
                    diagnostic_ty: authored_ret,
                    check_shape,
                }),
        )?;
        return Ok(());
    }
    let crate::MemberKey::Named(method) = member else {
        // A signature without a host function of its own runs whatever the
        // live value holds: a construct signature of a prelude constructor
        // held in a user interface, for one.
        let live_args = call_span
            .and_then(|span| ctx.ta.authored_call_arguments(span))
            .map_or(CallArguments::Typed(args), CallArguments::Authored);
        cast::emit_box(emitter, ctx, recv_ty)?;
        emit_live_member_call(emitter, ctx, iface, member, live_args, type_args, call_span)?;
        return emit_live_member_return_cast(emitter, ctx, call_ret_ty);
    };
    // Class method: check for a shadowing own data property first (e.g. a
    // subclass field `m = () => …` or an instance write `o.m = …`), falling
    // back to the class's vtable slot when none is present.
    if ctx.symbols.class_method_slot(iface, method).is_some() {
        if ctx.symbols.is_class_payload_method(iface, method)
            && ctx.symbols.field_name_string_global_idx(method).is_some()
        {
            emit_class_method_dispatch(emitter, ctx, iface, method, args, type_args, call_ret_ty)?;
        } else {
            emit_class_vtable_dispatch(emitter, ctx, iface, method, args, type_args, call_ret_ty)?;
        }
        return Ok(());
    }
    if let Some(slot) = vtable_slot_for_method(method) {
        if matches!(recv_ty.lowered(), Type::ClassRef { .. })
            && ctx.symbols.field_name_string_global_idx(method).is_some()
            && ctx
                .symbols
                .closure_struct_type_idx(crate::codegen::closures::ClosureSig::of(
                    args.len(),
                    call_ret_ty,
                )?)
                .is_some()
        {
            emit_class_universal_method_dispatch(
                emitter,
                ctx,
                method,
                slot,
                args,
                type_args,
                call_ret_ty,
            )?;
            return Ok(());
        }
        emit_vtable_dispatch_on_object_stack(emitter, ctx, slot);
        cast::emit_coerce_to_slot(emitter, ctx, &Type::String, call_ret_ty)?;
        return Ok(());
    }
    // shape-based dispatch for user-declared interface
    // methods. The receiver is `Type::InterfaceRef`, the method
    // came through `find_method` against a `VTable`-dispatch
    // interface, and there's no built-in vtable slot. Lower as
    // field-name scan → cast to closure → call_ref, exactly as if
    // the user had written `(recv.method)(args)` against a
    // function-typed field. Reuses the `$ObjectShape` field-name scan
    // machinery and the closure ABI. A union of the interface's instances
    // (`Box<number> | Box<string>`) holds a value of the interface either way.
    if matches!(
        recv_ty.lowered(),
        Type::InterfaceRef { .. } | Type::AliasRef { .. }
    ) || recv_ty.interface_instance_union_members().is_some()
    {
        emit_generic_interface_method_via_shape(
            emitter,
            ctx,
            args,
            ShapeMethodCall {
                method,
                type_args,
                call_ret_ty,
                slot_index_local: None,
                packs_rest: call_span.is_some_and(|span| ctx.ta.is_rest_packed_call(span)),
            },
        )?;
        return Ok(());
    }
    Err(crate::codegen::internal_failure(format!(
        "method dispatch was not registered for `{iface}.{method}`"
    )))
}

/// The prelude helper that resolves a call of `member` on a live value.
pub(in crate::codegen) fn live_member_helper(member: crate::MemberKey<'_>) -> &'static str {
    match member {
        crate::MemberKey::Named(_) => "__value_member",
        crate::MemberKey::Call => "__value_call",
        crate::MemberKey::Construct => "__value_construct",
    }
}

fn direct_class_field_slot(
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    name: &str,
) -> Option<u32> {
    ctx.symbols.class_field_slot(mangled, name).filter(|_| {
        !ctx.symbols.is_class_payload_method(mangled, name)
            && !class_has_accessor(ctx, mangled, name)
    })
}

pub(super) fn class_has_accessor(
    ctx: &CodegenCtx,
    mangled: &crate::MangledName,
    name: &str,
) -> bool {
    ctx.symbols
        .class_method_slot(
            mangled,
            &crate::codegen::classes::accessor_getter_name(name),
        )
        .is_some()
        || ctx
            .symbols
            .class_method_slot(
                mangled,
                &crate::codegen::classes::accessor_setter_name(name),
            )
            .is_some()
}

fn emit_class_property_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver_ty: &Type,
    property: &str,
    result_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // A built-in class's getter (`Map#size`) is nothing a field or own
    // property can shadow, so the read calls its vtable slot rather than
    // scanning the payload for its closure.
    let getter = crate::codegen::classes::accessor_getter_name(property);
    if let Type::ClassRef { mangled, .. } = receiver_ty.lowered()
        && let Some(struct_idx) = ctx.symbols.class_struct_type_idx(mangled)
        && let Some(builtin) = crate::codegen::classes::prelude_ancestor(
            ctx.symbols,
            struct_idx,
            &crate::codegen::classes::HOST_CLASSES,
        )
        && ctx.symbols.class_method_slot(&builtin, &getter).is_some()
    {
        return emit_class_vtable_dispatch(emitter, ctx, mangled, &getter, &[], &[], result_ty);
    }
    let object_shape = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| {
            crate::codegen::internal_failure("class property read requires object shape intrinsic")
        })?
        .object_shape;
    let receiver = stash_receiver_as_object_shape(emitter, receiver_ty, object_shape)?;
    emit_object_property_read_as(
        emitter,
        ctx,
        receiver,
        property,
        result_ty,
        check_ty,
        nominal_class(receiver_ty),
    )
}

/// Interface method dispatch on the live receiver already on the stack.
/// Resolve a constructor's static member or an object's field before evaluating
/// arguments, then invoke the resulting closure with that receiver.
///
/// `slot_index_local` names a local that already holds the method slot's index.
/// The accessor paths resolve it to decide *whether* to dispatch, and the scan
/// is the expensive part of this sequence, so they hand it over rather than
/// repeat it; every other caller passes `None`.
pub(in crate::codegen) fn emit_interface_method_via_shape_with_receiver_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    method: &str,
    args: &[ExprId],
    call_ret_ty: &Type,
    slot_index_local: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_generic_interface_method_via_shape(
        emitter,
        ctx,
        args,
        ShapeMethodCall {
            method,
            type_args: &[],
            call_ret_ty,
            slot_index_local,
            packs_rest: false,
        },
    )
}

#[derive(Clone, Copy)]
struct ShapeMethodCall<'a> {
    method: &'a str,
    type_args: &'a [Type],
    call_ret_ty: &'a Type,
    slot_index_local: Option<u32>,
    packs_rest: bool,
}

/// [`emit_interface_method_via_shape_with_receiver_on_stack`] for a generic
/// method, whose closure binds `type_args` for the call.
fn emit_generic_interface_method_via_shape(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
    call: ShapeMethodCall<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let args: Vec<_> = args
        .iter()
        .copied()
        .map(ShapeArgument::Expression)
        .collect();
    emit_shape_method_with_type_arguments(emitter, ctx, &args, call)?;
    Ok(())
}

enum ShapeArgument {
    Expression(ExprId),
    Local { slot: u32, ty: Type },
}

impl ShapeArgument {
    fn ty(&self, ctx: &CodegenCtx) -> Result<Type, crate::compiler_error::CompilerFailure> {
        Ok(match self {
            Self::Expression(id) => ctx
                .ta
                .try_expr(*id)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone(),
            Self::Local { ty, .. } => ty.clone(),
        })
    }

    fn emit(
        &self,
        emitter: &mut FunctionEmitter,
        ctx: &CodegenCtx,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let _: () = match self {
            Self::Expression(id) => emit_expr(emitter, ctx, *id)?,
            Self::Local { slot, .. } => {
                emitter.instruction(Instruction::LocalGet(*slot));
            }
        };
        Ok(())
    }
}

fn emit_shape_method_with_arguments(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    method: &str,
    args: &[ShapeArgument],
    call_ret_ty: &Type,
    slot_index_local: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_shape_method_with_type_arguments(
        emitter,
        ctx,
        args,
        ShapeMethodCall {
            method,
            type_args: &[],
            call_ret_ty,
            slot_index_local,
            packs_rest: false,
        },
    )
}

fn emit_shape_method_with_type_arguments(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ShapeArgument],
    call: ShapeMethodCall<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let ShapeMethodCall {
        method,
        type_args,
        call_ret_ty,
        slot_index_local,
        packs_rest,
    } = call;
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;

    // Build the closure signature from the arg types and the
    // call's return type. `classify` reduces to (arity, is_void).
    let arg_tys: Vec<Type> = args.iter().map(|a| a.ty(ctx)).collect::<Result<_, _>>()?;
    let fn_ty = Type::Function {
        generics: Default::default(),
        params: arg_tys,
        ret: Box::new(call_ret_ty.clone()),
        predicate: None,
        // call-site arg shape — variadic packing has already
        // happened upstream by this point, so this signature is the
        // fixed-arity post-pack form.
        has_rest: false,
        optional: 0,
    };
    let closure_sig = crate::codegen::closures::classify(&fn_ty)?;
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure struct registered for the method's signature (SUB-166)",
            )
        })?;
    let fn_type_idx = ctx
        .symbols
        .closure_func_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure funcref type registered for the method's signature",
            )
        })?;

    let rcv_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object),
    }))?;
    let closure_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(closure_struct_idx),
    }))?;

    // Keep the live receiver: a constructor stored at an interface type is
    // a closure, while a user implementation carries an object shape.
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalSet(rcv_local));

    // An accessor caller has already proved and scanned an object shape.
    // Otherwise resolve by name on the live carrier before evaluating arguments.
    emitter.instruction(Instruction::LocalGet(rcv_local));
    if let Some(index_local) = slot_index_local {
        let shape =
            stash_receiver_as_object_shape(emitter, &Type::Unknown, intrinsics.object_shape)?;
        emit_field_slot_get(emitter, intrinsics, shape, index_local);
    } else {
        // A missing method reports that it isn't callable.
        emit_dynamic_property_read(emitter, ctx, method, &Type::Unknown, GET_FIELD)?;
    }

    let method_value = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(method_value));
    let mut evaluated_args = Vec::with_capacity(args.len());
    for arg in args {
        arg.emit(emitter, ctx)?;
        cast::emit_box(emitter, ctx, &arg.ty(ctx)?)?;
        let slot = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
        emitter.instruction(Instruction::LocalSet(slot));
        evaluated_args.push(slot);
    }
    // A hybrid calls as the closure it holds.
    emit_unwrap_hybrid(emitter, intrinsics, method_value);
    emitter.instruction(Instruction::LocalGet(method_value));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.closure,
    )));
    emitter.instruction(Instruction::I32Eqz);
    emitter.emit_if(BlockType::Empty);
    crate::codegen::throw::emit_type_error_throw(emitter, ctx, "Value is not callable");
    emitter.emit_end();

    // 3. Cast to the matching closure struct type. closure
    // ABI: every Function-typed value stored in an `$Object` slot is
    // a `(ref $closure_<sig>)`.
    crate::codegen::closure_coercions::emit_erased_cast_of(
        emitter,
        ctx,
        crate::codegen::closures::ClosureSig::of(args.len(), call_ret_ty)?,
        packs_rest,
        method_value,
    )?;
    emitter.instruction(Instruction::LocalTee(closure_local));

    // 4. Push the closure env (slot 2) as the implicit first arg.
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 2,
    });

    crate::codegen::this_binding::bind(emitter, ctx, rcv_local)?;
    if !type_args.is_empty() {
        crate::codegen::generic_binding::emit_rebind(emitter, ctx, type_args)?;
    }
    // 5. Emit each user arg, boxing to `(ref $Object)` per the
    // closure ABI's erasure.
    for slot in evaluated_args {
        emitter.instruction(Instruction::LocalGet(slot));
    }

    // 6. Push the funcref (slot 1) and call_ref.
    emitter.instruction(Instruction::LocalGet(closure_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::CallRef(fn_type_idx));

    // 7. Validate and unbox the erased return. Callers hand this the declared
    // return type verbatim; a mismatched implementation throws `TypeError`.
    let _: () = if !call_ret_ty.is_void() {
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            call_ret_ty,
        )?;
    };
    Ok(())
}

/// Replace a hybrid in `local`, a `(ref null $Object)`, with the closure it
/// holds, so the closure call ABI applies to it as to any function.
pub(in crate::codegen) fn emit_unwrap_hybrid(
    emitter: &mut FunctionEmitter,
    intrinsics: crate::codegen::intrinsics::IntrinsicTypeIndices,
    local: u32,
) {
    emitter.instruction(Instruction::LocalGet(local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.callable_shape,
    )));
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intrinsics.callable_shape,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.callable_shape,
        field_index: crate::codegen::CALLABLE_SHAPE_CLOSURE,
    });
    emitter.instruction(Instruction::LocalSet(local));
    emitter.emit_end();
}

/// Map a universal string-returning vtable method name to its slot index in
/// `$VTable`. Only `toString` (slot 0) and `toJson` (slot 1) have the
/// `(ref $Object) -> (ref $string)` signature that `emit_vtable_dispatch_on_object_stack`
/// invokes; user interface methods named `equals` or `hash` dispatch by name
/// like any other method.
fn vtable_slot_for_method(method: &str) -> Option<u32> {
    match method {
        "toString" => Some(0),
        "toJson" => Some(1),
        _ => None,
    }
}

/// Emit `recv.vtable.<slot>(recv)` for an `$Object`-shaped receiver.
/// Stack at exit: the slot's return type (today: `(ref $string)`
/// for slot 0, the only slot reachable through `emit_method_call`).
/// `Type::Array` also flows here through generic receivers because
/// `$Array <: $Object`; the implicit subtype upcast lets the
/// `(ref $Object)` field-0 access work uniformly.
/// Dispatches a vtable method (`slot`) on a receiver — a non-null
/// `(ref $Object)` (or subtype) — already on the stack. The nullable-union
/// `JSON.stringify` arm evaluates the receiver once into a local, null-checks
/// it, then re-pushes the non-null cast into this tail.
pub(in crate::codegen) fn emit_vtable_dispatch_on_object_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    slot: u32,
) {
    let Some(intrinsics) = ctx.require(
        ctx.symbols.intrinsic_type_indices(),
        "intrinsics declared by codegen entry",
    ) else {
        return;
    };
    // Per-slot funcref type. Slots 0 (toString) and 1 (toJson) share
    // operational signature `(ref $Object) -> (ref $string)` but are
    // declared as distinct sub-funcrefs inside the `$Object` rec
    // group, so `call_ref` needs the slot's own type index.
    let fn_type_idx = match slot {
        0 => intrinsics.to_string_fn,
        1 => intrinsics.to_json_fn,
        _ => {
            ctx.fail("vtable string dispatch requires toString or toJson slot");
            return;
        }
    };
    let Some(obj_local) = ctx.latch(emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object),
    }))) else {
        return;
    };
    let Some(fn_local) = ctx.latch(emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(fn_type_idx),
    }))) else {
        return;
    };
    // the receiver may arrive as `(ref null $Object)` when
    // it's typed `unknown`. Coerce to non-null before stashing in
    // `obj_local`. Traps on null at runtime — calling `.toString()`
    // on null isn't meaningful, and narrowed-away null branches
    // never reach here.
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalTee(obj_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: slot,
    });
    emitter.instruction(Instruction::LocalSet(fn_local));
    emitter.instruction(Instruction::LocalGet(obj_local));
    emitter.instruction(Instruction::LocalGet(fn_local));
    emitter.instruction(Instruction::CallRef(fn_type_idx));
}

/// Push each argument, coercing it into the callee's recorded slot type.
/// `slots` is `None` when no ABI was recorded, in which case the arguments are
/// already at their declared types.
pub(super) fn emit_args_into_slots(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
    slots: Option<&[ValType]>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_args_into_slots_with_defaults(emitter, ctx, args, slots, |_| false, &[])
}

/// Direct `super.toString()` targeting a global-scope built-in prototype whose
/// `toString` is not declared as a class method (`submilli:prelude#Error`, its
/// built-in subclasses, `Map`, `Set`, or `submilli:prelude#Object`).
fn emit_super_prototype_to_string(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    this: u32,
    owner: &crate::MangledName,
    args: &[ExprId],
    span: crate::Span,
    call_ret_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    if args.is_empty() {
        emit_discarded_call_arguments(emitter, ctx, span)?;
    } else {
        for &arg in args {
            emit_expr(emitter, ctx, arg)?;
            emitter.instruction(Instruction::Drop);
        }
    }
    if owner.as_str().starts_with("submilli:prelude#")
        && let Some(vtable) = ctx.symbols.class_vtable_global_idx(owner)
    {
        // A prelude class's vtable slot 0 holds its non-virtual host
        // `toString` (`Error#toString`, `[object Map]`, `[object Set]`).
        emitter.instruction(Instruction::LocalGet(this));
        emitter.instruction(Instruction::GlobalGet(vtable));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: intrinsics.vtable,
            field_index: 0,
        });
        emitter.instruction(Instruction::CallRef(intrinsics.to_string_fn));
    } else if *owner == crate::mangle::prelude("Object") {
        super::emit_inline_string_literal(emitter, ctx, "[object Object]")?;
    } else {
        return Err(crate::codegen::internal_failure(
            "global-scope base class vtable allocated for super.toString()",
        ));
    }
    let abi = MethodSlotAbi {
        types: false,
        has_rest: false,
        has_non_rest_overload: false,
        params: Vec::new(),
        rest_function_params: Vec::new(),
        ret: Some(ctx.symbols.value_type(&Type::String)?),
        ret_rest_function: false,
    };
    emit_slot_return_cast(emitter, ctx, call_ret_ty, Some(&abi))?;
    Ok(())
}

fn emit_args_into_slots_with_defaults(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
    slots: Option<&[ValType]>,
    param_is_rest_function: impl Fn(usize) -> bool,
    defaults: &[Option<crate::DefaultValue>],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if slots.is_some_and(|slots| slots.len() != args.len()) {
        return Err(crate::codegen::internal_failure(
            "call ABI argument count mismatch",
        ));
    }
    let locals: Vec<_> = args
        .iter()
        .map(|&arg| {
            emit_expr(emitter, ctx, arg)?;
            let local = emitter.add_anonymous_local(
                ctx.symbols.value_type(
                    &ctx.ta
                        .try_expr(arg)
                        .map_err(crate::codegen::arena_failure)?
                        .ty,
                )?,
            )?;
            emitter.instruction(Instruction::LocalSet(local));
            Ok::<_, crate::compiler_error::CompilerFailure>(local)
        })
        .collect::<Result<_, _>>()?;
    for (i, (&arg, local)) in args.iter().zip(locals).enumerate() {
        emitter.instruction(Instruction::LocalGet(local));
        if let Some(slot) = slots.and_then(|s| s.get(i).copied()) {
            crate::codegen::argument_defaults::emit_argument(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(arg)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
                slot,
                param_is_rest_function(i),
                defaults.get(i).and_then(Option::as_ref),
            )?;
        }
    }
    Ok(())
}

/// Emits arguments for an overloaded direct/static host method whose physical
/// Wasm ABI takes leading fixed slots followed by a single packed `$Array`
/// rest slot (such as `Object.assign(target, source1, source2)` matching a
/// fixed-arity overload while the host expects `(target, sources)`). Evaluates
/// every argument left-to-right into locals before packing the tail into `$Array`.
fn emit_args_packing_rest_slot(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
    slots: &[ValType],
    param_is_rest_function: impl Fn(usize) -> bool,
    defaults: &[Option<crate::DefaultValue>],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some((_, fixed_slots)) = slots.split_last() else {
        return Err(crate::codegen::internal_failure(
            "call ABI argument count mismatch",
        ));
    };
    if args.len() < fixed_slots.len() {
        return Err(crate::codegen::internal_failure(
            "call ABI argument count mismatch",
        ));
    }
    let locals = emit_args_into_locals(emitter, ctx, args)?;
    for (i, ((local, ty), &slot)) in locals.iter().zip(fixed_slots).enumerate() {
        emitter.instruction(Instruction::LocalGet(*local));
        crate::codegen::argument_defaults::emit_argument(
            emitter,
            ctx,
            ty,
            slot,
            param_is_rest_function(i),
            defaults.get(i).and_then(Option::as_ref),
        )?;
    }
    emit_packed_rest(emitter, ctx, &locals[fixed_slots.len()..])
}

/// Evaluates `args` left to right, each into a local of its own type.
fn emit_args_into_locals(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
) -> Result<Vec<(u32, Type)>, crate::compiler_error::CompilerFailure> {
    args.iter()
        .map(|&arg| {
            emit_expr(emitter, ctx, arg)?;
            let ty = ctx
                .ta
                .try_expr(arg)
                .map_err(crate::codegen::arena_failure)?
                .ty
                .clone();
            let local = emitter.add_anonymous_local(ctx.symbols.value_type(&ty)?)?;
            emitter.instruction(Instruction::LocalSet(local));
            Ok((local, ty))
        })
        .collect()
}

/// Packs the evaluated arguments of a rest parameter into its `$Array`.
fn emit_packed_rest(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    tail: &[(u32, Type)],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let array_idx = ctx.symbols.array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let raw_array_idx = ctx.symbols.raw_array_type_idx().ok_or_else(|| {
        crate::codegen::internal_failure("Type::Array requires intrinsic types declared")
    })?;
    let array_vtable_global = ctx
        .symbols
        .prelude_global_idx("array_vtable")
        .ok_or_else(|| crate::codegen::internal_failure("array_vtable imported from prelude"))?;
    emitter.instruction(Instruction::GlobalGet(array_vtable_global));
    for (local, ty) in tail {
        emitter.instruction(Instruction::LocalGet(*local));
        cast::emit_box(emitter, ctx, ty)?;
    }
    emitter.instruction(Instruction::ArrayNewFixed {
        array_type_index: raw_array_idx,
        array_size: crate::codegen::wasm_u32(tail.len())?,
    });
    emitter.instruction(Instruction::I32Const(i32::try_from(tail.len()).map_err(
        |_| crate::codegen::internal_failure("rest argument list too large"),
    )?));
    emitter.instruction(Instruction::StructNew(array_idx));
    Ok(())
}

/// Emits arguments for a direct/static host method when a shorter overload or
/// alternate front end omits trailing defaulted parameters that the Wasm host
/// import still accepts (such as `Array.from(iterable)` omitting `mapFn`).
/// Refuses with an internal failure if any omitted slot has no declared default.
fn emit_args_into_slots_with_omitted_defaults(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
    slots: &[ValType],
    param_is_rest_function: impl Fn(usize) -> bool,
    defaults: &[Option<crate::DefaultValue>],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let omitted_defaults: Vec<&crate::DefaultValue> = (args.len()..slots.len())
        .map(|i| {
            defaults
                .get(i)
                .and_then(Option::as_ref)
                .ok_or_else(|| crate::codegen::internal_failure("call ABI argument count mismatch"))
        })
        .collect::<Result<_, _>>()?;
    emit_args_into_slots_with_defaults(
        emitter,
        ctx,
        args,
        slots.get(..args.len()),
        &param_is_rest_function,
        defaults,
    )?;
    for ((i, &slot), default) in slots
        .iter()
        .enumerate()
        .skip(args.len())
        .zip(omitted_defaults)
    {
        crate::codegen::argument_defaults::emit_omitted_default(
            emitter,
            ctx,
            slot,
            param_is_rest_function(i),
            default,
        )?;
    }
    Ok(())
}

/// The physical signature a Direct/Static-dispatch wrapper call must be
/// coerced into: the recorded one, or the same shape rebuilt from a
/// [`GenericMethodCall`](TypedExprKind::GenericMethodCall)'s typecheck-time
/// metadata, which describes the same erasure one call at a time.
///
/// A wrapper's `func_idx` and its recorded ABI come from two loops gated on
/// different sets — `is_value_used` for the value-symbol walk, versus
/// `is_interface_member_used` (which also skips `Dispatch::VTable` interfaces
/// wholesale) for the walk that records the ABI. A promotion pass keeps the
/// two aligned; nothing in either loop *enforces* it, so a resolvable wrapper
/// with no record stays possible, in the same sense as the "defensive" arm on
/// the dispatch match above. Rebuilding costs a branch and removes a silent
/// mis-emit — args pushed at their declared types into erased slots — from the
/// failure modes of a future gating change.
fn wrapper_abi_for_call(
    ctx: &CodegenCtx,
    direct_key: &crate::MangledName,
    args: &[ExprId],
    generic_args: Option<&[crate::GenericArgument]>,
    return_cast: Option<&Type>,
    call_ret_ty: &Type,
) -> Result<MethodSlotAbi, crate::compiler_error::CompilerFailure> {
    if let Some(recorded) = ctx.symbols.iface_method_abi(direct_key) {
        return Ok(recorded.clone());
    }
    let erased = ctx.symbols.value_type(&Type::Unknown)?;
    let slot_is_erased =
        |i: usize| generic_args.is_some_and(|flags| flags.get(i).is_some_and(|g| g.is_generic));
    Ok(MethodSlotAbi {
        types: false,
        has_rest: false,
        has_non_rest_overload: false,
        params: args
            .iter()
            .enumerate()
            .map(|(i, &a)| {
                Ok::<_, crate::compiler_error::CompilerFailure>(if slot_is_erased(i) {
                    erased
                } else {
                    ctx.symbols.value_type(
                        &ctx.ta
                            .try_expr(a)
                            .map_err(crate::codegen::arena_failure)?
                            .ty,
                    )?
                })
            })
            .collect::<Result<_, _>>()?,
        rest_function_params: Vec::new(),
        ret: match return_cast {
            Some(_) => Some(erased),
            None => (!call_ret_ty.is_void())
                .then(|| ctx.symbols.value_type(call_ret_ty))
                .transpose()?,
        },
        ret_rest_function: return_cast.is_none()
            && crate::codegen::closure_coercions::is_rest_function(call_ret_ty),
    })
}

/// If an `Array#filter`, `find`, or `findLast` call narrowed its return type
/// via a type-predicate overload without an outer `Cast` wrapper (for example
/// in an optional chain or from an alternate front end), returns the runtime
/// check shape codegen must validate against a lying predicate. Shared with
/// `analysis` and `recursive_validators` so every checked shape has its field
/// names, accessor signatures, and recursive validators prepared before emit.
pub(in crate::codegen) fn predicate_return_check_shape(
    iface: &crate::MangledName,
    member: crate::MemberKey<'_>,
    receiver_ty: &Type,
    authored_ret: &Type,
) -> Option<Type> {
    if *iface != crate::mangle::prelude("Array")
        || matches!(
            authored_ret.lowered(),
            Type::Void | Type::Unknown | Type::Never
        )
    {
        return None;
    }
    let crate::MemberKey::Named(name) = member else {
        return None;
    };
    if !matches!(name, "filter" | "find" | "findLast") {
        return None;
    }
    let concrete_receiver = crate::typechecker::infer::narrowing::strip_nullish(receiver_ty);
    if let Some(elem) = array_receiver_element_type(&concrete_receiver) {
        let raw_ret = match name {
            "filter" => Type::Array(Box::new(elem)),
            "find" | "findLast" => Type::union(vec![elem, Type::Undefined]),
            _ => return None,
        };
        if raw_ret == *authored_ret {
            return None;
        }
    }
    Some(authored_ret.clone())
}

#[derive(Clone, Copy)]
struct ReturnShapeCheck<'a> {
    diagnostic_ty: &'a Type,
    check_shape: &'a Type,
}

fn array_receiver_element_type(ty: &Type) -> Option<Type> {
    match ty.peel() {
        Type::Array(elem) => Some((**elem).clone()),
        Type::Tuple(tuple) => Some(tuple.element_union()),
        Type::Union(members) => {
            let elems: Option<Vec<Type>> =
                members.iter().map(array_receiver_element_type).collect();
            elems.map(Type::union)
        }
        _ => None,
    }
}

/// Cast an erased slot result back to the call-site type. A slot whose result
/// already matches needs nothing.
fn emit_slot_return_cast(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    call_ret_ty: &Type,
    abi: Option<&MethodSlotAbi>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_slot_return_cast_checked(emitter, ctx, call_ret_ty, abi, None)
}

fn emit_slot_return_cast_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    call_ret_ty: &Type,
    abi: Option<&MethodSlotAbi>,
    predicate_check: Option<ReturnShapeCheck<'_>>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if matches!(call_ret_ty.lowered(), Type::Never) {
        emitter.instruction(Instruction::Unreachable);
        return Ok(());
    }
    let slot_ret = abi.and_then(|abi| abi.ret);
    // A resultless slot still produces `undefined`, including when a widened
    // call site reads it as `unknown`.
    if abi.is_some_and(|abi| abi.ret.is_none()) {
        emit_undefined(emitter, ctx)?;
    }
    let target_is_untyped = matches!(call_ret_ty.lowered(), Type::Void | Type::Unknown);
    let call_ret_is_rest = crate::codegen::closure_coercions::is_rest_function(call_ret_ty);
    let rest_convention_differs = abi.is_some_and(|abi| abi.ret_rest_function != call_ret_is_rest);
    if target_is_untyped
        || predicate_check.is_some()
        || slot_ret != Some(ctx.symbols.value_type(call_ret_ty)?)
        || rest_convention_differs
    {
        match slot_ret {
            Some(ValType::F64) => cast::emit_box(emitter, ctx, &Type::Number)?,
            Some(ValType::I32) => cast::emit_box(emitter, ctx, &Type::Boolean)?,
            _ => {}
        }
        if let Some(ReturnShapeCheck {
            diagnostic_ty,
            check_shape,
        }) = predicate_check
        {
            crate::codegen::cast_check::emit_shape_cast_on_stack_as(
                emitter,
                ctx,
                call_ret_ty,
                diagnostic_ty,
                check_shape,
            )?;
        } else if !target_is_untyped {
            // A method's `Map<K, V>` or `Set<T>` result has the entries the call's
            // types say: testing the class alone spares a walk of every entry on
            // each `map.set(…)`.
            let checked = crate::codegen::cast_check::erase_builtin_collection_args(call_ret_ty);
            crate::codegen::cast_check::emit_checked_cast_on_stack(
                emitter,
                ctx,
                &Type::Unknown,
                checked.as_ref().unwrap_or(call_ret_ty),
            )?;
        }
    }
    crate::codegen::field_guards::attach(emitter, ctx, call_ret_ty)?;
    Ok(())
}

/// Class method dispatch that gives an own data property precedence over the
/// prototype vtable slot, evaluating every argument expression once in
/// JavaScript order (receiver -> callee lookup -> arguments -> call).
#[allow(clippy::too_many_arguments)]
fn emit_class_method_dispatch(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    class: &crate::MangledName,
    method: &str,
    args: &[ExprId],
    type_args: &[Type],
    call_ret_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let struct_idx = ctx
        .symbols
        .class_struct_type_idx(class)
        .ok_or_else(|| crate::codegen::internal_failure("class struct type recorded"))?;
    let vtable_idx = ctx
        .symbols
        .class_vtable_type_idx(class)
        .ok_or_else(|| crate::codegen::internal_failure("class vtable type recorded"))?;
    let slot = ctx
        .symbols
        .class_method_slot(class, method)
        .ok_or_else(|| crate::codegen::internal_failure("class method slot recorded"))?;
    let sig_idx = ctx
        .symbols
        .class_method_sig(class, method)
        .ok_or_else(|| crate::codegen::internal_failure("class method sig recorded"))?;
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(method)
        .ok_or_else(|| crate::codegen::internal_failure("class method name interned"))?;

    let rcv_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(struct_idx),
    }))?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(struct_idx)));
    emitter.instruction(Instruction::LocalSet(rcv_local));

    let rcv_shape = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object_shape),
    }))?;
    emitter.instruction(Instruction::LocalGet(rcv_local));
    emitter.instruction(Instruction::LocalSet(rcv_shape));

    let (own_slot, own_val) = emit_own_data_callee_lookup(emitter, ctx, rcv_shape, name_global)?;

    let nullable_fn = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(sig_idx),
    });
    let fn_local = emitter.add_anonymous_local(nullable_fn)?;
    emitter.instruction(Instruction::LocalGet(own_slot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32LtS);
    emitter.emit_if(BlockType::Result(nullable_fn));
    emitter.instruction(Instruction::LocalGet(rcv_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: struct_idx,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: vtable_idx,
        field_index: slot,
    });
    emitter.emit_else();
    emitter.instruction(Instruction::RefNull(HeapType::Concrete(sig_idx)));
    emitter.emit_end();
    emitter.instruction(Instruction::LocalSet(fn_local));

    let evaluated = emit_evaluated_args(emitter, ctx, args)?;

    let abi = ctx.symbols.class_method_abi(class, method).cloned();
    let result_vt = ctx.symbols.value_type(call_ret_ty)?;
    emitter.instruction(Instruction::LocalGet(own_slot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Result(result_vt));
    emit_invoke_own_method_value(
        emitter,
        ctx,
        &evaluated,
        OwnMethodCall {
            rcv_shape,
            own_val,
            type_args,
            call_ret_ty,
            packs_rest: abi.as_ref().is_some_and(|a| a.has_rest),
        },
    )?;
    emitter.emit_else();
    if let Some(abi) = &abi
        && abi.params.len() != evaluated.len()
    {
        return Err(crate::codegen::internal_failure(
            "call ABI argument count mismatch",
        ));
    }
    emitter.instruction(Instruction::LocalGet(rcv_local));
    for (i, (local, arg_ty)) in evaluated.iter().enumerate() {
        emitter.instruction(Instruction::LocalGet(*local));
        if let Some(slot_vt) = abi.as_ref().and_then(|a| a.params.get(i).copied()) {
            cast::emit_coerce_to_wasm_slot(emitter, ctx, arg_ty, slot_vt)?;
        }
    }
    if abi.as_ref().is_some_and(|abi| abi.types) {
        if type_args.is_empty() {
            crate::codegen::generic_binding::emit_no_types(emitter, ctx)?;
        } else {
            crate::codegen::runtime_descriptors::environment(emitter, ctx, type_args)?;
        }
    }
    emitter.instruction(Instruction::LocalGet(fn_local));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::CallRef(sig_idx));
    emit_slot_return_cast(emitter, ctx, call_ret_ty, abi.as_ref())?;
    emitter.emit_end();
    Ok(())
}

/// Universal method (`toString` / `toJson`) on a class instance that has no
/// declared method slot: check for an own data property first, falling back to
/// the universal vtable slot.
#[allow(clippy::too_many_arguments)]
fn emit_class_universal_method_dispatch(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    method: &str,
    vtable_slot: u32,
    args: &[ExprId],
    type_args: &[Type],
    call_ret_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(method)
        .ok_or_else(|| crate::codegen::internal_failure("universal method name interned"))?;

    let rcv_shape = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object_shape),
    }))?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intrinsics.object_shape,
    )));
    emitter.instruction(Instruction::LocalSet(rcv_shape));

    let (own_slot, own_val) = emit_own_data_callee_lookup(emitter, ctx, rcv_shape, name_global)?;
    let evaluated = emit_evaluated_args(emitter, ctx, args)?;

    let result_vt = ctx.symbols.value_type(call_ret_ty)?;
    emitter.instruction(Instruction::LocalGet(own_slot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Result(result_vt));
    emit_invoke_own_method_value(
        emitter,
        ctx,
        &evaluated,
        OwnMethodCall {
            rcv_shape,
            own_val,
            type_args,
            call_ret_ty,
            packs_rest: false,
        },
    )?;
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(rcv_shape));
    emit_vtable_dispatch_on_object_stack(emitter, ctx, vtable_slot);
    if ctx.symbols.value_type(&Type::String)? != result_vt {
        cast::emit_coerce_to_slot(emitter, ctx, &Type::String, call_ret_ty)?;
    }
    emitter.emit_end();
    Ok(())
}

/// Look up a present own data property on `rcv_shape` and load its boxed value
/// before evaluating call arguments so JS evaluation order is preserved.
fn emit_own_data_callee_lookup(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    rcv_shape: u32,
    name_global: u32,
) -> Result<(u32, u32), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let own_slot = emitter.add_anonymous_local(ValType::I32)?;
    emit_field_lookup(
        emitter,
        ctx,
        rcv_shape,
        name_global,
        crate::codegen::field_lookup::LOOKUP_OWN_DATA,
    );
    emitter.instruction(Instruction::LocalSet(own_slot));

    let nullable_object = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let own_val = emitter.add_anonymous_local(nullable_object)?;
    emitter.instruction(Instruction::LocalGet(own_slot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Result(nullable_object));
    emit_field_slot_get(emitter, intrinsics, rcv_shape, own_slot);
    emitter.emit_else();
    emitter.instruction(Instruction::RefNull(HeapType::Concrete(intrinsics.object)));
    emitter.emit_end();
    emitter.instruction(Instruction::LocalSet(own_val));
    Ok((own_slot, own_val))
}

/// Evaluate each call argument once into an anonymous local.
fn emit_evaluated_args(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    args: &[ExprId],
) -> Result<Vec<(u32, Type)>, crate::compiler_error::CompilerFailure> {
    let mut evaluated = Vec::with_capacity(args.len());
    for &arg in args {
        let arg_ty = ctx
            .ta
            .try_expr(arg)
            .map_err(crate::codegen::arena_failure)?
            .ty
            .clone();
        emit_expr(emitter, ctx, arg)?;
        let local = emitter.add_anonymous_local(ctx.symbols.value_type(&arg_ty)?)?;
        emitter.instruction(Instruction::LocalSet(local));
        evaluated.push((local, arg_ty));
    }
    Ok(evaluated)
}

#[derive(Clone, Copy)]
struct OwnMethodCall<'a> {
    rcv_shape: u32,
    own_val: u32,
    type_args: &'a [Type],
    call_ret_ty: &'a Type,
    packs_rest: bool,
}

/// Invoke an own-property value (`own_val`, already fetched from `rcv_shape`)
/// with pre-evaluated arguments, binding `rcv_shape` as `this`.
fn emit_invoke_own_method_value(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    evaluated: &[(u32, Type)],
    call: OwnMethodCall<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let OwnMethodCall {
        rcv_shape,
        own_val,
        type_args,
        call_ret_ty,
        packs_rest,
    } = call;
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let closure_sig = crate::codegen::closures::ClosureSig::of(evaluated.len(), call_ret_ty)?;
    let closure_struct_idx = ctx
        .symbols
        .closure_struct_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure("closure struct registered for the method's signature")
        })?;
    let fn_type_idx = ctx
        .symbols
        .closure_func_type_idx(closure_sig)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "closure funcref type registered for the method's signature",
            )
        })?;
    let closure_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(closure_struct_idx),
    }))?;
    let rcv_object = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object),
    }))?;
    emitter.instruction(Instruction::LocalGet(rcv_shape));
    emitter.instruction(Instruction::LocalSet(rcv_object));

    emit_unwrap_hybrid(emitter, intrinsics, own_val);
    emitter.instruction(Instruction::LocalGet(own_val));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        intrinsics.closure,
    )));
    emitter.instruction(Instruction::I32Eqz);
    emitter.emit_if(BlockType::Empty);
    crate::codegen::throw::emit_type_error_throw(emitter, ctx, "Value is not callable");
    emitter.emit_end();

    crate::codegen::closure_coercions::emit_erased_cast_of(
        emitter,
        ctx,
        closure_sig,
        packs_rest,
        own_val,
    )?;
    emitter.instruction(Instruction::LocalTee(closure_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 2,
    });
    crate::codegen::this_binding::bind(emitter, ctx, rcv_object)?;
    if !type_args.is_empty() {
        crate::codegen::generic_binding::emit_rebind(emitter, ctx, type_args)?;
    }
    for (local, arg_ty) in evaluated {
        emitter.instruction(Instruction::LocalGet(*local));
        cast::emit_box(emitter, ctx, arg_ty)?;
    }
    emitter.instruction(Instruction::LocalGet(closure_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::CallRef(fn_type_idx));
    if !call_ret_ty.is_void() && !matches!(call_ret_ty.lowered(), Type::Unknown) {
        crate::codegen::cast_check::emit_checked_cast_on_stack(
            emitter,
            ctx,
            &Type::Unknown,
            call_ret_ty,
        )?;
        crate::codegen::field_guards::attach(emitter, ctx, call_ret_ty)?;
    }
    Ok(())
}

/// Static-path class method dispatch. The receiver `(ref $Foo)` is on the stack.
/// Loads the vtable (struct slot 0) of the receiver's *static* class, reads the
/// method funcref at its slot, then `call_ref`s it with the receiver as self +
/// the args. Slots are inherited at the same index, so a parent-typed receiver
/// dispatches to the runtime override automatically.
///
/// Generic-class slots are erased: the physical sig takes/returns
/// `(ref null $Object)` where the declared type was a class type param. The
/// slot's recorded [`MethodSlotAbi`] drives coercion of the args and the
/// cast of the erased return back to `call_ret_ty` — self-sufficiently, since
/// plain `MethodCall`, optional-chain parts, and the synthesized accessor
/// calls carry no generic metadata.
/// Whether `class` is or extends a built-in class and its vtable has the
/// accessor slot `slot` (`set lastIndex` of a `RegExp`): a typed read or
/// write of that property calls the slot directly rather than finding its
/// closure by name.
pub(super) fn is_host_class_accessor(
    ctx: &CodegenCtx,
    class: &crate::MangledName,
    slot: &str,
) -> bool {
    ctx.symbols
        .class_struct_type_idx(class)
        .and_then(|struct_idx| {
            crate::codegen::classes::prelude_ancestor(
                ctx.symbols,
                struct_idx,
                &crate::codegen::classes::HOST_CLASSES,
            )
        })
        .is_some()
        && ctx.symbols.class_method_slot(class, slot).is_some()
}

/// Call `class`'s accessor slot `slot` on the instance in `receiver`, passing
/// the value in `value` to a setter, and leave the result as `ret_ty`.
pub(super) fn emit_accessor_slot_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    class: &crate::MangledName,
    slot: &str,
    receiver: u32,
    value: Option<(u32, &Type)>,
    ret_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let missing = || crate::codegen::internal_failure("host class accessor slot recorded");
    let struct_idx = ctx
        .symbols
        .class_struct_type_idx(class)
        .ok_or_else(missing)?;
    let vtable_idx = ctx
        .symbols
        .class_vtable_type_idx(class)
        .ok_or_else(missing)?;
    let field = ctx
        .symbols
        .class_method_slot(class, slot)
        .ok_or_else(missing)?;
    let sig_idx = ctx
        .symbols
        .class_method_sig(class, slot)
        .ok_or_else(missing)?;
    let abi = ctx.symbols.class_method_abi(class, slot).cloned();
    emitter.instruction(Instruction::LocalGet(receiver));
    if let Some((local, ty)) = value {
        emitter.instruction(Instruction::LocalGet(local));
        cast::emit_box(emitter, ctx, ty)?;
    }
    emitter.instruction(Instruction::LocalGet(receiver));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(struct_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: struct_idx,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: vtable_idx,
        field_index: field,
    });
    emitter.instruction(Instruction::CallRef(sig_idx));
    emit_slot_return_cast(emitter, ctx, ret_ty, abi.as_ref())
}

fn emit_class_vtable_dispatch(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    class: &crate::MangledName,
    method: &str,
    args: &[ExprId],
    type_args: &[Type],
    call_ret_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let struct_idx = ctx
        .symbols
        .class_struct_type_idx(class)
        .ok_or_else(|| crate::codegen::internal_failure("class struct type recorded"))?;
    let vtable_idx = ctx
        .symbols
        .class_vtable_type_idx(class)
        .ok_or_else(|| crate::codegen::internal_failure("class vtable type recorded"))?;
    let slot = ctx
        .symbols
        .class_method_slot(class, method)
        .ok_or_else(|| crate::codegen::internal_failure("class method slot recorded"))?;
    let sig_idx = ctx
        .symbols
        .class_method_sig(class, method)
        .ok_or_else(|| crate::codegen::internal_failure("class method sig recorded"))?;

    let rcv_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(struct_idx),
    }))?;
    // Defensive cast: the receiver is `(ref $Foo)` on the direct path, but the
    // optional-chain path may hand us a wider `(ref null $Object)`.
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(struct_idx)));
    emitter.instruction(Instruction::LocalSet(rcv_local));

    // Load the method funcref from the vtable, stash it.
    emitter.instruction(Instruction::LocalGet(rcv_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: struct_idx,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: vtable_idx,
        field_index: slot,
    });
    let fn_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(sig_idx),
    }))?;
    emitter.instruction(Instruction::LocalSet(fn_local));

    // self (`(ref $Foo)` <: the sig's `(ref $Object)`), then args, then funcref.
    let abi = ctx.symbols.class_method_abi(class, method).cloned();
    emitter.instruction(Instruction::LocalGet(rcv_local));
    emit_args_into_slots(
        emitter,
        ctx,
        args,
        abi.as_ref().map(|a| a.params.as_slice()),
    )?;
    // A generic slot takes the call's type arguments after its parameters;
    // a call without any (an override without type parameters called
    // directly) passes null, which a generic body would bind as poisoned.
    if abi.as_ref().is_some_and(|abi| abi.types) {
        if type_args.is_empty() {
            crate::codegen::generic_binding::emit_no_types(emitter, ctx)?;
        } else {
            crate::codegen::runtime_descriptors::environment(emitter, ctx, type_args)?;
        }
    }
    emitter.instruction(Instruction::LocalGet(fn_local));
    emitter.instruction(Instruction::CallRef(sig_idx));
    emit_slot_return_cast(emitter, ctx, call_ret_ty, abi.as_ref())?;
    Ok(())
}

fn emit_intrinsic_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    kind: Intrinsic,
    args: &[ExprId],
    result_ty: &Type,
    source_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let _: () = match kind {
        Intrinsic::Assert => {
            // `assert(cond, msg)` — throw `new Error(msg)` on false.
            // JS-style left-to-right argument evaluation: cond first,
            // then msg (stashed in a local for the throw path).
            if args.len() != 2 {
                return Err(crate::codegen::internal_failure(
                    "assert requires two arguments",
                ));
            }
            emit_expr(emitter, ctx, args[0])?;
            cast::emit_condition_to_i32(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(args[0])
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            emit_expr(emitter, ctx, args[1])?;
            let message_type = &ctx
                .ta
                .try_expr(args[1])
                .map_err(crate::codegen::arena_failure)?
                .ty;
            let msg_local = emitter.add_anonymous_local(ctx.symbols.value_type(message_type)?)?;
            emitter.instruction(Instruction::LocalSet(msg_local));
            emitter.instruction(Instruction::I32Eqz);
            emitter.emit_if(BlockType::Empty);
            emitter.instruction(Instruction::LocalGet(msg_local));
            cast::emit_coerce_to_slot(emitter, ctx, message_type, &Type::String)?;
            let ctor_idx = ctx
                .symbols
                .prelude_member_idx("Error", "constructor")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("Error#constructor exported from prelude")
                })?;
            crate::codegen::throw::emit_no_error_options(emitter);
            emitter.instruction(Instruction::Call(ctor_idx));
            crate::codegen::throw::emit_error_throw(emitter, ctx);
            emitter.emit_end();
            emit_undefined(emitter, ctx)?;
        }
        Intrinsic::JsonStringify => {
            super::json::emit_stringify(emitter, ctx, args, result_ty, source_ty)?;
        }
        Intrinsic::JsonParse => {
            super::json::emit_parse(emitter, ctx, args)?;
        }
        Intrinsic::ToString => {
            let [value] = args else {
                return Err(crate::codegen::internal_failure(
                    "string conversion requires one argument",
                ));
            };
            emit_expr(emitter, ctx, *value)?;
            cast::emit_box(
                emitter,
                ctx,
                &ctx.ta
                    .try_expr(*value)
                    .map_err(crate::codegen::arena_failure)?
                    .ty,
            )?;
            let function = ctx
                .symbols
                .prelude_func_idx("__value_to_string")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("dynamic string conversion collected")
                })?;
            emitter.instruction(Instruction::Call(function));
        }
        Intrinsic::ToObject => {
            let [value] = args else {
                return Err(crate::codegen::internal_failure(
                    "object conversion requires one argument",
                ));
            };
            emit_expr(emitter, ctx, *value)?;
            let function = ctx
                .symbols
                .prelude_member_idx("ObjectConstructor", "#toObject")
                .ok_or_else(|| {
                    crate::codegen::internal_failure("object conversion helper collected")
                })?;
            emitter.instruction(Instruction::Call(function));
        }
        // `BigInt.fromString(s)` — the remaining
        // bigint-producing intrinsic after retired
        // `BigIntFromNumber` / `NumberFromBigInt` in favour of the
        // call-signature wrappers on `BigIntConstructor` /
        // `NumberConstructor`. Wraps the host result `(i32 sign, ref
        // $rawBigInt limbs)` into a `$bigint` struct.
        Intrinsic::BigIntFromString => {
            if args.len() != 1 {
                return Err(crate::codegen::internal_failure(
                    "BigInt.fromString requires one argument",
                ));
            }
            emit_expr(emitter, ctx, args[0])?;
            let arg_ty = &ctx
                .ta
                .try_expr(args[0])
                .map_err(crate::codegen::arena_failure)?
                .ty;
            cast::emit_coerce_to_slot(emitter, ctx, arg_ty, &Type::String)?;
            // The arg is `(ref $string)`; the host fn takes
            // `(ref $rawString)`. Pull the raw array out via slot 1.
            let string_type_idx = ctx
                .symbols
                .string_type_idx()
                .ok_or_else(|| crate::codegen::internal_failure("$string registered"))?;
            emitter.instruction(Instruction::StructGet {
                struct_type_index: string_type_idx,
                field_index: 1,
            });
            let host_idx = ctx
                .symbols
                .func_idx(&crate::mangle::host(
                    crate::runtime::BIGINT_MODULE_NAME,
                    "fromString",
                ))
                .ok_or_else(|| {
                    crate::codegen::internal_failure(
                        "submilli:bigint.fromString import recorded by codegen bootstrap",
                    )
                })?;
            emit_bigint_wrap_host_result(emitter, ctx, host_idx);
        }
    };
    Ok(())
}

/// Emit `lhs.vtable.equals(lhs, rhs)` for two operands of `$Object`
/// subtypes (objects, arrays, functions, boxed values). Stack at entry: `[lhs, rhs]`.
/// Stack at exit: `[i32]` (1 if equal, 0 otherwise — flipped via
/// `I32Eqz` for `BinOp::NotEq`).
fn emit_vtable_equality(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, op: BinOp) {
    ctx.latch(emit_vtable_equality_checked(emitter, ctx, op));
}

fn emit_vtable_equality_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: BinOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    // The operands' own types may differ (two function types of different
    // arities), so both are stashed at the common `$Object` shape.
    let operand_ref = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let object_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let equals_fn_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.equals_fn),
    });

    // Stack: [lhs, rhs]. Stash both, load equals fn, restack args.
    let Some(lhs_local) = ctx.latch(emitter.add_anonymous_local(operand_ref)) else {
        return Ok(());
    };
    let Some(rhs_local) = ctx.latch(emitter.add_anonymous_local(operand_ref)) else {
        return Ok(());
    };
    let Some(lhs_object) = ctx.latch(emitter.add_anonymous_local(object_ref)) else {
        return Ok(());
    };
    let Some(rhs_object) = ctx.latch(emitter.add_anonymous_local(object_ref)) else {
        return Ok(());
    };
    let Some(eq_fn_local) = ctx.latch(emitter.add_anonymous_local(equals_fn_ref)) else {
        return Ok(());
    };

    emitter.instruction(Instruction::LocalSet(rhs_local));
    emitter.instruction(Instruction::LocalSet(lhs_local));

    emitter.instruction(Instruction::LocalGet(lhs_local));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalSet(lhs_object));
    emitter.instruction(Instruction::LocalGet(rhs_local));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalSet(rhs_object));

    emitter.instruction(Instruction::LocalGet(lhs_object));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(eq_fn_local));

    emitter.instruction(Instruction::LocalGet(lhs_object));
    emitter.instruction(Instruction::LocalGet(rhs_object));
    emitter.instruction(Instruction::LocalGet(eq_fn_local));
    emitter.instruction(Instruction::CallRef(intrinsics.equals_fn));

    if matches!(op, BinOp::NotEq) {
        emitter.instruction(Instruction::I32Eqz);
    }

    Ok(())
}

/// Boxed, null-aware `===` / `!==` dispatch. Used when either operand's static
/// type admits null, or when the operands have different Wasm representations.
/// Bridges the operands to a
/// common Wasm shape (`(ref null $Object)`) via `emit_box`, then
/// emits a 4-way condition:
///
/// - both null → equal (1).
/// - lhs null, rhs non-null → unequal (0).
/// - lhs non-null, rhs null → unequal (0).
/// - both non-null → `lhs.vtable.equals(lhs, rhs)`.
///
/// Final `I32Eqz` flips the result for `NotEq`.
fn emit_boxed_eq(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: ExprId,
    rhs: ExprId,
    op: BinOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared by codegen entry"))?;
    let object_null_ref = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let object_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let equals_fn_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intrinsics.equals_fn),
    });

    let lhs_ty = ctx
        .ta
        .try_expr(lhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    let rhs_ty = ctx
        .ta
        .try_expr(rhs)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();

    // Materialize lhs as (ref null $Object). `emit_box` wraps
    // primitive Wasm values into their `$Boxed*` shape and is a
    // no-op for ref types / unions, so both sides land on the
    // stack at the universal nullable shape.
    let lhs_local = emitter.add_anonymous_local(object_null_ref)?;
    let rhs_local = emitter.add_anonymous_local(object_null_ref)?;
    let lhs_nonnull_local = emitter.add_anonymous_local(object_ref)?;
    let eq_fn_local = emitter.add_anonymous_local(equals_fn_ref)?;

    emit_expr(emitter, ctx, lhs)?;
    cast::emit_box(emitter, ctx, &lhs_ty)?;
    emitter.instruction(Instruction::LocalSet(lhs_local));

    emit_expr(emitter, ctx, rhs)?;
    cast::emit_box(emitter, ctx, &rhs_ty)?;
    emitter.instruction(Instruction::LocalSet(rhs_local));

    // if lhs is null: result = (rhs is null)
    //     covers both-null (1) and lhs-only-null (0).
    // else: if rhs is null → 0; else vtable.equals dispatch.
    emitter.instruction(Instruction::LocalGet(lhs_local));
    emitter.instruction(Instruction::RefIsNull);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(rhs_local));
    emitter.instruction(Instruction::RefIsNull);
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(rhs_local));
    emitter.instruction(Instruction::RefIsNull);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_else();
    // Both non-null — vtable.equals on lhs's vtable.
    emitter.instruction(Instruction::LocalGet(lhs_local));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalTee(lhs_nonnull_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.object,
        field_index: 0,
    });
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(eq_fn_local));
    emitter.instruction(Instruction::LocalGet(lhs_nonnull_local));
    emitter.instruction(Instruction::LocalGet(rhs_local));
    emitter.instruction(Instruction::RefAsNonNull);
    emitter.instruction(Instruction::LocalGet(eq_fn_local));
    emitter.instruction(Instruction::CallRef(intrinsics.equals_fn));
    emitter.emit_end();
    emitter.emit_end();

    let _: () = if matches!(op, BinOp::NotEq) {
        emitter.instruction(Instruction::I32Eqz);
    };
    Ok(())
}

/// Emit a bigint literal. Small literals (≤ ±2^53 - 1)
/// fast-path through `submilli:bigint.fromNumber`; larger literals
/// are looked up in the bigint constants pool and materialized via
/// `array.new_data` over a per-program data segment, then wrapped
/// directly into `$bigint` with the prelude's vtable.
fn emit_bigint_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    digits: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    use crate::codegen::internal_failure;
    if let Some(entry) = ctx.bigints.lookup(digits)? {
        // Large literal — pack limbs from data segment, wrap with
        // bigint vtable directly (no host fn involved). Data-segment
        // index is offset by the string-pool count because string
        // segments come first in the module's data section.
        let raw_bigint_idx = ctx
            .symbols
            .raw_bigint_type_idx()
            .ok_or_else(|| internal_failure("the $rawBigInt intrinsic is not registered"))?;
        let bigint_idx = ctx
            .symbols
            .bigint_type_idx()
            .ok_or_else(|| internal_failure("the $bigint intrinsic is not registered"))?;
        let vtable_global = ctx
            .symbols
            .prelude_global_idx("bigint_vtable")
            .ok_or_else(|| internal_failure("bigint_vtable is not imported from the prelude"))?;
        let data_idx = crate::codegen::wasm_u32(ctx.strings.strings.len())?
            .checked_add(entry.data_idx)
            .ok_or_else(|| internal_failure("the module has too many data segments"))?;
        emitter.instruction(Instruction::GlobalGet(vtable_global));
        emitter.instruction(Instruction::I32Const(i32::from(entry.sign)));
        emitter.instruction(Instruction::I32Const(0));
        emitter.instruction(Instruction::I32Const(entry.limb_count.cast_signed()));
        emitter.instruction(Instruction::ArrayNewData {
            array_type_index: raw_bigint_idx,
            array_data_index: data_idx,
        });
        emitter.instruction(Instruction::StructNew(bigint_idx));
        return Ok(());
    }
    // The pool leaves only literals within f64's safe-integer range, so this
    // conversion is exact.
    // Construct via `submilli:bigint.fromNumber` + standard wrap.
    let v: i64 = digits
        .parse()
        .map_err(|_| internal_failure("an unpooled bigint literal is not a safe integer"))?;
    let host_idx = ctx
        .symbols
        .func_idx(&crate::mangle::host(
            crate::runtime::BIGINT_MODULE_NAME,
            "fromNumber",
        ))
        .ok_or_else(|| internal_failure("submilli:bigint.fromNumber is not imported"))?;
    emitter.instruction(Instruction::F64Const(Ieee64::from(v as f64)));
    emit_bigint_wrap_host_result(emitter, ctx, host_idx);
    Ok(())
}

/// regex-literal lowering. Each literal site allocates a
/// fresh `$regex` (JS-faithful per-site `lastIndex` semantics; see
/// `docs/regex.md`). Emit the source and flags as constant `$string`
/// values, then call the prelude's `RegExp` construct signature —
/// which invokes the `submilli:regex.compile` host fn and assembles
/// the receiver struct.
///
/// The pattern + flags have already been validated at infer time
/// (`typechecker::infer::expr::infer_regex` calls
/// `runtime::prelude::regex::engine::build_regex`), so the wrapper's compile call
/// here only fails on memory-cap exhaustion, which traps cleanly.
fn emit_regex_literal(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    source: &str,
    flags: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    super::emit_const_string_by_text(emitter, ctx, source)?;
    super::emit_const_string_by_text(emitter, ctx, flags)?;
    let ctor_idx = ctx
        .symbols
        .func_idx(&crate::mangle::construct_signature(
            &crate::mangle::prelude("RegExpConstructor"),
        ))
        .ok_or_else(|| {
            crate::codegen::internal_failure("the `RegExp` construct signature is not imported")
        })?;
    emitter.instruction(Instruction::Call(ctor_idx));
    Ok(())
}

/// helper — given a `(ref $bigint)` on top of the stack,
/// destructure it into `(i32 sign, ref $rawBigInt limbs)` on the
/// stack. Used by every codegen site that hands a bigint to a host
/// fn (`bigint.add` / `bigint.cmp` / `bigint.neg` /
/// `number.fromBigInt`).
fn emit_bigint_extract_to_stack(emitter: &mut FunctionEmitter, ctx: &CodegenCtx) {
    ctx.latch(emit_bigint_extract_to_stack_checked(emitter, ctx));
}

fn emit_bigint_extract_to_stack_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let bigint_idx = ctx
        .symbols
        .bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$bigint registered"))?;
    // Stash the receiver in a scratch local since we need two
    // struct.get reads.
    let Some(scratch) = ctx.latch(emitter.add_anonymous_local(wasm_encoder::ValType::Ref(
        wasm_encoder::RefType {
            nullable: false,
            heap_type: wasm_encoder::HeapType::Concrete(bigint_idx),
        },
    ))) else {
        return Ok(());
    };
    emitter.instruction(Instruction::LocalSet(scratch));
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: bigint_idx,
        field_index: 1, // sign
    });
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: bigint_idx,
        field_index: 2, // limbs
    });

    Ok(())
}

/// helper — call `host_func_idx` (whose result shape is
/// the standard `(i32 sign, ref $rawBigInt limbs)` bigint pair),
/// then wrap into a fresh `$bigint` struct with the prelude's
/// vtable. Stack at exit: `(ref $bigint)`.
fn emit_bigint_wrap_host_result(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    host_func_idx: u32,
) {
    ctx.latch(emit_bigint_wrap_host_result_checked(
        emitter,
        ctx,
        host_func_idx,
    ));
}

fn emit_bigint_wrap_host_result_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    host_func_idx: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::Call(host_func_idx));
    let bigint_idx = ctx
        .symbols
        .bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$bigint registered"))?;
    let raw_bigint_idx = ctx
        .symbols
        .raw_bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$rawBigInt registered"))?;
    let vtable_global = ctx
        .symbols
        .prelude_global_idx("bigint_vtable")
        .ok_or_else(|| {
            crate::codegen::internal_failure("bigint_vtable imported from prelude bootstrap")
        })?;
    // Stack: [sign, limbs]. Need [vtable, sign, limbs] for
    // struct.new $bigint. Use two scratch locals to reorder.
    let Some(scratch_limbs) = ctx.latch(emitter.add_anonymous_local(wasm_encoder::ValType::Ref(
        wasm_encoder::RefType {
            nullable: false,
            heap_type: wasm_encoder::HeapType::Concrete(raw_bigint_idx),
        },
    ))) else {
        return Ok(());
    };
    let Some(scratch_sign) = ctx.latch(emitter.add_anonymous_local(wasm_encoder::ValType::I32))
    else {
        return Ok(());
    };
    emitter.instruction(Instruction::LocalSet(scratch_limbs));
    emitter.instruction(Instruction::LocalSet(scratch_sign));
    emitter.instruction(Instruction::GlobalGet(vtable_global));
    emitter.instruction(Instruction::LocalGet(scratch_sign));
    emitter.instruction(Instruction::LocalGet(scratch_limbs));
    emitter.instruction(Instruction::StructNew(bigint_idx));

    Ok(())
}

/// inline binary bigint op. `op_name` is one of
/// "add" / "sub" / "mul" / "div" / "mod" — looked up
/// directly against `submilli:bigint.<op>`.
fn emit_bigint_binop_inline(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: ExprId,
    rhs: ExprId,
    op_name: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_primitive_operand(emitter, ctx, lhs)?;
    emit_bigint_extract_to_stack(emitter, ctx);
    let raw_bigint_idx = ctx
        .symbols
        .raw_bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$rawBigInt registered"))?;
    let lhs_limbs =
        emitter.add_anonymous_local(wasm_encoder::ValType::Ref(wasm_encoder::RefType {
            nullable: false,
            heap_type: wasm_encoder::HeapType::Concrete(raw_bigint_idx),
        }))?;
    let lhs_sign = emitter.add_anonymous_local(wasm_encoder::ValType::I32)?;
    emitter.instruction(Instruction::LocalSet(lhs_limbs));
    emitter.instruction(Instruction::LocalSet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_limbs));
    emit_primitive_operand(emitter, ctx, rhs)?;
    emit_bigint_extract_to_stack(emitter, ctx);
    let host_idx = ctx
        .symbols
        .func_idx(&crate::mangle::host(
            crate::runtime::BIGINT_MODULE_NAME,
            op_name,
        ))
        .ok_or_else(|| {
            crate::codegen::internal_failure(format!(
                "submilli:bigint.{op_name} import recorded by codegen bootstrap"
            ))
        })?;
    emit_bigint_wrap_host_result(emitter, ctx, host_idx);
    Ok(())
}

/// postfix `++` / `--` compute step for a bigint operand —
/// stack `[orig (ref $bigint)]` → `[new (ref $bigint)]`. Mirrors
/// [`emit_bigint_binop_inline`] but skips the lhs `emit_expr` (it's
/// already on the stack) and emits the rhs as a synthesized `1n`
/// literal via [`emit_bigint_literal`] (small-literal path:
/// `f64.const 1` + `submilli:bigint.fromNumber`).
fn emit_bigint_pm_one(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, op: crate::PostfixOp) {
    ctx.latch(emit_bigint_pm_one_checked(emitter, ctx, op));
}

fn emit_bigint_pm_one_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    op: crate::PostfixOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_bigint_extract_to_stack(emitter, ctx);
    let raw_bigint_idx = ctx
        .symbols
        .raw_bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$rawBigInt registered"))?;
    let Some(lhs_limbs) = ctx.latch(emitter.add_anonymous_local(wasm_encoder::ValType::Ref(
        wasm_encoder::RefType {
            nullable: false,
            heap_type: wasm_encoder::HeapType::Concrete(raw_bigint_idx),
        },
    ))) else {
        return Ok(());
    };
    let Some(lhs_sign) = ctx.latch(emitter.add_anonymous_local(wasm_encoder::ValType::I32)) else {
        return Ok(());
    };
    emitter.instruction(Instruction::LocalSet(lhs_limbs));
    emitter.instruction(Instruction::LocalSet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_limbs));
    if ctx.latch(emit_bigint_literal(emitter, ctx, "1")).is_none() {
        return Ok(());
    }
    emit_bigint_extract_to_stack(emitter, ctx);
    let op_name = match op {
        crate::PostfixOp::Inc => "add",
        crate::PostfixOp::Dec => "sub",
        crate::PostfixOp::NonNullAssert => {
            return Err(crate::codegen::internal_failure(
                "non-null assertion is not PostfixUnary",
            ));
        }
    };
    let host_idx = ctx
        .symbols
        .func_idx(&crate::mangle::host(
            crate::runtime::BIGINT_MODULE_NAME,
            op_name,
        ))
        .ok_or_else(|| {
            crate::codegen::internal_failure(format!(
                "submilli:bigint.{op_name} import recorded by codegen bootstrap"
            ))
        })?;
    emit_bigint_wrap_host_result(emitter, ctx, host_idx);

    Ok(())
}

/// Answers `<`, `>`, `<=` or `>=` from the signed difference `string_cmp` or
/// `bigint.cmp` left on the stack.
fn emit_difference_against_zero(
    emitter: &mut FunctionEmitter,
    op: BinOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::I32Const(0));
    let inst = match op {
        BinOp::Lt => Instruction::I32LtS,
        BinOp::Gt => Instruction::I32GtS,
        BinOp::Le => Instruction::I32LeS,
        BinOp::Ge => Instruction::I32GeS,
        _ => {
            return Err(crate::codegen::internal_failure(
                "invalid compiler emission dispatch",
            ));
        }
    };
    emitter.instruction(inst);
    Ok(())
}

/// `===` / `!==` on bigint — equal iff `cmp == 0`.
fn emit_bigint_cmp_eq_inline(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: ExprId,
    rhs: ExprId,
    op: BinOp,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_bigint_cmp_call(emitter, ctx, lhs, rhs)?;
    emitter.instruction(Instruction::I32Eqz);
    let _: () = if matches!(op, BinOp::NotEq) {
        emitter.instruction(Instruction::I32Eqz);
    };
    Ok(())
}

/// shared "two bigint operands → submilli:bigint.cmp"
/// setup. Stack at exit: `i32` (the raw cmp result, -1/0/1).
fn emit_bigint_cmp_call(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    lhs: ExprId,
    rhs: ExprId,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_primitive_operand(emitter, ctx, lhs)?;
    emit_bigint_extract_to_stack(emitter, ctx);
    let raw_bigint_idx = ctx
        .symbols
        .raw_bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$rawBigInt registered"))?;
    let lhs_limbs =
        emitter.add_anonymous_local(wasm_encoder::ValType::Ref(wasm_encoder::RefType {
            nullable: false,
            heap_type: wasm_encoder::HeapType::Concrete(raw_bigint_idx),
        }))?;
    let lhs_sign = emitter.add_anonymous_local(wasm_encoder::ValType::I32)?;
    emitter.instruction(Instruction::LocalSet(lhs_limbs));
    emitter.instruction(Instruction::LocalSet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_sign));
    emitter.instruction(Instruction::LocalGet(lhs_limbs));
    emit_primitive_operand(emitter, ctx, rhs)?;
    emit_bigint_extract_to_stack(emitter, ctx);
    let cmp_idx = ctx
        .symbols
        .func_idx(&crate::mangle::host(
            crate::runtime::BIGINT_MODULE_NAME,
            "cmp",
        ))
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "submilli:bigint.cmp import recorded by codegen bootstrap",
            )
        })?;
    emitter.instruction(Instruction::Call(cmp_idx));
    Ok(())
}

/// Evaluate plain literal values once, including overwritten expressions.
fn evaluate_object_members(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    members: &[TypedObjectMember],
) -> Result<HashMap<ExprId, u32>, crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let mut values = HashMap::new();
    for member in members {
        let TypedObjectMember::Value(value_id) = *member else {
            return Err(crate::codegen::internal_failure(
                "spread field reached plain object lowering",
            ));
        };
        let value_ty = &ctx
            .ta
            .try_expr(value_id)
            .map_err(crate::codegen::arena_failure)?
            .ty;
        emit_expr(emitter, ctx, value_id)?;
        cast::emit_box(emitter, ctx, value_ty)?;
        let local = emitter.add_anonymous_local(object_ref(intrinsics.object))?;
        emitter.instruction(Instruction::LocalSet(local));
        values.insert(value_id, local);
    }
    Ok(values)
}

fn object_ref(object_type: u32) -> ValType {
    ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(object_type),
    })
}

/// Array indices use JavaScript's string-hint property-key conversion.
pub(super) fn emit_index_number(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if ty == &Type::Unknown {
        let function = ctx
            .symbols
            .prelude_func_idx("__value_to_index")
            .ok_or_else(|| crate::codegen::internal_failure("dynamic index helper collected"))?;
        emitter.instruction(Instruction::Call(function));
    } else {
        cast::emit_coerce_to_slot(emitter, ctx, ty, &Type::Number)?;
    };
    Ok(())
}

fn emit_computed_object(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    members: &[TypedObjectMember],
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let Some(intr) = ctx.require(ctx.symbols.intrinsic_type_indices(), "intrinsics declared")
    else {
        return Ok(());
    };
    let Some(merge) = ctx.require(
        ctx.symbols
            .prelude_member_idx("ObjectConstructor", "#spread"),
        "spread helper imported",
    ) else {
        return Ok(());
    };
    let object = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.object),
    }))?;
    for _ in 0..4 {
        emitter.instruction(Instruction::RefNull(HeapType::Concrete(intr.object)));
    }
    emitter.instruction(Instruction::Call(merge));
    emitter.instruction(Instruction::LocalSet(object));
    for member in members {
        emitter.instruction(Instruction::LocalGet(object));
        match member {
            TypedObjectMember::Computed { key, value } => {
                emit_expr(emitter, ctx, *key)?;
                crate::codegen::cast_check::emit_operation_cast_on_stack(
                    emitter,
                    ctx,
                    &ctx.ta
                        .try_expr(*key)
                        .map_err(crate::codegen::arena_failure)?
                        .ty,
                    &Type::String,
                )?;
                emit_expr(emitter, ctx, *value)?;
                cast::emit_box(
                    emitter,
                    ctx,
                    &ctx.ta
                        .try_expr(*value)
                        .map_err(crate::codegen::arena_failure)?
                        .ty,
                )?;
                let Some(symbol) = ctx.require(
                    ctx.symbols
                        .prelude_member_idx("ObjectConstructor", "#setField"),
                    "dynamic write imported",
                ) else {
                    return Ok(());
                };
                emitter.instruction(Instruction::Call(symbol));
            }
            TypedObjectMember::Spread { source, .. } => {
                emit_expr(emitter, ctx, *source)?;
                for _ in 0..2 {
                    emitter.instruction(Instruction::RefNull(HeapType::Concrete(intr.object)));
                }
                emitter.instruction(Instruction::Call(merge));
                emitter.instruction(Instruction::LocalSet(object));
            }
            TypedObjectMember::Value(_) => {
                ctx.fail("computed literal contains an unlowered named field");
                return Ok(());
            }
        }
    }
    emitter.instruction(Instruction::LocalGet(object));
    Ok(())
}

fn emit_object_index_postfix(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
    index: ExprId,
    op: crate::PostfixOp,
    read_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_expr(emitter, ctx, receiver)?;
    cast::emit_box(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(receiver)
            .map_err(crate::codegen::arena_failure)?
            .ty,
    )?;
    let object = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(object));
    emit_expr(emitter, ctx, index)?;
    crate::codegen::cast_check::emit_operation_cast_on_stack(
        emitter,
        ctx,
        &ctx.ta
            .try_expr(index)
            .map_err(crate::codegen::arena_failure)?
            .ty,
        &Type::String,
    )?;
    emit_record_postfix_on_stack(emitter, ctx, receiver, object, op, read_ty, GET_FIELD)
}

/// The receiver and key have already been evaluated exactly once. `getter`
/// reads the old value.
fn emit_record_postfix_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    receiver: ExprId,
    object: u32,
    op: crate::PostfixOp,
    read_ty: &Type,
    getter: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let key = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::String)?)?;
    emitter.instruction(Instruction::LocalSet(key));
    emitter.instruction(Instruction::LocalGet(object));
    emitter.instruction(Instruction::LocalGet(key));
    let Some(symbol) = ctx.require(
        ctx.symbols.prelude_member_idx("ObjectConstructor", getter),
        "record read imported",
    ) else {
        return Ok(());
    };
    emitter.instruction(Instruction::Call(symbol));
    let label = crate::codegen::bounds::receiver_name(ctx.ta, ctx.held_values, receiver)?;
    emit_checked_record_read(
        emitter,
        ctx,
        read_ty,
        KeyOperand::Local(key),
        RecordProbe {
            record: Some(object),
            present_flag: None,
        },
        &label,
    )?;
    cast::emit_box(emitter, ctx, read_ty)?;
    emit_postfix_numeric(emitter, ctx, &Type::Unknown);
    let old = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalTee(old));
    emit_postfix_delta(emitter, ctx, op, &Type::Unknown);
    let updated = emitter.add_anonymous_local(ctx.symbols.value_type(&Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(updated));
    emitter.instruction(Instruction::LocalGet(object));
    emitter.instruction(Instruction::LocalGet(key));
    emitter.instruction(Instruction::LocalGet(updated));
    let Some(symbol) = ctx.require(
        ctx.symbols
            .prelude_member_idx("ObjectConstructor", "#setField"),
        "record write imported",
    ) else {
        return Ok(());
    };
    emitter.instruction(Instruction::Call(symbol));
    emitter.instruction(Instruction::LocalGet(old));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::invariant_tests::{assert_internal, with_context};
    use crate::{FileId, Span, TypedAst, TypedExpr};

    #[test]
    fn missing_method_dispatch_is_a_compiler_error() {
        with_context(
            &TypedAst::new(),
            &crate::codegen::SymbolTable::default(),
            |ctx| {
                let mut emitter = FunctionEmitter::new(ctx, &[]).unwrap();
                let error = emit_method_call_with_receiver_on_stack(
                    &mut emitter,
                    ctx,
                    &Type::Number,
                    &crate::mangle::prelude("MissingInterface"),
                    crate::MemberKey::Named("missingMethod"),
                    &[],
                    None,
                    &[],
                    None,
                    &Type::Number,
                    &Type::Number,
                    None,
                )
                .unwrap_err();
                assert!(error.to_string().contains("MissingInterface.missingMethod"));
                assert_internal(error);
            },
        );
    }

    #[test]
    fn call_and_chain_metadata_are_checked_before_operands() {
        with_context(
            &TypedAst::new(),
            &crate::codegen::SymbolTable::default(),
            |ctx| {
                let mut emitter = FunctionEmitter::new(ctx, &[]).unwrap();
                assert_internal(
                    emit_intrinsic_call(
                        &mut emitter,
                        ctx,
                        Intrinsic::Assert,
                        &[],
                        &Type::Void,
                        &Type::Void,
                    )
                    .unwrap_err(),
                );
                assert_internal(
                    emit_intrinsic_call(
                        &mut emitter,
                        ctx,
                        Intrinsic::BigIntFromString,
                        &[],
                        &Type::BigInt,
                        &Type::BigInt,
                    )
                    .unwrap_err(),
                );
                assert_internal(
                    emit_direct_call(
                        &mut emitter,
                        ctx,
                        false,
                        0,
                        &[Type::Number],
                        &Type::Void,
                        &[],
                    )
                    .unwrap_err(),
                );
                assert_internal(
                    emit_args_into_slots(&mut emitter, ctx, &[], Some(&[ValType::F64]))
                        .unwrap_err(),
                );
                assert_internal(
                    emit_chain_parts(
                        &mut emitter,
                        ctx,
                        ExprId(0),
                        &[],
                        1,
                        &Type::Number,
                        &Type::Number,
                        None,
                        None,
                    )
                    .unwrap_err(),
                );
                assert_internal(
                    emit_chain_parts(
                        &mut emitter,
                        ctx,
                        ExprId(0),
                        &[],
                        0,
                        &Type::Number,
                        &Type::Number,
                        Some(&[]),
                        None,
                    )
                    .unwrap_err(),
                );
            },
        );
    }

    #[test]
    fn uninterned_literal_fails_and_a_fresh_emitter_still_works() {
        let mut ta = TypedAst::new();
        let string = ta
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::String("missing".into()),
                ty: Type::String,
                span: Span::at(FileId(0)),
            })
            .unwrap();
        let number = ta
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Number(3.0),
                ty: Type::Number,
                span: Span::at(FileId(0)),
            })
            .unwrap();
        with_context(&ta, &crate::codegen::SymbolTable::default(), |ctx| {
            let mut failed = FunctionEmitter::new(ctx, &[]).unwrap();
            assert_internal(emit_expr(&mut failed, ctx, string).unwrap_err());
            drop(failed);
            let mut healthy = FunctionEmitter::new(ctx, &[]).unwrap();
            emit_expr(&mut healthy, ctx, number).unwrap();
            healthy.instruction(Instruction::Drop);
            healthy.build().unwrap();
        });
    }
}
