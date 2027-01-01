//! A prelude class whose methods the host implements, laid out exactly as
//! codegen lays out a class it imports (`codegen/imported_classes.rs`), so the
//! guest reconstructs the same `(rec $C_vtable $C)` group, imports the vtable
//! global this module defines, and extends the class like any other.
//!
//! An instance the host builds is a script class's instance in every respect:
//! the `$ObjectShape` header, a `field_names` list of the data fields followed
//! by one marked name per method and accessor half, and a payload holding the
//! data then one closure per slot. The closures are what a read by name finds
//! (`m.size`, a structural interface's method), as for a compiled class whose
//! constructor prologue stores them (`ClassPlan::emit_ctor_body`). Here each
//! closure's function is a host adapter that calls the slot's own `Func` with
//! the closure's environment, the instance, as `this`.

use std::sync::Arc;

use wasmtime::{
    ArrayRef, ArrayRefPre, AsContextMut, Caller, Engine, FieldType, Finality, Func, FuncType,
    Global, GlobalType, HeapType, Linker, Mutability, RecGroupBuilder, RefType, Rooted,
    StorageType, Store, StructRef, StructRefPre, StructType, Val, ValType,
};

use crate::MangledName;
use crate::codegen::classes::{VTABLE_PARENT_SLOT, vtable_global_export_name};
use crate::codegen::field_names::{ACCESSOR_MARKER, INTERNAL, METHOD_MARKER, PUBLIC};
use crate::runtime::StoreData;
use crate::runtime::host::fatal_host_error;
use crate::runtime::intrinsic_types::IntrinsicTypes;

/// The payload slot of a built-in collection's state: its one internal slot
/// (`[[MapData]]`, `[[SetData]]`), first in the payload.
pub(crate) const STATE_SLOT: u32 = 0;

/// The call metadata of a method whose one parameter accepts `undefined`
/// (a type parameter's, `Map#get(key: K)`), so a call through a looser
/// function type may leave it out.
pub(crate) const ACCEPTS_UNDEFINED: &str = r#"[{"u":true}]"#;

/// One vtable slot of a host class: a method, or `get <property>` /
/// `set <property>` for an accessor half. A class lists its slots in vtable
/// order, sorted by
/// `(name, accessor)` as `imported_classes` sorts a class's own slots, and
/// registers each slot's body under `<class>#<name>` with [`slot_types`]'s
/// type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotDecl {
    pub(crate) name: &'static str,
    pub(crate) arity: usize,
    /// The slot takes the trailing `$types` environment.
    pub(crate) generic: bool,
    /// The slot's result, as `slot_wasm_result` lowers the declared return.
    pub(crate) result: SlotResult,
    /// The argument metadata of a method whose parameters have defaults or
    /// accept `undefined` (`codegen::call_arguments::metadata`), which its
    /// closure carries so a call through a structural type may leave them out.
    pub(crate) parameters: Option<&'static str>,
}

/// A slot's result: a method's declared `boolean`, `number`, `string` or
/// `Uint8Array` lowers as itself (`i32`, `f64`, `(ref $String)`,
/// `(ref $Uint8Array)`); anything else, a getter's included, is erased.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotResult {
    Erased,
    Boolean,
    Number,
    String,
    Uint8Array,
}

impl SlotResult {
    /// The result of a method declared to return `ret`.
    fn of(ret: &crate::Type) -> Self {
        match ret {
            crate::Type::Boolean => Self::Boolean,
            crate::Type::Number => Self::Number,
            crate::Type::String => Self::String,
            crate::Type::Uint8Array => Self::Uint8Array,
            _ => Self::Erased,
        }
    }
}

impl SlotDecl {
    pub(crate) const fn new(name: &'static str, arity: usize) -> Self {
        Self {
            name,
            arity,
            generic: false,
            result: SlotResult::Erased,
            parameters: None,
        }
    }

    pub(crate) const fn generic(self) -> Self {
        Self {
            generic: true,
            ..self
        }
    }

    pub(crate) const fn returns_boolean(self) -> Self {
        Self {
            result: SlotResult::Boolean,
            ..self
        }
    }

    /// The slot's call metadata (`codegen::call_arguments::metadata`), for a
    /// method with a rest parameter or one that accepts `undefined`
    /// ([`ACCEPTS_UNDEFINED`]).
    pub(crate) const fn with_parameters(self, parameters: &'static str) -> Self {
        Self {
            parameters: Some(parameters),
            ..self
        }
    }

    pub(crate) const fn returns_string(self) -> Self {
        Self {
            result: SlotResult::String,
            ..self
        }
    }

    pub(crate) const fn returns_uint8_array(self) -> Self {
        Self {
            result: SlotResult::Uint8Array,
            ..self
        }
    }

    fn accessor(&self) -> bool {
        self.name.starts_with("get ") || self.name.starts_with("set ")
    }
}

/// The vtable field of the slot `name`, for a class's constant: matching on
/// it with a `panic!` for `None` makes a missing slot fail the build.
pub(crate) const fn vtable_field(slots: &[SlotDecl], name: &str) -> Option<usize> {
    let mut index = 0;
    while index < slots.len() {
        if str_eq(slots[index].name, name) {
            return Some(crate::codegen::classes::VTABLE_METHOD_SLOT_BASE as usize + index);
        }
        index += 1;
    }
    None
}

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// The Wasm type of each slot, in order.
pub(crate) fn slot_types(
    engine: &Engine,
    intr: &IntrinsicTypes,
    slots: &[SlotDecl],
) -> Vec<FuncType> {
    slots
        .iter()
        .map(|slot| slot_func_type(engine, intr, slot))
        .collect()
}

/// A slot's Wasm type: the receiver, each parameter erased, the `$types`
/// environment of a generic slot, and the result `slot_wasm_result` gives the
/// declared return.
fn slot_func_type(engine: &Engine, intr: &IntrinsicTypes, slot: &SlotDecl) -> FuncType {
    let this = ValType::Ref(RefType::new(false, intr.object.clone().into()));
    let erased = ValType::Ref(RefType::new(true, intr.object.clone().into()));
    let mut params = vec![this];
    params.extend(std::iter::repeat_n(erased.clone(), slot.arity));
    if slot.generic {
        params.push(ValType::Ref(RefType::new(
            true,
            intr.object_fields.clone().into(),
        )));
    }
    let result = match slot.result {
        SlotResult::Erased => erased,
        SlotResult::Boolean => ValType::I32,
        SlotResult::Number => ValType::F64,
        SlotResult::String => ValType::Ref(RefType::new(false, intr.string.clone().into())),
        SlotResult::Uint8Array => {
            ValType::Ref(RefType::new(false, intr.uint8_array.clone().into()))
        }
    };
    FuncType::new(engine, params, [result])
}

/// The class's instance type, as the guest reconstructs it: what a host
/// function taking or returning an instance declares.
pub(crate) fn instance_type(
    engine: &Engine,
    intr: &IntrinsicTypes,
    slots: &[SlotDecl],
) -> wasmtime::Result<StructType> {
    Ok(class_types(engine, intr, slot_types(engine, intr, slots))?.1)
}

/// The Wasm type of the slot `name`, under which its body is registered.
pub(crate) fn slot_type(
    engine: &Engine,
    intr: &IntrinsicTypes,
    slots: &[SlotDecl],
    name: &str,
) -> wasmtime::Result<FuncType> {
    slots
        .iter()
        .find(|slot| slot.name == name)
        .map(|slot| slot_func_type(engine, intr, slot))
        .ok_or_else(|| fatal_host_error(format!("host class: no slot `{name}`")))
}

/// What a host class is: its name, its internal slots (the payload prefix,
/// named as `package_declaration::is_internal_slot` names them), its vtable
/// slots in order and its universal slots.
pub(crate) struct HostClassSpec<'a> {
    pub(crate) key: &'a MangledName,
    pub(crate) internal_slots: &'a [&'static str],
    pub(crate) slots: &'a [SlotDecl],
    pub(crate) universal: UniversalSlots,
}

/// A slot and its registered body.
struct LinkedSlot {
    decl: SlotDecl,
    func: Func,
}

/// The four universal vtable slots. A host class's JSON is its own `toJson`
/// slot's, never the default data-field object, so its "default JSON" flag is
/// 0, which a script subclass inherits.
pub(crate) struct UniversalSlots {
    pub(crate) to_string: Func,
    pub(crate) to_json: Func,
    pub(crate) equals: Func,
    pub(crate) hash: Func,
}

#[derive(Clone)]
pub(crate) struct HostClass {
    instance_type: StructType,
    vtable: Global,
    field_names: Global,
    data_fields: usize,
    closures: Arc<[ClosureSlot]>,
}

struct ClosureSlot {
    closure_type: StructType,
    adapter: Func,
    /// The slot's argument metadata, a `$string`, which the closure's
    /// environment wraps the instance with.
    parameters: Option<Global>,
    /// The store's cache ID of the parsed metadata, 0 until the first
    /// instance's is parsed, so the instances share one parse
    /// (`prelude::arguments::metadata`).
    parameters_id: std::sync::atomic::AtomicI64,
    /// The metadata's `call_arguments::ENDS_IN_REST_FIELD`.
    ends_in_rest: i32,
}

impl ClosureSlot {
    /// The closure's environment for the instance `this`: `this` itself, or,
    /// for a slot with argument metadata, `this` wrapped with it, as codegen
    /// wraps a closure's environment (`codegen::call_arguments::wrap`). The
    /// first instance's metadata is parsed here and the rest reuse its cache
    /// ID, so a class's instances share one parsed copy rather than one each.
    fn env(&self, caller: &mut Caller<'_, StoreData>, this: Val) -> wasmtime::Result<Val> {
        use std::sync::atomic::Ordering;
        let id = self.parameters_id.load(Ordering::Relaxed);
        let Some(wrapped) = self.wrap(caller, this, id)? else {
            return Ok(this);
        };
        let env = Val::AnyRef(Some(wrapped.to_anyref()));
        if id == 0 {
            // `metadata` records the cache ID it assigns in the wrapper's
            // field 2.
            crate::runtime::prelude::arguments::metadata(caller, &env)?;
            let Val::I64(parsed) = wrapped.field(&mut *caller, 2)? else {
                return Err(fatal_host_error(
                    "host class: invalid call metadata cache ID",
                ));
            };
            self.parameters_id.store(parsed, Ordering::Relaxed);
        }
        Ok(env)
    }

    /// [`Self::env`] while the runtime is installed: the metadata is parsed
    /// at the first call through the closure, not here.
    fn env_at_install(&self, store: &mut Store<StoreData>, this: Val) -> wasmtime::Result<Val> {
        Ok(match self.wrap(store, this, 0)? {
            Some(wrapped) => Val::AnyRef(Some(wrapped.to_anyref())),
            None => this,
        })
    }

    /// `this` wrapped with the slot's argument metadata and the cache ID
    /// `id` of its parsed form; `None` for a slot with no metadata.
    fn wrap(
        &self,
        ctx: &mut impl AsContextMut<Data = StoreData>,
        this: Val,
        id: i64,
    ) -> wasmtime::Result<Option<Rooted<StructRef>>> {
        let Some(parameters) = self.parameters else {
            return Ok(None);
        };
        let metadata = crate::runtime::prelude::arguments::metadata_type(ctx)?;
        let text = parameters.get(&mut *ctx);
        let pre = StructRefPre::new(&mut *ctx, (*metadata).clone());
        StructRef::new(
            &mut *ctx,
            &pre,
            &[this, text, Val::I64(id), Val::I32(self.ends_in_rest)],
        )
        .map(Some)
    }
}

impl HostClass {
    /// Build the class's types and vtable, define the vtable global under the
    /// name the guest imports, and make the closure adapters.
    pub(crate) fn install(
        linker: &mut Linker<StoreData>,
        store: &mut Store<StoreData>,
        intr: &IntrinsicTypes,
        string_vtable: Val,
        spec: HostClassSpec<'_>,
    ) -> wasmtime::Result<Self> {
        let HostClassSpec {
            key,
            internal_slots,
            slots,
            universal,
        } = spec;
        let engine = store.engine().clone();
        let linked = slots
            .iter()
            .map(|decl| {
                let name = crate::mangle::extend(key, decl.name);
                match linker.get(
                    &mut *store,
                    crate::runtime::prelude::MODULE_NAME,
                    name.as_str(),
                )? {
                    wasmtime::Extern::Func(func) => Ok(LinkedSlot { decl: *decl, func }),
                    _ => Err(fatal_host_error(format!(
                        "host class: `{name}` is not a function"
                    ))),
                }
            })
            .collect::<wasmtime::Result<Vec<_>>>()?;
        let (vtable_type, instance_type) =
            class_types(&engine, intr, slot_types(&engine, intr, slots))?;
        let vtable = make_vtable(store, vtable_type, &linked, universal)?;
        linker.define(
            &mut *store,
            crate::runtime::prelude::MODULE_NAME,
            vtable_global_export_name(key).as_str(),
            vtable,
        )?;
        let field_names = make_field_names(store, intr, string_vtable, internal_slots, &linked)?;
        let closures = linked
            .iter()
            .map(|slot| closure_slot(store, intr, string_vtable, slot))
            .collect::<wasmtime::Result<Vec<_>>>()?;
        Ok(Self {
            instance_type,
            vtable,
            field_names,
            data_fields: internal_slots.len(),
            closures: closures.into(),
        })
    }

    /// Allocate an instance whose data fields are `data`, with a closure per
    /// slot after them.
    pub(crate) fn new_instance(
        &self,
        caller: &mut Caller<'_, StoreData>,
        data: &[Val],
    ) -> wasmtime::Result<Rooted<StructRef>> {
        if data.len() != self.data_fields {
            return Err(fatal_host_error("host class: data field count mismatch"));
        }
        // One payload slot per data field and per closure, each closure its
        // own struct, and the metadata wrapper of a closure with optional
        // parameters.
        let wrappers = self
            .closures
            .iter()
            .filter(|closure| closure.parameters.is_some())
            .count();
        crate::runtime::fuel::charge(
            &mut *caller,
            crate::runtime::fuel::ELEM,
            (self.data_fields + 2 * self.closures.len() + wrappers) as u64,
        )?;
        let closure_vtable = crate::runtime::host::host_closure_vtable(caller)?;
        self.allocate(caller, data, closure_vtable, |caller, slot, this| {
            slot.env(caller, this)
        })
    }

    /// Allocate an instance while the runtime is installed, for a global the
    /// host defines (`console`): what [`Self::new_instance`] makes, for a
    /// class with no data fields, spending none of the program's fuel. The
    /// store's `HostAbi` is not set yet, so `closure_vtable` is passed in.
    pub(crate) fn new_instance_at_install(
        &self,
        store: &mut Store<StoreData>,
        closure_vtable: Val,
    ) -> wasmtime::Result<Rooted<StructRef>> {
        if self.data_fields != 0 {
            return Err(fatal_host_error(
                "host class: an instance built at install has no data fields",
            ));
        }
        self.allocate(store, &[], closure_vtable, |store, slot, this| {
            slot.env_at_install(store, this)
        })
    }

    /// Allocate an instance: the payload holds `data`, then one closure per
    /// slot, whose environment `env` gives for the slot and the instance.
    /// The closures need the instance, so `undefined` holds their places
    /// until it exists.
    fn allocate<C: AsContextMut<Data = StoreData>>(
        &self,
        ctx: &mut C,
        data: &[Val],
        closure_vtable: Val,
        mut env: impl FnMut(&mut C, &ClosureSlot, Val) -> wasmtime::Result<Val>,
    ) -> wasmtime::Result<Rooted<StructRef>> {
        let object_fields = crate::runtime::intrinsic_types::intrinsic_types(&mut *ctx)?
            .object_fields
            .clone();
        let mut payload = data.to_vec();
        payload.extend(std::iter::repeat_n(
            crate::runtime::prelude::undefined::value(ctx)?,
            self.closures.len(),
        ));
        let pre = ArrayRefPre::new(&mut *ctx, object_fields);
        let fields = ArrayRef::new_fixed(&mut *ctx, &pre, &payload)?;
        let vtable = self.vtable.get(&mut *ctx);
        let names = self.field_names.get(&mut *ctx);
        let pre = StructRefPre::new(&mut *ctx, self.instance_type.clone());
        let instance = StructRef::new(
            &mut *ctx,
            &pre,
            &[
                vtable,
                names,
                Val::AnyRef(Some(fields.to_anyref())),
                Val::AnyRef(None),
                Val::I64(0),
            ],
        )?;
        let this = Val::AnyRef(Some(instance.to_anyref()));
        for (index, slot) in self.closures.iter().enumerate() {
            let env = env(ctx, slot, this)?;
            let state = crate::runtime::prelude::closure::new_property_state(ctx)?;
            let pre = StructRefPre::new(&mut *ctx, slot.closure_type.clone());
            let closure = StructRef::new(
                &mut *ctx,
                &pre,
                &[
                    closure_vtable,
                    Val::FuncRef(Some(slot.adapter)),
                    env,
                    state,
                    Val::I64(0),
                ],
            )?;
            let at = u32::try_from(data.len() + index).map_err(fatal_host_error)?;
            fields.set(&mut *ctx, at, Val::AnyRef(Some(closure.to_anyref())))?;
        }
        Ok(instance)
    }

    /// Whether `value` is an instance of this class or of a subclass: the
    /// host twin of codegen's nominal `instanceof` walk
    /// (`emit_nominal_instance_test`).
    pub(crate) fn is_instance(
        &self,
        caller: &mut Caller<'_, StoreData>,
        value: &Val,
    ) -> wasmtime::Result<bool> {
        let target = self.vtable.get(&mut *caller);
        let class_vtable = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
            .class_vtable
            .clone();
        let Some(mut link) = vtable_of(caller, value)? else {
            return Ok(false);
        };
        loop {
            let Val::AnyRef(Some(vt)) = link else {
                return Ok(false);
            };
            let Some(vt_struct) = vt.as_struct(&mut *caller)? else {
                return Ok(false);
            };
            if !vt_struct.matches_ty(&mut *caller, &class_vtable)? {
                return Ok(false);
            }
            if same_ref(caller, &Val::AnyRef(Some(vt)), &target)? {
                return Ok(true);
            }
            link = vt_struct.field(&mut *caller, VTABLE_PARENT_SLOT as usize)?;
        }
    }

    /// Whether `value` is an instance of exactly this class, not a subclass.
    pub(crate) fn is_exact(
        &self,
        caller: &mut Caller<'_, StoreData>,
        value: &Val,
    ) -> wasmtime::Result<bool> {
        let target = self.vtable.get(&mut *caller);
        match vtable_of(caller, value)? {
            Some(vtable) => same_ref(caller, &vtable, &target),
            None => Ok(false),
        }
    }
}

/// Whether `value` is an instance of a class, compiled or host-built: the
/// cheap test before asking which class.
pub(crate) fn is_class_instance(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<bool> {
    let Some(Val::AnyRef(Some(vtable))) = vtable_of(caller, value)? else {
        return Ok(false);
    };
    let Some(vtable) = vtable.as_struct(&mut *caller)? else {
        return Ok(false);
    };
    let class_vtable = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
        .class_vtable
        .clone();
    vtable.matches_ty(&mut *caller, &class_vtable)
}

/// The payload slot `index` of a class instance.
pub(crate) fn payload_slot(
    caller: &mut Caller<'_, StoreData>,
    instance: &Rooted<StructRef>,
    index: u32,
) -> wasmtime::Result<Val> {
    match instance.field(&mut *caller, 2)? {
        Val::AnyRef(Some(fields)) => fields.unwrap_array(&mut *caller)?.get(&mut *caller, index),
        _ => Err(fatal_host_error("host class: instance payload is missing")),
    }
}

/// The payload slot `index` of `value` when it is a class instance that has
/// one; `None` for any other value.
pub(crate) fn try_payload_slot(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
    index: u32,
) -> wasmtime::Result<Option<Val>> {
    let Some(instance) = instance_of(caller, value)? else {
        return Ok(None);
    };
    let Val::AnyRef(Some(payload)) = instance.field(&mut *caller, 2)? else {
        return Ok(None);
    };
    let Some(payload) = payload.as_array(&mut *caller)? else {
        return Ok(None);
    };
    if index >= payload.len(&*caller)? {
        return Ok(None);
    }
    payload.get(&mut *caller, index).map(Some)
}

/// Write the payload slot `index` of a class instance.
pub(crate) fn set_payload_slot(
    caller: &mut Caller<'_, StoreData>,
    instance: &Rooted<StructRef>,
    index: u32,
    value: Val,
) -> wasmtime::Result<()> {
    match instance.field(&mut *caller, 2)? {
        Val::AnyRef(Some(fields)) => {
            fields
                .unwrap_array(&mut *caller)?
                .set(&mut *caller, index, value)
        }
        _ => Err(fatal_host_error("host class: instance payload is missing")),
    }
}

fn vtable_of(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<Option<Val>> {
    match instance_of(caller, value)? {
        Some(object) => Ok(Some(object.field(&mut *caller, 0)?)),
        None => Ok(None),
    }
}

/// `value` as an `$ObjectShape`, a class instance's layout.
fn instance_of(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let Val::AnyRef(Some(any)) = value else {
        return Ok(None);
    };
    let Some(object) = any.as_struct(&mut *caller)? else {
        return Ok(None);
    };
    let object_type = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
        .object_shape
        .clone();
    if !object.matches_ty(&mut *caller, &object_type)? {
        return Ok(None);
    }
    Ok(Some(object))
}

/// Whether `a` and `b` are the same object.
pub(crate) fn same_ref(
    caller: &mut Caller<'_, StoreData>,
    a: &Val,
    b: &Val,
) -> wasmtime::Result<bool> {
    match (a, b) {
        (Val::AnyRef(Some(a)), Val::AnyRef(Some(b))) => Rooted::ref_eq(&*caller, a, b),
        _ => Ok(false),
    }
}

pub(crate) fn class_types(
    engine: &Engine,
    intr: &IntrinsicTypes,
    methods: Vec<FuncType>,
) -> wasmtime::Result<(StructType, StructType)> {
    let mut builder = RecGroupBuilder::new(engine);
    let vtable_label = builder.declare_struct();
    let instance_label = builder.declare_struct();
    let mut def = builder.define_struct(vtable_label);
    def.finality(Finality::NonFinal);
    def.supertype(intr.class_vtable.clone());
    for ty in [
        &intr.to_string_fn,
        &intr.to_json_fn,
        &intr.equals_fn,
        &intr.hash_fn,
    ] {
        def.field(ref_field(ty.clone().into(), false));
    }
    def.field(ref_field(intr.class_vtable.clone().into(), true));
    def.field(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::I32),
    ));
    for ty in methods {
        def.field(ref_field(ty.into(), false));
    }
    def.finish();
    let mut def = builder.define_struct(instance_label);
    def.finality(Finality::NonFinal);
    def.supertype(intr.object_shape.clone());
    def.forward_ref_field(vtable_label)
        .mutability(Mutability::Const)
        .nullable(false)
        .finish();
    def.field(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::Ref(RefType::new(
            false,
            intr.field_names.clone().into(),
        ))),
    ));
    def.field(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::Ref(RefType::new(
            false,
            intr.object_fields.clone().into(),
        ))),
    ));
    def.field(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::Ref(RefType::ANYREF)),
    ));
    def.field(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::I64),
    ));
    def.finish();
    let group = builder.build().map_err(fatal_host_error)?;
    let vtable = group
        .get_struct(vtable_label)
        .ok_or_else(|| fatal_host_error("host class: declared vtable type is missing"))?;
    let instance = group
        .get_struct(instance_label)
        .ok_or_else(|| fatal_host_error("host class: declared instance type is missing"))?;
    Ok((vtable, instance))
}

fn ref_field(heap: HeapType, nullable: bool) -> FieldType {
    FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::Ref(RefType::new(nullable, heap))),
    )
}

fn make_vtable(
    store: &mut Store<StoreData>,
    ty: StructType,
    slots: &[LinkedSlot],
    universal: UniversalSlots,
) -> wasmtime::Result<Global> {
    let mut fields = vec![
        Val::FuncRef(Some(universal.to_string)),
        Val::FuncRef(Some(universal.to_json)),
        Val::FuncRef(Some(universal.equals)),
        Val::FuncRef(Some(universal.hash)),
        Val::AnyRef(None),
        Val::I32(0),
    ];
    fields.extend(slots.iter().map(|slot| Val::FuncRef(Some(slot.func))));
    let pre = StructRefPre::new(&mut *store, ty.clone());
    let vtable = StructRef::new(&mut *store, &pre, &fields)?;
    Global::new(
        &mut *store,
        GlobalType::new(
            ValType::Ref(RefType::new(false, ty.into())),
            Mutability::Const,
        ),
        Val::AnyRef(Some(vtable.to_anyref())),
    )
}

/// The shared `field_names` array: the data fields, then a marked name per
/// slot, as `ClassLayout::payload_field_names` lists a compiled class's.
fn make_field_names(
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
    internal_slots: &[&'static str],
    slots: &[LinkedSlot],
) -> wasmtime::Result<Global> {
    let marked = marked_name_type(store.engine(), intr)?;
    let pre = StructRefPre::new(&mut *store, marked);
    let mut names = Vec::with_capacity(internal_slots.len() + slots.len());
    // Every name is marked `(presence or slot marker, privacy)`: an internal
    // slot is present and internal, a slot is its kind's marker.
    let entries = internal_slots
        .iter()
        .map(|name| (*name, PRESENT, INTERNAL))
        .chain(slots.iter().map(|slot| {
            let marker = if slot.decl.accessor() {
                ACCESSOR_MARKER
            } else {
                METHOD_MARKER
            };
            (slot.decl.name, marker, PUBLIC)
        }));
    for (name, flag, privacy) in entries {
        let raw = install_string(store, name)?;
        let fields = [
            string_vtable,
            Val::AnyRef(Some(raw.to_anyref())),
            Val::I64(0),
            Val::I32(flag),
            Val::I32(privacy),
        ];
        let name = StructRef::new(&mut *store, &pre, &fields)?;
        names.push(Val::AnyRef(Some(name.to_anyref())));
    }
    let pre = ArrayRefPre::new(&mut *store, intr.field_names.clone());
    let names = ArrayRef::new_fixed(&mut *store, &pre, &names)?;
    Global::new(
        &mut *store,
        GlobalType::new(
            ValType::Ref(RefType::new(false, intr.field_names.clone().into())),
            Mutability::Const,
        ),
        Val::AnyRef(Some(names.to_anyref())),
    )
}

/// A `$rawString` payload built while the runtime is installed. It is the
/// runtime's own, so unlike `write_submilli_string`, it spends none of the
/// program's fuel.
fn install_string(store: &mut Store<StoreData>, s: &str) -> wasmtime::Result<Rooted<ArrayRef>> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let array = crate::runtime::host::string_array_type(store.engine());
    let pre = ArrayRefPre::new(&mut *store, array);
    ArrayRef::new_from_i16_slice(&mut *store, &pre, &units)
}

/// A `$string` built while the runtime is installed, held in a global so each
/// instance can share it; like [`install_string`], it spends no fuel.
fn install_string_value(
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
    s: &str,
) -> wasmtime::Result<Global> {
    let raw = install_string(store, s)?;
    let pre = StructRefPre::new(&mut *store, intr.string.clone());
    let string = StructRef::new(
        &mut *store,
        &pre,
        &[
            string_vtable,
            Val::AnyRef(Some(raw.to_anyref())),
            Val::I64(0),
        ],
    )?;
    Global::new(
        &mut *store,
        GlobalType::new(
            ValType::Ref(RefType::new(false, intr.string.clone().into())),
            Mutability::Const,
        ),
        Val::AnyRef(Some(string.to_anyref())),
    )
}

/// A marked name's presence flag: the field holds a value.
const PRESENT: i32 = 1;

/// The compiler's marked-name layout: a `$string` subtype adding presence (or
/// a slot marker) and privacy (`codegen::field_names::declare_optional_name_type`).
fn marked_name_type(engine: &Engine, intr: &IntrinsicTypes) -> wasmtime::Result<StructType> {
    let mut fields: Vec<_> = intr.string.fields().collect();
    fields.push(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::I32),
    ));
    fields.push(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::I32),
    ));
    crate::runtime::gc_singleton::singleton_struct(
        engine,
        Finality::Final,
        Some(intr.string.clone()),
        fields,
    )
}

/// The closure type, host adapter and argument metadata for one slot. The
/// adapter has the closure ABI, `(ref any env, (ref null $Object) × arity) ->
/// (ref null $Object)`; it calls the slot with the instance `env` holds as
/// `this`, passes no type arguments to a generic slot, and boxes a primitive
/// result.
fn closure_slot(
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
    slot: &LinkedSlot,
) -> wasmtime::Result<ClosureSlot> {
    let (func_type, closure_type) = crate::runtime::prelude::iterator::value_closure_type(
        store.engine(),
        intr,
        slot.decl.arity,
    )?;
    let parameters = slot
        .decl
        .parameters
        .map(|text| install_string_value(store, intr, string_vtable, text))
        .transpose()?;
    let ends_in_rest = match slot.decl.parameters {
        Some(text) => crate::codegen::call_arguments::ends_in_rest(
            &crate::codegen::call_arguments::parse_metadata(text).map_err(fatal_host_error)?,
        ),
        None => 0,
    };
    let body = slot.func;
    let generic = slot.decl.generic;
    let wrapped = parameters.is_some();
    let adapter = crate::runtime::fuel::host_func_async(
        &mut *store,
        func_type,
        move |mut caller, params, results| {
            Box::new(async move {
                let mut args = params.to_vec();
                if wrapped {
                    // The environment is the metadata wrapping the instance.
                    let env = crate::runtime::host::abi_arg(params, 0)?;
                    let Val::AnyRef(Some(env)) = env else {
                        return Err(fatal_host_error("host class: closure has no environment"));
                    };
                    let metadata = env
                        .as_struct(&mut caller)?
                        .ok_or_else(|| fatal_host_error("host class: closure metadata missing"))?;
                    args[0] = metadata.field(&mut caller, 0)?;
                }
                if generic {
                    args.push(Val::AnyRef(None));
                }
                let mut out = [Val::AnyRef(None)];
                crate::runtime::stack::call_guest_async(&mut caller, body, &args, &mut out).await?;
                *crate::runtime::host::abi_result(results, 0)? = box_result(&mut caller, out[0])?;
                Ok(())
            })
        },
    );
    Ok(ClosureSlot {
        closure_type,
        adapter,
        parameters,
        parameters_id: std::sync::atomic::AtomicI64::new(0),
        ends_in_rest,
    })
}

/// A slot's result as the closure ABI's `(ref null $Object)`.
fn box_result(caller: &mut Caller<'_, StoreData>, value: Val) -> wasmtime::Result<Val> {
    Ok(match value {
        Val::I32(flag) => crate::runtime::prelude::iterator::box_boolean(caller, flag != 0)?,
        Val::F64(bits) => Val::AnyRef(Some(
            crate::runtime::host::write_boxed_number_struct(caller, f64::from_bits(bits))?
                .to_anyref(),
        )),
        other => other,
    })
}

/// The slots a declaration implies, in vtable order: one per method, with
/// its arity, generics, result and call metadata, and one per accessor half
/// (`get year`), whose result is always erased. The declaration is a class,
/// or an interface whose one object the host makes (`Console`). It is what
/// [`assert_slots_follow`] checks a hand-written table against, and the table
/// itself for a class whose members are too many to list by hand (the
/// Temporal types). The names and call metadata are leaked: the Temporal
/// classes cache their tables, so once per class per process; a test's
/// assertion leaks per call.
pub(crate) fn declared_slots(declaration: &crate::TypeKind) -> wasmtime::Result<Vec<SlotDecl>> {
    let (methods, accessors) = match declaration {
        crate::TypeKind::Class {
            methods, accessors, ..
        } => (methods, accessors.as_slice()),
        crate::TypeKind::Interface { methods, .. } => (methods, &[][..]),
        _ => {
            return Err(fatal_host_error(
                "host class: not declared as a class or an interface",
            ));
        }
    };
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let mut slots: Vec<SlotDecl> = methods
        .iter()
        .map(|(name, sig)| {
            let parameters =
                crate::codegen::call_arguments::param_metadata(&sig.params, None, None).map_err(
                    |_| fatal_host_error(format!("host class: `{name}` has no call metadata")),
                )?;
            Ok(SlotDecl {
                name: leak(name.clone()),
                arity: sig.params.len(),
                generic: !sig.generics.is_empty(),
                result: SlotResult::of(&sig.ret),
                parameters: parameters.map(leak),
            })
        })
        .chain(accessors.iter().map(|accessor| {
            let (name, arity) = match accessor {
                crate::AccessorSig::Getter { name, .. } => {
                    (crate::codegen::classes::accessor_getter_name(name), 0)
                }
                crate::AccessorSig::Setter { name, .. } => {
                    (crate::codegen::classes::accessor_setter_name(name), 1)
                }
            };
            Ok(SlotDecl::new(leak(name), arity))
        }))
        .collect::<wasmtime::Result<_>>()?;
    slots.sort_by(|a, b| a.name.cmp(b.name));
    Ok(slots)
}

/// Assert that a host class's hand-written slots are the ones its
/// declaration implies ([`declared_slots`]).
#[cfg(test)]
pub(crate) fn assert_slots_follow(declaration: &crate::TypeKind, slots: &[SlotDecl]) {
    let declared = declared_slots(declaration).expect("a host class's declaration implies slots");
    assert_eq!(declared.as_slice(), slots);
}
