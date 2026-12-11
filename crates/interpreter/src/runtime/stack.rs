//! Soft call-stack accounting and catchable `RangeError` overflow handling.
//!
//! Pure Wasm recursion and host-to-guest re-entry share a store-bound mutable
//! global (`submilli:prelude#__stack_remaining`, in bytes). Each Wasm function
//! charges its frame cost on entry and restores it on return or `try_table`
//! unwind; each host re-entry charges its measured native-stack crossing
//! through [`call_guest_async`] and restores it when the call returns. When the
//! budget cannot cover the next frame or crossing — or if a nested engine call
//! still hits `Trap::StackOverflow` — the runtime throws a catchable guest
//! `RangeError("Maximum call stack size exceeded")` instead of trapping.

use std::cell::Cell;
use std::future::Future;

use wasmtime::{
    Caller, Func, FuncType, Global, GlobalType, Instance, Linker, Module, Mutability, Store, Val,
    ValType,
};

use crate::runtime::StoreData;
use crate::runtime::host::{register_host_fn, stack_overflow_error, throw_host_error};

/// Standard JavaScript message for call stack exhaustion.
pub const MAX_CALL_STACK_MESSAGE: &str = "Maximum call stack size exceeded";

/// Extra stack budget granted to `submilli-wasm` on top of `max_wasm_stack`.
///
/// The soft guard checks `__stack_remaining` inside the callee's prologue,
/// which runs after `submilli-wasm` pushes the callee's frame. Reserving 1 MiB
/// above `max_wasm_stack` ensures any valid single Wasm frame (up to 50,000
/// locals plus operands) can enter its prologue and throw a catchable
/// `RangeError` instead of trapping in `push_call`, even on small configured
/// stack budgets like `1 KiB` or `16 KiB`.
pub(crate) const ENGINE_FRAME_HEADROOM: usize = 1024 * 1024;

/// Conservative native-stack charge for a host crossing when no outer entry
/// recorded a thread stack base (e.g., direct test invocations).
const DEFAULT_HOST_CROSSING_BYTES: usize = 4 * 1024;

pub(crate) fn stack_remaining_name() -> crate::MangledName {
    crate::mangle::prelude("__stack_remaining")
}

pub(crate) fn throw_stack_overflow_name() -> crate::MangledName {
    crate::mangle::prelude("__throw_stack_overflow")
}

/// Register the store-less host helper compiled Wasm calls when a function
/// prologue detects stack exhaustion.
pub(crate) fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    register_host_fn(
        linker,
        crate::runtime::prelude::MODULE_NAME,
        throw_stack_overflow_name(),
        FuncType::new(&engine, [], []),
        |_caller, _params, _results| Err(stack_overflow_error()),
    )
}

/// Define the store-bound mutable `__stack_remaining` global initialized from
/// the store's configured `max_wasm_stack`.
pub(crate) fn install_store_bound(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
) -> wasmtime::Result<Global> {
    let initial = soft_stack_limit(store.data().max_wasm_stack);
    let global = Global::new(
        &mut *store,
        GlobalType::new(ValType::I32, Mutability::Var),
        Val::I32(initial),
    )?;
    linker.define(
        &mut *store,
        crate::runtime::prelude::MODULE_NAME,
        stack_remaining_name().as_str(),
        global,
    )?;
    Ok(global)
}

/// Instantiate a module (running its Wasm start function) at the top level of
/// a store, resetting `__stack_remaining` before and after and recording this
/// thread's stack address across polls so nested host re-entries measure their
/// real native-stack delta.
pub(crate) async fn instantiate_top_level_async(
    linker: &Linker<StoreData>,
    store: &mut Store<StoreData>,
    module: &Module,
) -> wasmtime::Result<Instance> {
    reset_budget(store);
    let outcome = poll_with_native_sp!(linker.instantiate_async(&mut *store, module));
    reset_budget(store);
    outcome
}

/// Invoke a top-level guest export on `store`, bracketing it with full soft
/// stack budget reset and native-stack base tracking across polls.
pub(crate) async fn call_top_level_async(
    store: &mut Store<StoreData>,
    func: Func,
    args: &[Val],
    results: &mut [Val],
) -> wasmtime::Result<()> {
    reset_budget(store);
    let outcome = poll_with_native_sp!(func.call_async(&mut *store, args, results));
    reset_budget(store);
    outcome
}

/// Re-enter guest code from a host function, charging the measured native-stack
/// crossing against `__stack_remaining` and turning any stack exhaustion (soft
/// or engine-level `Trap::StackOverflow`) into a catchable guest `RangeError`.
pub(crate) async fn call_guest_async(
    caller: &mut Caller<'_, StoreData>,
    func: Func,
    args: &[Val],
    results: &mut [Val],
) -> wasmtime::Result<()> {
    let stack_global = caller
        .data()
        .host_abi
        .as_ref()
        .map(|abi| abi.stack_remaining);
    let saved_remaining = stack_global.and_then(|global| global.get(&mut *caller).i32());

    let current_sp = native_stack_position();
    let prev_sp = LAST_NATIVE_SP.try_with(Cell::get).unwrap_or(0);
    let crossing_bytes = if prev_sp == 0 {
        DEFAULT_HOST_CROSSING_BYTES
    } else {
        prev_sp
            .abs_diff(current_sp)
            .max(DEFAULT_HOST_CROSSING_BYTES)
    };

    if let (Some(global), Some(saved)) = (stack_global, saved_remaining) {
        let charge = i32::try_from(crossing_bytes).unwrap_or(i32::MAX);
        if saved < charge {
            return Err(throw_host_error(caller, stack_overflow_error()));
        }
        let _ = global.set(&mut *caller, Val::I32(saved.saturating_sub(charge)));
    }

    let outcome = poll_with_native_sp!(func.call_async(&mut *caller, args, results));

    if let (Some(global), Some(saved)) = (stack_global, saved_remaining) {
        let _ = global.set(&mut *caller, Val::I32(saved));
    }

    match outcome {
        Ok(()) => Ok(()),
        Err(err)
            if err.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::StackOverflow) =>
        {
            Err(throw_host_error(caller, stack_overflow_error()))
        }
        Err(err) => Err(err),
    }
}

fn soft_stack_limit(max_wasm_stack: usize) -> i32 {
    i32::try_from(max_wasm_stack).unwrap_or(i32::MAX)
}

fn reset_budget(store: &mut Store<StoreData>) {
    let Some(global) = store
        .data()
        .host_abi
        .as_ref()
        .map(|abi| abi.stack_remaining)
    else {
        return;
    };
    let limit = soft_stack_limit(store.data().max_wasm_stack);
    let _ = global.set(&mut *store, Val::I32(limit));
}

macro_rules! poll_with_native_sp {
    ($future:expr) => {{
        let mut future = std::pin::pin!($future);
        std::future::poll_fn(|cx| {
            let _guard = NativeSpGuard::enter();
            future.as_mut().poll(cx)
        })
        .await
    }};
}
use poll_with_native_sp;

thread_local! {
    /// Native stack address at the most recent tracked guest entry/re-entry on
    /// this thread (`0` outside any tracked poll). Restored on every poll exit
    /// so async task migration across worker threads never compares pointers
    /// from different thread stacks.
    static LAST_NATIVE_SP: Cell<usize> = const { Cell::new(0) };
}

#[inline(never)]
fn native_stack_position() -> usize {
    let marker = 0u8;
    std::hint::black_box(std::ptr::addr_of!(marker)).addr()
}

struct NativeSpGuard(usize);

impl NativeSpGuard {
    fn enter() -> Self {
        let current = native_stack_position();
        let previous = LAST_NATIVE_SP
            .try_with(|cell| cell.replace(current))
            .unwrap_or(0);
        Self(previous)
    }
}

impl Drop for NativeSpGuard {
    fn drop(&mut self) {
        let _ = LAST_NATIVE_SP.try_with(|cell| cell.set(self.0));
    }
}
