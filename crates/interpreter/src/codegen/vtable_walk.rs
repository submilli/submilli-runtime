//! Exception-safe depth accounting around generated structural vtable bodies.

use wasm_encoder::{BlockType, Catch, Function, Instruction, ValType};

use super::internal_failure;
use super::symbol_table::SymbolTable;
use crate::compiler_error::CompilerFailure;

pub(super) fn guarded_body(
    body: u32,
    params: u32,
    result: ValType,
    symbols: &SymbolTable,
) -> Result<Function, CompilerFailure> {
    let enter = symbols
        .prelude_func_idx("vtable_walk_enter")
        .ok_or_else(|| internal_failure("the vtable walk guard is not imported"))?;
    let leave = symbols
        .prelude_func_idx("vtable_walk_leave")
        .ok_or_else(|| internal_failure("the vtable walk guard is not imported"))?;
    let has_guard = symbols.stack_guard().is_some();
    let locals: Vec<(u32, ValType)> = if has_guard {
        vec![(1, ValType::I32)]
    } else {
        Vec::new()
    };
    let saved_stack_local = params;
    let mut f = Function::new(locals);
    let guard = super::stack_guard::FrameGuard::emit_if_guarded(
        &mut f,
        symbols,
        params as usize,
        usize::from(has_guard),
        (params as usize).saturating_add(4),
    );
    if let Some(guard) = guard {
        guard.emit_save_to(&mut f, saved_stack_local);
    }
    // An entry failure belongs to the caller's frame: do not decrement it here.
    f.instruction(&Instruction::Call(enter));
    f.instruction(&Instruction::Block(BlockType::Result(ValType::EXNREF)));
    f.instruction(&Instruction::TryTable(
        BlockType::Result(result),
        std::borrow::Cow::Owned(vec![Catch::AllRef { label: 0 }]),
    ));
    for param in 0..params {
        f.instruction(&Instruction::LocalGet(param));
    }
    f.instruction(&Instruction::Call(body));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Call(leave));
    super::stack_guard::emit_return(&mut f, guard);
    f.instruction(&Instruction::End);
    if let Some(guard) = guard {
        guard.emit_restore_from(&mut f, saved_stack_local);
    }
    f.instruction(&Instruction::Call(leave));
    f.instruction(&Instruction::ThrowRef);
    f.instruction(&Instruction::End);
    Ok(f)
}
