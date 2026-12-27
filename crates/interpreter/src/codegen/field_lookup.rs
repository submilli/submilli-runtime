//! Shared two-pass lookup for data, method, and accessor names on ObjectShape values.
use wasm_encoder::{BlockType, Function, HeapType, Instruction, RefType, ValType};

use super::field_names::{
    ACCESSOR_MARKER, INTERNAL, METHOD_MARKER, PROMISED, PROTOCOL_MARKER, emit_name_flag,
};
use super::{CodegenCtx, function_emitter::FunctionEmitter};
use crate::{Ident, Span};

/// Read lookup: present own data property first, else prototype method/protocol.
pub(crate) const LOOKUP_DATA_OR_METHOD: i32 = 0;
/// Accessor lookup: internal `get <prop>` / `set <prop>` slot.
pub(crate) const LOOKUP_ACCESSOR: i32 = 1;
/// Own data lookup: present own data property only (ignores methods/accessors/absent).
pub(crate) const LOOKUP_OWN_DATA: i32 = 2;
/// Writable data lookup: present own data property first, else absent data slot
/// (never a promised one, and never overwrites a method or protocol slot in place).
pub(crate) const LOOKUP_WRITABLE_DATA: i32 = 3;

#[derive(Clone, Copy)]
enum SlotFilter {
    PresentOwnData,
    PrototypeMember,
    AbsentData,
    Accessor,
}

pub(super) fn allocate(
    types: &mut wasm_encoder::TypeSection,
    symbols: &mut super::symbol_table::SymbolTable,
    next_type: &mut u32,
    next_function: &mut u32,
) -> Result<u32, crate::compiler_error::CompilerFailure> {
    let signature = *next_type;
    crate::codegen::next_index(next_type)?;
    types.ty().function(
        [
            ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::Concrete(
                    symbols.object_shape_type_idx().ok_or_else(|| {
                        crate::codegen::internal_failure("ObjectShape registered")
                    })?,
                ),
            }),
            symbols.value_type(&crate::Type::String)?,
            ValType::I32,
        ],
        [ValType::I32],
    );
    symbols.field_lookup_function = Some(*next_function);
    crate::codegen::next_index(next_function)?;
    Ok(signature)
}

pub(super) fn body(ctx: &CodegenCtx) -> Result<Function, crate::compiler_error::CompilerFailure> {
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| crate::codegen::internal_failure("intrinsic types registered"))?;
    let params = [
        (
            "object",
            ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::Concrete(intrinsics.object_shape),
            }),
        ),
        ("name", ctx.symbols.value_type(&crate::Type::String)?),
        ("mode", ValType::I32),
    ]
    .map(|(name, ty)| {
        (
            Ident {
                name: name.into(),
                span: Span::at(ctx.file),
            },
            ty,
        )
    });
    let mut emitter = FunctionEmitter::new(ctx, &params)?;
    emit_lookup(&mut emitter, ctx)?;
    emitter.build()
}

fn emit_lookup(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    let object_shape_idx = ctx
        .symbols
        .object_shape_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("ObjectShape type registered"))?;
    let field_names_type_idx = ctx
        .symbols
        .field_names_type_idx()
        .ok_or_else(|| crate::codegen::internal_failure("field_names type registered"))?;
    let names_local = emitter.add_anonymous_local(ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(field_names_type_idx),
    }))?;
    let i_local = emitter.add_anonymous_local(ValType::I32)?;
    let len_local = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::LocalGet(0));
    emitter.instruction(Instruction::StructGet {
        struct_type_index: object_shape_idx,
        field_index: 1,
    });
    emitter.instruction(Instruction::LocalSet(names_local));
    emitter.instruction(Instruction::LocalGet(names_local));
    emitter.instruction(Instruction::ArrayLen);
    emitter.instruction(Instruction::LocalSet(len_local));
    let string_eq_idx = ctx
        .symbols
        .prelude_func_idx("string_eq")
        .ok_or_else(|| crate::codegen::internal_failure("submilli:prelude.string_eq imported"))?;

    let scan = |emitter: &mut FunctionEmitter,
                filter: SlotFilter|
     -> Result<(), crate::compiler_error::CompilerFailure> {
        emit_field_name_scan_pass(
            emitter,
            field_names_type_idx,
            names_local,
            i_local,
            len_local,
            1,
            None,
            ctx,
            filter,
        )?;
        emit_field_name_scan_pass(
            emitter,
            field_names_type_idx,
            names_local,
            i_local,
            len_local,
            1,
            Some(string_eq_idx),
            ctx,
            filter,
        )
    };

    emitter.instruction(Instruction::LocalGet(2));
    emitter.instruction(Instruction::I32Const(LOOKUP_ACCESSOR));
    emitter.instruction(Instruction::I32Eq);
    emitter.emit_if(BlockType::Empty);
    scan(emitter, SlotFilter::Accessor)?;
    emitter.emit_else();
    // Modes 0, 2, and 3 all give present own data properties first priority.
    scan(emitter, SlotFilter::PresentOwnData)?;
    emitter.instruction(Instruction::LocalGet(2));
    emitter.instruction(Instruction::I32Const(LOOKUP_DATA_OR_METHOD));
    emitter.instruction(Instruction::I32Eq);
    emitter.emit_if(BlockType::Empty);
    scan(emitter, SlotFilter::PrototypeMember)?;
    emitter.emit_else();
    emitter.instruction(Instruction::LocalGet(2));
    emitter.instruction(Instruction::I32Const(LOOKUP_WRITABLE_DATA));
    emitter.instruction(Instruction::I32Eq);
    emitter.emit_if(BlockType::Empty);
    scan(emitter, SlotFilter::AbsentData)?;
    emitter.emit_end();
    emitter.emit_end();
    emitter.emit_end();

    emitter.instruction(Instruction::I32Const(-1));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_field_name_scan_pass(
    emitter: &mut FunctionEmitter,
    field_names_type_idx: u32,
    names_local: u32,
    i_local: u32,
    len_local: u32,
    name_local: u32,
    string_eq_idx: Option<u32>,
    ctx: &CodegenCtx,
    filter: SlotFilter,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emitter.instruction(Instruction::I32Const(0));
    emitter.instruction(Instruction::LocalSet(i_local));
    emitter.emit_block(BlockType::Empty);
    emitter.emit_loop(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(i_local));
    emitter.instruction(Instruction::LocalGet(len_local));
    emitter.instruction(Instruction::I32Eq);
    emitter.instruction(Instruction::BrIf(1));
    emitter.instruction(Instruction::LocalGet(names_local));
    emitter.instruction(Instruction::LocalGet(i_local));
    emitter.instruction(Instruction::ArrayGet(field_names_type_idx));
    emit_slot_filter(emitter, ctx, filter)?;
    // A built-in class's internal slot is no property, and a write adds a
    // promised property rather than fill its slot. The first is present data
    // and the second absent, so no other filter could match them.
    let excluded = match filter {
        SlotFilter::PresentOwnData => Some(INTERNAL),
        SlotFilter::AbsentData => Some(PROMISED),
        SlotFilter::PrototypeMember | SlotFilter::Accessor => None,
    };
    if let Some(privacy) = excluded {
        emitter.instruction(Instruction::LocalGet(names_local));
        emitter.instruction(Instruction::LocalGet(i_local));
        emitter.instruction(Instruction::ArrayGet(field_names_type_idx));
        super::field_names::emit_name_has_privacy(emitter, ctx, privacy)?;
        emitter.instruction(Instruction::I32Eqz);
        emitter.instruction(Instruction::I32And);
    }
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(names_local));
    emitter.instruction(Instruction::LocalGet(i_local));
    emitter.instruction(Instruction::ArrayGet(field_names_type_idx));
    emitter.instruction(Instruction::LocalGet(name_local));
    if let Some(string_eq_idx) = string_eq_idx {
        emitter.instruction(Instruction::Call(string_eq_idx));
    } else {
        emitter.instruction(Instruction::RefEq);
    }
    emitter.emit_if(BlockType::Empty);
    emitter.instruction(Instruction::LocalGet(i_local));
    emitter.instruction(Instruction::Return);
    emitter.emit_end();
    emitter.emit_end();
    emitter.instruction(Instruction::LocalGet(i_local));
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::I32Add);
    emitter.instruction(Instruction::LocalSet(i_local));
    emitter.instruction(Instruction::Br(0));
    emitter.emit_end();
    emitter.emit_end();

    Ok(())
}

fn emit_slot_filter(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    filter: SlotFilter,
) -> Result<(), crate::compiler_error::CompilerFailure> {
    emit_name_flag(emitter, ctx)?;
    match filter {
        SlotFilter::PresentOwnData => {
            emitter.instruction(Instruction::I32Const(0));
            emitter.instruction(Instruction::I32GtS);
        }
        SlotFilter::AbsentData => {
            emitter.instruction(Instruction::I32Eqz);
        }
        SlotFilter::Accessor => {
            emitter.instruction(Instruction::I32Const(ACCESSOR_MARKER));
            emitter.instruction(Instruction::I32Eq);
        }
        SlotFilter::PrototypeMember => {
            let flag = emitter.add_anonymous_local(ValType::I32)?;
            emitter.instruction(Instruction::LocalTee(flag));
            emitter.instruction(Instruction::I32Const(METHOD_MARKER));
            emitter.instruction(Instruction::I32Eq);
            emitter.instruction(Instruction::LocalGet(flag));
            emitter.instruction(Instruction::I32Const(PROTOCOL_MARKER));
            emitter.instruction(Instruction::I32Eq);
            emitter.instruction(Instruction::I32Or);
        }
    }
    Ok(())
}
