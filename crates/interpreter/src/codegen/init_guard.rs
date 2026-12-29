//! Module variables read or written before their declaration has run.
//!
//! A function can run during module initialization, before a later `let`,
//! `const` or static field has been initialized. JavaScript throws a
//! `ReferenceError` there. A Wasm global already holds a zero or null default,
//! so a guarded global gets an `i32` flag that the start function sets once its
//! binding is initialized; every other access checks the flag first.
//!
//! Each guarded global is initialized once its declaration stores its value.
//! A static field is guarded field by field, so a function that runs during
//! its class's static initialization reads an earlier static and throws on a
//! later one. JavaScript would find `undefined` there, which a typed Wasm slot
//! can't hold, and its default would be a wrong value or a null reference. The
//! message names the class, as Node's does for a class not yet initialized.
//!
//! A private static field is the exception: JavaScript has no `#s` on the class
//! until its initializer runs, so using it earlier throws a `TypeError` there
//! and here. Its flag also answers `PrivateStaticDefined`.
//!
//! A class is guarded the same way: constructing it, calling one of its
//! static methods or testing `instanceof` against it before its declaration
//! has run throws. Its flag is set where the declaration stands, before its
//! static fields initialize, so they can use the class.
//!
//! Only a binding declared after some top-level code that could call a
//! function is guarded. Before that point nothing can reach a function body,
//! so the binding is always initialized by the time any function uses it.

use std::collections::{BTreeMap, BTreeSet};

use wasm_encoder::{BlockType, ConstExpr, GlobalSection, GlobalType, Instruction, ValType};

use crate::codegen::CodegenCtx;
use crate::codegen::function_emitter::FunctionEmitter;
use crate::codegen::symbol_table::SymbolTable;
use crate::compiler_error::CompilerFailure;
use crate::{MangledName, StmtId, TypedAst, TypedExprKind, TypedStmtKind};

/// One guarded global and the top-level statement that declares it.
#[derive(Clone, Debug, PartialEq)]
pub struct InitGuard {
    pub global: MangledName,
    pub subject: GuardSubject,
    pub declared_by: StmtId,
}

/// What a guard protects, which decides the error an early use throws.
#[derive(Clone, Debug, PartialEq)]
pub enum GuardSubject {
    /// A variable, a class, or a public static field, reported by its class's
    /// name. An early use throws a `ReferenceError`.
    Binding(String),
    /// A private static field, by its name (`#s`). An early use throws a
    /// `TypeError`.
    PrivateStatic(String),
}

/// How a guarded global is used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    Read,
    Write,
}

impl GuardSubject {
    /// The error class an early use throws.
    pub fn error_class(&self) -> &'static str {
        match self {
            Self::Binding(_) => "ReferenceError",
            Self::PrivateStatic(_) => "TypeError",
        }
    }

    /// Every message an early use can throw.
    pub fn messages(&self) -> [String; 2] {
        [Access::Read, Access::Write].map(|access| self.message(access))
    }

    /// The error's message, worded as Node words it.
    pub fn message(&self, access: Access) -> String {
        match (self, access) {
            (Self::Binding(binding), _) => {
                format!("Cannot access '{binding}' before initialization")
            }
            (Self::PrivateStatic(name), Access::Read) => format!(
                "Cannot read private member {name} from an object whose class did not declare it"
            ),
            (Self::PrivateStatic(name), Access::Write) => format!(
                "Cannot write private member {name} to an object whose class did not declare it"
            ),
        }
    }
}

/// A class that can be used before its declaration has run.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassGuard {
    pub name: String,
    /// What a use of the class goes through: the class itself (for
    /// `instanceof`), its constructor and its static methods.
    pub uses: Vec<MangledName>,
    /// The index into the top-level statements before which the class is
    /// declared.
    pub declared_at: usize,
}

/// A guarded binding's flag, as codegen allocated it.
#[derive(Clone, Debug, PartialEq)]
pub struct InitFlag {
    pub flag_idx: u32,
    /// The statement that initializes a global; `None` for a class, which no
    /// statement writes.
    pub declared_by: Option<StmtId>,
    pub subject: GuardSubject,
}

/// The module globals that need an initialization flag, in declaration order.
pub fn guarded_globals(ta: &TypedAst) -> Result<Vec<InitGuard>, CompilerFailure> {
    // Inherited mutable static slots have no top-level initializer; their
    // initialization point is their subclass's declaration in `guarded_classes`.
    // Excluding them here prevents a top-level write like `Sub.x = Sub.x + 1`
    // from being mistaken for a first declaration.
    let inherited_statics = inherited_static_global_names(ta);
    let declared: BTreeSet<&MangledName> = ta
        .globals
        .iter()
        .map(|g| &g.mangled_name)
        .filter(|mangled| !inherited_statics.contains(*mangled))
        .collect();
    let private_statics = private_static_names(ta);
    let mut seen = BTreeSet::new();
    let mut code_may_have_run = false;
    let mut guards = Vec::new();
    for &stmt_id in &ta.top_level_statements {
        let stmt = ta
            .try_stmt(stmt_id)
            .map_err(crate::codegen::arena_failure)?;
        // The initializer runs before its own binding is initialized.
        code_may_have_run |= may_run_code(ta, stmt_id, &inherited_statics)?;
        let TypedStmtKind::AssignGlobal { ident, mangled, .. } = &stmt.kind else {
            continue;
        };
        // `seen` records every first declaration, guarded or not, so a later
        // write is never taken for one.
        let is_first_declaration = declared.contains(mangled) && seen.insert(mangled);
        if !is_first_declaration || !code_may_have_run {
            continue;
        }
        guards.push(InitGuard {
            global: mangled.clone(),
            subject: match private_statics.get(mangled) {
                Some(name) => GuardSubject::PrivateStatic((*name).to_string()),
                None => GuardSubject::Binding(reported_binding(&ident.name).to_string()),
            },
            declared_by: stmt_id,
        });
    }
    Ok(guards)
}

/// The top-level classes that need an initialization flag.
pub fn guarded_classes(ta: &TypedAst) -> Result<Vec<ClassGuard>, CompilerFailure> {
    let inherited_statics = inherited_static_global_names(ta);
    let mut code_may_have_run = Vec::with_capacity(ta.top_level_statements.len() + 1);
    code_may_have_run.push(false);
    for &stmt_id in &ta.top_level_statements {
        let before = code_may_have_run.last().copied().unwrap_or(false);
        code_may_have_run.push(before || may_run_code(ta, stmt_id, &inherited_statics)?);
    }
    let mut guards = Vec::new();
    for decl in &ta.types {
        let crate::TypedTypeDecl::Class(class) = decl else {
            continue;
        };
        let Some(&declared_at) = ta.class_declaration_points.get(&class.mangled_name) else {
            continue;
        };
        if !code_may_have_run.get(declared_at).copied().unwrap_or(false) {
            continue;
        }
        let mangled = &class.mangled_name;
        let mut uses = vec![
            mangled.clone(),
            crate::mangle::extend(mangled, "constructor"),
        ];
        uses.extend(class_static_function_names(ta, class));
        uses.extend(class_inherited_static_global_names(ta, class));
        guards.push(ClassGuard {
            name: class.name.name.clone(),
            uses,
            declared_at,
        });
    }
    Ok(guards)
}

/// What each flag protects, for the analysis pass, which interns the messages
/// and notes the error classes the checks throw.
pub fn guard_subjects(ta: &TypedAst) -> Result<Vec<GuardSubject>, CompilerFailure> {
    let globals = guarded_globals(ta)?.into_iter().map(|guard| guard.subject);
    let classes = guarded_classes(ta)?
        .into_iter()
        .map(|class| GuardSubject::Binding(class.name));
    Ok(globals.chain(classes).collect())
}

fn inherited_static_global_names(ta: &TypedAst) -> BTreeSet<MangledName> {
    ta.types
        .iter()
        .filter_map(|decl| match decl {
            crate::TypedTypeDecl::Class(class) => {
                Some(class_inherited_static_global_names(ta, class))
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// The private static fields' names (`#s`), by their globals.
fn private_static_names(ta: &TypedAst) -> BTreeMap<MangledName, &str> {
    ta.types
        .iter()
        .filter_map(|decl| match decl {
            crate::TypedTypeDecl::Class(class) => Some(class),
            _ => None,
        })
        .flat_map(|class| {
            class
                .static_fields
                .iter()
                .filter(|(_, field)| field.private_name)
                .map(|(name, _)| {
                    (
                        crate::mangle::static_member(&class.mangled_name, name),
                        name.as_str(),
                    )
                })
        })
        .collect()
}

/// Whether running a top-level statement can call a function or access a class
/// binding before its declaration (such as a top-level write to an inherited
/// mutable static with an inert RHS like `Sub.x = 5`).
fn may_run_code(
    ta: &TypedAst,
    stmt_id: StmtId,
    inherited_statics: &BTreeSet<MangledName>,
) -> Result<bool, CompilerFailure> {
    let stmt = ta
        .try_stmt(stmt_id)
        .map_err(crate::codegen::arena_failure)?;
    match &stmt.kind {
        TypedStmtKind::AssignGlobal { mangled, value, .. } => {
            Ok(inherited_statics.contains(mangled) || !is_inert(ta, *value)?)
        }
        _ => Ok(true),
    }
}

/// Static fields are lowered to globals named `Class.field`; the binding a
/// read of one needs is its class.
fn reported_binding(global_name: &str) -> &str {
    global_name
        .split_once('.')
        .map_or(global_name, |(class, _)| class)
}

/// Allocates one flag per guarded global and class, starting unset. Returns
/// how many globals were added.
pub fn allocate_flags(
    ta: &TypedAst,
    globals: &mut GlobalSection,
    symbols: &mut SymbolTable,
    next_global_idx: &mut u32,
) -> Result<u32, CompilerFailure> {
    let guards = guarded_globals(ta)?;
    for guard in &guards {
        let flag_idx = allocate_flag(globals, next_global_idx)?;
        symbols.record_init_guard(
            guard.global.clone(),
            InitFlag {
                flag_idx,
                declared_by: Some(guard.declared_by),
                subject: guard.subject.clone(),
            },
        );
    }
    let classes = guarded_classes(ta)?;
    for class in &classes {
        let flag_idx = allocate_flag(globals, next_global_idx)?;
        for used in &class.uses {
            symbols.record_init_guard(
                used.clone(),
                InitFlag {
                    flag_idx,
                    declared_by: None,
                    subject: GuardSubject::Binding(class.name.clone()),
                },
            );
        }
        symbols.record_class_declaration_flag(class.declared_at, flag_idx);
    }
    crate::codegen::wasm_u32(guards.len() + classes.len())
}

fn allocate_flag(
    globals: &mut GlobalSection,
    next_global_idx: &mut u32,
) -> Result<u32, CompilerFailure> {
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(0),
    );
    let flag_idx = *next_global_idx;
    crate::codegen::next_index(next_global_idx)?;
    Ok(flag_idx)
}

/// Before a read or other use of a guarded global, function or class, throw
/// unless its binding is initialized.
pub(crate) fn emit_check(emitter: &mut FunctionEmitter, ctx: &CodegenCtx, global: &MangledName) {
    emit_access_check(emitter, ctx, global, Access::Read);
}

/// [`emit_check`] before a write to a guarded global.
pub(crate) fn emit_write_check(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    global: &MangledName,
) {
    emit_access_check(emitter, ctx, global, Access::Write);
}

fn emit_access_check(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    global: &MangledName,
    access: Access,
) {
    let Some(flag) = ctx.symbols.init_guard(global) else {
        return;
    };
    emitter.instruction(Instruction::GlobalGet(flag.flag_idx));
    emitter.instruction(Instruction::I32Eqz);
    emitter.emit_if(BlockType::Empty);
    crate::codegen::throw::emit_builtin_error_throw(
        emitter,
        ctx,
        flag.subject.error_class(),
        &flag.subject.message(access),
    );
    emitter.emit_end();
}

/// Push whether a private static field is defined. One without a flag is
/// initialized before any code can ask.
pub(crate) fn emit_is_defined(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    global: &MangledName,
) -> Result<(), CompilerFailure> {
    // A name that is no global has no flag either, and would read as defined.
    if ctx.symbols.global_idx(global).is_none() {
        return Err(crate::codegen::internal_failure(
            "a private static's global was not declared",
        ));
    }
    emitter.instruction(match ctx.symbols.init_guard(global) {
        Some(flag) => Instruction::GlobalGet(flag.flag_idx),
        None => Instruction::I32Const(1),
    });
    Ok(())
}

/// Whether `stmt`, a write to `global`, is its declaration, which marks it
/// initialized; any other write is checked.
pub(crate) fn is_declaration(ctx: &CodegenCtx, global: &MangledName, stmt: StmtId) -> bool {
    ctx.symbols
        .init_guard(global)
        .is_some_and(|flag| flag.declared_by == Some(stmt))
}

/// Mark the classes declared before top-level statement `index` initialized.
pub(crate) fn emit_mark_classes_declared(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    index: usize,
) {
    for &flag_idx in ctx.symbols.class_declaration_flags(index) {
        emitter.instruction(Instruction::I32Const(1));
        emitter.instruction(Instruction::GlobalSet(flag_idx));
    }
}

pub(crate) fn emit_mark_initialized(
    emitter: &mut FunctionEmitter,
    ctx: &CodegenCtx,
    global: &MangledName,
) {
    let Some(flag) = ctx.symbols.init_guard(global) else {
        return;
    };
    emitter.instruction(Instruction::I32Const(1));
    emitter.instruction(Instruction::GlobalSet(flag.flag_idx));
}

/// Whether evaluating `expr` can never run a function body or read a class
/// binding that may still be uninitialized.
fn is_inert(ta: &TypedAst, expr: crate::ExprId) -> Result<bool, CompilerFailure> {
    let expr = ta.try_expr(expr).map_err(crate::codegen::arena_failure)?;
    Ok(match &expr.kind {
        TypedExprKind::Number(_)
        | TypedExprKind::BigInt(_)
        | TypedExprKind::String(_)
        | TypedExprKind::Boolean(_)
        | TypedExprKind::Null => true,
        // Reading a static function reads its class binding.
        TypedExprKind::FunctionRef { mangled, .. } => !is_class_static_function_name(ta, mangled),
        // An operator on an object can call its `toString` or `valueOf`.
        TypedExprKind::Unary { operand, .. } => is_primitive_literal(ta, *operand)?,
        TypedExprKind::Binary { lhs, rhs, .. } => {
            is_primitive_literal(ta, *lhs)? && is_primitive_literal(ta, *rhs)?
        }
        TypedExprKind::TupleLiteral { elements, .. } => all_inert(ta, elements.iter().copied())?,
        TypedExprKind::ArrayLiteral { elements, .. } => {
            let mut values = Vec::with_capacity(elements.len());
            for element in elements {
                let crate::TypedArrayElement::Value(id) = element else {
                    return Ok(false);
                };
                values.push(*id);
            }
            all_inert(ta, values.into_iter())?
        }
        _ => false,
    })
}

fn is_class_static_function_name(ta: &TypedAst, mangled: &MangledName) -> bool {
    ta.types.iter().any(|decl| {
        let crate::TypedTypeDecl::Class(class) = decl else {
            return false;
        };
        is_class_static_function(class, mangled)
    })
}

fn class_static_function_names(ta: &TypedAst, class: &crate::TypedClassDecl) -> Vec<MangledName> {
    let mut names: BTreeSet<MangledName> = static_method_names(class).collect();
    for function in &ta.functions {
        if is_class_static_function(class, &function.mangled_name) {
            names.insert(function.mangled_name.clone());
        }
    }
    names.into_iter().collect()
}

/// Inherited mutable static field slots declared on `class` (which have no
/// top-level initializer of their own and therefore no global init guard).
/// Guarding them under `class`'s declaration flag rejects reads and writes
/// through `class` before its declaration runs.
fn class_inherited_static_global_names(
    ta: &TypedAst,
    class: &crate::TypedClassDecl,
) -> Vec<MangledName> {
    ta.globals
        .iter()
        .filter(|g| {
            crate::codegen::class_static_field_name(&class.mangled_name, &g.mangled_name)
                .is_some_and(|field| !class.static_fields.contains_key(&field))
        })
        .map(|g| g.mangled_name.clone())
        .collect()
}

fn is_class_static_function(class: &crate::TypedClassDecl, mangled: &MangledName) -> bool {
    mangled
        .as_str()
        .strip_prefix(class.mangled_name.as_str())
        .is_some_and(|rest| rest.starts_with("#static#"))
}

fn static_method_names(class: &crate::TypedClassDecl) -> impl Iterator<Item = MangledName> + '_ {
    class
        .static_methods
        .keys()
        .map(|method| crate::mangle::static_member(&class.mangled_name, method))
}

fn is_primitive_literal(ta: &TypedAst, expr: crate::ExprId) -> Result<bool, CompilerFailure> {
    let expr = ta.try_expr(expr).map_err(crate::codegen::arena_failure)?;
    Ok(matches!(
        expr.kind,
        TypedExprKind::Number(_)
            | TypedExprKind::BigInt(_)
            | TypedExprKind::String(_)
            | TypedExprKind::Boolean(_)
    ))
}

fn all_inert(
    ta: &TypedAst,
    mut exprs: impl Iterator<Item = crate::ExprId>,
) -> Result<bool, CompilerFailure> {
    exprs.try_fold(true, |inert, id| Ok(inert && is_inert(ta, id)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_write_with_inert_rhs_before_subclass_declaration_guards_subclass() {
        let source = "\
            class Base { static x: number = 1; }\n\
            Sub.x = 5;\n\
            class Sub extends Base {}\n\
            function main(): void {}\n";
        let (ta, diagnostics) = crate::compile::typecheck_to_typed_ast(source, crate::FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let globals = guarded_globals(&ta).unwrap();
        assert!(
            !globals
                .iter()
                .any(|g| g.global.as_str().ends_with("Sub#static#x")),
            "inherited static write must not be treated as a global declaration: {globals:?}"
        );
        let classes = guarded_classes(&ta).unwrap();
        assert!(
            classes.iter().any(|c| {
                c.name == "Sub" && c.uses.iter().any(|u| u.as_str().ends_with("Sub#static#x"))
            }),
            "subclass must be TDZ-guarded when written before its declaration: {classes:?}"
        );
    }
}
