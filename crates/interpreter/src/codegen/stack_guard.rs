//! Wasm call-stack guard emission: charges each function frame against the
//! runtime's `submilli:prelude#__stack_remaining` global on entry, restores it
//! on return and `try_table` unwind, and calls `submilli:prelude#__throw_stack_overflow`
//! (throwing a catchable `RangeError: Maximum call stack size exceeded`) before
//! the engine's hard `max_wasm_stack` traps.

use wasm_encoder::{
    BlockType, Function, FunctionSection, ImportSection, Instruction, Module, TypeSection, ValType,
};
use wasmparser::{
    CompositeInnerType, FunctionSectionReader, ImportSectionReader, Imports, Parser, Payload,
    TypeRef, TypeSectionReader,
};

use crate::codegen::CodegenCtx;
use crate::codegen::function_emitter::FunctionEmitter;
use crate::codegen::symbol_table::SymbolTable;
use crate::compiler_error::CompilerFailure;

/// Matches `submilli-wasm`'s `size_of::<Frame>()` on 64-bit targets.
const FRAME_HEADER_BYTES: usize = 72;

/// Matches `submilli-wasm`'s `SLOT_CHARGE` (bytes charged per operand/local slot).
const SLOT_BYTES: usize = 8;

/// Extra slots reserved for the guard's own prologue/epilogue operands and
/// conservative rounding so the soft counter never underestimates the engine.
const GUARD_SLACK_SLOTS: usize = 4;

/// Minimum byte charge per guarded Wasm frame.
///
/// With the default 8 MiB `max_wasm_stack`, this caps simple recursive script
/// functions and closures alike around ~10,000–16,000 frames (matching V8's
/// ~10,000-frame ballpark) while keeping the full 8 MiB native budget available
/// for host-method re-entry, and allowing minimal value-returning programs
/// (`__main_output` + `main`) under the server's 1 KiB minimum stack setting.
/// Larger frames charge their exact higher footprint so they still hit the soft
/// `RangeError` before the engine traps.
const MIN_FRAME_BYTES: usize = 512;

/// Unconditional `submilli:prelude` imports for the soft call-stack guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackGuardImports {
    pub stack_remaining_global: u32,
    pub throw_overflow_func: u32,
}

/// Active stack-guard charge emitted at a function's prologue, used to emit
/// matching epilogues and `try_table` save/restore sequences.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameGuard {
    stack_global: u32,
    cost: i32,
}

impl FrameGuard {
    /// Emit a stack-guard prologue into `func` if `symbols` carries the guard
    /// imports. Returns the matching [`FrameGuard`] for epilogue emission.
    pub(crate) fn emit_if_guarded(
        func: &mut Function,
        symbols: &SymbolTable,
        n_params: usize,
        n_locals: usize,
        max_operands: usize,
    ) -> Option<Self> {
        let imports = symbols.stack_guard()?;
        let cost = frame_cost(n_params, n_locals, max_operands);
        func.instruction(&Instruction::GlobalGet(imports.stack_remaining_global));
        func.instruction(&Instruction::I32Const(cost));
        func.instruction(&Instruction::I32LtS);
        func.instruction(&Instruction::If(BlockType::Empty));
        func.instruction(&Instruction::Call(imports.throw_overflow_func));
        func.instruction(&Instruction::Unreachable);
        func.instruction(&Instruction::End);
        func.instruction(&Instruction::GlobalGet(imports.stack_remaining_global));
        func.instruction(&Instruction::I32Const(cost));
        func.instruction(&Instruction::I32Sub);
        func.instruction(&Instruction::GlobalSet(imports.stack_remaining_global));
        Some(Self {
            stack_global: imports.stack_remaining_global,
            cost,
        })
    }

    /// Credit this frame's budget back on normal return or fallthrough. Leaves
    /// any return value on the operand stack untouched.
    pub(crate) fn emit_epilogue(self, func: &mut Function) {
        func.instruction(&Instruction::GlobalGet(self.stack_global));
        func.instruction(&Instruction::I32Const(self.cost));
        func.instruction(&Instruction::I32Add);
        func.instruction(&Instruction::GlobalSet(self.stack_global));
    }

    /// Save `__stack_remaining` into `local` before entering a raw `try_table`.
    pub(crate) fn emit_save_to(self, func: &mut Function, local: u32) {
        func.instruction(&Instruction::GlobalGet(self.stack_global));
        func.instruction(&Instruction::LocalSet(local));
    }

    /// Restore `__stack_remaining` from `local` in a raw `try_table` catch pad.
    pub(crate) fn emit_restore_from(self, func: &mut Function, local: u32) {
        func.instruction(&Instruction::LocalGet(local));
        func.instruction(&Instruction::GlobalSet(self.stack_global));
    }
}

/// Emit the optional stack-guard epilogue followed by `Instruction::Return`.
pub(crate) fn emit_return(func: &mut Function, guard: Option<FrameGuard>) {
    if let Some(guard) = guard {
        guard.emit_epilogue(func);
    }
    func.instruction(&Instruction::Return);
}

/// Save `__stack_remaining` into an anonymous local before entering a
/// `try_table` so its catch pad can restore the exact budget after unwinding.
pub(crate) fn emit_save(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
) -> Result<Option<u32>, CompilerFailure> {
    let Some(imports) = ctx.symbols.stack_guard() else {
        return Ok(None);
    };
    let saved = emitter.add_anonymous_local(ValType::I32)?;
    emitter.instruction(Instruction::GlobalGet(imports.stack_remaining_global));
    emitter.instruction(Instruction::LocalSet(saved));
    Ok(Some(saved))
}

/// Restore `__stack_remaining` from the local returned by [`emit_save`].
pub(crate) fn emit_restore(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, saved: Option<u32>) {
    if let (Some(imports), Some(saved)) = (ctx.symbols.stack_guard(), saved) {
        emitter.instruction(Instruction::LocalGet(saved));
        emitter.instruction(Instruction::GlobalSet(imports.stack_remaining_global));
    }
}

#[derive(Clone, Copy, Debug)]
enum TypeArity {
    Func { params: usize, results: usize },
    Struct { fields: usize },
    Other,
}

/// Type and function arities extracted from the finalized Wasm module sections
/// before emitting function bodies, enabling exact operand-stack height
/// estimation without duplicating type tracking across codegen emitters.
#[derive(Debug, Default)]
pub(crate) struct ModuleArities {
    types: Vec<TypeArity>,
    func_types: Vec<u32>,
}

impl ModuleArities {
    pub(crate) fn from_sections(
        type_section: &TypeSection,
        import_section: &ImportSection,
        function_section: &FunctionSection,
    ) -> Result<Self, CompilerFailure> {
        let mut module = Module::new();
        if !type_section.is_empty() {
            module.section(type_section);
        }
        if !import_section.is_empty() {
            module.section(import_section);
        }
        if !function_section.is_empty() {
            module.section(function_section);
        }
        let bytes = module.finish();

        let mut types = Vec::new();
        let mut func_types = Vec::new();
        for payload in Parser::new(0).parse_all(&bytes) {
            let payload = payload.map_err(|err| {
                crate::codegen::internal_failure(format!("encoded module header unreadable: {err}"))
            })?;
            match payload {
                Payload::TypeSection(reader) => parse_type_section(reader, &mut types)?,
                Payload::ImportSection(reader) => parse_import_section(reader, &mut func_types)?,
                Payload::FunctionSection(reader) => {
                    parse_function_section(reader, &mut func_types)?;
                    // Stop before `Payload::End`, which rejects a module that has a
                    // non-empty function section without a matching code section.
                    break;
                }
                _ => {}
            }
        }

        Ok(Self { types, func_types })
    }

    fn func_call(&self, func_idx: u32) -> Option<(usize, usize)> {
        let type_idx = *self.func_types.get(func_idx as usize)?;
        self.type_call(type_idx)
    }

    fn type_call(&self, type_idx: u32) -> Option<(usize, usize)> {
        match *self.types.get(type_idx as usize)? {
            TypeArity::Func { params, results } => Some((params, results)),
            _ => None,
        }
    }

    fn struct_fields(&self, type_idx: u32) -> Option<usize> {
        match *self.types.get(type_idx as usize)? {
            TypeArity::Struct { fields } => Some(fields),
            _ => None,
        }
    }
}

/// Upper bound on the operand-stack height reached by `instructions`.
///
/// When `arities` is supplied (all real codegen), `call`, `call_ref`, and
/// `struct.new` consume their exact operand counts so frames are sized tightly.
/// Without `arities` (standalone unit tests), those ops fall back to a
/// conservative `+1`.
pub(crate) fn estimate_max_operands(
    instructions: &[Instruction<'_>],
    arities: Option<&ModuleArities>,
) -> usize {
    let mut cur = 0usize;
    let mut peak = 0usize;
    let mut blocks: Vec<(usize, bool)> = Vec::new();

    for inst in instructions {
        match inst {
            Instruction::Block(ty) | Instruction::Loop(ty) | Instruction::TryTable(ty, _) => {
                blocks.push((cur, !matches!(ty, BlockType::Empty)));
            }
            Instruction::If(ty) => {
                cur = cur.saturating_sub(1);
                blocks.push((cur, !matches!(ty, BlockType::Empty)));
            }
            Instruction::Else => {
                cur = blocks.last().map_or(0, |(base, _)| *base);
            }
            Instruction::End => {
                if let Some((base, has_result)) = blocks.pop() {
                    cur = base.saturating_add(usize::from(has_result));
                    peak = peak.max(cur);
                }
            }
            Instruction::Unreachable
            | Instruction::Return
            | Instruction::Br(_)
            | Instruction::BrTable(_, _)
            | Instruction::Throw(_)
            | Instruction::ThrowRef => {
                cur = blocks.last().map_or(0, |(base, _)| *base);
            }
            Instruction::Call(func_idx) => {
                if let Some((params, results)) = arities.and_then(|a| a.func_call(*func_idx)) {
                    cur = cur.saturating_sub(params).saturating_add(results);
                } else {
                    cur = cur.saturating_add(1);
                }
                peak = peak.max(cur);
            }
            Instruction::CallRef(type_idx)
            | Instruction::CallIndirect {
                type_index: type_idx,
                ..
            } => {
                if let Some((params, results)) = arities.and_then(|a| a.type_call(*type_idx)) {
                    cur = cur
                        .saturating_sub(params.saturating_add(1))
                        .saturating_add(results);
                } else {
                    cur = cur.saturating_add(1);
                }
                peak = peak.max(cur);
            }
            Instruction::StructNew(type_idx) => {
                if let Some(fields) = arities.and_then(|a| a.struct_fields(*type_idx)) {
                    cur = cur.saturating_sub(fields).saturating_add(1);
                } else {
                    cur = cur.saturating_add(1);
                }
                peak = peak.max(cur);
            }
            Instruction::LocalGet(_)
            | Instruction::GlobalGet(_)
            | Instruction::I32Const(_)
            | Instruction::I64Const(_)
            | Instruction::F32Const(_)
            | Instruction::F64Const(_)
            | Instruction::RefNull(_)
            | Instruction::RefFunc(_)
            | Instruction::StructNewDefault(_)
            | Instruction::MemorySize(_)
            | Instruction::TableSize(_) => {
                cur = cur.saturating_add(1);
                peak = peak.max(cur);
            }
            Instruction::ArrayNewFixed { array_size, .. } => {
                cur = cur.saturating_sub(*array_size as usize).saturating_add(1);
                peak = peak.max(cur);
            }
            Instruction::Drop
            | Instruction::LocalSet(_)
            | Instruction::GlobalSet(_)
            | Instruction::BrIf(_)
            | Instruction::I32Add
            | Instruction::I32Sub
            | Instruction::I32Mul
            | Instruction::I32DivS
            | Instruction::I32DivU
            | Instruction::I32RemS
            | Instruction::I32RemU
            | Instruction::I32And
            | Instruction::I32Or
            | Instruction::I32Xor
            | Instruction::I32Shl
            | Instruction::I32ShrS
            | Instruction::I32ShrU
            | Instruction::I32Rotl
            | Instruction::I32Rotr
            | Instruction::I32Eq
            | Instruction::I32Ne
            | Instruction::I32LtS
            | Instruction::I32LtU
            | Instruction::I32GtS
            | Instruction::I32GtU
            | Instruction::I32LeS
            | Instruction::I32LeU
            | Instruction::I32GeS
            | Instruction::I32GeU
            | Instruction::I64Add
            | Instruction::I64Sub
            | Instruction::I64Mul
            | Instruction::I64DivS
            | Instruction::I64DivU
            | Instruction::I64RemS
            | Instruction::I64RemU
            | Instruction::I64And
            | Instruction::I64Or
            | Instruction::I64Xor
            | Instruction::I64Shl
            | Instruction::I64ShrS
            | Instruction::I64ShrU
            | Instruction::I64Rotl
            | Instruction::I64Rotr
            | Instruction::I64Eq
            | Instruction::I64Ne
            | Instruction::I64LtS
            | Instruction::I64LtU
            | Instruction::I64GtS
            | Instruction::I64GtU
            | Instruction::I64LeS
            | Instruction::I64LeU
            | Instruction::I64GeS
            | Instruction::I64GeU
            | Instruction::F32Add
            | Instruction::F32Sub
            | Instruction::F32Mul
            | Instruction::F32Div
            | Instruction::F32Min
            | Instruction::F32Max
            | Instruction::F32Copysign
            | Instruction::F32Eq
            | Instruction::F32Ne
            | Instruction::F32Lt
            | Instruction::F32Gt
            | Instruction::F32Le
            | Instruction::F32Ge
            | Instruction::F64Add
            | Instruction::F64Sub
            | Instruction::F64Mul
            | Instruction::F64Div
            | Instruction::F64Min
            | Instruction::F64Max
            | Instruction::F64Copysign
            | Instruction::F64Eq
            | Instruction::F64Ne
            | Instruction::F64Lt
            | Instruction::F64Gt
            | Instruction::F64Le
            | Instruction::F64Ge
            | Instruction::RefEq
            | Instruction::ArrayGet(_)
            | Instruction::ArrayGetS(_)
            | Instruction::ArrayGetU(_)
            | Instruction::ArrayNew(_)
            | Instruction::ArrayNewData { .. }
            | Instruction::ArrayNewElem { .. }
            | Instruction::TableGrow(_) => {
                cur = cur.saturating_sub(1);
            }
            Instruction::Select
            | Instruction::TypedSelect(_)
            | Instruction::StructSet { .. }
            | Instruction::I32Store(_)
            | Instruction::I64Store(_)
            | Instruction::F32Store(_)
            | Instruction::F64Store(_)
            | Instruction::TableSet(_) => {
                cur = cur.saturating_sub(2);
            }
            Instruction::ArraySet(_)
            | Instruction::TableFill(_)
            | Instruction::TableCopy { .. }
            | Instruction::TableInit { .. }
            | Instruction::MemoryCopy { .. }
            | Instruction::MemoryFill(_)
            | Instruction::MemoryInit { .. } => {
                cur = cur.saturating_sub(3);
            }
            Instruction::ArrayFill(_) => {
                cur = cur.saturating_sub(4);
            }
            Instruction::ArrayCopy { .. } => {
                cur = cur.saturating_sub(5);
            }
            _ => {}
        }
    }

    peak
}

fn frame_cost(n_params: usize, n_locals: usize, max_operands: usize) -> i32 {
    let slots = n_params
        .saturating_add(n_locals)
        .saturating_add(max_operands)
        .saturating_add(GUARD_SLACK_SLOTS);
    let actual = FRAME_HEADER_BYTES.saturating_add(slots.saturating_mul(SLOT_BYTES));
    let bytes = actual.max(MIN_FRAME_BYTES);
    i32::try_from(bytes).unwrap_or(i32::MAX)
}

fn parse_type_section(
    reader: TypeSectionReader<'_>,
    types: &mut Vec<TypeArity>,
) -> Result<(), CompilerFailure> {
    for group in reader {
        let group =
            group.map_err(|_| crate::codegen::internal_failure("encoded type entry unreadable"))?;
        for sub in group.into_types() {
            let arity = match sub.composite_type.inner {
                CompositeInnerType::Func(func) => TypeArity::Func {
                    params: func.params().len(),
                    results: func.results().len(),
                },
                CompositeInnerType::Struct(st) => TypeArity::Struct {
                    fields: st.fields.len(),
                },
                CompositeInnerType::Array(_) | CompositeInnerType::Cont(_) => TypeArity::Other,
            };
            types.push(arity);
        }
    }
    Ok(())
}

fn parse_import_section(
    reader: ImportSectionReader<'_>,
    func_types: &mut Vec<u32>,
) -> Result<(), CompilerFailure> {
    for entry in reader {
        let entry = entry
            .map_err(|_| crate::codegen::internal_failure("encoded import entry unreadable"))?;
        match entry {
            Imports::Single(_, imp) => {
                if let TypeRef::Func(type_idx) = imp.ty {
                    func_types.push(type_idx);
                }
            }
            Imports::Compact1 { items, .. } => {
                for item in items {
                    let item = item.map_err(|_| {
                        crate::codegen::internal_failure("encoded import item unreadable")
                    })?;
                    if let TypeRef::Func(type_idx) = item.ty {
                        func_types.push(type_idx);
                    }
                }
            }
            Imports::Compact2 { ty, names, .. } => {
                if let TypeRef::Func(type_idx) = ty {
                    for name in names {
                        let _ = name.map_err(|_| {
                            crate::codegen::internal_failure("encoded import name unreadable")
                        })?;
                        func_types.push(type_idx);
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_function_section(
    reader: FunctionSectionReader<'_>,
    func_types: &mut Vec<u32>,
) -> Result<(), CompilerFailure> {
    for type_idx in reader {
        let type_idx = type_idx
            .map_err(|_| crate::codegen::internal_failure("encoded function entry unreadable"))?;
        func_types.push(type_idx);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_tracks_deep_nested_expression() {
        let mut instructions = Vec::new();
        for _ in 0..50 {
            instructions.push(Instruction::F64Const(1.0.into()));
        }
        instructions.push(Instruction::Call(0));
        for _ in 0..50 {
            instructions.push(Instruction::F64Add);
        }
        assert_eq!(estimate_max_operands(&instructions, None), 51);
    }

    #[test]
    fn estimate_uses_exact_call_and_struct_arities() {
        let mut types = TypeSection::new();
        types
            .ty()
            .function([ValType::F64, ValType::F64], [ValType::F64]);
        types.ty().struct_([
            wasm_encoder::FieldType {
                element_type: wasm_encoder::StorageType::Val(ValType::I32),
                mutable: false,
            },
            wasm_encoder::FieldType {
                element_type: wasm_encoder::StorageType::Val(ValType::F64),
                mutable: false,
            },
            wasm_encoder::FieldType {
                element_type: wasm_encoder::StorageType::Val(ValType::I64),
                mutable: false,
            },
        ]);
        let imports = ImportSection::new();
        let mut functions = FunctionSection::new();
        functions.function(0);
        let arities = ModuleArities::from_sections(&types, &imports, &functions).expect("arities");

        let instructions = [
            Instruction::I32Const(0),
            Instruction::F64Const(1.0.into()),
            Instruction::I64Const(0),
            Instruction::StructNew(1),
            Instruction::Drop,
            Instruction::F64Const(1.0.into()),
            Instruction::F64Const(2.0.into()),
            Instruction::Call(0),
            Instruction::Drop,
            Instruction::F64Const(3.0.into()),
            Instruction::F64Const(4.0.into()),
            Instruction::Call(0),
            Instruction::Drop,
        ];
        assert_eq!(estimate_max_operands(&instructions, Some(&arities)), 3);
    }
}
