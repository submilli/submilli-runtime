//! The structural conformance test and its consumers: `x as T`, the `!`
//! non-null assertion, and the read guard on a narrowed field redeclaration.

use wasm_encoder::{BlockType, Function, HeapType, Instruction, RefType, ValType};

use crate::codegen::function_emitter::expr::emit_expr;
use crate::codegen::function_emitter::json::emit_inline_const_raw_string;
use crate::codegen::function_emitter::{FunctionEmitter, cast};
use crate::codegen::{CodegenCtx, cast_diagnostics as diagnostic};
use crate::{ExprId, Ident, Span, Type};

pub const TYPE_TAG_STRINGS: &[&str] = &[
    "string",
    "number",
    "boolean",
    "function",
    "object",
    "null",
    "undefined",
];
pub(super) const RECURSIVE_VALIDATOR_CAPACITY: i32 = 1024;

/// Structural tests that may enclose one another while the compiler emits a
/// runtime check: one level per type, union member, field or element on the way
/// to a value. [`MAX_TYPE_DEPTH`](crate::compiler_limits::MAX_TYPE_DEPTH) bounds
/// one type, but a check goes on into the members of each interface it reaches.
/// A level takes up to 45 KiB of stack in unoptimized builds, so this many fit
/// in less than half of
/// [`COMPILER_STACK_BYTES`](crate::compiler_limits::COMPILER_STACK_BYTES).
/// A check this deep would also exceed the limit on steps or on a function's
/// locals, but only once the recursion returns.
pub(super) const MAX_VALIDATOR_DEPTH: u32 = 1024;

#[derive(Clone, Copy)]
struct ValidatorState {
    visited: u32,
    validator_ids: u32,
    depth: u32,
}

#[derive(Clone, Copy)]
struct FieldConformanceLocals {
    object: u32,
    field: u32,
}

#[derive(Clone, Copy)]
struct CollectionStorage {
    backing: u32,
    backing_type: u32,
    order_len_field: u32,
    order: u32,
}

pub fn error_prefix(target_ty: &Type) -> String {
    format!("type mismatch: expected {target_ty}, got ")
}

/// `value as target_ty`. `check` is `Some(shape)` when a runtime structural check is needed
/// (the source isn't a static subtype of the target — `unknown`/downcasts); `None` for a
/// statically-proven upcast (repr-only narrow). `shape` has interfaces reduced to their
/// object shapes so this walks plain structural types.
/// `cast_span` is the cast expression's own span, mapped while its runtime
/// check is emitted so a limit the check reaches, and a failed check, are
/// reported at the cast rather than at the last part of the value. The code
/// after the cast maps to the enclosing span again.
pub fn emit_cast(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
    target_ty: &Type,
    check: Option<&Type>,
    cast_span: crate::Span,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let source_ty = ctx
        .ta
        .try_expr(value)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();

    // unknown accepts every value — box to $Object, no test.
    if matches!(target_ty.peel(), Type::Unknown) {
        emit_expr(emitter, ctx, value)?;
        cast::emit_box(emitter, ctx, &source_ty)?;
        return Ok(());
    }

    let Some(check_shape) = check else {
        let static_ty = ctx
            .ta
            .source_type(value)
            .map_err(crate::codegen::arena_failure)?;
        if crate::codegen::closure_coercions::is_union_call_cast(static_ty, target_ty) {
            emit_expr(emitter, ctx, value)?;
            cast::emit_box(emitter, ctx, &source_ty)?;
            return crate::codegen::closure_coercions::emit_union_call_cast(
                emitter, ctx, target_ty,
            );
        }
        if &source_ty != static_ty {
            emit_expr(emitter, ctx, value)?;
            let enclosing = map_cast_span(emitter, cast_span);
            emit_checked_cast_on_stack(emitter, ctx, &source_ty, target_ty)?;
            restore_span(emitter, enclosing);
            return Ok(());
        }
        // Statically-proven upcast: coerce function slots directly so trailing
        // optional and rest adapters are wrapped without erasing the source type;
        // otherwise box then narrow representation with no runtime test.
        emit_expr(emitter, ctx, value)?;
        if matches!(target_ty.lowered(), Type::Function { .. }) {
            return cast::emit_coerce_to_slot(emitter, ctx, &source_ty, target_ty);
        }
        cast::emit_box(emitter, ctx, &source_ty)?;
        cast::emit_cast_to(emitter, ctx, target_ty)?;
        return Ok(());
    };

    let mark = emitter.single_evaluation_mark();
    emit_expr(emitter, ctx, value)?;
    emitter.end_single_evaluations(mark)?;
    let enclosing = map_cast_span(emitter, cast_span);
    cast::emit_box(emitter, ctx, &source_ty)?;
    emit_shape_cast_on_stack(emitter, ctx, target_ty, check_shape)?;
    restore_span(emitter, enclosing);
    Ok(())
}

/// The runtime half of `value as target_ty` for the boxed value on the stack:
/// test it against `check_shape` and narrow it, or throw the cast's
/// `TypeError`.
pub(crate) fn emit_shape_cast_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    target_ty: &Type,
    check_shape: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_shape_cast_on_stack_as(emitter, ctx, target_ty, target_ty, check_shape)
}

/// Like [`emit_shape_cast_on_stack`], but keeps the Wasm output coercion on
/// `slot_ty` while reporting `diagnostic_ty` in the thrown `TypeError` (used
/// when `runtime_values` widened `slot_ty` to `Type::Unknown` while the
/// authored check target remained concrete).
pub(crate) fn emit_shape_cast_on_stack_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    slot_ty: &Type,
    diagnostic_ty: &Type,
    check_shape: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let object_idx = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?
        .object;
    let scratch_ty = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(object_idx),
    });
    let scratch = emitter.add_anonymous_local(scratch_ty)?;
    emitter.instruction(Instruction::LocalSet(scratch));
    let previous_diagnostic = diagnostic::begin(emitter, ctx);

    emit_structural_test(emitter, ctx, scratch, check_shape, diagnostic_ty)?;

    let target_val = ctx.symbols.value_type(slot_ty)?;
    let block_ty = BlockType::Result(target_val);
    emitter.emit_if(block_ty);
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, slot_ty)?;
    emitter.emit_else();
    emit_cast_throw(emitter, ctx, scratch, diagnostic_ty);
    emitter.emit_end();
    emitter.cast_diagnostic = previous_diagnostic;
    Ok(())
}

/// Maps `cast_span` to the code that follows, returning the span it replaces.
fn map_cast_span(emitter: &mut FunctionEmitter, cast_span: crate::Span) -> Option<crate::Span> {
    let enclosing = emitter.last_mapped_span();
    emitter.record_span(cast_span);
    enclosing
}

fn restore_span(emitter: &mut FunctionEmitter, enclosing: Option<crate::Span>) {
    if let Some(span) = enclosing {
        emitter.record_span(span);
    }
}

/// `value!`. Converts a runtime `null` into a catchable `TypeError` instead
/// of relying on `ref.as_non_null`, which would trap.
pub fn emit_non_null_assert(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value: ExprId,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let source_ty = ctx
        .ta
        .try_expr(value)
        .map_err(crate::codegen::arena_failure)?
        .ty
        .clone();
    emit_expr(emitter, ctx, value)?;
    emit_non_null_assert_on_stack(emitter, ctx, &source_ty, target_ty)?;
    Ok(())
}

/// `!` applied to a value already on the stack at `source_ty`'s slot — the
/// optional-chain form, where the operand is the step before rather than an
/// expression this can emit itself.
pub fn emit_non_null_assert_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    source_ty: &Type,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    cast::emit_box(emitter, ctx, source_ty)?;

    let object_idx = object_idx_of(ctx)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx))?;
    emitter.instruction(Instruction::LocalSet(scratch));

    emitter.instruction(Instruction::LocalGet(scratch));
    crate::codegen::function_emitter::expr::emit_is_nullish(emitter, ctx)?;
    emitter.emit_if(BlockType::Result(ctx.symbols.value_type(target_ty)?));
    crate::codegen::throw::emit_type_error_throw(
        emitter,
        ctx,
        crate::codegen::throw::NON_NULL_ASSERT_MESSAGE,
    );
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, target_ty)?;
    emitter.emit_end();

    Ok(())
}

/// Pushes i32 1 if the `(ref null $Object)` in `value_local` structurally conforms to
/// `ty`, 0 otherwise — no throw, so it composes inside unions/fields/elements. Recurses
/// into object fields, array elements, tuple slots, and union members; verifies number and
/// string literal values.
///
/// `typed_ast::runtime_type_is_testable` is the shared allowlist deciding which
/// types may reach this function. `codegen::analysis::note_shape_member_names`
/// separately registers the per-name globals an arm's field scan reads. A new
/// arm must update that registration when it reads names, and may enter the
/// allowlist only if every value the type admits is one this test accepts.
///
/// `named` is the type a limit error names: the type the program wrote, where
/// `ty` is the shape it was reduced to.
pub(super) fn emit_structural_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    named: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    ctx.checking(named, || {
        emit_structural_test_inner(
            emitter,
            ctx,
            value_local,
            ty,
            &mut std::collections::BTreeSet::new(),
            None,
        )?;
        // A step's own code follows its charge, so the finished check is
        // measured again before the function can reach the engine.
        ctx.check_function_limits(emitter)
    })
}

fn emit_structural_test_inner(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    ctx.nested_validator(emitter, |emitter| {
        emit_one_structural_test(
            emitter,
            ctx,
            value_local,
            ty,
            interface_stack,
            validator_state,
        )
    })
}

/// The body of [`emit_structural_test_inner`], whose tests of the type's parts
/// go back through it.
fn emit_one_structural_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    ctx.charge_validator_step(emitter)?;
    let checkpoint = diagnostic::checkpoint(emitter, ctx);
    let i32_block = BlockType::Result(ValType::I32);
    // A refined type parameter (e.g. `T & {}`) must satisfy both its refinement
    // shape and `T`'s runtime descriptor. Test the refinement shape first so `{}`
    // rejects `null`/`undefined` before calling `T`'s descriptor.
    if let Some((original, inner)) = refined_type_param(ty) {
        emit_test_admitting_closure(emitter, ctx, value_local, inner, |emitter| {
            emit_structural_test_inner(
                emitter,
                ctx,
                value_local,
                inner,
                interface_stack,
                validator_state,
            )
        })?;
        emitter.emit_if(i32_block);
        emit_structural_test_inner(
            emitter,
            ctx,
            value_local,
            original,
            interface_stack,
            validator_state,
        )?;
        emitter.emit_else();
        emitter.instruction(Instruction::I32Const(0));
        emitter.emit_end();
    } else {
        match ty.lowered() {
            Type::Union(members) => {
                let union = diagnostic::union_start(emitter, ctx, members);
                let mut first = true;
                for m in members {
                    diagnostic::union_next(emitter, ctx);
                    emit_structural_test_inner(
                        emitter,
                        ctx,
                        value_local,
                        m,
                        interface_stack,
                        validator_state,
                    )?;
                    diagnostic::union_keep(emitter, ctx, union);
                    if first {
                        first = false;
                    } else {
                        emitter.instruction(Instruction::I32Or);
                    }
                }
                if first {
                    emitter.instruction(Instruction::I32Const(0));
                }
                diagnostic::union_end(emitter, ctx, union)?;
            }
            // Resolved intersection bases can retain compound property meets
            // (arrays, recursive interfaces, or indexed objects). Every operand
            // must accept the same value; don't erase these validator constraints.
            Type::Intersection(members) => {
                emit_intersection_members_test(
                    emitter,
                    ctx,
                    value_local,
                    members,
                    ty.is_callable_intersection(),
                    |emitter, member| {
                        emit_structural_test_inner(
                            emitter,
                            ctx,
                            value_local,
                            member,
                            interface_stack,
                            validator_state,
                        )
                    },
                )?;
            }
            Type::Null => {
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefIsNull);
            }
            Type::Undefined | Type::Void => {
                emitter.instruction(Instruction::LocalGet(value_local));
                crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
            }
            // `{}` holds every value but `null` and `undefined`.
            Type::Unknown if ty.peel().is_empty_object() => {
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefIsNull);
                emitter.instruction(Instruction::LocalGet(value_local));
                crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
                emitter.instruction(Instruction::I32Or);
                emitter.instruction(Instruction::I32Eqz);
            }
            // `object` holds every value but the primitives, `null` and `undefined`.
            Type::Unknown if matches!(ty.peel(), Type::NonPrimitive) => {
                crate::codegen::function_emitter::expr::emit_is_non_primitive(
                    emitter,
                    ctx,
                    value_local,
                    crate::codegen::function_emitter::expr::Closures::AreObjects,
                )?;
            }
            Type::Unknown => emitter.instruction(Instruction::I32Const(1)),
            Type::Number => emit_ref_test(emitter, value_local, boxed_number_idx(ctx)?),
            Type::Boolean => emit_ref_test(emitter, value_local, boxed_boolean_idx(ctx)?),
            Type::String => emit_ref_test(emitter, value_local, string_idx(ctx)?),
            Type::NumberEnum { .. } | Type::StringEnum { .. } => {
                if let Some(crate::FieldNarrowingTest::Shape(members)) =
                    ctx.ta.runtime_type_tests.get(ty.lowered())
                    && members.lowered() != ty.lowered()
                {
                    emit_structural_test_inner(
                        emitter,
                        ctx,
                        value_local,
                        members,
                        interface_stack,
                        validator_state,
                    )?;
                } else {
                    emit_representation_test(emitter, ctx, value_local, ty)?;
                }
            }
            Type::BigInt => emit_ref_test(
                emitter,
                value_local,
                ctx.symbols.bigint_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure("$BigInt intrinsic registered")
                })?,
            ),
            Type::BigIntLiteral(digits) => {
                emit_bigint_literal_test(emitter, ctx, value_local, digits)?;
            }
            Type::Uint8Array => emit_ref_test(
                emitter,
                value_local,
                ctx.symbols.uint8_array_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure("$Uint8Array intrinsic registered")
                })?,
            ),
            Type::Function { has_rest, .. } => {
                emit_function_structural_test(emitter, ctx, value_local, ty, *has_rest)?;
            }
            // Generic leaves use the caller's concrete predicate when available.
            // Legacy entry points without descriptors retain their erased checks.
            Type::TypeVar(name) | Type::GenericParam { name, .. } => {
                super::runtime_descriptors::test_parameter(emitter, ctx, name, value_local)?;
            }
            Type::NumberLiteral(n) => {
                let boxed = boxed_number_idx(ctx)?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(boxed)));
                emitter.emit_if(i32_block);
                let read_number = |emitter: &mut FunctionEmitter| {
                    emitter.instruction(Instruction::LocalGet(value_local));
                    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(boxed)));
                    emitter.instruction(Instruction::StructGet {
                        struct_type_index: boxed,
                        field_index: 1,
                    });
                };
                read_number(emitter);
                if n.0.is_nan() {
                    // An enum member may hold `NaN`, the one number that is
                    // not equal to itself.
                    read_number(emitter);
                    emitter.instruction(Instruction::F64Ne);
                } else {
                    emitter.instruction(Instruction::F64Const(n.0.into()));
                    emitter.instruction(Instruction::F64Eq);
                }
                emitter.emit_else();
                emitter.instruction(Instruction::I32Const(0));
                emitter.emit_end();
            }
            Type::BooleanLiteral(value) => {
                let boxed = boxed_boolean_idx(ctx)?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(boxed)));
                emitter.emit_if(i32_block);
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(boxed)));
                emitter.instruction(Instruction::StructGet {
                    struct_type_index: boxed,
                    field_index: 1,
                });
                emitter.instruction(Instruction::I32Const(i32::from(*value)));
                emitter.instruction(Instruction::I32Eq);
                emitter.emit_else();
                emitter.instruction(Instruction::I32Const(0));
                emitter.emit_end();
            }
            Type::TemplateLiteral { .. } => {
                let string = string_idx(ctx)?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(string)));
                emitter.emit_if(i32_block);
                emitter.instruction(Instruction::LocalGet(value_local));
                let domain = serde_json::to_string(
                    &crate::property_keys::runtime_domain(ty).map_err(|error| {
                        error.into_failure(crate::compiler_error::CompilerStage::Codegen, None)
                    })?,
                )
                .map_err(|error| {
                    crate::codegen::internal_failure(format!(
                        "could not encode template type: {error}"
                    ))
                })?;
                emit_inline_string_checked(emitter, ctx, &domain)?;
                let helper = ctx
                    .symbols
                    .prelude_member_idx("ObjectConstructor", "#matchesKeyDomain")
                    .ok_or_else(|| crate::codegen::internal_failure("template matcher imported"))?;
                emitter.instruction(Instruction::Call(helper));
                emitter.emit_else();
                emitter.instruction(Instruction::I32Const(0));
                emitter.emit_end();
            }
            Type::StringLiteral(s) => {
                let str_idx = string_idx(ctx)?;
                let intr = ctx
                    .symbols
                    .intrinsic_type_indices()
                    .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(str_idx)));
                emitter.emit_if(i32_block);
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(str_idx)));
                emitter.instruction(Instruction::StructGet {
                    struct_type_index: str_idx,
                    field_index: 1,
                });
                let raw_local = emitter.add_anonymous_local(ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(intr.raw_string),
                }))?;
                emitter.instruction(Instruction::LocalSet(raw_local));
                crate::codegen::function_emitter::json::emit_raw_string_matches_literal(
                    emitter, intr, raw_local, s,
                );
                emitter.emit_else();
                emitter.instruction(Instruction::I32Const(0));
                emitter.emit_end();
            }
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                if let Some(crate::FieldNarrowingTest::Interface(test)) =
                    ctx.ta.runtime_type_tests.get(ty.peel())
                {
                    // `ty.peel()` keeps `reduce_cast_target`'s normalized, enum-reduced
                    // `Type::Object` field checks, whereas `InterfaceRef`-only carriers
                    // such as `FunctionAny` live on the original interface's descriptor.
                    let mut augmented;
                    let test = if reduced_interface_admits_closure(ctx.ta, ty)
                        && !test
                            .non_shape_carriers
                            .contains(&crate::InterfaceCarrier::FunctionAny)
                    {
                        augmented = test.clone();
                        augmented
                            .non_shape_carriers
                            .insert(crate::InterfaceCarrier::FunctionAny);
                        &augmented
                    } else {
                        test
                    };
                    return emit_interface_test_inner(
                        emitter,
                        ctx,
                        value_local,
                        ty,
                        test,
                        interface_stack,
                        validator_state,
                    );
                }
                let shape_idx = ctx.symbols.object_shape_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure("$ObjectShape intrinsic registered")
                })?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(shape_idx)));
                emitter.emit_if(i32_block);
                let obj_local = emitter.add_anonymous_local(ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(shape_idx),
                }))?;
                emitter.instruction(Instruction::LocalGet(value_local));
                emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(shape_idx)));
                emitter.instruction(Instruction::LocalSet(obj_local));
                let field_local =
                    emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
                emitter.instruction(Instruction::I32Const(1)); // accumulator
                for ordered in diagnostic::check_order(emitter, fields) {
                    emit_field_conformance(
                        emitter,
                        ctx,
                        FieldConformanceLocals {
                            object: obj_local,
                            field: field_local,
                        },
                        ordered,
                        interface_stack,
                        validator_state,
                    )?;
                    emitter.instruction(Instruction::I32And);
                }
                // Each property must fit every signature whose key matches its name.
                for index in crate::stored_index_signatures(index, more_indexes) {
                    emit_index_conformance(
                        emitter,
                        ctx,
                        obj_local,
                        index,
                        interface_stack,
                        validator_state,
                    )?;
                    emitter.instruction(Instruction::I32And);
                }
                emitter.emit_else();
                if reduced_interface_admits_closure(ctx.ta, ty) {
                    let intr = ctx
                        .symbols
                        .intrinsic_type_indices()
                        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
                    emit_ref_test(emitter, value_local, intr.closure);
                } else {
                    emitter.instruction(Instruction::I32Const(0));
                }
                emitter.emit_end();
            }
            Type::Array(elem) => {
                emit_elements_test(
                    emitter,
                    ctx,
                    value_local,
                    elem,
                    interface_stack,
                    validator_state,
                    None,
                )?;
            }
            Type::Tuple(elems) => {
                emit_tuple_test(
                    emitter,
                    ctx,
                    value_local,
                    elems,
                    interface_stack,
                    validator_state,
                )?;
            }
            // Type operators (`keyof T`, `T[K]`, mapped, conditional and
            // types) and a utility over `T` are erased like `T`, with
            // no descriptor of their own to test against (casts to them are
            // rejected at typecheck, SUB-2152), so a read guard over one admits the
            // value. So does one codegen instantiated (`Partial<{ a: number }>` for
            // a generic class's field): it has no type table to evaluate it with.
            // An intersection with a primitive member never gets here: `lowered()`,
            // which this match is on, reads it as that primitive.
            operator if operator.is_utility_application() || operator.is_type_operator() => {
                emitter.instruction(Instruction::I32Const(1));
            }
            // Recursion back-edge: delegate to the alias's generated validator, which
            // re-enters this test on the alias body. Terminates on the finite value.
            Type::AliasRef { .. } => {
                let func_idx =
                    ctx.symbols
                        .runtime_validator_idx(ty.lowered())
                        .ok_or_else(|| {
                            crate::codegen::internal_failure(
                                "recursive runtime validator pre-allocated during discovery",
                            )
                        })?;
                emitter.instruction(Instruction::LocalGet(value_local));
                let visited = emit_validator_state(emitter, ctx, validator_state)?;
                super::runtime_descriptors::validator_environment(emitter, ctx, ty)?;
                emitter.instruction(Instruction::Call(func_idx));
                diagnostic::load_recursive(emitter, ctx, visited);
            }
            Type::InterfaceRef { .. } => emit_interface_ref_test(
                emitter,
                ctx,
                value_local,
                ty,
                interface_stack,
                validator_state,
            )?,
            // A built-in collection's type arguments are its entries' types, which
            // the check validates as an array's elements are; with none to check
            // it tests the class alone.
            Type::ClassRef { mangled, args, .. }
                if is_builtin_collection(mangled)
                    && args.iter().all(|arg| *arg == Type::Unknown) =>
            {
                let intrinsics = ctx
                    .symbols
                    .intrinsic_type_indices()
                    .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
                let (class, state) = if *mangled == crate::mangle::prelude("Map") {
                    ("Map", intrinsics.map)
                } else {
                    ("Set", intrinsics.set)
                };
                emit_builtin_state_test(emitter, ctx, value_local, class, state)?;
            }
            Type::ClassRef { mangled, args, .. }
                if *mangled == crate::mangle::prelude("Map") && args.len() == 2 =>
            {
                emit_map_carrier_test(
                    emitter,
                    ctx,
                    value_local,
                    &args[0],
                    &args[1],
                    interface_stack,
                    validator_state,
                )?;
            }
            Type::ClassRef { mangled, args, .. }
                if *mangled == crate::mangle::prelude("Set") && args.len() == 1 =>
            {
                emit_set_carrier_test(
                    emitter,
                    ctx,
                    value_local,
                    &args[0],
                    interface_stack,
                    validator_state,
                )?;
            }
            // Nominal, not structural: same-shape sibling classes canonicalize to one
            // WasmGC type, so membership is the vtable-parent walk `instanceof` uses.
            // Unreachable from `as` (class targets are rejected at typecheck); reached
            // from the narrowed-field read guard.
            Type::ClassRef { mangled, .. } => {
                let vtable_global =
                    ctx.symbols
                        .class_vtable_global_idx(mangled)
                        .ok_or_else(|| {
                            crate::codegen::internal_failure("class vtable global recorded")
                        })?;
                emitter.instruction(Instruction::LocalGet(value_local));
                cast::emit_nominal_instance_test(emitter, ctx, vtable_global)?;
                if let Some(validator) = ctx.symbols.runtime_validator_idx(ty.lowered()) {
                    emitter.emit_if(BlockType::Result(ValType::I32));
                    emitter.instruction(Instruction::LocalGet(value_local));
                    let visited = emit_validator_state(emitter, ctx, validator_state)?;
                    super::runtime_descriptors::validator_environment(emitter, ctx, ty)?;
                    emitter.instruction(Instruction::Call(validator));
                    diagnostic::load_recursive(emitter, ctx, visited);
                    emitter.emit_else();
                    emitter.instruction(Instruction::I32Const(0));
                    emitter.emit_end();
                }
            }
            // Rejected at typecheck (`unsupported_cast_target_reason`); defensive 0.
            _ => emitter.instruction(Instruction::I32Const(0)),
        }
    }
    diagnostic::finish(
        emitter,
        ctx,
        checkpoint,
        diagnostic::Tested::Value {
            ty,
            local: value_local,
        },
    )?;
    Ok(())
}

/// Whether `ty` is the `named(...)` object reduction of a weak `InterfaceRef`
/// whose runtime descriptor admits `$Closure` carriers (`FunctionAny`).
/// Plain object types and `type` aliases (`(ref $ObjectShape)` slots) are not
/// interfaces in `runtime_type_tests` and return `false`.
fn reduced_interface_admits_closure(ta: &crate::TypedAst, mut ty: &Type) -> bool {
    let mut innermost = None;
    while let Type::Alias { ty: body, .. } | Type::Refined { ty: body, .. } = ty {
        if let Type::Alias {
            mangled,
            package,
            name,
            args,
            ..
        } = ty
        {
            innermost = Some((mangled, package, name, args));
        }
        ty = body;
    }
    let Some((mangled, package, name, args)) = innermost else {
        return false;
    };
    let key = Type::InterfaceRef {
        mangled: mangled.clone(),
        package: package.clone(),
        name: name.clone(),
        args: args.clone(),
    };
    if let Some(crate::FieldNarrowingTest::Interface(test)) = ta.runtime_type_tests.get(&key) {
        return test
            .non_shape_carriers
            .contains(&crate::InterfaceCarrier::FunctionAny);
    }
    ta.runtime_type_tests.iter().any(|(k, v)| {
        matches!(
            (k, v),
            (
                Type::InterfaceRef { mangled: m, .. },
                crate::FieldNarrowingTest::Interface(test),
            ) if m == mangled
                && test
                    .non_shape_carriers
                    .contains(&crate::InterfaceCarrier::FunctionAny)
        )
    })
}

/// Pushes whether the value in `value_local` is a closure that can stand for
/// the function type `ty`. A rest closure shares the struct of its Wasm arity
/// but takes its arguments packed, and only a closure whose environment carries
/// argument metadata can have one. So a closure of the target's struct without
/// metadata passes outright for a fixed-arity target, and one that takes its
/// last argument packed passes outright for a target ending in a rest
/// parameter. `__value_defaults_fit` decides every other case.
fn emit_function_structural_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    has_rest: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let signature = crate::codegen::closures::classify(ty)?;
    let closure_struct = ctx
        .symbols
        .closure_struct_type_idx(signature)
        .ok_or_else(|| {
            crate::codegen::internal_failure("closure signature registered during analysis")
        })?;
    let target = super::closure_coercions::DefaultsFitTarget::callable_as(signature, has_rest);
    // A `void` function fits a function type returning `unknown`, as in
    // TypeScript; the cast adapts its convention.
    let returns_unknown = matches!(ty.lowered(), Type::Function { ret, .. } if matches!(ret.lowered(), Type::Unknown));
    let target = if returns_unknown {
        target.either_convention()
    } else {
        target
    };
    let fit = |emitter: &mut FunctionEmitter| {
        super::closure_coercions::emit_defaults_fit(emitter, ctx, value_local, target)
    };
    emit_ref_test(emitter, value_local, closure_struct);
    emitter.emit_if(BlockType::Result(ValType::I32));
    if has_rest {
        super::closure_coercions::emit_takes_packed_rest(
            emitter,
            ctx,
            value_local,
            closure_struct,
        )?;
        emitter.emit_else();
        emitter.instruction(Instruction::I32Const(0));
        emitter.emit_end();
        emitter.emit_if(BlockType::Result(ValType::I32));
        emitter.instruction(Instruction::I32Const(1));
        emitter.emit_else();
        fit(emitter)?;
        emitter.emit_end();
        return Ok(());
    }
    super::closure_coercions::emit_may_have_argument_metadata(
        emitter,
        ctx,
        value_local,
        closure_struct,
    )?;
    emitter.emit_if(BlockType::Result(ValType::I32));
    fit(emitter)?;
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(1));
    emitter.emit_end();
    emitter.emit_else();
    fit(emitter)?;
    emitter.emit_end();
    Ok(())
}

fn is_type_param(ty: &Type) -> bool {
    matches!(ty, Type::GenericParam { .. } | Type::TypeVar(_))
}

fn refined_type_param(ty: &Type) -> Option<(&Type, &Type)> {
    let Type::Refined {
        original,
        ty: inner,
    } = ty.without_aliases()
    else {
        return None;
    };
    is_type_param(original.peel()).then_some((original, inner))
}

/// Pushes i32 1 if `value_local` passes every member of `members`, handling
/// rest-parameter overloads inside callable intersections via
/// [`emit_callable_intersection_rest_member_test`] and delegating every other
/// member to `emit_member`. Where a member tests functions, an object member
/// that requires no property admits a closure.
fn emit_intersection_members_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    members: &[Type],
    callable_intersection: bool,
    mut emit_member: impl FnMut(
        &mut FunctionEmitter,
        &Type,
    ) -> Result<(), crate::compiler_error::CompilerFailure>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // Evaluate concrete members (such as `{}` / `null` / `undefined`) before
    // generic type-parameter descriptors, short-circuiting on the first failure.
    let ordered = members
        .iter()
        .filter(|member| !is_type_param(member.lowered()))
        .chain(
            members
                .iter()
                .filter(|member| is_type_param(member.lowered())),
        );
    let i32_block = BlockType::Result(ValType::I32);
    let a_member_tests_functions = members
        .iter()
        .any(|member| is_type_param(member.lowered()) || has_call_signature(ctx.ta, member));
    let mut emitted = 0usize;
    for member in ordered {
        if emitted > 0 {
            emitter.emit_if(i32_block);
        }
        if callable_intersection
            && let Type::Function {
                params,
                optional,
                ret,
                has_rest: true,
                ..
            } = member.lowered()
        {
            emit_callable_intersection_rest_member_test(
                emitter,
                ctx,
                value_local,
                params,
                *optional,
                ret,
            )?;
        } else if a_member_tests_functions {
            emit_test_admitting_closure(emitter, ctx, value_local, member, |emitter| {
                emit_member(emitter, member)
            })?;
        } else {
            emit_member(emitter, member)?;
        }
        emitted += 1;
    }
    if emitted == 0 {
        emitter.instruction(Instruction::I32Const(1));
    } else {
        for _ in 1..emitted {
            emitter.emit_else();
            emitter.instruction(Instruction::I32Const(0));
            emitter.emit_end();
        }
    }
    Ok(())
}

/// Whether `ty` is a function type or an interface that can be called, whose
/// test decides whether a function fits it.
pub fn has_call_signature(ta: &crate::TypedAst, ty: &Type) -> bool {
    match ta.runtime_type_tests.get(ty.lowered()) {
        Some(crate::FieldNarrowingTest::Interface(test)) => test.call.is_some(),
        _ => matches!(ty.lowered(), Type::Function { .. }),
    }
}

/// Pushes i32 1 if `value_local` passes `emit_test`, the test of `ty`, or is a
/// closure and `ty` an object type that requires no property. For one part of
/// an intersection whose other parts decide whether a function fits: an
/// object's own test rejects every closure.
fn emit_test_admitting_closure(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    emit_test: impl FnOnce(&mut FunctionEmitter) -> Result<(), crate::compiler_error::CompilerFailure>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if !every_property_may_be_absent(ctx, ty) {
        return emit_test(emitter);
    }
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    emit_ref_test(emitter, value_local, intr.closure);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::I32Const(1));
    emitter.emit_else();
    emit_test(emitter)?;
    emitter.emit_end();
    Ok(())
}

/// Whether `ty` is an object type a value with no properties of its own
/// satisfies. A `$Closure` is such a value: a function given properties by
/// `Object.assign` is a callable `$ObjectShape` instead.
fn every_property_may_be_absent(ctx: &CodegenCtx, ty: &Type) -> bool {
    let shape = match ctx.ta.runtime_type_tests.get(ty.lowered()) {
        Some(crate::FieldNarrowingTest::Interface(test)) => {
            return test.shape_allowed
                && test.call.is_none()
                && test.index.is_none()
                && test.members.values().all(property_may_be_absent);
        }
        Some(crate::FieldNarrowingTest::Shape(shape)) => shape,
        // The other tests don't list the properties; the type itself does.
        _ => ty,
    };
    matches!(shape.lowered(), Type::Object { fields, index: None, .. }
        if fields.values().all(property_may_be_absent))
}

/// Pushes i32 1 if `value_local` is a `$bigint` equal to `digits`, 0 otherwise.
fn emit_bigint_literal_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    digits: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let (expected_sign, expected_limbs) =
        crate::codegen::bigint_pool::parse_signed_decimal_limbs(digits)?;
    let expected_len = crate::codegen::wasm_u32(expected_limbs.len())?;
    let bigint_idx = ctx
        .symbols
        .bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$BigInt intrinsic registered"))?;
    let raw_bigint_idx = ctx
        .symbols
        .raw_bigint_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$rawBigInt intrinsic registered"))?;
    let i32_block = BlockType::Result(ValType::I32);

    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(bigint_idx)));
    emitter.emit_if(i32_block);

    let bigint_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(bigint_idx),
    }))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(bigint_idx)));
    emitter.instruction(Instruction::LocalTee(bigint_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: bigint_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::I32Const(expected_sign));
    emitter.instruction(Instruction::I32Eq);
    emitter.emit_if(i32_block);

    emitter.instruction(Instruction::LocalGet(bigint_local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: bigint_idx,
        field_index: 2,
    });
    if expected_limbs.is_empty() {
        // Zero has sign == 0 and length == 0; nothing further to compare.
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::I32Const(0));
        emitter.instruction(Instruction::I32Eq);
    } else {
        ctx.charge_validator_steps(emitter, u64::from(expected_len))?;
        let limbs_local = emitter.add_anonymous_local(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(raw_bigint_idx),
        }))?;
        emitter.instruction(Instruction::LocalTee(limbs_local));
        emitter.instruction(Instruction::ArrayLen);
        emitter.instruction(Instruction::I32Const(expected_len.cast_signed()));
        emitter.instruction(Instruction::I32Eq);
        emitter.emit_if(i32_block);
        emitter.instruction(Instruction::I32Const(1));
        for (index, &limb) in expected_limbs.iter().enumerate() {
            let slot = crate::codegen::wasm_u32(index)?;
            emitter.instruction(Instruction::LocalGet(limbs_local));
            emitter.instruction(Instruction::I32Const(slot.cast_signed()));
            emitter.instruction(Instruction::ArrayGet(raw_bigint_idx));
            emitter.instruction(Instruction::I64Const(limb.cast_signed()));
            emitter.instruction(Instruction::I64Eq);
            emitter.instruction(Instruction::I32And);
        }
        emitter.emit_else();
        emitter.instruction(Instruction::I32Const(0));
        emitter.emit_end();
    }

    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();

    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

/// Pushes whether `value_local` satisfies a rest-parameter overload member of
/// a callable `Type::Intersection`. Unlike a standalone `has_rest: true`
/// function slot (whose calls pass the rest arguments packed), a callable
/// intersection is erased to `$Object` and dispatched unpacked, so a rest
/// overload only requires accepting its required prefix arity
/// (`params.len() - 1 - optional`).
fn emit_callable_intersection_rest_member_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    params: &[Type],
    optional: usize,
    ret: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let required_prefix = params.len().saturating_sub(1).saturating_sub(optional);
    let prefix_sig = crate::codegen::closures::ClosureSig::of(required_prefix, ret)?;
    let target = super::closure_coercions::DefaultsFitTarget::callable_as(prefix_sig, false);
    let target = if matches!(ret.lowered(), Type::Unknown) {
        target.either_convention()
    } else {
        target
    };
    super::closure_coercions::emit_defaults_fit(emitter, ctx, value_local, target)
}

fn emit_interface_ref_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let key = ty.lowered().clone();
    if ctx.symbols.generic_runtime_validator(&key).is_some() {
        emit_validator_or_representation(emitter, ctx, value_local, ty, &key, validator_state)?;
        return Ok(());
    }
    let _: () = match ctx.ta.runtime_type_tests.get(&key) {
        Some(crate::FieldNarrowingTest::Shape(shape)) => emit_structural_test_inner(
            emitter,
            ctx,
            value_local,
            shape,
            interface_stack,
            validator_state,
        )?,
        Some(crate::FieldNarrowingTest::Interface(test)) if interface_stack.insert(key.clone()) => {
            emit_interface_test_inner(
                emitter,
                ctx,
                value_local,
                ty,
                test,
                interface_stack,
                validator_state,
            )?;
            interface_stack.remove(&key);
        }
        _ => {
            emit_validator_or_representation(emitter, ctx, value_local, ty, &key, validator_state)?;
        }
    };
    Ok(())
}

fn emit_validator_or_representation(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    key: &Type,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if let Some(func_idx) = ctx.symbols.runtime_validator_idx(key) {
        emitter.instruction(Instruction::LocalGet(value_local));
        let visited = emit_validator_state(emitter, ctx, validator_state)?;
        super::runtime_descriptors::validator_environment(emitter, ctx, key)?;
        emitter.instruction(Instruction::Call(func_idx));
        diagnostic::load_recursive(emitter, ctx, visited);
    } else {
        emit_representation_test(emitter, ctx, value_local, ty)?;
    };
    Ok(())
}

/// Validate an erased value against its declared target before casting it.
/// Mismatches become a catchable `TypeError` instead of an unchecked Wasm trap.
pub(crate) fn emit_checked_cast_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    source_ty: &Type,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    cast::emit_box(emitter, ctx, source_ty)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(scratch));
    let previous_diagnostic = emitter.cast_diagnostic.take();
    if diagnostic::has_nested_paths(target_ty) {
        diagnostic::begin(emitter, ctx);
    }
    emit_checked_value_test(emitter, ctx, scratch, target_ty)?;
    emitter.emit_if(BlockType::Result(ctx.symbols.value_type(target_ty)?));
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, target_ty)?;
    emitter.emit_else();
    emit_cast_throw(emitter, ctx, scratch, target_ty);
    emitter.emit_end();
    emitter.cast_diagnostic = previous_diagnostic;
    Ok(())
}

/// Pushes i32 1 if the `(ref null $Object)` in `scratch` is a value of
/// `target_ty`, 0 otherwise: the test behind [`emit_checked_cast_on_stack`].
fn emit_checked_value_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    // No value is a `never`. It is registered with the representation test,
    // which would accept any reference.
    if matches!(target_ty.lowered(), Type::Never) {
        emitter.instruction(Instruction::I32Const(0));
        return Ok(());
    }
    // Handle refinements, `{}`, `object`, bigint literals, and type parameters
    // before consulting `runtime_type_tests` on `target_ty.lowered()`: `{}`,
    // `object`, and `T & {}` all lower to `Type::Unknown`, and a refined
    // `T & X` or `(A & B)` lowers to `X`, which would otherwise shadow the
    // outer constraint when `X` or `unknown` has a registered shape test.
    if let Type::Refined { original, ty } = target_ty.without_aliases()
        && let Type::Intersection(members) = original.peel()
    {
        emit_all_members_test(
            emitter,
            ctx,
            scratch,
            members,
            original.is_callable_intersection(),
        )?;
        emit_checked_value_test(emitter, ctx, scratch, ty)?;
        emitter.instruction(Instruction::I32And);
        return Ok(());
    }
    if let Some((original, inner)) = refined_type_param(target_ty) {
        emit_test_admitting_closure(emitter, ctx, scratch, inner, |emitter| {
            emit_checked_value_test(emitter, ctx, scratch, inner)
        })?;
        emitter.emit_if(BlockType::Result(ValType::I32));
        emit_checked_value_test(emitter, ctx, scratch, original)?;
        emitter.emit_else();
        emitter.instruction(Instruction::I32Const(0));
        emitter.emit_end();
        return Ok(());
    }
    if target_ty.peel().is_empty_object()
        || matches!(target_ty.peel(), Type::NonPrimitive)
        || matches!(target_ty.lowered(), Type::BigIntLiteral(_))
        || is_type_param(target_ty.lowered())
    {
        return emit_structural_test(emitter, ctx, scratch, target_ty, target_ty);
    }
    match ctx.ta.runtime_type_tests.get(target_ty.lowered()) {
        Some(crate::FieldNarrowingTest::Interface(test)) => {
            emit_interface_test(emitter, ctx, scratch, target_ty, test)?;
        }
        Some(crate::FieldNarrowingTest::Shape(shape)) => {
            emit_structural_test(emitter, ctx, scratch, shape, target_ty)?;
        }
        // A value of an intersection is a value of each of its members; the
        // representation test would check only the common slot. One with a
        // primitive member (a brand, `string & { kind: "id" }`) lowers as
        // that primitive, so it is tested as the primitive below.
        _ if let Type::Intersection(members) = target_ty.lowered() => {
            emit_all_members_test(
                emitter,
                ctx,
                scratch,
                members,
                target_ty.is_callable_intersection(),
            )?;
        }
        // A function that declares fewer parameters than the target, or
        // trailing defaults, still fits when its adapter can stand for the
        // target, which the cast then builds.
        _ if matches!(target_ty.lowered(), Type::Function { .. }) => {
            emit_structural_test(emitter, ctx, scratch, target_ty, target_ty)?;
        }
        _ => emit_target_test(emitter, ctx, scratch, target_ty)?,
    }
    Ok(())
}

/// Pushes i32 1 if the value in `scratch` passes the test of every one of
/// `members`, 0 otherwise.
fn emit_all_members_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
    members: &[Type],
    callable_intersection: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_intersection_members_test(
        emitter,
        ctx,
        scratch,
        members,
        callable_intersection,
        |emitter, member| emit_checked_value_test(emitter, ctx, scratch, member),
    )
}

/// Validate an erased parameter before rebinding it to the declaration's
/// physical slot. Interface values may have host-owned carriers that cannot be
/// reconstructed structurally here (for example Temporal plain-date structs),
/// so parameters require representation safety; concrete value types retain
/// the stronger structural check.
pub(crate) fn emit_checked_parameter_cast_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    source_ty: &Type,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if !is_interface_parameter(target_ty) {
        emit_checked_cast_on_stack(emitter, ctx, source_ty, target_ty)?;
        return Ok(());
    }

    cast::emit_box(emitter, ctx, source_ty)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(scratch));
    emit_representation_test(emitter, ctx, scratch, target_ty)?;
    emitter.emit_if(BlockType::Result(ctx.symbols.value_type(target_ty)?));
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, target_ty)?;
    emitter.emit_else();
    emit_cast_throw(emitter, ctx, scratch, target_ty);
    emitter.emit_end();
    Ok(())
}

fn is_interface_parameter(ty: &Type) -> bool {
    match ty.lowered() {
        Type::InterfaceRef { .. } => true,
        Type::Union(members) => {
            let mut non_null = members
                .iter()
                .filter(|member| !matches!(member.lowered(), Type::Null | Type::Undefined));
            non_null
                .next()
                .is_some_and(|member| matches!(member.lowered(), Type::InterfaceRef { .. }))
                && non_null.next().is_none()
        }
        _ => false,
    }
}

/// Require the carrier an operation consumes, without validating its contents
/// or invoking getters. Reading a value itself does not perform this check.
pub(crate) fn emit_operation_cast_on_stack(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    source_ty: &Type,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    cast::emit_box(emitter, ctx, source_ty)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(scratch));
    // Operation checks validate only the carrier, so they have no nested path.
    let previous_diagnostic = emitter.cast_diagnostic.take();
    if matches!(target_ty.lowered(), Type::Function { .. }) {
        let signature = crate::codegen::closures::classify(target_ty.lowered())?;
        emit_representation_test(emitter, ctx, scratch, target_ty)?;
        let opposite = crate::codegen::closures::ClosureSig {
            is_void: !signature.is_void,
            ..signature
        };
        if let Some(structure) = ctx.symbols.closure_struct_type_idx(opposite) {
            emit_ref_test(emitter, scratch, structure);
            emitter.instruction(Instruction::I32Or);
        }
        emitter.emit_if(BlockType::Result(ValType::I32));
        emitter.instruction(Instruction::I32Const(1));
        emitter.emit_else();
        super::closure_coercions::emit_defaults_fit(
            emitter,
            ctx,
            scratch,
            super::closure_coercions::DefaultsFitTarget::callable_as(
                signature,
                super::closure_coercions::is_rest_function(target_ty),
            )
            .either_convention(),
        )?;
        emitter.emit_end();
    } else {
        emit_target_test(emitter, ctx, scratch, target_ty)?;
    }
    emitter.emit_if(BlockType::Result(ctx.symbols.value_type(target_ty)?));
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, target_ty)?;
    emitter.emit_else();
    emit_cast_throw(emitter, ctx, scratch, target_ty);
    emitter.emit_end();
    emitter.cast_diagnostic = previous_diagnostic;
    Ok(())
}

/// Pushes whether `value_local` holds a `target_ty`, for a target without a
/// recorded runtime test. A primitive slot (`1 | 2` is an `f64`) has no
/// reference shape to test, so its values are told apart structurally.
fn emit_target_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if matches!(
        ctx.symbols.value_type(target_ty)?,
        ValType::F64 | ValType::I32
    ) {
        emit_structural_test(emitter, ctx, value_local, target_ty, target_ty)
    } else {
        emit_representation_test(emitter, ctx, value_local, target_ty)
    }
}

/// The conservative fallback for types without a full structural validator.
/// It cannot distinguish two interface values sharing `$Object`, but it proves
/// the following representation cast safe and turns representation mismatches
/// into a catchable `TypeError` rather than a Wasm trap.
fn emit_representation_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let ValType::Ref(target) = ctx.symbols.value_type(target_ty)? else {
        return Err(crate::codegen::internal_failure(
            "representation test requires a reference type",
        ));
    };
    let allows_null = cast::target_allows_null(ctx, target_ty)?;
    if allows_null {
        emitter.instruction(Instruction::LocalGet(value_local));
        emitter.instruction(Instruction::RefIsNull);
        emitter.emit_if(BlockType::Result(ValType::I32));
        emitter.instruction(Instruction::I32Const(1));
        emitter.emit_else();
    }
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(target.heap_type));
    if allows_null {
        emitter.emit_end();
    };
    Ok(())
}

/// The read of a class field whose declaration narrows an inherited one. The
/// slot is shared with the parent's declaration, so it can hold a value this
/// declaration does not admit (spec.md §Classes) — test before casting and throw
/// a named, catchable `TypeError` instead of letting `ref.cast` raise a bare
/// `cast failure`. The raw payload slot value is on the stack.
///
/// Pushes i32 1 if the object in `obj_local` carries property `fname` at a value
/// conforming to `field`, 0 otherwise.
///
/// A data slot is read and tested. No data slot is not the same as "absent": an
/// accessor-backed property has no slot, and the value it would answer with is
/// behind a getter this must not call — a conformance predicate that runs user
/// code could throw or have side effects. The accessor slot's existence is
/// therefore accepted here; the accessor call validates its erased return at
/// the actual read. Neither slot means the property really is missing, and only
/// an optional field tolerates that.
///
/// The read counterpart is `expr::emit_object_property_read_as`, which makes the
/// same three-way distinction and calls the getter because it needs the value.
fn emit_field_conformance(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    locals: FieldConformanceLocals,
    ordered: diagnostic::OrderedField<'_>,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let (fname, field) = (ordered.name, ordered.field);
    let checkpoint = diagnostic::checkpoint(emitter, ctx);
    let parent_path = diagnostic::field(emitter, ctx, ordered);
    let i32_block = BlockType::Result(ValType::I32);
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let name_global = ctx
        .symbols
        .field_name_string_global_idx(fname)
        .ok_or_else(|| {
            crate::codegen::internal_failure(
                "per-name string global recorded for cast-target field",
            )
        })?;
    let index_local = emitter.add_anonymous_local(ValType::I32)?;
    crate::codegen::function_emitter::expr::emit_object_field_index_by_name(
        emitter,
        ctx,
        locals.object,
        name_global,
    );
    emitter.instruction(Instruction::LocalTee(index_local));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(i32_block);
    crate::codegen::function_emitter::expr::emit_field_slot_get(
        emitter,
        intrinsics,
        locals.object,
        index_local,
    );
    emitter.instruction(Instruction::LocalSet(locals.field));
    emit_structural_test_inner(
        emitter,
        ctx,
        locals.field,
        &field.ty,
        interface_stack,
        validator_state,
    )?;
    let may_be_absent = property_may_be_absent(field);
    if may_be_absent {
        emitter.instruction(Instruction::LocalGet(locals.field));
        crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
        emitter.instruction(Instruction::I32Or);
    } else {
        // A required undefined-valued property must still exist on the object.
        emitter.instruction(Instruction::LocalGet(locals.object));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: intrinsics.object_shape,
            field_index: 1,
        });
        emitter.instruction(Instruction::LocalGet(index_local));
        emitter.instruction(Instruction::ArrayGet(intrinsics.field_names));
        crate::codegen::field_names::emit_name_presence(emitter, ctx)?;
        emitter.instruction(Instruction::LocalGet(locals.field));
        crate::codegen::function_emitter::expr::emit_is_nullish(emitter, ctx)?;
        emitter.instruction(Instruction::I32Eqz);
        emitter.instruction(Instruction::I32Or);
        emitter.instruction(Instruction::I32And);
    }
    emitter.emit_else();
    let getter = crate::codegen::classes::accessor_getter_name(fname);
    if may_be_absent {
        // Absent and accessor-backed both conform, so the branch is constant.
        emitter.instruction(Instruction::I32Const(1));
    } else if crate::codegen::function_emitter::expr::accessor_branch_emittable(ctx, &getter) {
        let _ = crate::codegen::function_emitter::expr::emit_is_accessor_backed(
            emitter,
            ctx,
            locals.object,
            &getter,
            crate::AccessorKind::Get,
        )?;
    } else {
        emitter.instruction(Instruction::I32Const(0));
    }
    emitter.emit_end();
    // Reached unset only when the field itself is missing: a present value's
    // own test records what it expected.
    diagnostic::finish(
        emitter,
        ctx,
        checkpoint,
        diagnostic::Tested::Absent { ty: &field.ty },
    )?;
    diagnostic::pop(emitter, parent_path);
    Ok(())
}

pub fn emit_narrowed_field_read(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    result_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_narrowed_field_read_as(emitter, ctx, check, result_ty, result_ty)
}

/// Like [`emit_narrowed_field_read`], preserving `NonNull` enforcement even
/// when a parameterized guard upgrades `check.test` to `Shape(target)`.
pub(super) fn emit_narrowed_field_read_guarded(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    result_ty: &Type,
    enforce_non_null: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_narrowed_field_read_inner(emitter, ctx, check, result_ty, result_ty, enforce_non_null)
}

pub(crate) fn emit_narrowed_field_read_as(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    result_ty: &Type,
    check_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let enforce_non_null = matches!(check.test, crate::FieldNarrowingTest::NonNull);
    emit_narrowed_field_read_inner(emitter, ctx, check, result_ty, check_ty, enforce_non_null)
}

/// Checks a narrowed class field value read through a structural view: accepts
/// any value legal under the runtime class's `declared_ty` (even when the view
/// was control-flow narrowed to a smaller subset) OR under `view_ty` (when the
/// structural view itself is wider than `declared_ty`, such as a base interface).
pub(crate) fn emit_narrowed_field_read_as_either(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    result_ty: &Type,
    declared_ty: &Type,
    view_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    if declared_ty.peel() == view_ty.peel() {
        return emit_narrowed_field_read_as(emitter, ctx, check, result_ty, declared_ty);
    }
    let result_val = ctx.symbols.value_type(result_ty)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(scratch));
    let enforce_non_null = matches!(check.test, crate::FieldNarrowingTest::NonNull);
    let previous_diagnostic = emitter.cast_diagnostic.take();
    emit_narrowed_field_validity(
        emitter,
        ctx,
        check,
        scratch,
        result_ty,
        declared_ty,
        enforce_non_null,
    )?;
    emitter.cast_diagnostic = previous_diagnostic;
    emitter.emit_if(BlockType::Result(result_val));
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, result_ty)?;
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(scratch));
    emit_narrowed_field_read_inner(emitter, ctx, check, result_ty, view_ty, enforce_non_null)?;
    emitter.emit_end();
    Ok(())
}

fn emit_narrowed_field_read_inner(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    result_ty: &Type,
    check_ty: &Type,
    enforce_non_null: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let result_val = ctx.symbols.value_type(result_ty)?;
    let scratch = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(scratch));
    let test = select_narrowed_field_test(ctx, check, check_ty);
    // Representation and null checks cannot descend to a nested location.
    // Keep ordinary property reads free of unused diagnostic state.
    let previous_diagnostic = emitter.cast_diagnostic.take();
    let nested_check = match test {
        crate::FieldNarrowingTest::Shape(ty) => diagnostic::has_nested_paths(ty),
        crate::FieldNarrowingTest::Interface(_) => true,
        _ => false,
    };
    if nested_check {
        diagnostic::begin(emitter, ctx);
    }
    emit_narrowed_field_validity_with_test(
        emitter,
        ctx,
        test,
        scratch,
        result_ty,
        check_ty,
        enforce_non_null,
    )?;
    emitter.emit_if(BlockType::Result(result_val));
    emitter.instruction(Instruction::LocalGet(scratch));
    cast::emit_cast_to(emitter, ctx, result_ty)?;
    emitter.emit_else();
    emit_inline_string(emitter, ctx, &check.message);
    diagnostic::append_failure(emitter, ctx);
    emit_type_error_from_message(emitter, ctx);
    emitter.emit_end();
    emitter.cast_diagnostic = previous_diagnostic;
    Ok(())
}

fn select_narrowed_field_test<'a>(
    ctx: &'a CodegenCtx,
    check: &'a crate::FieldNarrowingCheck,
    check_ty: &Type,
) -> &'a crate::FieldNarrowingTest {
    // Prefer the concrete read-time descriptor. `runtime_type_tests` is keyed
    // by `ty.peel()` (not `ty.lowered()`), keeping `{}` and `object` distinct
    // from `unknown`. Imported legacy declarations fall back to their recorded test.
    let runtime_test = ctx.ta.runtime_type_tests.get(check_ty.peel());
    if check
        .minimal_test_target
        .as_ref()
        .is_some_and(|target| target.peel() == check_ty.peel())
    {
        if matches!(check.test, crate::FieldNarrowingTest::NonNull) {
            &check.test
        } else {
            &crate::FieldNarrowingTest::Representation
        }
    } else {
        match runtime_test {
            Some(crate::FieldNarrowingTest::Representation)
                if !matches!(&check.test, crate::FieldNarrowingTest::Representation) =>
            {
                &check.test
            }
            Some(test) => test,
            None => &check.test,
        }
    }
}

fn emit_narrowed_field_validity(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    check: &crate::FieldNarrowingCheck,
    scratch: u32,
    result_ty: &Type,
    check_ty: &Type,
    enforce_non_null: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let test = select_narrowed_field_test(ctx, check, check_ty);
    emit_narrowed_field_validity_with_test(
        emitter,
        ctx,
        test,
        scratch,
        result_ty,
        check_ty,
        enforce_non_null,
    )
}

fn emit_narrowed_field_validity_with_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    test: &crate::FieldNarrowingTest,
    scratch: u32,
    result_ty: &Type,
    check_ty: &Type,
    enforce_non_null: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match test {
        crate::FieldNarrowingTest::NonNull => {
            if !emit_non_null_test(emitter, ctx, scratch, check_ty, result_ty)?.emitted {
                emitter.instruction(Instruction::I32Const(1));
            }
        }
        crate::FieldNarrowingTest::Shape(shape) => {
            emit_structural_test(emitter, ctx, scratch, shape, check_ty)?;
            // When the narrowing originated from `NonNull`, also AND in its
            // semantic null/undefined check so erased shapes (such as utility
            // applications or partially-erased intersections) cannot bypass
            // null/undefined rejection while keeping any descriptor checks on
            // `shape` intact.
            let rejected_null = if enforce_non_null {
                let outcome = emit_non_null_test(emitter, ctx, scratch, check_ty, result_ty)?;
                if outcome.emitted {
                    emitter.instruction(Instruction::I32And);
                }
                outcome.rejected_null
            } else {
                false
            };
            // `emit_cast_to` lifts to non-null for every target it does not admit
            // a null for, so those are exactly the targets a `null` in the slot
            // would trap on.
            if !rejected_null
                && (!cast::target_allows_null(ctx, check_ty)?
                    || !cast::target_allows_null(ctx, result_ty)?)
            {
                emit_is_non_null(emitter, scratch);
                emitter.instruction(Instruction::I32And);
            }
        }
        crate::FieldNarrowingTest::Interface(test) => {
            emit_interface_test(emitter, ctx, scratch, check_ty, test)?;
        }
        crate::FieldNarrowingTest::Substituted => {
            emit_representation_test(emitter, ctx, scratch, check_ty)?;
        }
        crate::FieldNarrowingTest::Representation => {
            emit_representation_test(emitter, ctx, scratch, check_ty)?;
        }
    }
    Ok(())
}

struct NonNullTestOutcome {
    emitted: bool,
    rejected_null: bool,
}

/// Emits the semantic null/undefined check for `FieldNarrowingTest::NonNull`
/// when `check_ty` (or a tighter `result_ty`) rejects `null` and/or `undefined`.
/// Returns `emitted: false` when both `null` and `undefined` are admitted.
fn emit_non_null_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
    check_ty: &Type,
    result_ty: &Type,
) -> Result<NonNullTestOutcome, crate::compiler_error::CompilerFailure> {
    let nullish = super::type_nullish::nullish_set(ctx, check_ty)?;
    let result_nullish = (result_ty != check_ty)
        .then(|| super::type_nullish::nullish_set(ctx, result_ty))
        .transpose()?;
    let allows_null = nullish.allows_null()
        && result_nullish.is_none_or(super::type_nullish::NullishSet::allows_null)
        && cast::target_allows_null(ctx, result_ty)?;
    let allows_undefined = nullish.allows_undefined()
        && result_nullish.is_none_or(super::type_nullish::NullishSet::allows_undefined);
    match (allows_null, allows_undefined) {
        (true, true) => Ok(NonNullTestOutcome {
            emitted: false,
            rejected_null: false,
        }),
        (false, true) => {
            emit_is_non_null(emitter, scratch);
            Ok(NonNullTestOutcome {
                emitted: true,
                rejected_null: true,
            })
        }
        (true, false) => {
            emitter.instruction(Instruction::LocalGet(scratch));
            crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
            emitter.instruction(Instruction::I32Eqz);
            Ok(NonNullTestOutcome {
                emitted: true,
                rejected_null: false,
            })
        }
        (false, false) => {
            emitter.instruction(Instruction::LocalGet(scratch));
            crate::codegen::function_emitter::expr::emit_is_nullish(emitter, ctx)?;
            emitter.instruction(Instruction::I32Eqz);
            Ok(NonNullTestOutcome {
                emitted: true,
                rejected_null: true,
            })
        }
    }
}

/// `ty` is the type `test` checks, named if the check exhausts its step limit.
fn emit_interface_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    test: &crate::InterfaceNarrowingTest,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    ctx.checking(ty, || {
        emit_interface_test_inner(
            emitter,
            ctx,
            value_local,
            ty,
            test,
            &mut std::collections::BTreeSet::new(),
            None,
        )?;
        ctx.check_function_limits(emitter)
    })
}

fn emit_interface_test_inner(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    ty: &Type,
    test: &crate::InterfaceNarrowingTest,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    ctx.charge_validator_step(emitter)?;
    let checkpoint = diagnostic::checkpoint(emitter, ctx);
    if test.nullable || test.undefined {
        emitter.instruction(Instruction::LocalGet(value_local));
        if test.nullable && test.undefined {
            crate::codegen::function_emitter::expr::emit_is_nullish(emitter, ctx)?;
        } else if test.undefined {
            crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
        } else {
            emitter.instruction(Instruction::RefIsNull);
        }
        emitter.emit_if(BlockType::Result(ValType::I32));
        emitter.instruction(Instruction::I32Const(1));
        emitter.emit_else();
    }

    if !test.shape_allowed {
        emit_non_shape_interface_test(
            emitter,
            ctx,
            value_local,
            test,
            interface_stack,
            validator_state,
        )?;
        if test.nullable || test.undefined {
            emitter.emit_end();
        }
        return Ok(());
    }

    // A `Map` or `Set` is a class instance, so it has the `$ObjectShape`
    // header, but where the target admits a collection it is judged by its
    // entries alone: its methods alone would satisfy an `Iterable<T>`.
    let collection_carriers = has_collection_carrier(test);
    if collection_carriers {
        emit_builtin_instance_test(
            emitter,
            ctx,
            value_local,
            crate::codegen::classes::PreludeClass::Root("Map"),
        )?;
        emit_builtin_instance_test(
            emitter,
            ctx,
            value_local,
            crate::codegen::classes::PreludeClass::Root("Set"),
        )?;
        emitter.instruction(Instruction::I32Or);
        emitter.emit_if(BlockType::Result(ValType::I32));
        emit_non_shape_interface_test(
            emitter,
            ctx,
            value_local,
            test,
            interface_stack,
            validator_state,
        )?;
        emitter.emit_else();
    }
    let shape_idx = ctx
        .symbols
        .object_shape_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$ObjectShape intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(shape_idx)));
    emitter.emit_if(BlockType::Result(ValType::I32));
    let object_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(shape_idx),
    }))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(shape_idx)));
    emitter.instruction(Instruction::LocalSet(object_local));
    let field_local = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::I32Const(1));
    // A shape satisfies a call signature only as a hybrid, which holds the
    // function it runs.
    if test.call.is_some() {
        let hybrid_idx = ctx
            .symbols
            .intrinsic_type_indices()
            .ok_or_else(|| crate::codegen::internal_failure("intrinsic types registered"))?
            .callable_shape;
        emitter.instruction(Instruction::LocalGet(value_local));
        emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(hybrid_idx)));
        emitter.instruction(Instruction::I32And);
    }
    for ordered in diagnostic::check_order(emitter, &test.members) {
        let (name, field) = (ordered.name, ordered.field);
        if test.methods.contains(name) {
            let parent_path = diagnostic::field(emitter, ctx, ordered);
            let name_global = ctx
                .symbols
                .field_name_string_global_idx(name)
                .ok_or_else(|| {
                    crate::codegen::internal_failure("interface narrowing method name registered")
                })?;
            crate::codegen::function_emitter::expr::emit_object_field_read_by_name(
                emitter,
                ctx,
                object_local,
                name_global,
            );
            emitter.instruction(Instruction::LocalSet(field_local));
            emit_structural_test_inner(
                emitter,
                ctx,
                field_local,
                &field.ty,
                interface_stack,
                validator_state,
            )?;
            diagnostic::pop(emitter, parent_path);
        } else {
            emit_field_conformance(
                emitter,
                ctx,
                FieldConformanceLocals {
                    object: object_local,
                    field: field_local,
                },
                ordered,
                interface_stack,
                validator_state,
            )?;
        }
        emitter.instruction(Instruction::I32And);
    }
    for index in crate::stored_index_signatures(&test.index, &test.more_indexes) {
        emit_index_conformance(
            emitter,
            ctx,
            object_local,
            index,
            interface_stack,
            validator_state,
        )?;
        emitter.instruction(Instruction::I32And);
    }
    // A direct-dispatch interface may use `$ObjectShape` only as an inert
    // receiver carrier (`InterfaceCarrier::ObjectShape`; no prelude interface
    // does now); its methods are host imports, not payload slots. Admit those
    // exact carriers alongside ordinary structural conformance.
    emit_non_shape_interface_test(
        emitter,
        ctx,
        value_local,
        test,
        interface_stack,
        validator_state,
    )?;
    emitter.instruction(Instruction::I32Or);
    emitter.emit_else();
    emit_non_shape_interface_test(
        emitter,
        ctx,
        value_local,
        test,
        interface_stack,
        validator_state,
    )?;
    emitter.emit_end();
    if collection_carriers {
        emitter.emit_end();
    }

    if test.nullable || test.undefined {
        emitter.emit_end();
    }
    diagnostic::finish(
        emitter,
        ctx,
        checkpoint,
        diagnostic::Tested::Value {
            ty,
            local: value_local,
        },
    )?;
    Ok(())
}

fn emit_non_shape_interface_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    test: &crate::InterfaceNarrowingTest,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    use crate::InterfaceCarrier;

    let matches_any = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(matches_any));
    for carrier in &test.non_shape_carriers {
        let intr = ctx
            .symbols
            .intrinsic_type_indices()
            .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
        match carrier {
            InterfaceCarrier::ArrayAny => emit_structural_test_inner(
                emitter,
                ctx,
                value_local,
                &Type::Array(Box::new(Type::Unknown)),
                interface_stack,
                validator_state,
            )?,
            InterfaceCarrier::Array(ty) | InterfaceCarrier::Function(ty) => {
                emit_structural_test_inner(
                    emitter,
                    ctx,
                    value_local,
                    ty,
                    interface_stack,
                    validator_state,
                )?;
            }
            InterfaceCarrier::FunctionAny => {
                emit_ref_test(emitter, value_local, intr.closure);
            }
            InterfaceCarrier::Number => emit_ref_test(emitter, value_local, boxed_number_idx(ctx)?),
            InterfaceCarrier::Boolean => {
                emit_ref_test(emitter, value_local, boxed_boolean_idx(ctx)?);
            }
            InterfaceCarrier::String => emit_ref_test(emitter, value_local, string_idx(ctx)?),
            InterfaceCarrier::BigInt => emit_ref_test(emitter, value_local, intr.bigint),
            InterfaceCarrier::Uint8Array => emit_ref_test(emitter, value_local, intr.uint8_array),
            InterfaceCarrier::MapAny => {
                emit_builtin_instance_test(
                    emitter,
                    ctx,
                    value_local,
                    crate::codegen::classes::PreludeClass::Root("Map"),
                )?;
            }
            InterfaceCarrier::Map(key, value) => {
                emit_map_carrier_test(
                    emitter,
                    ctx,
                    value_local,
                    key,
                    value,
                    interface_stack,
                    validator_state,
                )?;
            }
            InterfaceCarrier::SetAny => {
                emit_builtin_instance_test(
                    emitter,
                    ctx,
                    value_local,
                    crate::codegen::classes::PreludeClass::Root("Set"),
                )?;
            }
            InterfaceCarrier::Set(element) => {
                emit_set_carrier_test(
                    emitter,
                    ctx,
                    value_local,
                    element,
                    interface_stack,
                    validator_state,
                )?;
            }
            InterfaceCarrier::RegExpMatch => {
                emit_regexp_array_test(emitter, ctx, value_local, true, validator_state)?;
                emit_ref_test(emitter, value_local, intr.regex_match_box);
                emitter.instruction(Instruction::I32And);
            }
            InterfaceCarrier::RegExpMatchArray => {
                emit_regexp_array_test(emitter, ctx, value_local, false, validator_state)?;
            }
            InterfaceCarrier::RegExp
            | InterfaceCarrier::TemporalInstant
            | InterfaceCarrier::TemporalDuration
            | InterfaceCarrier::TemporalZonedDateTime
            | InterfaceCarrier::TemporalPlainDate
            | InterfaceCarrier::TemporalPlainTime
            | InterfaceCarrier::TemporalPlainDateTime
            | InterfaceCarrier::TemporalPlainYearMonth
            | InterfaceCarrier::TemporalPlainMonthDay => {
                let class = carrier_class(carrier).ok_or_else(|| {
                    crate::codegen::internal_failure("a class carrier names its class")
                })?;
                emit_builtin_instance_test(emitter, ctx, value_local, class)?;
            }
            InterfaceCarrier::ObjectShape => {
                emit_ref_test(emitter, value_local, intr.object_shape);
            }
            InterfaceCarrier::Url => emit_ref_test(emitter, value_local, intr.url),
            InterfaceCarrier::FsStat => emit_ref_test(emitter, value_local, intr.fs_stat),
            InterfaceCarrier::FsPeek => emit_ref_test(emitter, value_local, intr.fs_peek),
            InterfaceCarrier::FsDirEntry => emit_ref_test(emitter, value_local, intr.fs_dir_entry),
            InterfaceCarrier::FsInfo => emit_ref_test(emitter, value_local, intr.fs_info),
            InterfaceCarrier::FsMountInfo => {
                emit_ref_test(emitter, value_local, intr.fs_mount_info);
            }
            InterfaceCarrier::FsFileWriter => {
                emit_ref_test(emitter, value_local, intr.fs_file_writer);
            }
            InterfaceCarrier::HttpResponse => {
                emit_ref_test(emitter, value_local, intr.http_response);
            }
            InterfaceCarrier::HttpDownloadResult => {
                emit_ref_test(emitter, value_local, intr.http_download_result);
            }
            InterfaceCarrier::SessionEntry => {
                emit_ref_test(emitter, value_local, intr.session_entry);
            }
            InterfaceCarrier::SessionPage => emit_ref_test(emitter, value_local, intr.session_page),
        }
        emitter.instruction(Instruction::LocalGet(matches_any));
        emitter.instruction(Instruction::I32Or);
        emitter.instruction(Instruction::LocalSet(matches_any));
    }
    emitter.instruction(Instruction::LocalGet(matches_any));
    Ok(())
}

/// The whole match, captures and named groups remain mutable through widened
/// aliases, so a checked cast validates their contents even on a branded result.
/// Tests the match carrier's own fields (`groups`, and `index`/`input` when
/// `require_exec_metadata` holds for `RegExpExecArray`), independent of which
/// members the target interface declares.
fn emit_regexp_array_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    require_exec_metadata: bool,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_structural_test_inner(
        emitter,
        ctx,
        value_local,
        &Type::Array(Box::new(Type::regexp_element())),
        &mut std::collections::BTreeSet::new(),
        validator_state,
    )?;
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    // The successful element test establishes the array carrier. Nothing calls
    // guest code between that test and these length/storage reads.
    emitter.emit_if(BlockType::Result(ValType::I32));
    emit_regexp_whole_match_test(emitter, ctx, value_local)?;
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    emit_ref_test(emitter, value_local, intr.regex_match_box);
    emitter.emit_if(BlockType::Result(ValType::I32));
    let flags = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intr.regex_match_box,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.regex_match_box,
        field_index: 6,
    });
    emitter.instruction(Instruction::LocalTee(flags));
    emitter.instruction(Instruction::I32Const(4));
    emitter.instruction(Instruction::I32And);
    let groups_local = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.emit_if(BlockType::Result(scratch_object_ty(object_idx_of(ctx)?)));
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intr.regex_match_box,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.regex_match_box,
        field_index: 5,
    });
    emitter.emit_else();
    super::function_emitter::expr::emit_undefined(emitter, ctx)?;
    emitter.emit_end();
    emitter.instruction(Instruction::LocalSet(groups_local));
    let groups_ty = crate::runtime::prelude::regex::groups_type();
    emit_structural_test_inner(
        emitter,
        ctx,
        groups_local,
        &groups_ty,
        &mut std::collections::BTreeSet::new(),
        validator_state,
    )?;
    // Exec results require index (bit 1) and input (bit 2); MatchArray permits their absence.
    if require_exec_metadata {
        const EXEC_REQUIRED_METADATA: i32 = 1 | 2;
        emitter.instruction(Instruction::LocalGet(flags));
        emitter.instruction(Instruction::I32Const(EXEC_REQUIRED_METADATA));
        emitter.instruction(Instruction::I32And);
        emitter.instruction(Instruction::I32Const(EXEC_REQUIRED_METADATA));
        emitter.instruction(Instruction::I32Eq);
        emitter.instruction(Instruction::I32And);
    }
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(1));
    emitter.emit_end();
    emitter.instruction(Instruction::I32And);
    Ok(())
}

/// Called only after the array carrier and its elements have been validated.
fn emit_regexp_whole_match_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let array_idx = ctx
        .symbols
        .array_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$Array intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 2,
    });
    // A nonempty logical array has a backing slot zero. Check before loading it
    // so empty/truncated arrays fail the cast instead of trapping on the read.
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::ArrayGet(intr.raw_array));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(string_idx(
        ctx,
    )?)));
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

/// Whether `class` is a built-in collection (`classes::BUILTIN_COLLECTIONS`).
fn is_builtin_collection(class: &crate::MangledName) -> bool {
    crate::codegen::classes::BUILTIN_COLLECTIONS
        .iter()
        .any(|name| *class == crate::mangle::prelude(name))
}

/// `ty` with a built-in collection's type arguments erased to `unknown`: the
/// check of a value whose entries its static type already fixes, such as the
/// collection a `Map#set` returns, which tests the class without walking every
/// entry.
pub(crate) fn erase_builtin_collection_args(ty: &Type) -> Option<Type> {
    match ty.lowered() {
        Type::ClassRef {
            mangled,
            package,
            name,
            args,
        } if is_builtin_collection(mangled) => Some(Type::ClassRef {
            mangled: mangled.clone(),
            package: package.clone(),
            name: name.clone(),
            args: vec![Type::Unknown; args.len()],
        }),
        _ => None,
    }
}

/// Whether the test admits a `Map` or a `Set` carrier.
pub(crate) fn has_collection_carrier(test: &crate::InterfaceNarrowingTest) -> bool {
    test.non_shape_carriers.iter().any(|carrier| {
        matches!(
            carrier,
            crate::InterfaceCarrier::Map(..)
                | crate::InterfaceCarrier::MapAny
                | crate::InterfaceCarrier::Set(_)
                | crate::InterfaceCarrier::SetAny
        )
    })
}

/// The prelude class a carrier is the nominal test of, `instanceof` that
/// class: `RegExp` and the Temporal classes, whose carriers stay in the
/// contract though a front end tests the classes with `InstanceOf`.
pub(crate) fn carrier_class(
    carrier: &crate::InterfaceCarrier,
) -> Option<crate::codegen::classes::PreludeClass> {
    use crate::InterfaceCarrier;
    use crate::codegen::classes::PreludeClass;
    Some(match carrier {
        InterfaceCarrier::RegExp => PreludeClass::Root("RegExp"),
        InterfaceCarrier::TemporalInstant => PreludeClass::Member("Temporal", "Instant"),
        InterfaceCarrier::TemporalDuration => PreludeClass::Member("Temporal", "Duration"),
        InterfaceCarrier::TemporalZonedDateTime => {
            PreludeClass::Member("Temporal", "ZonedDateTime")
        }
        InterfaceCarrier::TemporalPlainDate => PreludeClass::Member("Temporal", "PlainDate"),
        InterfaceCarrier::TemporalPlainTime => PreludeClass::Member("Temporal", "PlainTime"),
        InterfaceCarrier::TemporalPlainDateTime => {
            PreludeClass::Member("Temporal", "PlainDateTime")
        }
        InterfaceCarrier::TemporalPlainYearMonth => {
            PreludeClass::Member("Temporal", "PlainYearMonth")
        }
        InterfaceCarrier::TemporalPlainMonthDay => {
            PreludeClass::Member("Temporal", "PlainMonthDay")
        }
        _ => return None,
    })
}

/// Whether the value is an instance of the prelude class `class` (`Map`,
/// `Set`, `RegExp`, `Temporal.*`) or a subclass: the nominal `instanceof` walk.
fn emit_builtin_instance_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    class: crate::codegen::classes::PreludeClass,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let mangled = class.mangled();
    let vtable = ctx
        .symbols
        .class_vtable_global_idx(&mangled)
        .ok_or_else(|| {
            crate::codegen::internal_failure(format!(
                "the `{mangled}` class is imported for its test"
            ))
        })?;
    emitter.instruction(Instruction::LocalGet(value_local));
    crate::codegen::function_emitter::cast::emit_nominal_instance_test(emitter, ctx, vtable)
}

/// The value's internal slot (`[[MapData]]`, `[[SetData]]`): payload slot 0.
/// Run only on an instance of the class.
fn emit_builtin_state(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        intr.object_shape,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.object_shape,
        field_index: 2,
    });
    emitter.instruction(Instruction::I32Const(
        crate::runtime::host_class::STATE_SLOT as i32,
    ));
    emitter.instruction(Instruction::ArrayGet(intr.object_fields));
    Ok(())
}

/// Whether the value is an instance of `class` whose internal slot holds its
/// state (`state_type`): the constructor ran.
fn emit_builtin_state_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    class: &'static str,
    state_type: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_builtin_instance_test(
        emitter,
        ctx,
        value_local,
        crate::codegen::classes::PreludeClass::Root(class),
    )?;
    emitter.emit_if(BlockType::Result(ValType::I32));
    emit_builtin_state(emitter, ctx, value_local)?;
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(state_type)));
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

fn emit_set_carrier_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    element: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    emit_builtin_state_test(emitter, ctx, value_local, "Set", intr.set)?;
    emitter.emit_if(BlockType::Result(ValType::I32));
    let backing = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.set),
    }))?;
    let elements = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    }))?;
    let order = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_index_array),
    }))?;
    emit_builtin_state(emitter, ctx, value_local)?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(intr.set)));
    emitter.instruction(Instruction::LocalTee(backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.set,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(elements));
    emitter.instruction(Instruction::LocalGet(backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.set,
        field_index: 3,
    });
    emitter.instruction(Instruction::LocalSet(order));
    emit_ordered_collection_members_test(
        emitter,
        ctx,
        CollectionStorage {
            backing,
            backing_type: intr.set,
            order_len_field: 4,
            order,
        },
        &[(elements, element)],
        interface_stack,
        validator_state,
    )?;
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

fn emit_map_carrier_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    key: &Type,
    value: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    emit_builtin_state_test(emitter, ctx, value_local, "Map", intr.map)?;
    emitter.emit_if(BlockType::Result(ValType::I32));
    let backing = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.map),
    }))?;
    let keys = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    }))?;
    let values = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    }))?;
    let order = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_index_array),
    }))?;
    emit_builtin_state(emitter, ctx, value_local)?;
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(intr.map)));
    emitter.instruction(Instruction::LocalTee(backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.map,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(keys));
    emitter.instruction(Instruction::LocalGet(backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.map,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(values));
    emitter.instruction(Instruction::LocalGet(backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: intr.map,
        field_index: 4,
    });
    emitter.instruction(Instruction::LocalSet(order));
    emit_ordered_collection_members_test(
        emitter,
        ctx,
        CollectionStorage {
            backing,
            backing_type: intr.map,
            order_len_field: 5,
            order,
        },
        &[(keys, key), (values, value)],
        interface_stack,
        validator_state,
    )?;
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

fn emit_ordered_collection_members_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    storage: CollectionStorage,
    payloads: &[(u32, &Type)],
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let acc = emitter.add_anonymous_local(ValType::I32)?;
    let cursor = emitter.add_anonymous_local(ValType::I32)?;
    let slot = emitter.add_anonymous_local(ValType::I32)?;
    let member = emitter.add_anonymous_local(scratch_object_ty(intr.object))?;
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::LocalSet(acc));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(cursor));
    emitter.emit_block(BlockType::Empty);
    emitter.emit_loop(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(cursor));
    emitter.instruction(Instruction::LocalGet(storage.backing));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: storage.backing_type,
        field_index: storage.order_len_field,
    });
    emitter.instruction(Instruction::I32GeU);
    emitter.instruction(Instruction::BrIf(1));
    emitter.instruction(Instruction::LocalGet(storage.order));
    emitter.instruction(Instruction::LocalGet(cursor));
    emitter.instruction(Instruction::ArrayGet(intr.raw_index_array));
    emitter.instruction(Instruction::LocalTee(slot));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::I32GeS);
    emitter.emit_if(BlockType::Empty);
    for (position, (payload, ty)) in payloads.iter().enumerate() {
        let parent_path = diagnostic::index(emitter, ctx, cursor);
        let member_path = diagnostic::entry_part(
            emitter,
            ctx,
            if payloads.len() == 1 || position == 1 {
                "value"
            } else {
                "key"
            },
        );
        emitter.instruction(Instruction::LocalGet(*payload));
        emitter.instruction(Instruction::LocalGet(slot));
        emitter.instruction(Instruction::ArrayGet(intr.raw_array));
        emitter.instruction(Instruction::LocalSet(member));
        emitter.instruction(Instruction::LocalGet(acc));
        emit_structural_test_inner(emitter, ctx, member, ty, interface_stack, validator_state)?;
        diagnostic::pop(emitter, member_path);
        diagnostic::pop(emitter, parent_path);
        emitter.instruction(Instruction::I32And);
        emitter.instruction(Instruction::LocalSet(acc));
    }
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(cursor));
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::I32Add);
    emitter.instruction(Instruction::LocalSet(cursor));
    emitter.instruction(Instruction::Br(0));
    emitter.emit_end();
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(acc));
    Ok(())
}

fn emit_validator_state(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    validator_state: Option<ValidatorState>,
) -> Result<u32, crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| super::internal_failure("intrinsic types are not declared"))?;
    let visited = if let Some(state) = validator_state {
        state.visited
    } else {
        let local = emitter.add_anonymous_local(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(intr.raw_array),
        }))?;
        emitter.instruction(Instruction::I32Const(
            RECURSIVE_VALIDATOR_CAPACITY * 2 + diagnostic::SLOTS,
        ));
        emitter.instruction(Instruction::ArrayNewDefault(intr.raw_array));
        emitter.instruction(Instruction::LocalSet(local));
        local
    };
    diagnostic::save_recursive(emitter, ctx, visited)?;
    emitter.instruction(Instruction::LocalGet(visited));
    if let Some(state) = validator_state {
        emitter.instruction(Instruction::LocalGet(state.validator_ids));
        emitter.instruction(Instruction::LocalGet(state.depth));
        emitter.instruction(Instruction::I32Const(1));
        emitter.instruction(Instruction::I32Add);
    } else {
        emitter.instruction(Instruction::I32Const(RECURSIVE_VALIDATOR_CAPACITY));
        emitter.instruction(Instruction::ArrayNewDefault(intr.raw_index_array));
        emitter.instruction(Instruction::I32Const(0));
    }
    Ok(visited)
}

/// Body of a recursive runtime validator:
/// `(ref null $Object, ref $rawArray visited, ref $rawIndexArray ids, i32 depth, ref $ObjectFields types) -> i32`.
/// A `(value, validator)` pair already present on the active recursion path
/// closes a valid cycle without conflating mutually recursive shapes.
/// The fixed-capacity path rejects an implausibly deep acyclic graph rather than
/// overflowing the Wasm stack or accepting an unchecked tail.
pub(crate) fn emit_runtime_validator_body(
    ctx: &CodegenCtx,
    key: &Type,
    body: &Type,
    rejects_polymorphic_edge: bool,
    validator_id: i32,
) -> Result<Function, crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let object_idx = intr.object;
    let object_ref_null = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(object_idx),
    });
    let raw_array_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    });
    let raw_index_array_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_index_array),
    });
    let ident = |name: &str| Ident {
        name: name.to_string(),
        span: Span::at(ctx.file),
    };
    let mut emitter = FunctionEmitter::new(
        ctx,
        &[
            (ident("v"), object_ref_null),
            (ident("visited"), raw_array_ref),
            (ident("validator_ids"), raw_index_array_ref),
            (ident("depth"), ValType::I32),
            (
                ident("types"),
                super::runtime_descriptors::environment_type(ctx.symbols)?,
            ),
        ],
    )?;
    super::runtime_descriptors::bind(
        &mut emitter,
        &super::runtime_descriptors::parameters(key),
        4,
    )?;
    if rejects_polymorphic_edge {
        emitter.instruction(Instruction::I32Const(0));
        return emitter.build();
    }
    diagnostic::enter_recursive(&mut emitter, ctx);
    let checkpoint = diagnostic::checkpoint(&mut emitter, ctx);
    let parameters = super::runtime_descriptors::parameters(key);
    let seen = emitter.add_anonymous_local(ValType::I32)?;
    let index = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(seen));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(index));
    emitter.emit_block(BlockType::Empty);
    emitter.emit_loop(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(index));
    emitter.instruction(Instruction::LocalGet(3));
    emitter.instruction(Instruction::I32GeU);
    emitter.instruction(Instruction::BrIf(1));
    emitter.instruction(Instruction::LocalGet(1));
    emitter.instruction(Instruction::LocalGet(index));
    emitter.instruction(Instruction::I32Const(2));
    emitter.instruction(Instruction::I32Mul);
    emitter.instruction(Instruction::ArrayGet(intr.raw_array));
    emitter.instruction(Instruction::LocalGet(0));
    emitter.instruction(Instruction::RefEq);
    emitter.instruction(Instruction::LocalGet(2));
    emitter.instruction(Instruction::LocalGet(index));
    emitter.instruction(Instruction::ArrayGet(intr.raw_index_array));
    emitter.instruction(Instruction::I32Const(validator_id));
    emitter.instruction(Instruction::I32Eq);
    emitter.instruction(Instruction::I32And);
    emitter.emit_if(BlockType::Empty);
    emit_same_validator_environment(&mut emitter, ctx, index, parameters.len())?;
    emitter.instruction(Instruction::LocalSet(seen));
    emitter.instruction(Instruction::LocalGet(seen));
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::Br(3));
    emitter.emit_end();
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(index));
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::I32Add);
    emitter.instruction(Instruction::LocalSet(index));
    emitter.instruction(Instruction::Br(0));
    emitter.emit_end();
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(seen));
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::I32Const(1));
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(3));
    emitter.instruction(Instruction::I32Const(RECURSIVE_VALIDATOR_CAPACITY));
    emitter.instruction(Instruction::I32GeU);
    emitter.emit_if(BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(1));
    emitter.instruction(Instruction::LocalGet(3));
    emitter.instruction(Instruction::I32Const(2));
    emitter.instruction(Instruction::I32Mul);
    emitter.instruction(Instruction::LocalGet(0));
    emitter.instruction(Instruction::ArraySet(intr.raw_array));
    if !parameters.is_empty() {
        emit_store_validator_environment(&mut emitter, ctx)?;
    }
    emitter.instruction(Instruction::LocalGet(2));
    emitter.instruction(Instruction::LocalGet(3));
    emitter.instruction(Instruction::I32Const(validator_id));
    emitter.instruction(Instruction::ArraySet(intr.raw_index_array));
    let mut interface_stack = std::collections::BTreeSet::new();
    if let Some(crate::FieldNarrowingTest::Interface(test)) =
        ctx.ta.runtime_type_tests.get(key.lowered())
    {
        interface_stack.insert(key.lowered().clone());
        emit_interface_test_inner(
            &mut emitter,
            ctx,
            0,
            key,
            test,
            &mut interface_stack,
            Some(ValidatorState {
                visited: 1,
                validator_ids: 2,
                depth: 3,
            }),
        )?;
    } else {
        // A recursive alias or interface body is checked under its declared
        // name, so failure diagnostics and weak-interface carrier checks keep
        // that identity rather than seeing only the anonymous expanded shape.
        let named_body = match key {
            Type::AliasRef {
                mangled,
                package,
                name,
                args,
            }
            | Type::InterfaceRef {
                mangled,
                package,
                name,
                args,
            } => Some(Type::alias_ty(
                package.clone(),
                name.clone(),
                mangled.clone(),
                args.clone(),
                Box::new(body.clone()),
            )),
            _ => None,
        };
        emit_structural_test_inner(
            &mut emitter,
            ctx,
            0,
            named_body.as_ref().unwrap_or(body),
            &mut interface_stack,
            Some(ValidatorState {
                visited: 1,
                validator_ids: 2,
                depth: 3,
            }),
        )?;
    }
    emitter.emit_end();
    emitter.emit_end();
    diagnostic::finish(
        &mut emitter,
        ctx,
        checkpoint,
        diagnostic::Tested::Value { ty: key, local: 0 },
    )?;
    diagnostic::save_recursive(&mut emitter, ctx, 1)?;
    ctx.check_function_limits(&mut emitter)?;
    emitter.build()
}

fn emit_is_non_null(emitter: &mut FunctionEmitter, value_local: u32) {
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefIsNull);
    emitter.instruction(Instruction::I32Eqz);
}

fn emit_ref_test(emitter: &mut FunctionEmitter, value_local: u32, type_idx: u32) {
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(type_idx)));
}

fn boxed_number_idx(ctx: &CodegenCtx) -> Result<u32, crate::compiler_error::CompilerFailure> {
    ctx.symbols
        .boxed_number_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$BoxedNumber intrinsic registered"))
}

fn boxed_boolean_idx(ctx: &CodegenCtx) -> Result<u32, crate::compiler_error::CompilerFailure> {
    ctx.symbols
        .boxed_boolean_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$BoxedBoolean intrinsic registered"))
}

fn string_idx(ctx: &CodegenCtx) -> Result<u32, crate::compiler_error::CompilerFailure> {
    ctx.symbols
        .string_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$string intrinsic registered"))
}

fn object_idx_of(ctx: &CodegenCtx) -> Result<u32, crate::compiler_error::CompilerFailure> {
    Ok(ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?
        .object)
}

fn scratch_object_ty(object_idx: u32) -> ValType {
    ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(object_idx),
    })
}

fn emit_cast_throw(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
    target_ty: &Type,
) {
    ctx.latch(emit_cast_throw_checked(emitter, ctx, scratch, target_ty));
}

fn emit_cast_throw_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
    target_ty: &Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let prefix = error_prefix(target_ty);
    emit_inline_string(emitter, ctx, &prefix);

    emit_runtime_type_string(emitter, ctx, scratch);

    let concat_idx = ctx
        .symbols
        .prelude_func_idx("string_concat")
        .ok_or_else(|| crate::codegen::internal_failure("string_concat imported from prelude"))?;
    emitter.instruction(Instruction::Call(concat_idx));

    diagnostic::append_failure(emitter, ctx);

    emit_type_error_from_message(emitter, ctx);

    Ok(())
}

fn emit_type_error_from_message(emitter: &mut FunctionEmitter, ctx: &CodegenCtx) {
    ctx.latch(emit_type_error_from_message_checked(emitter, ctx));
}

fn emit_type_error_from_message_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let new_idx = ctx
        .symbols
        .prelude_member_idx("TypeError", "constructor")
        .ok_or_else(|| {
            crate::codegen::internal_failure("TypeError#constructor imported from prelude")
        })?;
    crate::codegen::throw::emit_no_error_options(emitter);
    emitter.instruction(Instruction::Call(new_idx));

    // Constructor returns (ref null $Object); the throw helper narrows to
    // $Error so the throw carries the payload type the catch expects.
    crate::codegen::throw::emit_error_throw(emitter, ctx);

    Ok(())
}

pub(super) fn emit_inline_string(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, text: &str) {
    ctx.latch(emit_inline_string_checked(emitter, ctx, text));
}

fn emit_inline_string_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    text: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let string_vtable_idx = ctx
        .symbols
        .prelude_global_idx("string_vtable")
        .ok_or_else(|| crate::codegen::internal_failure("string_vtable imported"))?;
    emitter.instruction(Instruction::GlobalGet(string_vtable_idx));
    ctx.latch(emit_inline_const_raw_string(emitter, ctx, text));
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::StructNew(intr.string));

    Ok(())
}

/// Cascades ref.test on scratch to produce a JS-typeof-style tag string:
/// undefined, null, string, number, boolean, function, then array, which typeof
/// would call "object", then the "object" fallthrough.
pub(super) fn emit_runtime_type_string(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
) {
    ctx.latch(emit_runtime_type_string_checked(emitter, ctx, scratch));
}

fn emit_runtime_type_string_checked(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    scratch: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let string_type_idx = ctx
        .symbols
        .string_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$string intrinsic registered"))?;
    let string_ref = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(string_type_idx),
    });
    let block = BlockType::Result(string_ref);

    emitter.instruction(Instruction::LocalGet(scratch));
    crate::codegen::function_emitter::expr::emit_is_undefined(emitter, ctx)?;
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "undefined")?;
    emitter.emit_else();

    // null gets its own arm rather than JS's "object" tag — clearer cast error messages.
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefIsNull);
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "null")?;
    emitter.emit_else();

    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        string_type_idx,
    )));
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "string")?;
    emitter.emit_else();

    let num_idx = ctx
        .symbols
        .boxed_number_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$BoxedNumber intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(num_idx)));
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "number")?;
    emitter.emit_else();

    let bool_idx = ctx
        .symbols
        .boxed_boolean_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$BoxedBoolean intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(bool_idx)));
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "boolean")?;
    emitter.emit_else();

    let closure_idx = ctx
        .symbols
        .closure_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$Closure intrinsic registered"))?;
    let hybrid_idx = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsic types registered"))?
        .callable_shape;
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(closure_idx)));
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(hybrid_idx)));
    emitter.instruction(Instruction::I32Or);
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "function")?;
    emitter.emit_else();

    // Arrays too, so `got object` never answers an expected array or tuple.
    let array_idx = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsic types registered"))?
        .array;
    emitter.instruction(Instruction::LocalGet(scratch));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(array_idx)));
    emitter.emit_if(block);
    emit_type_tag(emitter, ctx, "array")?;
    emitter.emit_else();

    emit_type_tag(emitter, ctx, "object")?;

    for _ in 0..6 {
        emitter.emit_end();
    }

    emitter.emit_end();
    Ok(())
}

/// Whether an object without the property conforms to `field`. A missing key
/// reads as `undefined`, so a field that admits it conforms without one:
/// `{ parent: number | undefined }` round-trips through JSON.
fn property_may_be_absent(field: &crate::ObjectField) -> bool {
    field.optional || admits_undefined(&field.ty)
}

/// Whether `ty` spells `undefined`. A required `unknown` field still needs its key.
fn admits_undefined(ty: &Type) -> bool {
    match ty.lowered() {
        Type::Undefined | Type::Void => true,
        Type::Union(members) => members.iter().any(admits_undefined),
        _ => false,
    }
}

/// A tag the string pool interned is read from its data segment, which is
/// smaller than spelling it out at each of the many failure paths that name it.
fn emit_type_tag(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    tag: &str,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    match ctx.strings.lookup_text(tag) {
        Some(pool_idx) => {
            crate::codegen::function_emitter::emit_pooled_string(emitter, ctx, pool_idx)
        }
        None => emit_inline_string_checked(emitter, ctx, tag),
    }
}

/// Visited entries pair the value with its effective type arguments. Forwarded
/// descriptors preserve identity; growing arguments construct fresh ones.
fn emit_same_validator_environment(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    index: u32,
    count: usize,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::I32Const(1));
    if count == 0 {
        return Ok(());
    }
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    let closure = ctx
        .symbols
        .closure_struct_type_idx(super::field_guards::signature())
        .ok_or_else(|| crate::codegen::internal_failure("predicate closure type"))?;
    for slot in 0..count {
        emitter.instruction(Instruction::LocalGet(1));
        emitter.instruction(Instruction::LocalGet(index));
        emitter.instruction(Instruction::I32Const(2));
        emitter.instruction(Instruction::I32Mul);
        emitter.instruction(Instruction::I32Const(1));
        emitter.instruction(Instruction::I32Add);
        emitter.instruction(Instruction::ArrayGet(intr.raw_array));
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(closure)));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: closure,
            field_index: 2,
        });
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            intr.object_fields,
        )));
        emitter.instruction(Instruction::I32Const(slot as i32));
        emitter.instruction(Instruction::ArrayGet(intr.object_fields));
        emitter.instruction(Instruction::LocalGet(4));
        emitter.instruction(Instruction::I32Const(slot as i32));
        emitter.instruction(Instruction::ArrayGet(intr.object_fields));
        emitter.instruction(Instruction::RefEq);
        emitter.instruction(Instruction::I32And);
    }
    Ok(())
}

fn emit_store_validator_environment(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    let closure = ctx
        .symbols
        .closure_struct_type_idx(super::field_guards::signature())
        .ok_or_else(|| crate::codegen::internal_failure("predicate closure type"))?;
    emitter.instruction(Instruction::LocalGet(1));
    emitter.instruction(Instruction::LocalGet(3));
    emitter.instruction(Instruction::I32Const(2));
    emitter.instruction(Instruction::I32Mul);
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::I32Add);
    emitter.instruction(Instruction::GlobalGet(
        ctx.symbols
            .closure_vtable_global_idx()
            .ok_or_else(|| crate::codegen::internal_failure("closure vtable"))?,
    ));
    emitter.instruction(Instruction::RefFunc(
        *ctx.symbols
            .type_descriptor_functions
            .get(&Type::Unknown)
            .ok_or_else(|| {
                crate::codegen::internal_failure(
                    "validator environment descriptor is not registered",
                )
            })?,
    ));
    emitter.instruction(Instruction::LocalGet(4));
    crate::codegen::closures::emit_property_state(emitter, ctx)?;
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::StructNew(closure));
    emitter.instruction(Instruction::ArraySet(intr.raw_array));

    Ok(())
}

fn emit_tuple_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    elems: &crate::TupleType,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let i32_block = BlockType::Result(ValType::I32);
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let array_idx = ctx
        .symbols
        .array_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$Array intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(array_idx)));
    emitter.emit_if(i32_block);
    let raw_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    }))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(raw_local));
    // Validate the logical length before reading any tuple position.
    let length = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalTee(length));
    emitter.instruction(Instruction::I32Const(
        crate::codegen::wasm_u32(elems.required_len())?.cast_signed(),
    ));
    emitter.instruction(Instruction::I32GeU);
    if !elems.is_variadic() {
        emitter.instruction(Instruction::LocalGet(length));
        emitter.instruction(Instruction::I32Const(
            crate::codegen::wasm_u32(elems.len())?.cast_signed(),
        ));
        emitter.instruction(Instruction::I32LeU);
        emitter.instruction(Instruction::I32And);
    }
    emitter.emit_if(i32_block);
    let elem_local = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::I32Const(1));
    let prefix_len = elems.fixed_prefix_len();
    let suffix_len = elems.suffix_len();
    for (idx, et) in elems.elements[..prefix_len].iter().enumerate() {
        let is_optional = elems.is_optional_prefix(idx);
        if is_optional {
            emitter.instruction(Instruction::LocalGet(length));
            emitter.instruction(Instruction::I32Const(
                crate::codegen::wasm_u32(idx)?.cast_signed(),
            ));
            emitter.instruction(Instruction::I32LeU);
            emitter.emit_if(i32_block);
            emitter.instruction(Instruction::I32Const(1));
            emitter.emit_else();
        }
        let index = emitter.add_anonymous_local(ValType::I32)?;
        emitter.instruction(Instruction::I32Const(
            crate::codegen::wasm_u32(idx)?.cast_signed(),
        ));
        emitter.instruction(Instruction::LocalSet(index));
        let parent_path = diagnostic::index(emitter, ctx, index);
        emitter.instruction(Instruction::LocalGet(raw_local));
        emitter.instruction(Instruction::I32Const(
            crate::codegen::wasm_u32(idx)?.cast_signed(),
        ));
        emitter.instruction(Instruction::ArrayGet(intr.raw_array));
        emitter.instruction(Instruction::LocalSet(elem_local));
        emit_structural_test_inner(
            emitter,
            ctx,
            elem_local,
            et,
            interface_stack,
            validator_state,
        )?;
        diagnostic::pop(emitter, parent_path);
        if is_optional {
            emitter.emit_end();
        }
        emitter.instruction(Instruction::I32And);
    }
    if let Some(variadic) = &elems.variadic {
        match variadic.ty.lowered() {
            Type::Array(rest_elem) => {
                let acc = emitter.add_anonymous_local(ValType::I32)?;
                let i = emitter.add_anonymous_local(ValType::I32)?;
                let end = emitter.add_anonymous_local(ValType::I32)?;
                emitter.instruction(Instruction::LocalSet(acc));
                emitter.instruction(Instruction::I32Const(
                    crate::codegen::wasm_u32(prefix_len)?.cast_signed(),
                ));
                emitter.instruction(Instruction::LocalSet(i));
                emitter.instruction(Instruction::LocalGet(length));
                emitter.instruction(Instruction::I32Const(
                    crate::codegen::wasm_u32(suffix_len)?.cast_signed(),
                ));
                emitter.instruction(Instruction::I32Sub);
                emitter.instruction(Instruction::LocalSet(end));
                emitter.emit_block(BlockType::Empty);
                emitter.emit_loop(BlockType::Empty);
                emitter.instruction(Instruction::LocalGet(i));
                emitter.instruction(Instruction::LocalGet(end));
                emitter.instruction(Instruction::I32GeU);
                emitter.instruction(Instruction::BrIf(1));
                emitter.instruction(Instruction::LocalGet(raw_local));
                emitter.instruction(Instruction::LocalGet(i));
                emitter.instruction(Instruction::ArrayGet(intr.raw_array));
                emitter.instruction(Instruction::LocalSet(elem_local));
                emitter.instruction(Instruction::LocalGet(acc));
                let parent_path = diagnostic::index(emitter, ctx, i);
                emit_structural_test_inner(
                    emitter,
                    ctx,
                    elem_local,
                    rest_elem,
                    interface_stack,
                    validator_state,
                )?;
                diagnostic::pop(emitter, parent_path);
                emitter.instruction(Instruction::I32And);
                emitter.instruction(Instruction::LocalSet(acc));
                emitter.instruction(Instruction::LocalGet(i));
                emitter.instruction(Instruction::I32Const(1));
                emitter.instruction(Instruction::I32Add);
                emitter.instruction(Instruction::LocalSet(i));
                emitter.instruction(Instruction::Br(0));
                emitter.emit_end();
                emitter.emit_end();
                emitter.instruction(Instruction::LocalGet(acc));
            }
            Type::TypeVar(_) | Type::GenericParam { .. } => {
                // Erased generic spread in a read guard admits the middle slice.
            }
            _ => {
                return Err(crate::codegen::internal_failure(
                    "variadic tuple runtime test requires an array spread type",
                ));
            }
        }
        for (j, et) in elems.elements[prefix_len..].iter().enumerate() {
            let from_end = suffix_len - j;
            let index = emitter.add_anonymous_local(ValType::I32)?;
            emitter.instruction(Instruction::LocalGet(length));
            emitter.instruction(Instruction::I32Const(
                crate::codegen::wasm_u32(from_end)?.cast_signed(),
            ));
            emitter.instruction(Instruction::I32Sub);
            emitter.instruction(Instruction::LocalSet(index));
            let parent_path = diagnostic::index(emitter, ctx, index);
            emitter.instruction(Instruction::LocalGet(raw_local));
            emitter.instruction(Instruction::LocalGet(index));
            emitter.instruction(Instruction::ArrayGet(intr.raw_array));
            emitter.instruction(Instruction::LocalSet(elem_local));
            emit_structural_test_inner(
                emitter,
                ctx,
                elem_local,
                et,
                interface_stack,
                validator_state,
            )?;
            diagnostic::pop(emitter, parent_path);
            emitter.instruction(Instruction::I32And);
        }
    }
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

/// Tests each element of the array in `value_local`. When the array holds a
/// record's values, `record_keys` names a failing element by its key instead of
/// its index.
fn emit_elements_test(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    value_local: u32,
    elem: &Type,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
    record_keys: Option<diagnostic::RecordKeys>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let i32_block = BlockType::Result(ValType::I32);
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    let array_idx = ctx
        .symbols
        .array_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("$Array intrinsic registered"))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(array_idx)));
    emitter.emit_if(i32_block);
    let raw_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(intr.raw_array),
    }))?;
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(raw_local));
    let acc = emitter.add_anonymous_local(ValType::I32)?;
    let i = emitter.add_anonymous_local(ValType::I32)?;
    let len = emitter.add_anonymous_local(ValType::I32)?;
    let elem_local = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::LocalSet(acc));
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(i));
    emitter.instruction(Instruction::LocalGet(value_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(array_idx)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: array_idx,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(len));
    emitter.emit_block(BlockType::Empty);
    emitter.emit_loop(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(i));
    emitter.instruction(Instruction::LocalGet(len));
    emitter.instruction(Instruction::I32GeU);
    emitter.instruction(Instruction::BrIf(1));
    emitter.instruction(Instruction::LocalGet(raw_local));
    emitter.instruction(Instruction::LocalGet(i));
    emitter.instruction(Instruction::ArrayGet(intr.raw_array));
    emitter.instruction(Instruction::LocalSet(elem_local));
    emitter.instruction(Instruction::LocalGet(acc));
    let parent_path = match record_keys {
        Some(keys) => diagnostic::record_key(emitter, keys, i),
        None => diagnostic::index(emitter, ctx, i),
    };
    emit_structural_test_inner(
        emitter,
        ctx,
        elem_local,
        elem,
        interface_stack,
        validator_state,
    )?;
    diagnostic::pop(emitter, parent_path);
    emitter.instruction(Instruction::I32And);
    emitter.instruction(Instruction::LocalSet(acc));
    emitter.instruction(Instruction::LocalGet(i));
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::I32Add);
    emitter.instruction(Instruction::LocalSet(i));
    emitter.instruction(Instruction::Br(0));
    emitter.emit_end();
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(acc));
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    Ok(())
}

fn emit_index_conformance(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    object: u32,
    index: &crate::IndexSignature,
    interface_stack: &mut std::collections::BTreeSet<Type>,
    validator_state: Option<ValidatorState>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let domain = serde_json::to_string(&crate::property_keys::runtime_domain(&index.key).map_err(
        |error| error.into_failure(crate::compiler_error::CompilerStage::Codegen, None),
    )?)
    .map_err(|error| {
        crate::codegen::internal_failure(format!("could not encode index key domain: {error}"))
    })?;
    emit_inline_string_checked(emitter, ctx, &domain)?;
    let domain_local = emitter.add_anonymous_local(ValType::Ref(wasm_encoder::RefType {
        nullable: false,
        heap_type: HeapType::Concrete(string_idx(ctx)?),
    }))?;
    emitter.instruction(Instruction::LocalSet(domain_local));
    emitter.instruction(Instruction::LocalGet(object));
    let Some(symbol) = ctx.require(
        ctx.symbols
            .prelude_member_idx("ObjectConstructor", "#recordValues"),
        "record validator imported",
    ) else {
        return Ok(());
    };
    emitter.instruction(Instruction::LocalGet(domain_local));
    emitter.instruction(Instruction::Call(symbol));
    let values = emitter.add_anonymous_local(scratch_object_ty(object_idx_of(ctx)?))?;
    emitter.instruction(Instruction::LocalSet(values));
    let record_keys = diagnostic::record_keys(emitter, ctx, object, values, domain_local);
    emit_elements_test(
        emitter,
        ctx,
        values,
        &index.value,
        interface_stack,
        validator_state,
        record_keys,
    )?;
    Ok(())
}

#[cfg(test)]
mod representation_invariant_tests {
    use super::*;
    use crate::codegen::invariant_tests::{assert_internal, with_context};

    #[test]
    fn primitive_representation_test_returns_internal_failure() {
        with_context(
            &crate::TypedAst::new(),
            &crate::codegen::SymbolTable::default(),
            |ctx| {
                let mut emitter = FunctionEmitter::new(ctx, &[]).unwrap();
                assert_internal(
                    emit_representation_test(&mut emitter, ctx, 0, &Type::Number).unwrap_err(),
                );
            },
        );
    }
}
