# SUB-489: `Map` and `Set` as real classes, plus class values

## Context

`Map` and `Set` are prelude interfaces (`Dispatch::Direct`) backed by host structs (`$MapBacking`/`$SetBacking`) that subtype `$Object`, not `$ObjectShape`. `MapConstructor`/`SetConstructor` and two value consts complete them. So:
- `x instanceof Map` is rejected ("`instanceof` requires a class").
- `class MyMap extends Map<K, V>` is rejected.
- A `Map | Set` union can't be told apart at run time.

ts-rust refuses these constructs until `x instanceof Map` is an ordinary `InstanceOf { class: ClassRef }` (SUB-2502, merged into this issue).

Doron's direction (issue scope, 2026-12-01): built-ins become **real classes** on the standard class machinery. That means no discriminator, no host-opaque flavor and no parallel dispatch. This issue sets the pattern that SUB-2580 (RegExp), SUB-2581 (Temporal) and SUB-2582 (TextEncoder/TextDecoder/Console) follow.

Deleting the `Map`/`Set` value consts would break `const M: unknown = Map` (`static_binding_as_value.ts`). Doron decided (2026-12-02) to support **a class read as a value** in this PR, in the TypedAst contract and codegen only. That covers `new` through such a value, since TypeScript allows it. The engine's typechecker is being retired in favor of ts-rust, so it is not extended for class values. They are tested with hand-built TypedAst.

Branch: `doron/sub-489-map-and-set-as-real-classes-generic-extendable`, from `upstream/main` (#483 is merged). At start, copy this plan to `plans/sub-489-map-set-real-classes.md`.

## Decisions

1. **Declaration.**
   - Prelude `TypeKind::Class` `Map` with generics `K, V` and `Set` with `T`, in the `Error` mold (`runtime/prelude/error.rs:1030`).
   - Methods, constructor and the static `Map.groupBy` move onto the class. `size` becomes a getter accessor (`get size`).
   - `MapConstructor`, `SetConstructor` and the `Map`/`Set` value consts are deleted.
   - `ReadonlyMap`/`ReadonlySet` stay aliases: `Readonly<Map<K, V>>` over the `ClassRef`.
2. **Internal slot.**
   - Each class declares one private field, `[[MapData]]` / `[[SetData]]`, in payload slot 0. The name can't be a TypeScript identifier, so it can't collide with a subclass's field.
   - The slot holds the existing `$MapBacking`/`$SetBacking` struct, now only the state and never a user-visible value. Its `identity` field is dropped: identity is the instance header's i64.
   - The slot is hidden from enumeration through the hook `Error` already uses (`error::non_enumerable_slots`, generalized).
3. **Per-instance method closures.** Instances the host builds carry a closure for each method and accessor half, as a script class's instances do. Without them, `m.size` and reads by name through structural types return `undefined` (the class read path is a payload name scan). This is the issue's "dynamic path".
   - One shared host builder, `runtime/host_class.rs`. Map and Set use it.
   - git's `Repository` stays as it is; SUB-2518 moves it later (Doron, 2026-12-02).
4. **Subclassing works.**
   - Without its own `toString`/`toJson`/`equals`/`hash`, a guest subclass of a *prelude* class inherits that ancestor's universal slots and its default-JSON flag. Today only `Error` does (`extends_error`).
   - Matching JavaScript (per the ts-compat-if-sound rule), `new Sub(entries)` adds through the receiver's own `set`/`add` vtable slot whenever the instance isn't an exact `Map`/`Set`. An exact instance keeps the direct insert.
5. **Fast paths only for exact instances.** `Array.from`, `Object.fromEntries`, `new Map(other)` and the Set algebra fast paths check that the vtable is identical to Map's or Set's own. A subclass instance goes through its `iterator` slot.
   - The Set algebra methods still read `other`'s state directly. JavaScript calls `other.has`/`other.keys`; this small divergence is noted in the issue.
6. **Contract kept.**
   - `InterfaceCarrier::{Map, MapAny, Set, SetAny}` stay. Their codegen test becomes a nominal test, then a read of the state from slot 0 for entry validation.
   - The codegen intrinsics `map`/`set` (33/34) stay as the state struct types.
7. **Typechecker.** Only the mechanical change from `InterfaceRef` to `ClassRef` that Map/Set need. No union-method calls (`x.has(k)` of `Map | Set`); ts-rust lowers those itself with `instanceof`.
8. **Class values.**
   - New node `TypedExprKind::ClassValue { class: MangledName }`.
   - It yields one value per class per run that behaves like a JavaScript constructor:
     - `typeof` is `"function"`.
     - `String(C)` is `function C() { [native code] }` for every class. JavaScript prints a script class's source; this divergence is documented.
     - JSON leaves it out.
     - A call throws a `TypeError`.
     - `new` through it constructs the class.
   - Statics through a value (`M.groupBy`) and `x instanceof <value>` (CD-027 (b), rejected) stay out of scope.

## Contract (`crates/submilli-front-end`)

- **`typed_ast.rs`:** add `TypedExprKind::ClassValue { class: MangledName }`.
  - Doc: the class's constructor read as a value. Its type is the front end's: `unknown`, or an interface type carrying the class's construct signature.
  - `new v(…)` through it is the existing `MethodCall { member: ConstructSignature }` (dynamic `iface: prelude#Object`, or the interface).
  - Add the node to every exhaustive walker: children iterators, capture, desugar, `authority.rs`, `codegen/analysis.rs`, rendering, size.
- **`types.rs`:** add `Type::prelude_class(name, args)` next to `prelude_interface` (`:1167`) and `prelude_error_class` (`:1175`).
- **`InstanceOf`:** no change. `Map` is now a `ClassRef`.

## Runtime

### Shared builder: `runtime/host_class.rs` (new)

Generalize `stdlib/git/class.rs`'s pieces: `class_types`, `make_vtable`, `make_field_names`, `private_field_name_type`, `new_instance`. Inputs are a class `MangledName`, the registered slot `Func`s in vtable order, the universal slot funcs and the default-JSON flag, and the data field names.

It builds:
- The `(rec $C_vtable $C)` group. The vtable's supertype is `$ClassVTable`; the instance's is `$ObjectShape`. Instance fields: vtable, `field_names`, `object_fields`, anyref, i64.
- The vtable value, exported under `codegen::classes::vtable_global_export_name`.
- The `field_names` global: data fields, private-marked, then method names (`METHOD_MARKER`), then `get size` (`ACCESSOR_MARKER`). This mirrors `ClassLayout::payload_field_names` (`codegen/classes.rs:185`).
- `new_instance(caller, data) -> Val`. It fills the payload `[data…, closure per slot…]`. Each closure is the `$closure_<sig>` struct codegen's ctor prologue stores (`classes.rs:1681-1742`), with a host adapter `Func` cached per method that calls the slot body with the closure's `this` (the `iterator/mod.rs::build_iterator` pattern).

Slot order is sorted by `(name, accessor)`, as in `imported_classes.rs:632-693`. Generic methods (`union<U>` and the like) keep their trailing `$types` param.

### Map and Set (`runtime/prelude/map/`, `set/`)

- **`declare_types`:** the class declarations from Decision 1. `declare()`'s per-key value symbols and the `MapConstructor#<new>`/`SetConstructor#<new>` keys go. Wiring is at `prelude/declaration.rs:214` and `prelude/mod.rs:110`.
- **`install`:** register every method under `Map#<name>` / `Set#<name>` (plus `Map#get size`) with the class slot ABI:
  - receiver `(ref $Object)`;
  - each param erased to `(ref null $Object)`;
  - the return from `slot_wasm_result`: getters and `void` return erased `(ref null $Object)` (undefined); `boolean` returns i32.
  - Also register `Map#constructor`, `Map#constructor_init` and `Map#static#groupBy`.
  - The vtable, `field_names` global and closures are built store-bound in `install_vtables`, after the prelude vtables exist.
- **`constructor_init(self, entries)`:** allocate the state and write payload slot 0.
  - For an exact instance, insert directly.
  - For a subclass instance, call its `set`/`add` vtable slot for each entry (Decision 4), with `dispatch_vtable_slot`-style re-entry.
  - `constructor` = `new_instance` then init.
- **Helpers:**
  - `state(caller, receiver)` reads slot 0 and checks its type. A missing state is a catchable `TypeError`, never a trap.
  - `exact_state(caller, value)`: Some only when the vtable is Map's or Set's own.
  - `new_map_instance` / `new_set_instance` are for host-made collections: `groupBy`, Set algebra results, the `url` `Query` map, the `http` `Headers` map (`host_string_map_from_pairs`).
- **Universal slots** are Map's and Set's own host fns, moved out of the object vtable's `collection_backing_kind` branches (`vtable.rs:757, 903, 1060, 1120`). Default-JSON flag 0. This closes SUB-665's remaining items.
  - `toString`: `[object Map]` / `[object Set]`.
  - `toJson`: Map gives its entries object; Set throws the `TypeError`, as today.
  - `equals`: identity.
  - `hash`: `identity_hash`.
- **Iterators, `forEach`, ledger:** unchanged. They work on the state; `forEach` passes the instance as the third argument.

### Value-recognition sites to switch to a nominal test plus state

- `vtable.rs`: `collection_backing_kind` and `is_collection_backing`.
- `vtable/serialization.rs`: `is_map` (`:169-190`) and `uses_default_object_json` (`:205`).
- `array/mod.rs:983-995`: the `Array.from` fast path.
- `object/from_entries.rs:21-47`.
- `object/group_by.rs`.
- `stdlib/session/value.rs:82-131`: the refusal.
- `member.rs`: `receiver_interface` loses its Map/Set arm (instances are `$ObjectShape` now). `native_method_length` is kept only if closures still consult it.

The host nominal test is `error.rs::is_error`'s walk, generalized to "is an instance of class X".

### Hidden internal slots

Rename `error::non_enumerable_slots` to `object::hidden_slots`. Make it one vtable walk that answers both the Error slots and the Map/Set state slot. It has four call sites: `vtable.rs:943`, `object/assign.rs:177`, `object/mod.rs:217` and `object/mod.rs:492`. So `Object.keys`, `Object.entries`, spread, `Object.assign` and default JSON never show `[[MapData]]`.

## Codegen (`crates/interpreter/src/codegen`)

- **`imported_classes.rs`:** Map/Set reconstruct through the normal path (`compiled_class=false`). Verify that no runtime class context is generated for a host generic class: `has_instance_guards` stays false, and check `typechecker/infer/classes.rs` around 2460-2530.
- **`classes.rs`:** generalize `extends_error` (`:1261`) to the nearest prelude-class ancestor.
  - Each universal slot the subclass doesn't declare forwards to the ancestor vtable's slot: `call_ref` of the imported `X#vtable global` field. This generalizes `emit_error_slot_body`.
  - The default-JSON i32 (`:1136`) is 0 if the subclass declares `toJson`, or if its ancestor's flag is 0.
- **`function_emitter/expr.rs:7616-7627`:** the `super.toString()` case assumes every prelude class is an Error. Route it by ancestor instead.
- **`cast_check.rs:1566-1588` and `emit_map_carrier_test`/`emit_set_carrier_test` (`:1792-1910`):**
  - `MapAny`/`SetAny` become a nominal vtable walk against the imported Map or Set vtable global.
  - `Map(K, V)`/`Set(T)` become the same walk, then `struct.get` payload slot 0, `ref.cast` to the state intrinsic, then the existing entry checks.
  - Class carriers are tested before the `$ObjectShape` shape branch, because a Map instance now passes `ref.test $ObjectShape`.
- **`runtime_values.rs:96-111`:** drop `"Map"`/`"Set"` from `dynamic_member_interface`.
- **Class values (`expr.rs`, `analysis.rs`):**
  - For each class read by `ClassValue`, emit a construct function `$C$construct(env, args…)`. It runs `new C(args…)` through the same path as `TypedExprKind::New`:
    - the local ctor, or the imported `X#constructor` with `host_call_defaults`;
    - a guarded generic class gets the poisoned type context (the SUB-2137 rule): erased args never pass a wrong value silently;
    - an abstract class throws a `TypeError`.
  - The value itself is `ref.func` → closure, then a call of the new prelude helper `__class_value(tag, construct)`, cached per class in `StoreData::static_values` for run-wide identity.

## Runtime: class values (`runtime/prelude/object/static_value.rs`, `member.rs`)

- `__class_value(tag, construct)`:
  - Builds, once per class tag, a throwing closure. It reuses `build_throwing_closure` and `build_static_value_vtable`, with the message "Class constructor C cannot be invoked without 'new'".
  - The value carries the construct closure.
- `member.rs::construct_token` (`:169`): a class value gives `[null, "", construct]`, so `__value_invoke` calls the construct closure with the arguments.
- `authority.rs`:
  - A `ClassValue` of a host or package class records an edge to `X#constructor`/`constructor_init`, so capability analysis sees the possible construction.
  - `new` through a value stays a "dynamic constructor target" edge.

## Typechecker (engine front end, minimal)

- Replace `Type::prelude_interface("Map"|"Set")` with `Type::prelude_class`. There are about 45 sites, mainly in `map/install.rs`, `set/install.rs`, `infer/expr.rs`, `infer/classes.rs`, `assignable.rs`, `stdlib/url.rs:52,260` and `stdlib/http/declaration.rs:41,227`.
- These name-keyed checks move from `InterfaceRef` to `ClassRef`:
  - `readonly_collection` (`expr.rs:292`);
  - `drops_readonly` and `readonly_meets_mutator` (`assignable.rs:1815-1923`);
  - `narrow_set_intersection` (`expr.rs:10202`);
  - the readonly callback receivers (`lookup.rs:153-175, 929-960`): Interface-only, so add Class;
  - the carriers (`infer/classes.rs:1907-2142`);
  - the `Map.get` hint (`diagnostics.rs:358`);
  - `type_rendering.rs:548-575` (`Readonly(ClassRef Map)` renders as `ReadonlyMap<…>`);
  - `packages.rs:1884-1915` (editor `ReadonlyMap`/`ReadonlySet` text).
- `x instanceof Map` resolves through `bare_generic_class_target` to `Map<unknown, unknown>`. Remove the stale "Map/Set flip" comments (`expr.rs:15340`, `type_param_substitution.rs:1291`, `resolve_type.rs:1790`).
- `declaration.rs:613-645`: add Map/Set to the class allow-list. Make sure `format_definition`'s output for `submilli builtins Map` leaves out the private internal slot.

## Fixtures and tests

- **New fixtures** (`tests/fixtures/classes/`):
  - `map_set_instanceof.ts`: positives, negatives via `unknown`, if/else and `Map | Set` narrowing, `is Map<K, V>` guards.
  - `map_subclass.ts`: implicit and explicit `super()`, inherited calls, a `set` override calling `super.set`, `instanceof Map`, `size` through the subclass, `String`/JSON/`===` inherited. `Object.keys(sub)` lists only the subclass's fields; the internal slot is never shown.
  - `set_subclass_ctor_dispatch.ts`: `class Tags extends Set<string> { add(v) { return super.add(v.toLowerCase()); } }`; `new Tags(["A", "b"])` holds `a,b`.
  - `map_structural_reads.ts`: a `Map` at `interface HasSize { readonly size: number }`, at `{ get(k: string): number | undefined }`, and read through `unknown`.
  - A cross-package identity case, in the `classes/error_subclass_cross_package/` style.
- **Updated fixtures:**
  - The expectation strings listed by the sweep: `readonly_map_set_writes.ts`, `expect_error_readonly_*`, `expect_error_spread_map_backing.ts` (a spread of a class instance gives `{}`, as TypeScript does, so it becomes a positive fixture), `method_lift_substitutes_receiver_args.ts`, `type_guard_rendering_names_the_loss.ts`, `expect_error_builtin_object_slots.ts`, `http/errors/expect_error_headers_wrong_value_type.subm`.
  - `static_binding_as_value.ts` loses its `Map` lines; they move to the Rust test below.
- **Rust tests:**
  - `typed_value_codegen.rs`, class values with marker calls replaced by `ClassValue`:
    - `typeof`, `String`, JSON in an array, a call that throws a `TypeError`, identity;
    - `new` through a `Map` value with entries, a script class, a `MyMap` subclass and a guarded generic script class;
    - an authority edge for a host-class value.
  - A host/codegen fidelity pin per class: the builder's vtable, instance and closure types equal codegen's reconstruction. This replaces `map_backing_matches_codegen`/`set_backing_matches_codegen`, which stay as state pins.
  - `declaration.rs:488-690`, `codegen/mod.rs:4913-4979`, the `packages.rs` builtins tests, the snapshots and `crates/submilli-server/tests/{packages,mcp}.rs`, updated.

## Docs

- `docs/part-6-reference/built-ins.md`: regenerate the generated section (`docs-site/scripts/generate-reference.ts`). Map and Set become classes with `groupBy` as a static, and the `MapConstructor`/`SetConstructor` sections go.
- `docs/part-1-start-here/02-install.md:62-77` and `docs/part-6-reference/language.md:262-279`: `submilli builtins Map` now prints `class Map<K, V> {`.
- Recompute each edited page's `contentHash` (`docs/WRITING.md:187-210`).

## Linear (after approval)

- Filed SUB-2590 "Contract: a class read as a value (`ClassValue`), and `new` through it" in the interpreter project. Related: SUB-489, SUB-2580, SUB-2582, and the ts-rust row `construct-signatures`. It records what lands here and what's left: statics through a value, a script class's source text, `instanceof` of a value.
- Move SUB-489 to In Progress. The PR closes SUB-665's remaining items; link it.

## Verification

1. `cargo test -p submilli-front-end`.
2. `cargo test -p submilli-engine --test fixtures`, the whole suite, plus the new and updated fixtures.
3. `cargo test -p submilli-engine --test typed_value_codegen`.
4. `cargo test -p submilli-engine --lib`, which covers fidelity pins, declaration tests, `packages.rs` and the `stdlib/git` tests (Repository unchanged).
5. `cargo test -p submilli-server`, for the builtins lists.
6. Conformance: `SUBMILLI_TEST_NIGHTLY_ONLY=1 cargo test -p conformance`. Move tests that now pass out of `EXCLUDED.md`.
7. `submilli builtins Map` and `submilli docs Map` by hand: a class with no internal slot shown.
8. Clear `target/debug/incremental` if disk runs low.
9. `launch-review-agents-loop` before `open-pr`, as the repo requires.

## Risks

- **Host/codegen type fidelity** of the class group and closure types. A divergence traps every cast or fails linking. The pin test plus the fixtures catch it, so build the builder first and pin it before converting Map.
- **Allocation:** `new Set()` now allocates 18 closures plus the payload (17 for Map), the same cost per method as a script class.
- **Behavior changes:**
  - A `Map`/`Set` value is a class instance, so `Object.keys(m)` stays `[]` (hidden slot), and `{...m}` becomes `{}` (was an error).
  - Spreading or enumerating a subclass now shows its own fields, as JavaScript does.
