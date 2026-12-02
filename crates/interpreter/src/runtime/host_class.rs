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
    ArrayRef, ArrayRefPre, Caller, Engine, FieldType, Finality, Func, FuncType, Global, GlobalType,
    HeapType, Linker, Mutability, RecGroupBuilder, RefType, Rooted, StorageType, Store, StructRef,
    StructRefPre, StructType, Val, ValType,
};

use crate::MangledName;
use crate::codegen::classes::{VTABLE_PARENT_SLOT, vtable_global_export_name};
use crate::codegen::field_names::{ACCESSOR_MARKER, INTERNAL, METHOD_MARKER, PUBLIC};
use crate::runtime::StoreData;
use crate::runtime::host::{fatal_host_error, write_submilli_string};
use crate::runtime::intrinsic_types::IntrinsicTypes;

/// The payload slot of a built-in collection's state: its one internal slot
/// (`[[MapData]]`, `[[SetData]]`), first in the payload.
pub(crate) const STATE_SLOT: u32 = 0;

/// One vtable slot of a host class: a method, or `get <property>` /
/// `set <property>` for an accessor half. A class lists its slots in vtable
/// order, sorted by
/// `(name, accessor)` as `imported_classes` sorts a class's own slots, and
/// registers each slot's body under `<class>#<name>` with [`slot_types`]'s
/// type.
#[derive(Clone, Copy)]
pub(crate) struct SlotDecl {
    pub(crate) name: &'static str,
    pub(crate) arity: usize,
    /// The slot takes the trailing `$types` environment.
    pub(crate) generic: bool,
    /// The slot returns `boolean`, an `i32`; every other result is erased,
    /// a getter's included.
    pub(crate) returns_boolean: bool,
}

impl SlotDecl {
    pub(crate) const fn new(name: &'static str, arity: usize) -> Self {
        Self {
            name,
            arity,
            generic: false,
            returns_boolean: false,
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
            returns_boolean: true,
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
    let result = if slot.returns_boolean {
        ValType::I32
    } else {
        erased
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

#[derive(Clone)]
struct ClosureSlot {
    closure_type: StructType,
    adapter: Func,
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
            .map(|slot| closure_slot(store, intr, slot))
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
        // own struct.
        crate::runtime::fuel::charge(
            &mut *caller,
            crate::runtime::fuel::ELEM,
            (self.data_fields + 2 * self.closures.len()) as u64,
        )?;
        let intr = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?;
        // The closures need `this`, so the payload is filled after allocation.
        let mut payload = data.to_vec();
        payload.extend(std::iter::repeat_n(
            crate::runtime::prelude::undefined::value(caller)?,
            self.closures.len(),
        ));
        let pre = ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
        let fields = ArrayRef::new_fixed(&mut *caller, &pre, &payload)?;
        let vtable = self.vtable.get(&mut *caller);
        let names = self.field_names.get(&mut *caller);
        let pre = StructRefPre::new(&mut *caller, self.instance_type.clone());
        let instance = StructRef::new(
            &mut *caller,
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
        let closure_vtable = crate::runtime::host::host_closure_vtable(caller)?;
        for (index, slot) in self.closures.iter().enumerate() {
            let state = crate::runtime::prelude::closure::new_property_state(caller)?;
            let pre = StructRefPre::new(&mut *caller, slot.closure_type.clone());
            let closure = StructRef::new(
                &mut *caller,
                &pre,
                &[
                    closure_vtable,
                    Val::FuncRef(Some(slot.adapter)),
                    this,
                    state,
                    Val::I64(0),
                ],
            )?;
            let at = u32::try_from(self.data_fields + index).map_err(fatal_host_error)?;
            fields.set(&mut *caller, at, Val::AnyRef(Some(closure.to_anyref())))?;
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
    Ok(Some(object.field(&mut *caller, 0)?))
}

fn same_ref(caller: &mut Caller<'_, StoreData>, a: &Val, b: &Val) -> wasmtime::Result<bool> {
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
        let raw = write_submilli_string(&mut *store, name)?;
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

/// The closure type and host adapter for one slot. The adapter has the
/// closure ABI, `(ref any env, (ref null $Object) × arity) -> (ref null $Object)`;
/// it calls the slot with `env` as `this`, passes no type arguments to a
/// generic slot, and boxes a primitive result.
fn closure_slot(
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    slot: &LinkedSlot,
) -> wasmtime::Result<ClosureSlot> {
    let (func_type, closure_type) = crate::runtime::prelude::iterator::value_closure_type(
        store.engine(),
        intr,
        slot.decl.arity,
    )?;
    let body = slot.func;
    let generic = slot.decl.generic;
    let adapter = crate::runtime::fuel::host_func_async(
        &mut *store,
        func_type,
        move |mut caller, params, results| {
            Box::new(async move {
                let mut args = params.to_vec();
                if generic {
                    args.push(Val::AnyRef(None));
                }
                let mut out = [Val::AnyRef(None)];
                body.call_async(&mut caller, &args, &mut out).await?;
                *crate::runtime::host::abi_result(results, 0)? = box_result(&mut caller, out[0])?;
                Ok(())
            })
        },
    );
    Ok(ClosureSlot {
        closure_type,
        adapter,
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

/// Assert that a host class's slots are its declaration's methods and
/// accessor halves, with their arity, generics and `boolean` results. An
/// accessor half's result is always erased.
#[cfg(test)]
pub(crate) fn assert_slots_follow(class: &crate::TypeKind, slots: &[SlotDecl]) {
    let crate::TypeKind::Class {
        methods, accessors, ..
    } = class
    else {
        panic!("a host class is declared as a class");
    };
    let mut declared: Vec<(String, usize, bool, bool)> = methods
        .iter()
        .map(|(name, sig)| {
            (
                name.clone(),
                sig.params.len(),
                !sig.generics.is_empty(),
                sig.ret == crate::Type::Boolean,
            )
        })
        .chain(accessors.iter().map(|accessor| match accessor {
            crate::AccessorSig::Getter { name, .. } => (
                crate::codegen::classes::accessor_getter_name(name),
                0,
                false,
                false,
            ),
            crate::AccessorSig::Setter { name, .. } => (
                crate::codegen::classes::accessor_setter_name(name),
                1,
                false,
                false,
            ),
        }))
        .collect();
    declared.sort();
    let slots: Vec<(String, usize, bool, bool)> = slots
        .iter()
        .map(|slot| {
            (
                slot.name.to_owned(),
                slot.arity,
                slot.generic,
                slot.returns_boolean,
            )
        })
        .collect();
    assert_eq!(declared, slots);
}
