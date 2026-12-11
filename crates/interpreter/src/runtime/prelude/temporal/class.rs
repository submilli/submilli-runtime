//! The Temporal types as classes (`x instanceof Temporal.PlainDate`).
//!
//! A Temporal value is an instance of its prelude class, built by
//! `runtime::host_class` like `Map`'s. Its state, the host struct the
//! methods have always read (`$temporal_plain_date`, …), is in the instance's
//! internal slot ([`super::shared::TEMPORAL_STATE`]): [`wrap`] puts a state
//! in a new instance, and [`state_or_self`] takes it out of an instance or a
//! subclass's, so the methods read it whatever the receiver is.
//!
//! The methods keep their bodies. [`register_fn`] registers each instance
//! member under its class slot, with the slot ABI codegen calls through the
//! vtable (`Temporal#PlainDate#get year`), converting the erased arguments
//! to the types the body reads and its result to the slot's. A static whose
//! signature names a class gets the type codegen imports it with.

use std::sync::OnceLock;

use wasmtime::{Caller, FuncType, HeapType, Linker, RefType, Store, StructType, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{abi_arg, abi_result, fatal_host_error, range_error, type_error};
use crate::runtime::host_class::{
    self, HostClass, HostClassSpec, STATE_SLOT, SlotDecl, SlotResult, UniversalSlots,
};
use crate::runtime::intrinsic_types::IntrinsicTypes;
use crate::runtime::prelude::MODULE_NAME;
use crate::{MangledName, Param, Type};

use super::shared::{TEMPORAL_STATE, temporal_abi};

/// A Temporal type that is a class (`x instanceof Temporal.PlainDate`), with
/// a `<name>Constructor` interface for its statics and a JSON decoder.
/// `Temporal.Now` is a namespace, and the options bags are interfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TemporalClass {
    Instant,
    Duration,
    ZonedDateTime,
    PlainDate,
    PlainTime,
    PlainDateTime,
    PlainYearMonth,
    PlainMonthDay,
}

impl TemporalClass {
    /// Every class, in declaration order, which indexes per-class tables.
    pub(crate) const ALL: [Self; 8] = [
        Self::Instant,
        Self::Duration,
        Self::ZonedDateTime,
        Self::PlainDate,
        Self::PlainTime,
        Self::PlainDateTime,
        Self::PlainYearMonth,
        Self::PlainMonthDay,
    ];

    /// The name in the `Temporal` namespace (`PlainDate`).
    pub(crate) const fn local(self) -> &'static str {
        match self {
            Self::Instant => "Instant",
            Self::Duration => "Duration",
            Self::ZonedDateTime => "ZonedDateTime",
            Self::PlainDate => "PlainDate",
            Self::PlainTime => "PlainTime",
            Self::PlainDateTime => "PlainDateTime",
            Self::PlainYearMonth => "PlainYearMonth",
            Self::PlainMonthDay => "PlainMonthDay",
        }
    }

    /// The class named `local` in the `Temporal` namespace.
    pub(crate) fn from_local(local: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.local() == local)
    }

    /// The class whose key is `mangled`.
    pub(crate) fn from_key(mangled: &MangledName) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.key() == *mangled)
    }

    /// The class's key, `submilli:prelude#Temporal#<local>`.
    pub(crate) fn key(self) -> MangledName {
        crate::mangle::extend(&crate::mangle::prelude("Temporal"), self.local())
    }

    /// The interface of the `Temporal.<local>` value, which holds the statics:
    /// `<local>Constructor`.
    pub(crate) fn constructor_interface(self) -> String {
        format!("{}Constructor", self.local())
    }

    /// The construct signature of the `Temporal.<local>` value,
    /// `Temporal#<local>Constructor#<new>`.
    pub(super) fn construct_key(self) -> MangledName {
        crate::mangle::construct_signature(&crate::mangle::extend(
            &crate::mangle::prelude("Temporal"),
            &self.constructor_interface(),
        ))
    }

    /// The class's slots, in vtable order, from its declaration.
    fn slots(self) -> wasmtime::Result<&'static [SlotDecl]> {
        static SLOTS: OnceLock<Vec<wasmtime::Result<Vec<SlotDecl>>>> = OnceLock::new();
        let all = SLOTS.get_or_init(|| {
            let prelude =
                crate::runtime::prelude::declaration::cached_runtime_package_declarations().0;
            TemporalClass::ALL
                .iter()
                .map(|class| {
                    let symbol = prelude
                        .first()
                        .and_then(|prelude| {
                            prelude.types.get(&format!("Temporal#{}", class.local()))
                        })
                        .ok_or_else(|| {
                            fatal_host_error(format!(
                                "Temporal.{}: no class declaration",
                                class.local()
                            ))
                        })?;
                    host_class::declared_slots(&symbol.kind)
                })
                .collect()
        });
        match all.get(self as usize) {
            Some(Ok(slots)) => Ok(slots),
            Some(Err(error)) => Err(fatal_host_error(format!(
                "Temporal.{}: {error}",
                self.local()
            ))),
            None => Err(fatal_host_error("Temporal: no slot table")),
        }
    }

    /// The class's instance type, as the guest reconstructs it.
    pub(super) fn instance_type(
        self,
        engine: &wasmtime::Engine,
        intr: &IntrinsicTypes,
    ) -> wasmtime::Result<StructType> {
        host_class::instance_type(engine, intr, self.slots()?)
    }
}

/// The class and member of an instance member's key
/// (`Temporal#PlainDate#year` → `(PlainDate, "year")`); `None` for a static
/// (`Temporal#PlainDateConstructor#from`) or `Temporal.Now`'s functions.
fn instance_member(name: &MangledName) -> Option<(TemporalClass, &str)> {
    let prefix = crate::mangle::extend(&crate::mangle::prelude("Temporal"), "");
    let (local, member) = name
        .as_str()
        .strip_prefix(prefix.as_str())?
        .split_once('#')?;
    TemporalClass::from_local(local).map(|class| (class, member))
}

/// Register a Temporal host function. An instance member (`ty` takes the
/// receiver first) is registered as its class's slot: a property's getter
/// as `get <name>`, a method by its name. Anything else is registered with
/// [`host_type`]'s type for it.
pub(super) fn register_fn(
    linker: &mut Linker<StoreData>,
    module: &str,
    name: MangledName,
    ty: FuncType,
    body: impl Fn(&mut Caller<'_, StoreData>, &[Val], &mut [Val]) -> wasmtime::Result<()>
    + Send
    + Sync
    + 'static,
) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = crate::runtime::intrinsic_types::build_intrinsic_types(&engine)?;
    let Some((class, member)) = instance_member(&name) else {
        let ty = host_type(&engine, &intr, &name, ty)?;
        return crate::runtime::host::register_host_fn(linker, module, name, ty, body);
    };
    let local = class.local();
    let slots = class.slots()?;
    let getter = crate::codegen::classes::accessor_getter_name(member);
    let slot = slots
        .iter()
        .find(|slot| slot.name == member || slot.name == getter)
        .copied()
        .ok_or_else(|| fatal_host_error(format!("Temporal.{local}: no slot for `{member}`")))?;
    let params: Vec<ValType> = ty.params().collect();
    let results: Vec<ValType> = ty.results().collect();
    if params.len() != slot.arity + 1 || results.len() > 1 {
        return Err(fatal_host_error(format!(
            "Temporal.{local}.{member}: the host function does not match its slot"
        )));
    }
    let slot_type = host_class::slot_type(&engine, &intr, slots, slot.name)?;
    let label = format!("Temporal.{local}.{member}");
    crate::runtime::host::register_host_fn(
        linker,
        module,
        crate::mangle::extend(&class.key(), slot.name),
        slot_type,
        move |caller, args, out| {
            let mut converted = Vec::with_capacity(args.len());
            for (arg, expected) in args.iter().zip(&params) {
                converted.push(from_erased(caller, arg, expected, &label)?);
            }
            let mut raw: Vec<Val> = results.iter().map(placeholder).collect();
            body(caller, &converted, &mut raw)?;
            *abi_result(out, 0)? = to_slot_result(caller, raw.first().copied(), slot)?;
            Ok(())
        },
    )
}

/// An argument the slot passes erased, as the type the body reads.
fn from_erased(
    caller: &mut Caller<'_, StoreData>,
    arg: &Val,
    expected: &ValType,
    label: &str,
) -> wasmtime::Result<Val> {
    match expected {
        ValType::F64 => {
            let number = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
                .boxed_number
                .clone();
            if !crate::runtime::prelude::collection::is_a(caller, arg, &number)? {
                return Err(type_error(format!("{label}: expected a number")));
            }
            let value = crate::runtime::host::read_boxed_number(caller, arg, label)?;
            Ok(Val::F64(value.to_bits()))
        }
        ValType::Ref(reference) if !reference.is_nullable() && matches!(arg, Val::AnyRef(None)) => {
            Err(type_error(format!("{label}: expected a value, got null")))
        }
        ValType::Ref(_) => Ok(*arg),
        other => Err(fatal_host_error(format!(
            "{label}: a {other:?} parameter has no slot form"
        ))),
    }
}

/// A result slot for the body to write.
fn placeholder(ty: &ValType) -> Val {
    match ty {
        ValType::I32 => Val::I32(0),
        ValType::I64 => Val::I64(0),
        ValType::F32 => Val::F32(0),
        ValType::F64 => Val::F64(0),
        ValType::V128 => Val::V128(0u128.into()),
        ValType::Ref(_) => Val::AnyRef(None),
    }
}

/// The body's result as the slot's: a `boolean` or `number` method's stays
/// as it is, anything else is erased (a getter's included). A string is an
/// object, so it is the same either way.
fn to_slot_result(
    caller: &mut Caller<'_, StoreData>,
    value: Option<Val>,
    slot: SlotDecl,
) -> wasmtime::Result<Val> {
    Ok(match value {
        None => crate::runtime::prelude::undefined::value(caller)?,
        Some(Val::I32(flag)) if slot.result == SlotResult::Boolean => Val::I32(flag),
        Some(Val::I32(flag)) => crate::runtime::prelude::iterator::box_boolean(caller, flag != 0)?,
        Some(Val::F64(bits)) if slot.result == SlotResult::Number => Val::F64(bits),
        Some(Val::F64(bits)) => Val::AnyRef(Some(
            crate::runtime::host::write_boxed_number_struct(caller, f64::from_bits(bits))?
                .to_anyref(),
        )),
        Some(other) => other,
    })
}

/// `ty` as codegen imports the prelude function `name`: where its declared
/// signature names a Temporal class, the parameter or result is what the
/// class lowers to, its instance type or, in a union, a non-null
/// `(ref $Object)` unless the union admits `undefined` or `null`.
pub(super) fn host_type(
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
    name: &MangledName,
    ty: FuncType,
) -> wasmtime::Result<FuncType> {
    let Some((params, ret)) = declared_signature(name) else {
        return Ok(ty);
    };
    let lower = |declared: &crate::Type, host: ValType| -> wasmtime::Result<ValType> {
        Ok(match declared {
            crate::Type::ClassRef { mangled, .. } => match TemporalClass::from_key(mangled) {
                Some(class) => ValType::Ref(RefType::new(
                    false,
                    HeapType::ConcreteStruct(class.instance_type(engine, intr)?),
                )),
                None => host,
            },
            crate::Type::Union(members)
                if members.iter().any(|member| {
                    matches!(member, crate::Type::ClassRef { mangled, .. } if TemporalClass::from_key(mangled).is_some())
                }) =>
            {
                let nullable = members.iter().any(|member| {
                    matches!(
                        member,
                        crate::Type::Undefined
                            | crate::Type::Null
                            | crate::Type::Unknown
                            | crate::Type::Void
                    )
                });
                ValType::Ref(RefType::new(
                    nullable,
                    HeapType::ConcreteStruct(intr.object.clone()),
                ))
            }
            _ => host,
        })
    };
    let host_params: Vec<ValType> = ty.params().collect();
    if host_params.len() != params.len() {
        return Err(fatal_host_error(format!(
            "`{name}`: the host function does not match its declaration"
        )));
    }
    let params = params
        .iter()
        .zip(host_params)
        .map(|(param, host)| lower(&param.ty, host))
        .collect::<wasmtime::Result<Vec<_>>>()?;
    let results = ty
        .results()
        .map(|host| lower(ret, host))
        .collect::<wasmtime::Result<Vec<_>>>()?;
    Ok(FuncType::new(engine, params, results))
}

/// The declared parameters and result of the prelude function `name`.
fn declared_signature(
    name: &MangledName,
) -> Option<(&'static [crate::Param], &'static crate::Type)> {
    fn find<'a>(
        values: &'a std::collections::BTreeMap<String, crate::ValueSymbol>,
        namespaces: &'a std::collections::BTreeMap<String, crate::NamespaceSymbol>,
        name: &MangledName,
    ) -> Option<&'a crate::ValueSymbol> {
        values
            .values()
            .find(|value| value.mangled_name == *name)
            .or_else(|| {
                namespaces
                    .values()
                    .find_map(|ns| find(&ns.values, &ns.namespaces, name))
            })
    }
    let prelude = crate::runtime::prelude::declaration::cached_runtime_package_declarations()
        .0
        .first()?;
    match &find(&prelude.values, &prelude.namespaces, name)?.kind {
        crate::ValueKind::Function { params, ret, .. } => Some((params.as_slice(), ret)),
        _ => None,
    }
}

/// The Temporal classes, in [`TemporalClass::ALL`] order.
#[derive(Clone)]
pub(crate) struct TemporalClasses(std::sync::Arc<[HostClass]>);

impl TemporalClasses {
    /// Build each class against this store's slot funcs and define its vtable
    /// global. `universal` gives each class's universal slots.
    pub(super) fn install(
        linker: &mut Linker<StoreData>,
        store: &mut Store<StoreData>,
        intr: &IntrinsicTypes,
        string_vtable: Val,
        mut universal: impl FnMut(TemporalClass) -> UniversalSlots,
    ) -> wasmtime::Result<Self> {
        let classes = TemporalClass::ALL
            .into_iter()
            .map(|class| {
                HostClass::install(
                    linker,
                    store,
                    intr,
                    string_vtable,
                    HostClassSpec {
                        key: &class.key(),
                        internal_slots: &[TEMPORAL_STATE],
                        slots: class.slots()?,
                        universal: universal(class),
                    },
                )
            })
            .collect::<wasmtime::Result<Vec<_>>>()?;
        Ok(Self(classes.into()))
    }

    fn get(&self, class: TemporalClass) -> wasmtime::Result<&HostClass> {
        self.0
            .get(class as usize)
            .ok_or_else(|| fatal_host_error(format!("Temporal.{}: no class", class.local())))
    }

    /// Whether `value` is a Temporal state struct.
    fn is_state(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<bool> {
        let Val::AnyRef(Some(any)) = value else {
            return Ok(false);
        };
        let Some(state) = any.as_struct(&mut *caller)? else {
            return Ok(false);
        };
        let abi = temporal_abi(caller)?;
        for class in TemporalClass::ALL {
            if state.matches_ty(&*caller, abi.state_type(class))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The Temporal class `value` is an instance of, directly or through a
/// subclass.
pub(crate) fn class_of(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Option<TemporalClass>> {
    let classes = temporal_abi(caller)?.classes.clone();
    for class in TemporalClass::ALL {
        if classes.get(class)?.is_instance(caller, value)? {
            return Ok(Some(class));
        }
    }
    Ok(None)
}

/// A new `Temporal.<class>` holding `state`.
pub(super) fn wrap(
    caller: &mut Caller<'_, StoreData>,
    class: TemporalClass,
    state: Val,
) -> wasmtime::Result<Val> {
    let class = temporal_abi(caller)?.classes.get(class)?.clone();
    let instance = class.new_instance(caller, &[state])?;
    Ok(Val::AnyRef(Some(instance.to_anyref())))
}

/// A new `Temporal.<class>` sharing `value`'s state (a state never changes).
pub(super) fn copy(
    caller: &mut Caller<'_, StoreData>,
    class: TemporalClass,
    value: &Val,
) -> wasmtime::Result<Val> {
    let state = state_or_self(caller, value)?;
    wrap(caller, class, state)
}

/// Whether `value` is an instance of a script subclass of a Temporal class:
/// an instance holding a Temporal state that no Temporal class made itself.
pub(super) fn is_subclass_instance(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<bool> {
    let state = state_or_self(caller, value)?;
    if host_class::same_ref(caller, &state, value)? {
        return Ok(false);
    }
    let classes = temporal_abi(caller)?.classes.clone();
    for class in TemporalClass::ALL {
        if classes.get(class)?.is_exact(caller, value)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The state of a Temporal value: what the internal slot of an instance of
/// a Temporal class (or of a subclass) holds. Anything else, a state the host
/// holds itself included, is returned as it is.
pub(super) fn state_or_self(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Val> {
    match host_class::try_payload_slot(caller, value, STATE_SLOT)? {
        Some(state) if TemporalClasses::is_state(caller, &state)? => Ok(state),
        _ => Ok(*value),
    }
}

/// Register each class's `constructor`, which makes an instance (as does
/// `new` through the `Temporal.<local>` value), and `constructor_init`, which
/// `super(…)` of a subclass runs on the instance its constructor made. Both
/// take JavaScript's positional arguments ([`constructor_params`]).
pub(super) fn register_constructors(
    linker: &mut Linker<StoreData>,
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
) -> wasmtime::Result<()> {
    let object = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    for class in TemporalClass::ALL {
        let params: Vec<ValType> = constructor_params(class)
            .iter()
            .map(|param| match param.ty {
                crate::Type::BigInt => ValType::Ref(RefType::new(
                    false,
                    HeapType::ConcreteStruct(intr.bigint.clone()),
                )),
                crate::Type::String => ValType::Ref(RefType::new(
                    false,
                    HeapType::ConcreteStruct(intr.string.clone()),
                )),
                _ => ValType::F64,
            })
            .collect();
        let instance = ValType::Ref(RefType::new(
            false,
            HeapType::ConcreteStruct(class.instance_type(engine, intr)?),
        ));
        let key = class.key();
        for name in [
            crate::mangle::extend(&key, "constructor"),
            class.construct_key(),
        ] {
            crate::runtime::host::register_host_fn(
                linker,
                MODULE_NAME,
                name,
                FuncType::new(engine, params.clone(), [instance.clone()]),
                move |caller, args, results| {
                    let state = construct(caller, class, args)?;
                    *abi_result(results, 0)? = wrap(caller, class, state)?;
                    Ok(())
                },
            )?;
        }
        crate::runtime::host::register_host_fn(
            linker,
            MODULE_NAME,
            crate::mangle::extend(&key, "constructor_init"),
            FuncType::new(engine, std::iter::once(object.clone()).chain(params), []),
            move |caller, args, _results| {
                let state = construct(caller, class, args.get(1..).unwrap_or_default())?;
                let Val::AnyRef(Some(receiver)) = abi_arg(args, 0)? else {
                    return Err(fatal_host_error("Temporal: `super(…)` has no instance"));
                };
                let instance = receiver
                    .as_struct(&mut *caller)?
                    .ok_or_else(|| fatal_host_error("Temporal: `super(…)` has no instance"))?;
                host_class::set_payload_slot(caller, &instance, STATE_SLOT, state)
            },
        )?;
    }
    Ok(())
}

/// The wall-clock components a `PlainTime` or `PlainDateTime` constructor
/// takes after the date, each defaulting to 0.
const TIME_COMPONENTS: [&str; 6] = [
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];

/// A Temporal class's constructor parameters: JavaScript's positional ones,
/// for the ISO calendar only (no `calendar` or reference-day argument).
pub(super) fn constructor_params(class: TemporalClass) -> Vec<Param> {
    let required = |name: &str| Param::new(name, Type::Number);
    let optional =
        |name: &&str| Param::with_default(*name, Type::Number, crate::DefaultValue::Number(0.0));
    let epoch_nanoseconds = || Param::new("epochNanoseconds", Type::BigInt);
    match class {
        TemporalClass::PlainDate => vec![
            required("isoYear"),
            required("isoMonth"),
            required("isoDay"),
        ],
        TemporalClass::PlainTime => TIME_COMPONENTS.iter().map(optional).collect(),
        TemporalClass::PlainDateTime => [
            required("isoYear"),
            required("isoMonth"),
            required("isoDay"),
        ]
        .into_iter()
        .chain(TIME_COMPONENTS.iter().map(optional))
        .collect(),
        TemporalClass::PlainYearMonth => vec![required("isoYear"), required("isoMonth")],
        TemporalClass::PlainMonthDay => vec![required("isoMonth"), required("isoDay")],
        TemporalClass::Duration => super::shared::DURATION_FIELD_NAMES
            .iter()
            .map(optional)
            .collect(),
        TemporalClass::Instant => vec![epoch_nanoseconds()],
        TemporalClass::ZonedDateTime => {
            vec![epoch_nanoseconds(), Param::new("timeZone", Type::String)]
        }
    }
}

/// The state of `new Temporal.<class>(…args)`, its arguments validated as
/// JavaScript's constructor does: a component outside its range is a
/// `RangeError`, never constrained.
fn construct(
    caller: &mut Caller<'_, StoreData>,
    class: TemporalClass,
    args: &[Val],
) -> wasmtime::Result<Val> {
    use super::shared as s;
    let local = class.local();
    let number = |index: usize| -> wasmtime::Result<i64> { integer(args, index, local) };
    match class {
        TemporalClass::PlainDate => {
            let date = s::y_m_d_date(number(0)?, number(1)?, number(2)?, local)?;
            s::plain_date_state(
                caller,
                i32::from(date.year()),
                i32::from(date.month()),
                i32::from(date.day()),
            )
        }
        TemporalClass::PlainTime => {
            let time = time_at(args, 0, local)?;
            s::plain_time_state(
                caller,
                i32::from(time.hour()),
                i32::from(time.minute()),
                i32::from(time.second()),
                time.subsec_nanosecond(),
            )
        }
        TemporalClass::PlainDateTime => {
            let date = s::y_m_d_date(number(0)?, number(1)?, number(2)?, local)?;
            let time = time_at(args, 3, local)?;
            s::plain_date_time_state(
                caller,
                i32::from(date.year()),
                i32::from(date.month()),
                i32::from(date.day()),
                i32::from(time.hour()),
                i32::from(time.minute()),
                i32::from(time.second()),
                time.subsec_nanosecond(),
            )
        }
        TemporalClass::PlainYearMonth => {
            let date = s::y_m_d_date(number(0)?, number(1)?, 1, local)?;
            s::plain_year_month_state(caller, i32::from(date.year()), i32::from(date.month()))
        }
        TemporalClass::PlainMonthDay => {
            // A leap reference year, so `new Temporal.PlainMonthDay(2, 29)` is valid.
            let date = s::y_m_d_date(1972, number(0)?, number(1)?, local)?;
            s::plain_month_day_state(caller, i32::from(date.month()), i32::from(date.day()))
        }
        TemporalClass::Duration => {
            // JavaScript's ToIntegerIfIntegral, and the runtime's range.
            let mut fields = [0; 10];
            for (index, field) in fields.iter_mut().enumerate() {
                *field =
                    super::duration::field_from_f64(number_arg(args, index)?, index, "Duration")
                        .map_err(range_error)?;
            }
            let span = super::duration::from_fields(fields, "Duration").map_err(range_error)?;
            s::duration_state(caller, &span)
        }
        TemporalClass::Instant => {
            let timestamp = epoch_nanoseconds(caller, args, local)?;
            s::instant_state(caller, timestamp)
        }
        TemporalClass::ZonedDateTime => {
            let timestamp = epoch_nanoseconds(caller, args, local)?;
            let zone = crate::runtime::host::read_string_arg(
                caller,
                abi_arg(args, 1)?,
                "Temporal.ZonedDateTime",
            )?;
            let (zone, id) =
                super::zoned_date_time::resolve_time_zone(caller, &zone, "ZonedDateTime")?;
            s::zoned_date_time_state(caller, &timestamp.to_zoned(zone), &id)
        }
    }
}

/// Argument `index` as JavaScript's ToIntegerWithTruncation reads it: the
/// fraction dropped, and `NaN` or an infinity a `RangeError`, as is a value
/// past `i64`, which is out of every component's range.
fn integer(args: &[Val], index: usize, local: &str) -> wasmtime::Result<i64> {
    const I64_BOUND: f64 = 9_223_372_036_854_775_808.0;
    let value = number_arg(args, index)?;
    let truncated = value.trunc();
    if !value.is_finite() || truncated.abs() >= I64_BOUND {
        return Err(range_error(format!(
            "Temporal.{local}: argument {} is out of range, got {}",
            index + 1,
            crate::runtime::number::format_number_js(value)
        )));
    }
    Ok(truncated as i64)
}

fn number_arg(args: &[Val], index: usize) -> wasmtime::Result<f64> {
    match abi_arg(args, index)? {
        Val::F64(bits) => Ok(f64::from_bits(*bits)),
        other => Err(fatal_host_error(format!(
            "Temporal: constructor argument {index} is {other:?}, not a number"
        ))),
    }
}

/// The wall-clock time of the six components from argument `first`, each
/// checked against its own range as JavaScript does.
fn time_at(args: &[Val], first: usize, local: &'static str) -> wasmtime::Result<jiff::civil::Time> {
    let mut parts = [0; 6];
    for (offset, part) in parts.iter_mut().enumerate() {
        *part = integer(args, first + offset, local)?;
    }
    let [hour, minute, second, milli, micro, nano] = parts;
    for (value, name) in [
        (milli, "millisecond"),
        (micro, "microsecond"),
        (nano, "nanosecond"),
    ] {
        if !(0..=999).contains(&value) {
            return Err(range_error(format!(
                "Temporal.{local}: {name} must be in 0..=999, got {value}"
            )));
        }
    }
    super::shared::h_m_s_ns_time(
        hour,
        minute,
        second,
        milli * 1_000_000 + micro * 1_000 + nano,
        local,
    )
}

fn epoch_nanoseconds(
    caller: &mut Caller<'_, StoreData>,
    args: &[Val],
    local: &str,
) -> wasmtime::Result<jiff::Timestamp> {
    let label = format!("Temporal.{local}");
    let (sign, limbs) = crate::runtime::prelude::bigint::ops::read_bigint_struct(
        caller,
        abi_arg(args, 0)?,
        &label,
    )?;
    let nanoseconds = crate::runtime::prelude::bigint::ops::limbs_to_bigint(sign, &limbs)?;
    super::instant::from_epoch_nanoseconds(&nanoseconds).map_err(|_| {
        range_error(format!(
            "Temporal.{local}: epochNanoseconds {nanoseconds} is outside the representable range"
        ))
    })
}
