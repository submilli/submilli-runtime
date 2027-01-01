//! Bridges closure return conventions, omitted default arguments, ignored
//! trailing arguments, and packed rest arguments without changing the callee.

use wasm_encoder::{
    CodeSection, Function, FunctionSection, HeapType, Instruction, RefType, ValType,
};

use super::CodegenCtx;
use super::closures::ClosureSig;
use super::function_emitter::FunctionEmitter;
use super::symbol_table::SymbolTable;

/// The closure an adapter stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AdapterTarget {
    signature: ClosureSig,
    /// Whether the last argument is the array of a rest parameter, which the
    /// adapter passes on one by one.
    takes_packed_rest: bool,
}

impl AdapterTarget {
    fn new(signature: ClosureSig, takes_packed_rest: bool) -> Self {
        Self {
            // Either convention returns its result erased, and the host makes
            // a rest adapter's call, so one adapter serves both.
            signature: ClosureSig {
                is_void: signature.is_void && !takes_packed_rest,
                ..signature
            },
            takes_packed_rest,
        }
    }
}

pub fn allocate(
    symbols: &mut SymbolTable,
    next_func: &mut u32,
) -> Result<Vec<AdapterTarget>, crate::compiler_error::CompilerFailure> {
    let targets: std::collections::BTreeSet<_> = symbols
        .closure_signatures()
        .filter(|target| symbols.closure_struct_type_idx(opposite(*target)).is_some())
        .flat_map(|target| {
            let rest = (target.arity > 0).then(|| AdapterTarget::new(target, true));
            std::iter::once(AdapterTarget::new(target, false)).chain(rest)
        })
        .collect();
    super::closures::ensure_index_capacity(*next_func, Some(targets.len()), 0)?;
    for &target in &targets {
        symbols.record_closure_coercion(target, *next_func);
        *next_func += 1;
    }
    Ok(targets.into_iter().collect())
}

fn opposite(sig: ClosureSig) -> ClosureSig {
    ClosureSig {
        is_void: !sig.is_void,
        ..sig
    }
}

pub fn emit_entries(
    targets: &[AdapterTarget],
    functions: &mut FunctionSection,
    symbols: &SymbolTable,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for &target in targets {
        functions.function(
            symbols
                .closure_func_type_idx(target.signature)
                .ok_or_else(|| crate::codegen::internal_failure("target closure type"))?,
        );
    }
    Ok(())
}

pub fn emit_bodies(
    targets: &[AdapterTarget],
    code: &mut CodeSection,
    ctx: &CodegenCtx<'_>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    for &target in targets {
        code.function(&emit_body(target, ctx)?);
    }
    Ok(())
}

fn emit_body(
    target: AdapterTarget,
    ctx: &CodegenCtx<'_>,
) -> Result<Function, crate::compiler_error::CompilerFailure> {
    let AdapterTarget {
        signature: target,
        takes_packed_rest,
    } = target;
    let wrapper = ctx
        .symbols
        .this_environment_type
        .ok_or_else(|| crate::codegen::internal_failure("this environment"))?;
    let object = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?
        .object;
    let original = u32::from(target.arity) + 1;
    let receiver = original + 1;
    let env = original + 2;
    // In a module that binds type arguments, `emit_wrap` puts the original
    // inside a generic wrapper, whose descriptors a call through a generic
    // function type fills; the adapter forwards them to a generic original.
    let generic = ctx
        .symbols
        .generic_environment_type
        .map(|generic| (original + 3, generic));
    let mut locals = vec![
        (
            1,
            ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::Concrete(object),
            }),
        ),
        (
            1,
            ValType::Ref(RefType {
                nullable: true,
                heap_type: HeapType::Concrete(object),
            }),
        ),
        (
            1,
            ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::ANY,
            }),
        ),
    ];
    if generic.is_some() {
        locals.push((1, super::generic_binding::types_value_type(ctx.symbols)?));
    }
    let mut body = Function::new(locals);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(
        &mut body,
        ctx.symbols,
        usize::from(target.arity).saturating_add(1),
        if generic.is_some() { 4 } else { 3 },
        usize::from(target.arity).saturating_add(8),
    );
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(wrapper)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: wrapper,
        field_index: 1,
    });
    body.instruction(&Instruction::LocalSet(receiver));
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(wrapper)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: wrapper,
        field_index: 0,
    });
    if let Some((types, generic)) = generic {
        body.instruction(&Instruction::LocalTee(env));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(generic)));
        body.instruction(&Instruction::StructGet {
            struct_type_index: generic,
            field_index: 1,
        });
        body.instruction(&Instruction::LocalSet(types));
        body.instruction(&Instruction::LocalGet(env));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(generic)));
        body.instruction(&Instruction::StructGet {
            struct_type_index: generic,
            field_index: 0,
        });
    }
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(object)));
    body.instruction(&Instruction::LocalSet(original));
    // Call what an adapter of an adapter ultimately wraps, which takes every
    // argument JavaScript would pass it: an inner adapter would drop those
    // past its own arity. An adapter binds no receiver of its own.
    emit_original_identity(&mut body, ctx.symbols, original)?;
    let result = wasm_encoder::BlockType::Result(ctx.symbols.value_type(&crate::Type::Unknown)?);
    // A rest adapter learns how many arguments it passes only when called, so
    // it leaves every call to the host.
    let sources = if takes_packed_rest {
        Vec::new()
    } else {
        direct_sources(target, ctx.symbols)
    };
    for &source in &sources {
        let structure = ctx
            .symbols
            .closure_struct_type_idx(source)
            .ok_or_else(|| crate::codegen::internal_failure("source closure type"))?;
        emit_is_directly_callable(&mut body, ctx, structure, original, env)?;
        body.instruction(&Instruction::If(result));
        emit_direct_call(
            &mut body,
            ctx,
            source,
            target,
            original,
            receiver,
            env,
            generic.map(|(types, _)| types),
        )?;
        body.instruction(&Instruction::Else);
    }
    if let Some((types, _)) = generic {
        emit_rebound_original(&mut body, ctx, original, types)?;
    }
    emit_default_adapter_call(
        &mut body,
        ctx,
        target,
        takes_packed_rest,
        original,
        receiver,
        env,
    )?;
    for _ in &sources {
        body.instruction(&Instruction::End);
    }
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut body);
    }
    body.instruction(&Instruction::End);
    Ok(body)
}

/// The closures an adapter to `target` calls without re-entering the host: the
/// other return convention at the same arity, and every smaller arity, whose
/// closures ignore the trailing arguments. Every argument such a closure
/// declares is supplied, so its defaults are never needed, but a rest closure
/// expects the arguments past its fixed parameters packed, so
/// [`emit_is_directly_callable`] leaves those to the host.
fn direct_sources(target: ClosureSig, symbols: &SymbolTable) -> Vec<ClosureSig> {
    let smaller = (0..target.arity)
        .rev()
        .flat_map(|arity| [false, true].map(|is_void| ClosureSig { arity, is_void }));
    std::iter::once(opposite(target))
        .chain(smaller)
        .filter(|source| symbols.closure_struct_type_idx(*source).is_some())
        .collect()
}

/// Push whether the closure in `original` is a `structure` closure without
/// argument metadata, which an adapter can call directly. A closure with
/// metadata may have a rest parameter, and only the host's binding packs its
/// arguments. The metadata sits inside any receiver bindings of the closure's
/// environment; `env` is free to use as scratch until the call binds it.
fn emit_is_directly_callable(
    body: &mut Function,
    ctx: &CodegenCtx<'_>,
    structure: u32,
    original: u32,
    env: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let metadata = ctx
        .symbols
        .call_metadata_type
        .ok_or_else(|| crate::codegen::internal_failure("call metadata type"))?;
    body.instruction(&Instruction::LocalGet(original));
    body.instruction(&Instruction::RefTestNonNull(HeapType::Concrete(structure)));
    body.instruction(&Instruction::If(wasm_encoder::BlockType::Result(
        ValType::I32,
    )));
    body.instruction(&Instruction::LocalGet(original));
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: structure,
        field_index: 2,
    });
    body.instruction(&Instruction::LocalSet(env));
    for instruction in unwrap_receiver_bindings(ctx, env)? {
        body.instruction(&instruction);
    }
    body.instruction(&Instruction::LocalGet(env));
    body.instruction(&Instruction::RefTestNonNull(HeapType::Concrete(metadata)));
    body.instruction(&Instruction::I32Eqz);
    body.instruction(&Instruction::Else);
    body.instruction(&Instruction::I32Const(0));
    body.instruction(&Instruction::End);
    Ok(())
}

/// Replaces the environment in `env` with the one inside its receiver bindings
/// (`this_environment` wrappers), however many are nested.
fn unwrap_receiver_bindings(
    ctx: &CodegenCtx<'_>,
    env: u32,
) -> Result<[Instruction<'static>; 13], crate::compiler_error::CompilerFailure> {
    let wrapper = ctx
        .symbols
        .this_environment_type
        .ok_or_else(|| crate::codegen::internal_failure("this environment"))?;
    Ok([
        Instruction::Block(wasm_encoder::BlockType::Empty),
        Instruction::Loop(wasm_encoder::BlockType::Empty),
        Instruction::LocalGet(env),
        Instruction::RefTestNonNull(HeapType::Concrete(wrapper)),
        Instruction::I32Eqz,
        Instruction::BrIf(1),
        Instruction::LocalGet(env),
        Instruction::RefCastNonNull(HeapType::Concrete(wrapper)),
        Instruction::StructGet {
            struct_type_index: wrapper,
            field_index: 0,
        },
        Instruction::LocalSet(env),
        Instruction::Br(0),
        Instruction::End,
        Instruction::End,
    ])
}

/// Call the original closure with its own environment and the leading
/// `source.arity` arguments, then convert its result to `target`'s convention.
#[allow(clippy::too_many_arguments)]
fn emit_direct_call(
    body: &mut Function,
    ctx: &CodegenCtx<'_>,
    source: ClosureSig,
    _target: ClosureSig,
    original: u32,
    receiver: u32,
    env: u32,
    types: Option<u32>,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let wrapper = ctx
        .symbols
        .this_environment_type
        .ok_or_else(|| crate::codegen::internal_failure("this environment"))?;
    let structure = ctx
        .symbols
        .closure_struct_type_idx(source)
        .ok_or_else(|| crate::codegen::internal_failure("source closure type"))?;
    let signature = ctx
        .symbols
        .closure_func_type_idx(source)
        .ok_or_else(|| crate::codegen::internal_failure("source function type"))?;
    body.instruction(&Instruction::LocalGet(original));
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: structure,
        field_index: 2,
    });
    for instruction in super::this_binding::binding_instructions(wrapper, env, receiver) {
        body.instruction(&instruction);
    }
    if let Some(types) = types {
        emit_forward_types(body, ctx, types)?;
    }
    for i in 1..=u32::from(source.arity) {
        body.instruction(&Instruction::LocalGet(i));
    }
    body.instruction(&Instruction::LocalGet(original));
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: structure,
        field_index: 1,
    });
    body.instruction(&Instruction::CallRef(signature));
    Ok(())
}

/// With the original's environment on the stack, fills its empty generic
/// wrapper with the adapter's descriptors (a no-op when they're null, or for
/// an original that isn't generic).
fn emit_forward_types(
    body: &mut Function,
    ctx: &CodegenCtx<'_>,
    types: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let helper = ctx
        .symbols
        .generic_rebind
        .ok_or_else(|| crate::codegen::internal_failure("generic rebind helper"))?;
    body.instruction(&Instruction::LocalGet(types));
    body.instruction(&Instruction::Call(helper.func_idx));
    Ok(())
}

/// Before the host invokes the original, replaces it in `original` with a
/// copy whose environment holds the adapter's descriptors, so a generic
/// original the host calls still has its type arguments. The copy needs the
/// original's closure type; one of a shape this module doesn't know keeps
/// the original.
fn emit_rebound_original(
    body: &mut Function,
    ctx: &CodegenCtx<'_>,
    original: u32,
    types: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    body.instruction(&Instruction::LocalGet(types));
    body.instruction(&Instruction::RefIsNull);
    body.instruction(&Instruction::I32Eqz);
    body.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
    for signature in ctx.symbols.closure_signatures() {
        let Some(structure) = ctx.symbols.closure_struct_type_idx(signature) else {
            continue;
        };
        body.instruction(&Instruction::LocalGet(original));
        body.instruction(&Instruction::RefTestNonNull(HeapType::Concrete(structure)));
        body.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
        for field_index in 0..2 {
            body.instruction(&Instruction::LocalGet(original));
            body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
            body.instruction(&Instruction::StructGet {
                struct_type_index: structure,
                field_index,
            });
        }
        body.instruction(&Instruction::LocalGet(original));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
        body.instruction(&Instruction::StructGet {
            struct_type_index: structure,
            field_index: 2,
        });
        emit_forward_types(body, ctx, types)?;
        body.instruction(&Instruction::LocalGet(original));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(structure)));
        body.instruction(&Instruction::StructGet {
            struct_type_index: structure,
            field_index: 3,
        });
        body.instruction(&Instruction::I64Const(0));
        body.instruction(&Instruction::StructNew(structure));
        body.instruction(&Instruction::LocalSet(original));
        body.instruction(&Instruction::End);
    }
    body.instruction(&Instruction::End);
    Ok(())
}

/// Have the host call the original, which binds the adapter's arguments to its
/// parameters as JavaScript would: it drops those past the last one, fills
/// omitted ones, and packs its own rest parameter.
fn emit_default_adapter_call(
    body: &mut Function,
    ctx: &CodegenCtx<'_>,
    target: ClosureSig,
    takes_packed_rest: bool,
    original: u32,
    receiver: u32,
    scratch: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intr = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    body.instruction(&Instruction::LocalGet(original));
    body.instruction(&Instruction::LocalGet(receiver));
    body.instruction(&Instruction::GlobalGet(
        ctx.symbols
            .prelude_global_idx("array_vtable")
            .ok_or_else(|| crate::codegen::internal_failure("array vtable"))?,
    ));
    if takes_packed_rest {
        emit_unpacked_arguments(body, intr, target, scratch);
    } else {
        for i in 1..=u32::from(target.arity) {
            body.instruction(&Instruction::LocalGet(i));
        }
        body.instruction(&Instruction::ArrayNewFixed {
            array_type_index: intr.raw_array,
            array_size: u32::from(target.arity),
        });
        body.instruction(&Instruction::I32Const(i32::from(target.arity)));
    }
    body.instruction(&Instruction::StructNew(intr.array));
    body.instruction(&Instruction::Call(
        ctx.symbols
            .prelude_func_idx("__value_invoke_defaults")
            .ok_or_else(|| crate::codegen::internal_failure("default invocation collected"))?,
    ));
    Ok(())
}

/// Push the elements and the length of the array of every argument a rest
/// adapter was called with: its fixed arguments, then those packed in the last.
/// `elements` is a free local of type `anyref`.
fn emit_unpacked_arguments(
    body: &mut Function,
    intrinsics: super::intrinsics::IntrinsicTypeIndices,
    target: ClosureSig,
    elements: u32,
) {
    let rest = u32::from(target.arity);
    let fixed = i32::from(target.arity) - 1;
    let (raw_elements, element_count) = (1, 2);
    let rest_field = |body: &mut Function, field_index| {
        body.instruction(&Instruction::LocalGet(rest));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.array,
        )));
        body.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.array,
            field_index,
        });
    };
    let length = |body: &mut Function| {
        body.instruction(&Instruction::I32Const(fixed));
        rest_field(body, element_count);
        body.instruction(&Instruction::I32Add);
    };
    let new_elements = |body: &mut Function| {
        body.instruction(&Instruction::LocalGet(elements));
        body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.raw_array,
        )));
    };
    length(body);
    body.instruction(&Instruction::ArrayNewDefault(intrinsics.raw_array));
    body.instruction(&Instruction::LocalSet(elements));
    for index in 0..fixed {
        new_elements(body);
        body.instruction(&Instruction::I32Const(index));
        body.instruction(&Instruction::LocalGet(index.cast_unsigned() + 1));
        body.instruction(&Instruction::ArraySet(intrinsics.raw_array));
    }
    new_elements(body);
    body.instruction(&Instruction::I32Const(fixed));
    rest_field(body, raw_elements);
    body.instruction(&Instruction::I32Const(0));
    rest_field(body, element_count);
    body.instruction(&Instruction::ArrayCopy {
        array_type_index_dst: intrinsics.raw_array,
        array_type_index_src: intrinsics.raw_array,
    });
    new_elements(body);
    length(body);
}

/// Normalize reference values to a concrete closure slot, preserving the
/// underlying function identity across return-convention and default adapters,
/// with an explicit flag for whether the target closure slot represents a
/// rest-parameter function type.
pub fn emit_coercion(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    source: &crate::Type,
    target_slot: ValType,
    target_is_rest: bool,
) -> Result<bool, crate::compiler_error::CompilerFailure> {
    if !matches!(ctx.symbols.value_type(source)?, ValType::Ref(_)) {
        return Ok(false);
    }
    let target = ctx.symbols.closure_signatures().find(|signature| {
        ctx.symbols
            .closure_struct_type_idx(*signature)
            .is_some_and(|structure| {
                target_slot
                    == ValType::Ref(RefType {
                        nullable: false,
                        heap_type: HeapType::Concrete(structure),
                    })
            })
    });
    let Some(target) = target else {
        return Ok(false);
    };
    if takes_fewer_arguments(source, target)
        || omits_optional_arguments(source, target)
        || rest_convention_differs(source, target_is_rest)
    {
        let original =
            emitter.add_anonymous_local(ctx.symbols.value_type(&crate::Type::Unknown)?)?;
        emitter.instruction(Instruction::LocalSet(original));
        emit_wrap(
            emitter,
            ctx,
            AdapterTarget::new(target, target_is_rest),
            original,
        )?;
    } else {
        emit_erased_cast(emitter, ctx, target, target_is_rest)?;
    }
    Ok(true)
}

/// Whether `ty` is a rest-parameter function type whose trailing Wasm argument
/// slot holds the packed rest array.
pub(crate) fn is_rest_function(ty: &crate::Type) -> bool {
    matches!(ty.lowered(), crate::Type::Function { has_rest: true, .. })
}

/// Whether only one of `source` and the slot it goes to is a rest-parameter
/// function type. The two need an adapter whether or not their parameter counts
/// match: at equal arity, a direct call would pass a packed array where one
/// argument is expected, or the reverse.
pub(crate) fn rest_convention_differs(source: &crate::Type, target_is_rest: bool) -> bool {
    matches!(
        source.lowered(),
        crate::Type::Function { has_rest, .. } if *has_rest != target_is_rest
    )
}

/// A function statically known to declare trailing optional parameters past
/// `target`'s arity needs the adapter to pass `undefined` (or its default) for
/// each omitted trailing parameter.
fn omits_optional_arguments(source: &crate::Type, target: ClosureSig) -> bool {
    matches!(
        source.lowered(),
        crate::Type::Function {
            params,
            optional,
            has_rest: false,
            ..
        } if params.len() > usize::from(target.arity)
            && params.len().saturating_sub(*optional) <= usize::from(target.arity)
    )
}

/// Whether a cast from `source` to `target` adapts a union call's callee to
/// the signature the call passes arguments by, when the union has a member that
/// takes them otherwise: for a fixed-arity signature, one with a rest parameter
/// or trailing optional parameters beyond `target`'s arity, and for one with a
/// rest parameter, any member but a rest function of as many parameters. Such a
/// member needs the adapter to pack or unpack its rest argument, or to supply
/// `undefined`/defaults for its omitted trailing parameters.
pub fn is_union_call_cast(source: &crate::Type, target: &crate::Type) -> bool {
    let crate::Type::Function {
        params: target_params,
        has_rest: target_is_rest,
        ..
    } = target.lowered()
    else {
        return false;
    };
    let takes_arguments_otherwise = |member: &crate::Type| {
        let crate::Type::Function {
            params, has_rest, ..
        } = member.lowered()
        else {
            return false;
        };
        has_rest != target_is_rest
            || if *target_is_rest {
                params.len() != target_params.len()
            } else {
                params.len() > target_params.len()
            }
    };
    matches!(source.lowered(), crate::Type::Union(members)
        if members.iter().any(takes_arguments_otherwise))
}

/// Adapt the closure on the stack, of a union of function types, to the
/// signature `target`; see [`is_union_call_cast`].
pub fn emit_union_call_cast(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    target: &crate::Type,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let signature = super::closures::classify(target)?;
    if is_rest_function(target) {
        // A member that already takes the packed array passes as it is.
        return emit_erased_cast(emitter, ctx, signature, true);
    }
    let original = emitter.add_anonymous_local(ctx.symbols.value_type(&crate::Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(original));
    emit_wrap(emitter, ctx, AdapterTarget::new(signature, false), original)
}

/// A function statically known to declare fewer parameters than `target`
/// passes, and no rest parameter, always needs the adapter, so the runtime
/// check [`emit_erased_cast`] makes is skipped.
fn takes_fewer_arguments(source: &crate::Type, target: ClosureSig) -> bool {
    matches!(
        source.lowered(),
        crate::Type::Function { params, has_rest: false, .. } if params.len() < usize::from(target.arity)
    )
}

/// An erased field can carry either return convention or a method with trailing
/// defaults. Validate omitted arguments before adapting to the target ABI, whose
/// last argument is a packed rest array when `target_is_rest`.
pub fn emit_erased_cast(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    target: ClosureSig,
    target_is_rest: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let original = emitter.add_anonymous_local(ctx.symbols.value_type(&crate::Type::Unknown)?)?;
    emitter.instruction(Instruction::LocalSet(original));
    // A hybrid calls as the closure it holds.
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
    crate::codegen::function_emitter::expr::emit_unwrap_hybrid(emitter, intrinsics, original);
    emit_erased_cast_of(emitter, ctx, target, target_is_rest, original)
}

/// [`emit_erased_cast`] of the value in `original`, a `(ref null $Object)`
/// local that holds no hybrid.
pub fn emit_erased_cast_of(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    target: ClosureSig,
    target_is_rest: bool,
    original: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let target_struct = ctx
        .symbols
        .closure_struct_type_idx(target)
        .ok_or_else(|| crate::codegen::internal_failure("target closure"))?;
    let target_slot = ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(target_struct),
    });
    let source_struct = ctx
        .symbols
        .closure_struct_type_idx(opposite(target))
        .ok_or_else(|| crate::codegen::internal_failure("source closure"))?;
    emitter.instruction(Instruction::LocalGet(original));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
        target_struct,
    )));
    // Void and value-returning closures now share an erased-result ABI and
    // can canonicalize to the same Wasm type. Prefer the target before testing
    // the opposite signature so compatible calls do not gain adapter frames.
    emitter.emit_if(wasm_encoder::BlockType::Result(ValType::I32));
    emit_takes_packed_rest(emitter, ctx, original, target_struct)?;
    if target_is_rest {
        emitter.instruction(Instruction::I32Eqz);
    }
    emitter.emit_else();
    if target_is_rest {
        // A rest function is called with any number of arguments, so every
        // other function fits through the adapter.
        emitter.instruction(Instruction::I32Const(1));
    } else {
        emitter.instruction(Instruction::LocalGet(original));
        emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(
            source_struct,
        )));
        emitter.emit_if(wasm_encoder::BlockType::Result(ValType::I32));
        emitter.instruction(Instruction::I32Const(1));
        emitter.emit_else();
        emit_defaults_fit(
            emitter,
            ctx,
            original,
            DefaultsFitTarget::any_convention(target.arity),
        )?;
        emitter.emit_end();
    }
    emitter.emit_end();
    emitter.emit_if(wasm_encoder::BlockType::Result(target_slot));
    emit_wrap(
        emitter,
        ctx,
        AdapterTarget::new(target, target_is_rest),
        original,
    )?;
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(original));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        target_struct,
    )));
    emitter.emit_end();

    Ok(())
}

/// Pushes whether the last argument of `original`, known to be a non-null
/// `target_struct`, is a packed rest array: it is a rest closure or an adapter
/// standing for one.
pub(super) fn emit_takes_packed_rest(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    original: u32,
    target_struct: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_has_vtable(
        emitter,
        ctx,
        original,
        ctx.symbols.closure_coercion_vtable_type()?,
    )?;
    emitter.emit_if(wasm_encoder::BlockType::Result(ValType::I32));
    emit_has_vtable(
        emitter,
        ctx,
        original,
        ctx.symbols.rest_coercion_vtable_type()?,
    )?;
    emitter.emit_else();
    let metadata = ctx
        .symbols
        .call_metadata_type
        .ok_or_else(|| crate::codegen::internal_failure("call metadata type"))?;
    let env = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::ANY,
    }))?;
    emitter.instruction(Instruction::LocalGet(original));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        target_struct,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: target_struct,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalSet(env));
    emitter.instructions(unwrap_receiver_bindings(ctx, env)?);
    emitter.instruction(Instruction::LocalGet(env));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(metadata)));
    emitter.emit_if(wasm_encoder::BlockType::Result(ValType::I32));
    emitter.instruction(Instruction::LocalGet(env));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(metadata)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: metadata,
        field_index: super::call_arguments::ENDS_IN_REST_FIELD,
    });
    emitter.emit_else();
    emitter.instruction(Instruction::I32Const(0));
    emitter.emit_end();
    emitter.emit_end();
    Ok(())
}

fn emit_has_vtable(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    value: u32,
    vtable: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let object = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?
        .object;
    emitter.instruction(Instruction::LocalGet(value));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: object,
        field_index: 0,
    });
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(vtable)));
    Ok(())
}

/// Wrap the function in `original` in `target`'s adapter, keeping its identity.
fn emit_wrap(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    target: AdapterTarget,
    original: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_identity_vtable(emitter, ctx, original, target.takes_packed_rest)?;
    emitter.instruction(Instruction::RefFunc(
        ctx.symbols
            .closure_coercion(target)
            .ok_or_else(|| crate::codegen::internal_failure("coercion allocated"))?,
    ));
    emitter.instruction(Instruction::LocalGet(original));
    emitter.instruction(Instruction::RefAsNonNull);
    // A generic original takes a call's type arguments through its adapter.
    if ctx.symbols.generic_environment_type.is_some() {
        super::generic_binding::emit_creation_wrapper(emitter, ctx)?;
    }
    super::this_binding::wrap(emitter, ctx)?;
    super::closures::emit_property_state(emitter, ctx)?;
    emitter.instruction(Instruction::I64Const(0));
    emitter.instruction(Instruction::StructNew(
        ctx.symbols
            .closure_struct_type_idx(target.signature)
            .ok_or_else(|| crate::codegen::internal_failure("target closure"))?,
    ));

    Ok(())
}

/// The closure shape `__value_defaults_fit` checks a function against.
#[derive(Clone, Copy)]
pub(super) struct DefaultsFitTarget {
    arity: u8,
    /// The return convention, or `None` when either fits.
    is_void: Option<bool>,
}

impl DefaultsFitTarget {
    /// A closure of `arity` arguments, returning by either convention.
    pub(super) fn any_convention(arity: u8) -> Self {
        Self {
            arity,
            is_void: None,
        }
    }

    /// A closure that a call through a function type of `signature` can reach,
    /// whose last parameter is a rest parameter when `has_rest`. Such a call
    /// may pass nothing for the rest parameter, so the closure may require only
    /// the parameters before it.
    pub(super) fn callable_as(
        signature: crate::codegen::closures::ClosureSig,
        has_rest: bool,
    ) -> Self {
        Self {
            arity: signature.arity.saturating_sub(u8::from(has_rest)),
            is_void: Some(signature.is_void),
        }
    }

    /// This shape, returning by either convention.
    pub(super) fn either_convention(self) -> Self {
        Self {
            is_void: None,
            ..self
        }
    }
}

/// Pushes whether `__value_defaults_fit` lets the function in `function` stand
/// for a closure of `target`'s shape.
pub(super) fn emit_defaults_fit(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    function: u32,
    target: DefaultsFitTarget,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::LocalGet(function));
    emitter.instruction(Instruction::F64Const(f64::from(target.arity).into()));
    super::function_emitter::cast::emit_box(emitter, ctx, &crate::Type::Number)?;
    // Void and value-returning closures share an erased-result ABI, so a
    // known convention always reports one result.
    let results = target.is_void.map_or(-1.0, |_| 1.0);
    emitter.instruction(Instruction::F64Const(results.into()));
    super::function_emitter::cast::emit_box(emitter, ctx, &crate::Type::Number)?;
    emitter.instruction(Instruction::Call(
        ctx.symbols
            .prelude_func_idx("__value_defaults_fit")
            .ok_or_else(|| crate::codegen::internal_failure("default compatibility collected"))?,
    ));
    super::function_emitter::cast::emit_cast_to(emitter, ctx, &crate::Type::Boolean)?;

    Ok(())
}

/// Pushes whether the `structure` closure in `function` may declare a default
/// or a rest parameter. Only such a closure's environment carries argument
/// metadata, possibly under a bound receiver; any other one takes exactly the
/// arguments its struct's arity names, so a cast needs no host lookup for it.
pub(super) fn emit_may_have_argument_metadata(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    function_local: u32,
    closure_struct: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let metadata = ctx
        .symbols
        .call_metadata_type
        .ok_or_else(|| crate::codegen::internal_failure("call metadata type"))?;
    let receiver = ctx
        .symbols
        .this_environment_type
        .ok_or_else(|| crate::codegen::internal_failure("this environment"))?;
    let env = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::ANY,
    }))?;
    emitter.instruction(Instruction::LocalGet(function_local));
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
        closure_struct,
    )));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: closure_struct,
        field_index: 2,
    });
    emitter.instruction(Instruction::LocalTee(env));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(metadata)));
    emitter.instruction(Instruction::LocalGet(env));
    emitter.instruction(Instruction::RefTestNonNull(HeapType::Concrete(receiver)));
    emitter.instruction(Instruction::I32Or);
    Ok(())
}

/// The adapter vtable's field holding the function the adapter wraps. The
/// host reads it too (`closure::original`), so it must stay in step with
/// [`emit_vtable_type`].
pub(crate) const ADAPTER_ORIGINAL_FIELD: u32 = 4;

/// The fifth field ([`ADAPTER_ORIGINAL_FIELD`]) distinguishes adapter vtables
/// from ordinary and class vtables and carries the original function identity
/// across module boundaries. The vtable of an adapter that takes a packed rest
/// array is a subtype with the same fields, which tells the two apart.
pub fn emit_vtable_type(
    types: &mut wasm_encoder::TypeSection,
    symbols: &mut SymbolTable,
    next_type: &mut u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    use wasm_encoder::{
        CompositeInnerType, CompositeType, FieldType, StorageType, StructType, SubType,
    };
    super::closures::ensure_index_capacity(*next_type, Some(2), 0)?;
    let intrinsics = symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    let fields = [
        intrinsics.to_string_fn,
        intrinsics.to_json_fn,
        intrinsics.equals_fn,
        intrinsics.hash_fn,
        intrinsics.object,
    ]
    .into_iter()
    .map(|index| FieldType {
        element_type: StorageType::Val(ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::Concrete(index),
        })),
        mutable: false,
    })
    .collect::<Vec<_>>();
    let mut declare = |supertype, is_final| {
        types.ty().subtype(&SubType {
            is_final,
            supertype_idx: Some(supertype),
            composite_type: CompositeType {
                inner: CompositeInnerType::Struct(StructType {
                    fields: fields.clone().into_boxed_slice(),
                }),
                shared: false,
                descriptor: None,
                describes: None,
            },
        });
        let index = *next_type;
        symbols.record_struct_supertype(index, supertype);
        *next_type += 1;
        index
    };
    let adapter = declare(intrinsics.vtable, false);
    let rest_adapter = declare(adapter, true);
    symbols.record_closure_coercion_vtable_types(adapter, rest_adapter);

    Ok(())
}

fn emit_identity_vtable(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    original: u32,
    takes_packed_rest: bool,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    let vtable = ctx
        .symbols
        .closure_vtable_global_idx()
        .ok_or_else(|| crate::codegen::internal_failure("closure vtable"))?;
    for field in 0..4 {
        emitter.instruction(Instruction::GlobalGet(vtable));
        emitter.instruction(Instruction::StructGet {
            struct_type_index: intrinsics.vtable,
            field_index: field,
        });
    }
    emitter.instruction(Instruction::LocalGet(original));
    emitter.instruction(Instruction::RefAsNonNull);
    let adapter_vtable = if takes_packed_rest {
        ctx.symbols.rest_coercion_vtable_type()?
    } else {
        ctx.symbols.closure_coercion_vtable_type()?
    };
    emitter.instruction(Instruction::StructNew(adapter_vtable));

    Ok(())
}

pub fn emit_equals(
    symbols: &SymbolTable,
) -> Result<Function, crate::compiler_error::CompilerFailure> {
    let mut body = Function::new([]);
    emit_original_identity(&mut body, symbols, 0)?;
    emit_original_identity(&mut body, symbols, 1)?;
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::LocalGet(1));
    body.instruction(&Instruction::RefEq);
    body.instruction(&Instruction::End);
    Ok(body)
}

pub(in crate::codegen) fn emit_unwrap_adapters(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    local: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?;
    let object = intrinsics.object;
    let wrapper = ctx.symbols.closure_coercion_vtable_type()?;
    emitter.emit_block(wasm_encoder::BlockType::Empty);
    emitter.emit_loop(wasm_encoder::BlockType::Empty);
    crate::codegen::function_emitter::expr::emit_unwrap_hybrid(emitter, intrinsics, local);
    emitter.instruction(Instruction::LocalGet(local));
    emitter.instruction(Instruction::RefIsNull);
    emitter.instruction(Instruction::BrIf(1));
    emit_has_vtable(emitter, ctx, local, wrapper)?;
    emitter.instruction(Instruction::I32Eqz);
    emitter.instruction(Instruction::BrIf(1));
    emitter.instruction(Instruction::LocalGet(local));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: object,
        field_index: 0,
    });
    emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(wrapper)));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: wrapper,
        field_index: ADAPTER_ORIGINAL_FIELD,
    });
    emitter.instruction(Instruction::LocalSet(local));
    emitter.instruction(Instruction::Br(0));
    emitter.emit_end();
    emitter.emit_end();
    Ok(())
}

fn emit_original_identity(
    body: &mut Function,
    symbols: &SymbolTable,
    local: u32,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let object = symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsics"))?
        .object;
    let wrapper = symbols.closure_coercion_vtable_type()?;
    body.instruction(&Instruction::Block(wasm_encoder::BlockType::Empty));
    body.instruction(&Instruction::Loop(wasm_encoder::BlockType::Empty));
    body.instruction(&Instruction::LocalGet(local));
    body.instruction(&Instruction::RefIsNull);
    body.instruction(&Instruction::BrIf(1));
    body.instruction(&Instruction::LocalGet(local));
    body.instruction(&Instruction::StructGet {
        struct_type_index: object,
        field_index: 0,
    });
    body.instruction(&Instruction::RefTestNonNull(HeapType::Concrete(wrapper)));
    body.instruction(&Instruction::I32Eqz);
    body.instruction(&Instruction::BrIf(1));
    body.instruction(&Instruction::LocalGet(local));
    body.instruction(&Instruction::StructGet {
        struct_type_index: object,
        field_index: 0,
    });
    body.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(wrapper)));
    body.instruction(&Instruction::StructGet {
        struct_type_index: wrapper,
        field_index: ADAPTER_ORIGINAL_FIELD,
    });
    body.instruction(&Instruction::LocalSet(local));
    body.instruction(&Instruction::Br(0));
    body.instruction(&Instruction::End);
    body.instruction(&Instruction::End);

    Ok(())
}
