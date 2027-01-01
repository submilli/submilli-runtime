//! Maps [`MangledName`] to Wasm indices for types, functions, and globals —
//! both imported symbols and consumer-local declarations.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use wasm_encoder::{HeapType, RefType, ValType};

use crate::codegen::closure_coercions::AdapterTarget;
use crate::codegen::closures::ClosureSig;
use crate::codegen::internal_failure;
use crate::codegen::intrinsics::{IntrinsicTypeIndices, intrinsic_supertypes};
use crate::compiler_error::CompilerFailure;
use crate::{Dispatch, ExprId, MangledName, Type};

/// One step of a constructor's field-setup sequence, run after `super(...)`
/// (or at the top of a base class's init fn): own-field initializers and
/// parameter-property copies, in execution order.
#[derive(Clone, Debug)]
pub enum FieldSetup {
    /// `this.field = <initializer expr>`.
    Init { field: String, value: ExprId },
    /// Read the current parameter storage after defaults, including captured cells.
    ParamCopy {
        field: String,
        param: Box<crate::TypedParam>,
    },
    /// `this.field = undefined` for any non-abstract declared field without an
    /// initializer (excluding parameter properties and bodyless optional method
    /// signatures), defining an own property holding `undefined` at field setup
    /// time (`useDefineForClassFields: true`).
    Reset { field: String },
}

#[derive(Default, Clone, Copy, Debug)]
pub struct ClassGuardLayout {
    pub inheritance_depth: u32,
    pub named_payload_len: u32,
    pub has_instance_guards: bool,
}

#[derive(Default, Clone, Debug)]
pub struct SymbolTable {
    pub(crate) field_lookup_function: Option<u32>,
    pub(crate) number_remainder_function: Option<u32>,
    pub(crate) resultless_functions: BTreeSet<u32>,
    /// Declared defaults of a host function's Wasm parameters, by position.
    host_parameter_defaults: BTreeMap<u32, Vec<Option<crate::DefaultValue>>>,
    pub class_type_parameters: BTreeMap<MangledName, Vec<String>>,
    pub runtime_generic_functions: BTreeSet<MangledName>,
    pub field_guard_targets: BTreeMap<u32, Type>,
    pub type_descriptor_functions: BTreeMap<Type, u32>,
    pub type_descriptor_decoders: BTreeMap<Type, u32>,
    pub type_descriptor_globals: BTreeMap<Type, u32>,
    /// The global caching each tagged template site's template object, keyed
    /// by its `TemplateObject` node (`codegen::template_objects`).
    pub template_object_globals: BTreeMap<ExprId, u32>,
    /// The JSON Schema each descriptor type carries, for the types that have
    /// one (`codegen::descriptor_schema`).
    pub descriptor_schemas: BTreeMap<Type, String>,
    types: BTreeMap<MangledName, u32>,
    funcs: BTreeMap<MangledName, u32>,
    globals: BTreeMap<MangledName, u32>,
    global_types: BTreeMap<MangledName, Type>,
    init_guards: BTreeMap<MangledName, crate::codegen::init_guard::InitFlag>,
    /// The flags of guarded classes, by the index of the top-level statement
    /// their declaration precedes.
    class_declaration_flags: BTreeMap<usize, Vec<u32>>,
    intrinsic_type_indices: Option<IntrinsicTypeIndices>,
    pub(crate) null_receiver_type: Option<u32>,
    pub(crate) this_environment_type: Option<u32>,
    pub(crate) call_metadata_type: Option<u32>,
    /// `$generic_environment`, the wrapper a generic closure's environment
    /// carries its per-call descriptors in (`generic_binding`).
    pub(crate) generic_environment_type: Option<u32>,
    pub(crate) generic_rebind: Option<crate::codegen::generic_binding::RebindHelper>,
    pub(crate) function_argument_metadata: BTreeMap<MangledName, String>,
    /// The functions of compiled packages declared with overloads. A call by
    /// name passes the arguments of the overload it selects.
    pub(crate) overloaded_functions: BTreeSet<MangledName>,
    // Per-class WasmGC artifacts, keyed by the class's mangled name. Classes are
    // nominal (one struct type each), unlike arity-shared object subtypes.
    class_struct_type_idx: BTreeMap<MangledName, u32>,
    class_vtable_type_idx: BTreeMap<MangledName, u32>,
    class_vtable_global_idx: BTreeMap<MangledName, u32>,
    class_getter_global_idx: BTreeMap<MangledName, u32>,
    class_setter_global_idx: BTreeMap<MangledName, u32>,
    class_method_func_idx: BTreeMap<(MangledName, String), u32>,
    /// Wasm fn index of a class's constructor *init* function — the body that
    /// initializes fields on an already-allocated instance (self-first ABI), as
    /// distinct from the allocating entry constructor. `super(...)` calls it.
    class_ctor_init_func_idx: BTreeMap<MangledName, u32>,
    /// Wasm fn index of a class method's closure-ABI adapter, for the per-instance
    /// method closures placed in the object-fields payload (interface-typed dispatch).
    class_method_adapter_func_idx: BTreeMap<(MangledName, String), u32>,
    /// Wasm fn index of an adapting thunk placed in a vtable slot whose calling
    /// convention differs from the body it reaches: an inherited slot below an
    /// override, or a slot an abstract redeclaration added over an ancestor's
    /// body.
    class_vtable_thunk_func_idx: BTreeMap<VtableThunkKey, u32>,
    /// Vtable slot index (4 + declaration position) of a class method, for static
    /// `call_ref` dispatch; keyed for every class in the method's inheritance chain.
    class_method_slot: BTreeMap<(MangledName, String), u32>,
    /// Methods whose current callable value lives in the mutable instance payload.
    class_payload_methods: BTreeSet<(MangledName, String)>,
    /// Wasm fn-type index of a class method's signature, for the `call_ref`.
    class_method_sig: BTreeMap<(MangledName, String), u32>,
    /// Physical Wasm signature of a class method's vtable slot, keyed for every
    /// class in the chain like `class_method_sig`.
    class_method_abi: BTreeMap<(MangledName, String), MethodSlotAbi>,
    /// Wasm parameter types of a class's constructor (implicit subclass ctors
    /// inherit the parent's).
    class_ctor_abi: BTreeMap<MangledName, Vec<ValType>>,
    /// Struct slot index (4 + declaration position) of a class field, for
    /// `struct.get`/`struct.set` on a class-typed receiver.
    class_field_slot: BTreeMap<(MangledName, String), u32>,
    /// Sorted names of abstract properties whose narrowing check is declared by
    /// this class. Each entry occupies a fixed tail slot in this class's
    /// context-row environment so instance field guards survive dynamic field
    /// insertion and are available before/during/after construction.
    class_abstract_guard_slots: BTreeMap<MangledName, Vec<String>>,
    /// Read guards, keyed by `(class, field)`. See [`crate::FieldNarrowingCheck`].
    class_field_narrowing_check: BTreeMap<(MangledName, String), crate::FieldNarrowingCheck>,
    /// Declared read type of each guarded class field (fields carrying a
    /// [`crate::FieldNarrowingCheck`], expressed in terms of the class's own
    /// type parameters), keyed by `(class, field)`.
    class_field_declared_type: BTreeMap<(MangledName, String), Type>,
    /// Constructor field-setup steps (parameter-property copies then own-field
    /// initializers) emitted at the post-`super()` field-setup point.
    class_field_setup: BTreeMap<MangledName, Vec<FieldSetup>>,
    vtable_global_idx: BTreeMap<Type, u32>,
    field_names_global_idx: BTreeMap<Vec<super::field_names::FieldName>, u32>,
    optional_field_name_type: Option<u32>,
    field_name_string_global_idx: BTreeMap<String, u32>,
    // Keyed by ValType so language types sharing a Wasm representation share one box.
    box_type_idx: HashMap<ValType, u32>,
    /// Declared Wasm supertype of each struct type the module emits, child →
    /// parent, for [`ref_fits_slot`](Self::ref_fits_slot).
    struct_supertype: BTreeMap<u32, u32>,
    closure_func_type_idx: BTreeMap<ClosureSig, u32>,
    closure_struct_type_idx: BTreeMap<ClosureSig, u32>,
    closure_coercions: BTreeMap<AdapterTarget, u32>,
    closure_coercion_vtable_type: Option<u32>,
    rest_coercion_vtable_type: Option<u32>,
    env_type_idx: BTreeMap<ExprId, u32>,
    closure_func_idx: BTreeMap<ExprId, u32>,
    closure_vtable_global_idx: Option<u32>,
    /// The sole exception tag's index, recorded at import emission.
    error_tag_idx: Option<u32>,
    /// Unconditional prelude imports for the soft call-stack guard.
    stack_guard: Option<crate::codegen::stack_guard::StackGuardImports>,
    /// Each top-level function or class-constructor adapter's function index,
    /// closure ABI signature, and rest flag.
    adapters: BTreeMap<MangledName, FunctionAdapter>,
    adapter_closure_global_idx: BTreeMap<MangledName, u32>,
    /// The closure caches typed `anyref` because the function's package exports
    /// them, so its consumers share one closure; see `function_adapters`.
    shared_closure_globals: BTreeSet<MangledName>,
    /// Runtime validator helpers keyed by recursive alias or interface back-edges.
    runtime_validator_idx: BTreeMap<Type, u32>,
    generic_runtime_validators: BTreeMap<MangledName, (Vec<String>, u32)>,
    instance_field_guards: BTreeMap<(Type, MangledName, String), u32>,
    class_guard_layout: BTreeMap<MangledName, ClassGuardLayout>,
    // Closures, adapters, and direct-dispatch wrappers are NOT in this map.
    top_level_fns: BTreeMap<MangledName, TopLevelFn>,
    iface_dispatch: BTreeMap<MangledName, Dispatch>,
    /// The JavaScript string form of each static-dispatch interface's binding,
    /// which names the object the binding reads as when used as a value.
    static_value_tags: BTreeMap<MangledName, String>,
    /// Static-dispatch bindings keyed by the binding's own mangled name, so a
    /// user global whose type is a static-dispatch interface still reads its
    /// own Wasm global rather than the host binding's value.
    static_binding_tags: BTreeMap<MangledName, String>,
    /// Physical signature of each Direct/Static-dispatch interface wrapper,
    /// keyed by its `iface#method` dispatch key.
    iface_method_abi: BTreeMap<MangledName, MethodSlotAbi>,
    /// Authored (pre-widening) parameter types of local/imported functions and
    /// class methods, keyed by their mangled symbol name.
    authored_fn_param_types: BTreeMap<MangledName, Vec<Type>>,
    /// Authored (pre-widening) parameter types of local closures, keyed by
    /// closure `ExprId`.
    authored_closure_param_types: BTreeMap<crate::ExprId, Vec<Type>>,
    // Members declared `intrinsic` — codegen emits them inline; nothing imports.
    intrinsic_members: BTreeSet<MangledName>,
    /// Inherited mutable static field slots: maps `Sub#static#field` to
    /// `(own_flag_global_idx, Parent#static#field)`. Reads delegate to the
    /// parent while `own_flag == 0`; writes store into `Sub#static#field` and
    /// set `own_flag = 1`.
    inherited_static_parent: BTreeMap<MangledName, (u32, MangledName)>,
}

#[derive(Clone, Debug)]
pub struct TopLevelFn {
    pub wasm_idx: u32,
    pub params: Vec<Type>,
    pub ret: Type,
    /// `true` for host modules whose Wasm ABI uses raw `(ref $rawString)` instead of
    /// `(ref $string)`; drives per-arg extract and post-call rewrap in `emit_direct_call`.
    pub is_host: bool,
}

/// The physical Wasm signature of a dispatched method — a class-method vtable
/// slot, or a Direct/Static-dispatch interface wrapper — captured where the
/// signature is built rather than re-derived at each call site.
///
/// Each class method slot carries the erased parameter convention of the
/// declaration introducing that physical slot (originating declaration or a
/// convention-changing override) while preserving the originating slot's
/// return representation (`ret`) and monotonic `$types` flag (`types`); see
/// [`slot_value_type`](SymbolTable::slot_value_type). Interface wrappers erase
/// the interface's type parameters the same way. Call sites coerce arguments
/// into [`params`](Self::params) and cast [`ret`](Self::ret) back to the
/// call-site type; a method body binds `params` and returns `ret` whatever its
/// own annotations say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MethodSlotAbi {
    /// User parameters; the leading `self` is excluded.
    pub params: Vec<ValType>,
    /// For slots whose parameters are concrete Wasm types (interface wrappers),
    /// whether each parameter's type is a rest-parameter function (`(...x) => R`).
    /// Empty for erased class method vtable slots.
    pub rest_function_params: Vec<bool>,
    /// Whether the last entry of `params` is a packed rest `$Array`.
    pub has_rest: bool,
    /// Whether an overloaded Direct/Static host method whose physical Wasm ABI
    /// has a packed rest `$Array` also declares fixed-arity overloads without a
    /// rest parameter (such as `Object.assign(target, source)`).
    pub has_non_rest_overload: bool,
    /// `None` for a void slot.
    pub ret: Option<ValType>,
    /// Whether the originating slot's return type is a rest-parameter function
    /// type (`Type::Function { has_rest: true, .. }`). Preserved across class
    /// method overrides alongside `ret`.
    pub ret_rest_function: bool,
    /// Whether the slot takes a trailing `$types` environment after its
    /// parameters: a class method slot declared or overridden by a generic
    /// method, whose descendants all keep it.
    pub types: bool,
}

impl MethodSlotAbi {
    /// Whether two declarations of the same class method share a vtable
    /// calling convention (parameter count, rest packing, and `$types`).
    pub(crate) fn same_convention(&self, other: &Self) -> bool {
        self.params.len() == other.params.len()
            && self.has_rest == other.has_rest
            && self.types == other.types
    }

    pub(crate) fn param_is_rest_function(&self, index: usize) -> bool {
        self.rest_function_params
            .get(index)
            .copied()
            .unwrap_or(false)
    }
}

/// A top-level function or class-constructor adapter's function index and
/// emitted closure ABI shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionAdapter {
    pub func_idx: u32,
    pub closure: ClosureSig,
    pub has_rest: bool,
}

/// Identifies a vtable-slot adapting thunk so local subclasses inheriting an
/// override reuse one emitted function per `(owner, method, accessor, slot convention)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct VtableThunkKey {
    pub owner: MangledName,
    pub method: String,
    pub accessor: Option<crate::AccessorKind>,
    pub arity: usize,
    pub has_rest: bool,
    pub types: bool,
}

/// Whether a type occupies the erased (boxed) object slot rather than its own
/// concrete lowering. Class types are included: an erased slot must lower the
/// same way regardless of whether the class's struct type has been recorded yet
/// — imported classes are reconstructed before local slot signatures are built,
/// local classes after, and box cells are collected before either — and
/// regardless of which package is compiling it. A union erases whole if any
/// member does; a fully concrete union already lowers identically everywhere.
pub fn is_erased(ty: &Type) -> bool {
    match ty.lowered() {
        Type::TypeVar(_) | Type::GenericParam { .. } | Type::ClassRef { .. } => true,
        Type::Union(members) => members.iter().any(is_erased),
        _ => false,
    }
}

/// The *lowering* question — whether a Wasm slot of this type can hold null.
/// See [`may_hold_null`] for the language-level one.
pub(crate) fn is_nullable_ref(val: ValType) -> bool {
    matches!(val, ValType::Ref(RefType { nullable: true, .. }))
}

/// True iff `ty`'s value space contains `null`.
///
/// The *semantic* question, deliberately not `is_nullable_ref(value_type(ty))`:
/// an `InterfaceRef` and an unrecorded `ClassRef` lower to a nullable
/// `(ref null $Object)` without admitting `null` at the language level, and the
/// `ClassRef` lowering is phase-dependent besides. Codegen reads this wherever
/// it has to decide "can this value be null at runtime" — the null-aware `===`
/// dispatch, `JSON.stringify`, and the object-shape `toJson` emitter.
pub(crate) fn may_hold_null(ty: &Type) -> bool {
    match ty.lowered() {
        // A recursion back-edge is a name codegen has no body for, and the alias
        // it names often does list `null` (`type J = number | null | Wrap[]`).
        Type::Null
        | Type::Void
        | Type::Unknown
        | Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::KeyOf(_)
        | Type::IndexedAccess { .. }
        | Type::Mapped { .. }
        | Type::Conditional { .. }
        | Type::Intersection(_)
        | Type::AliasRef { .. } => true,
        Type::Union(members) => members.iter().any(may_hold_null),
        _ => false,
    }
}

impl SymbolTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn type_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.types.get(mangled).copied()
    }

    pub fn func_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.funcs.get(mangled).copied()
    }

    pub fn global_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.globals.get(mangled).copied()
    }

    pub fn global_type(&self, mangled: &MangledName) -> Option<&Type> {
        self.global_types.get(mangled)
    }

    pub fn inherited_static(&self, mangled: &MangledName) -> Option<(u32, &MangledName)> {
        self.inherited_static_parent
            .get(mangled)
            .map(|(flag, parent)| (*flag, parent))
    }

    pub fn init_guard(
        &self,
        global: &MangledName,
    ) -> Option<&crate::codegen::init_guard::InitFlag> {
        self.init_guards.get(global)
    }

    pub fn class_declaration_flags(&self, index: usize) -> &[u32] {
        self.class_declaration_flags
            .get(&index)
            .map_or(&[], Vec::as_slice)
    }

    pub fn prelude_func_idx(&self, symbol: &str) -> Option<u32> {
        self.func_idx(&crate::mangle::prelude(symbol))
    }

    pub fn prelude_member_idx(&self, interface: &str, member: &str) -> Option<u32> {
        self.func_idx(&crate::mangle::extend(
            &crate::mangle::prelude(interface),
            member,
        ))
    }

    pub fn prelude_global_idx(&self, symbol: &str) -> Option<u32> {
        self.global_idx(&crate::mangle::prelude(symbol))
    }

    pub fn string_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.string)
    }

    pub fn raw_string_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.raw_string)
    }

    pub fn bigint_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.bigint)
    }

    pub fn raw_bigint_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.raw_bigint)
    }

    pub fn regex_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.regex)
    }

    pub fn regex_match_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.regex_match)
    }

    pub fn regex_capture_array_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.regex_capture_array)
    }

    pub fn regex_match_box_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.regex_match_box)
    }

    pub fn boxed_number_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.boxed_number)
    }

    pub fn boxed_boolean_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.boxed_boolean)
    }

    pub fn raw_array_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.raw_array)
    }

    pub fn field_names_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.field_names)
    }

    pub fn object_shape_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.object_shape)
    }

    pub fn array_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.array)
    }

    pub fn raw_uint8_array_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.raw_uint8_array)
    }

    pub fn uint8_array_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.uint8_array)
    }

    pub fn closure_type_idx(&self) -> Option<u32> {
        self.intrinsic_type_indices.map(|i| i.closure)
    }

    pub fn intrinsic_type_indices(&self) -> Option<IntrinsicTypeIndices> {
        self.intrinsic_type_indices
    }

    pub fn object_subtype_idx(&self, ty: &Type) -> Option<u32> {
        match ty {
            Type::Object { .. } => self.object_shape_type_idx(),
            _ => None,
        }
    }

    pub fn class_struct_type_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.class_struct_type_idx.get(mangled).copied()
    }

    pub fn class_vtable_type_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.class_vtable_type_idx.get(mangled).copied()
    }

    pub fn class_vtable_global_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.class_vtable_global_idx.get(mangled).copied()
    }

    pub fn class_getter_global_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.class_getter_global_idx.get(mangled).copied()
    }

    pub fn class_setter_global_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.class_setter_global_idx.get(mangled).copied()
    }

    pub fn class_method_func_idx(&self, class: &MangledName, method: &str) -> Option<u32> {
        self.class_method_func_idx
            .get(&(class.clone(), method.to_string()))
            .copied()
    }

    pub fn class_ctor_init_func_idx(&self, class: &MangledName) -> Option<u32> {
        self.class_ctor_init_func_idx.get(class).copied()
    }

    pub fn class_method_adapter_func_idx(&self, class: &MangledName, method: &str) -> Option<u32> {
        self.class_method_adapter_func_idx
            .get(&(class.clone(), method.to_string()))
            .copied()
    }

    pub(crate) fn class_vtable_thunk_func_idx(&self, key: &VtableThunkKey) -> Option<u32> {
        self.class_vtable_thunk_func_idx.get(key).copied()
    }

    pub fn class_method_slot(&self, class: &MangledName, method: &str) -> Option<u32> {
        self.class_method_slot
            .get(&(class.clone(), method.to_string()))
            .copied()
    }

    pub fn is_class_payload_method(&self, class: &MangledName, method: &str) -> bool {
        self.class_payload_methods
            .contains(&(class.clone(), method.to_string()))
    }

    pub fn class_method_sig(&self, class: &MangledName, method: &str) -> Option<u32> {
        self.class_method_sig
            .get(&(class.clone(), method.to_string()))
            .copied()
    }

    pub fn class_method_abi(&self, class: &MangledName, method: &str) -> Option<&MethodSlotAbi> {
        self.class_method_abi
            .get(&(class.clone(), method.to_string()))
    }

    pub fn class_ctor_abi(&self, class: &MangledName) -> Option<&[ValType]> {
        self.class_ctor_abi.get(class).map(Vec::as_slice)
    }

    pub fn class_ctor_param_types(&self, class: &MangledName) -> &[crate::Type] {
        self.top_level_fn(&crate::mangle::extend(class, "constructor"))
            .map_or(&[], |ctor| ctor.params.as_slice())
    }

    pub fn class_field_slot(&self, class: &MangledName, field: &str) -> Option<u32> {
        self.class_field_slot
            .get(&(class.clone(), field.to_string()))
            .copied()
    }

    pub fn class_abstract_guard_slot(&self, class: &MangledName, field: &str) -> Option<u32> {
        let fields = self.class_abstract_guard_slots.get(class)?;
        fields
            .binary_search_by(|name| name.as_str().cmp(field))
            .ok()
            .and_then(|idx| u32::try_from(idx).ok())
    }

    pub fn class_abstract_guard_count(&self, class: &MangledName) -> u32 {
        self.class_abstract_guard_slots
            .get(class)
            .and_then(|fields| u32::try_from(fields.len()).ok())
            .unwrap_or(0)
    }

    /// `None` for every ordinary field. See [`crate::FieldNarrowingCheck`].
    pub fn class_field_narrowing_check(
        &self,
        class: &MangledName,
        field: &str,
    ) -> Option<&crate::FieldNarrowingCheck> {
        self.class_field_narrowing_check
            .get(&(class.clone(), field.to_string()))
    }

    /// Declared read type of `class`'s guarded `field`, with `class_args`
    /// substituted for `class`'s own type parameters under the compiler's type
    /// size limits.
    pub fn class_field_declared_type(
        &self,
        class: &MangledName,
        class_args: &[Type],
        field: &str,
    ) -> Result<Option<Type>, CompilerFailure> {
        let Some(ty) = self
            .class_field_declared_type
            .get(&(class.clone(), field.to_string()))
        else {
            return Ok(None);
        };
        let Some(params) = self.class_type_parameters.get(class) else {
            return Ok(Some(ty.clone()));
        };
        super::substitute_type_params(ty, params, class_args).map(Some)
    }

    pub fn class_field_narrowing_checks<'a>(
        &'a self,
        field: &'a str,
    ) -> impl Iterator<Item = (&'a MangledName, &'a crate::FieldNarrowingCheck)> + 'a {
        self.class_field_narrowing_check
            .iter()
            .filter(move |((_, name), _)| name == field)
            .map(|((class, _), check)| (class, check))
    }

    pub fn class_field_setup(&self, class: &MangledName) -> Option<&[FieldSetup]> {
        self.class_field_setup.get(class).map(Vec::as_slice)
    }

    pub fn vtable_global_idx(&self, ty: &Type) -> Option<u32> {
        self.vtable_global_idx.get(ty).copied()
    }

    pub fn record_optional_field_name_type(&mut self, index: u32) {
        self.optional_field_name_type = Some(index);
    }

    pub fn optional_field_name_type(&self) -> Result<u32, CompilerFailure> {
        self.optional_field_name_type
            .ok_or_else(|| internal_failure("optional field-name type was not declared"))
    }

    pub fn field_names_global_idx(
        &self,
        field_names: &[super::field_names::FieldName],
    ) -> Option<u32> {
        self.field_names_global_idx.get(field_names).copied()
    }

    pub fn field_name_string_global_idx(&self, name: &str) -> Option<u32> {
        self.field_name_string_global_idx.get(name).copied()
    }

    /// Box cells are keyed on [`slot_value_type`](Self::slot_value_type) so the
    /// key a binding registers during collection still resolves once class
    /// struct types are recorded. A cell for an erased type therefore holds
    /// `(ref null $Object)`; reads out of it need `emit_unerase`.
    pub fn box_type_idx(
        &self,
        ty: &Type,
    ) -> Result<Option<u32>, crate::compiler_error::CompilerFailure> {
        Ok(self.box_type_idx.get(&self.slot_value_type(ty)?).copied())
    }

    /// A box struct is the `(ref $box_T)` wrapper a captured-and-mutated binding
    /// is stored behind. Returns the payload type of `idx`, or `None` if `idx`
    /// is not one — so codegen can recognise a slot that holds a box rather than
    /// the value, and know what a `struct.get` off it leaves on the stack.
    ///
    /// The reverse scan is unambiguous because `box_types::collect` dedups by
    /// payload before recording, so one index is registered per payload type.
    pub fn box_payload_type(&self, idx: u32) -> Option<ValType> {
        self.box_type_idx
            .iter()
            .find(|&(_, &v)| v == idx)
            .map(|(payload, _)| *payload)
    }

    pub fn closure_func_type_idx(&self, sig: ClosureSig) -> Option<u32> {
        self.closure_func_type_idx.get(&sig).copied()
    }

    pub fn record_closure_coercion_vtable_types(&mut self, adapter: u32, rest_adapter: u32) {
        self.closure_coercion_vtable_type = Some(adapter);
        self.rest_coercion_vtable_type = Some(rest_adapter);
    }

    pub fn closure_coercion_vtable_type(
        &self,
    ) -> Result<u32, crate::compiler_error::CompilerFailure> {
        self.closure_coercion_vtable_type.ok_or_else(|| {
            crate::codegen::internal_failure("closure coercion vtable is not registered")
        })
    }

    /// The vtable of an adapter that takes a packed rest array, a subtype of
    /// [`Self::closure_coercion_vtable_type`].
    pub fn rest_coercion_vtable_type(&self) -> Result<u32, crate::compiler_error::CompilerFailure> {
        self.rest_coercion_vtable_type.ok_or_else(|| {
            crate::codegen::internal_failure("rest coercion vtable is not registered")
        })
    }

    pub fn closure_signatures(&self) -> impl Iterator<Item = ClosureSig> + '_ {
        self.closure_struct_type_idx.keys().copied()
    }

    pub fn record_closure_coercion(&mut self, target: AdapterTarget, index: u32) {
        self.closure_coercions.insert(target, index);
    }

    pub fn closure_coercion(&self, target: AdapterTarget) -> Option<u32> {
        self.closure_coercions.get(&target).copied()
    }

    pub fn closure_struct_type_idx(&self, sig: ClosureSig) -> Option<u32> {
        self.closure_struct_type_idx.get(&sig).copied()
    }

    pub fn env_type_idx(&self, expr_id: ExprId) -> Option<u32> {
        self.env_type_idx.get(&expr_id).copied()
    }

    pub fn closure_func_idx(&self, expr_id: ExprId) -> Option<u32> {
        self.closure_func_idx.get(&expr_id).copied()
    }

    pub fn closure_vtable_global_idx(&self) -> Option<u32> {
        self.closure_vtable_global_idx
    }

    pub fn adapter(&self, mangled: &MangledName) -> Option<FunctionAdapter> {
        self.adapters.get(mangled).copied()
    }

    pub fn adapter_closure_global_idx(&self, mangled: &MangledName) -> Option<u32> {
        self.adapter_closure_global_idx.get(mangled).copied()
    }

    pub fn is_shared_closure_global(&self, mangled: &MangledName) -> bool {
        self.shared_closure_globals.contains(mangled)
    }

    /// Whether a `value`-typed ref already satisfies a `slot` by WasmGC
    /// subtyping, so a coercion needs no instruction.
    ///
    /// Answers `false` whenever the relation isn't known — an unrecorded
    /// supertype edge, an abstract heap type — leaving the caller to emit a
    /// `ref.cast`, which is valid for any two types sharing a hierarchy. Wrong
    /// in that direction costs an always-succeeding cast; wrong in the other
    /// direction is a module the validator rejects.
    pub fn ref_fits_slot(&self, value: RefType, slot: RefType) -> bool {
        if value.nullable && !slot.nullable {
            return false;
        }
        let (HeapType::Concrete(value_idx), HeapType::Concrete(slot_idx)) =
            (value.heap_type, slot.heap_type)
        else {
            return value.heap_type == slot.heap_type;
        };
        let mut current = value_idx;
        while current != slot_idx {
            // Wasm requires a supertype to be declared before its subtypes, so
            // the walk strictly descends and terminates whatever the map holds.
            match self.struct_supertype.get(&current) {
                Some(&parent) if parent < current => current = parent,
                _ => return false,
            }
        }
        true
    }

    pub fn record_type(&mut self, mangled: MangledName, idx: u32) {
        self.types.insert(mangled, idx);
    }

    /// Also seeds the intrinsic hierarchy: those edges are fixed by the indices,
    /// so they can neither be known before this call nor go stale after it.
    pub fn set_intrinsic_type_indices(&mut self, indices: IntrinsicTypeIndices) {
        self.intrinsic_type_indices = Some(indices);
        for (child, parent) in intrinsic_supertypes(indices) {
            self.record_struct_supertype(child, parent);
        }
    }

    pub fn record_struct_supertype(&mut self, child: u32, parent: u32) {
        self.struct_supertype.insert(child, parent);
    }

    pub fn record_class_struct_type(&mut self, mangled: MangledName, idx: u32) {
        self.class_struct_type_idx.insert(mangled, idx);
    }

    pub fn record_class_vtable_type(&mut self, mangled: MangledName, idx: u32) {
        self.class_vtable_type_idx.insert(mangled, idx);
    }

    pub fn record_class_vtable_global(&mut self, mangled: MangledName, idx: u32) {
        self.class_vtable_global_idx.insert(mangled, idx);
    }

    pub fn record_class_getter_global(&mut self, mangled: MangledName, idx: u32) {
        self.class_getter_global_idx.insert(mangled, idx);
    }

    pub fn record_class_setter_global(&mut self, mangled: MangledName, idx: u32) {
        self.class_setter_global_idx.insert(mangled, idx);
    }

    pub fn record_class_method_func(&mut self, class: MangledName, method: String, idx: u32) {
        self.class_method_func_idx.insert((class, method), idx);
    }

    pub fn record_class_ctor_init_func(&mut self, class: MangledName, idx: u32) {
        self.class_ctor_init_func_idx.insert(class, idx);
    }

    pub fn record_class_method_adapter_func(
        &mut self,
        class: MangledName,
        method: String,
        idx: u32,
    ) {
        self.class_method_adapter_func_idx
            .insert((class, method), idx);
    }

    pub(crate) fn record_class_vtable_thunk_func(&mut self, key: VtableThunkKey, idx: u32) {
        self.class_vtable_thunk_func_idx.insert(key, idx);
    }

    pub fn record_class_method_slot(&mut self, class: MangledName, method: String, slot: u32) {
        self.class_method_slot.insert((class, method), slot);
    }

    pub(crate) fn record_host_parameter_defaults(
        &mut self,
        func_idx: u32,
        defaults: Vec<Option<crate::DefaultValue>>,
    ) {
        self.host_parameter_defaults.insert(func_idx, defaults);
    }

    /// The declared defaults for a call to host function `func_idx`, aligned
    /// to its `arg_count` arguments: entry `i` belongs to argument `i`.
    ///
    /// The arguments fill the trailing parameters, so any leading parameter
    /// without an argument (a method's receiver, already on the stack) is
    /// skipped. A function without recorded defaults has none.
    pub(crate) fn host_call_defaults(
        &self,
        func_idx: u32,
        arg_count: usize,
    ) -> &[Option<crate::DefaultValue>] {
        let defaults = self
            .host_parameter_defaults
            .get(&func_idx)
            .map_or(&[][..], Vec::as_slice);
        let receivers = defaults.len().saturating_sub(arg_count);
        defaults.get(receivers..).unwrap_or_default()
    }

    pub fn record_class_payload_method(&mut self, class: MangledName, method: String) {
        self.class_payload_methods.insert((class, method));
    }

    pub fn record_class_method_sig(&mut self, class: MangledName, method: String, sig: u32) {
        self.class_method_sig.insert((class, method), sig);
    }

    pub fn record_class_method_abi(
        &mut self,
        class: MangledName,
        method: String,
        abi: MethodSlotAbi,
    ) {
        self.class_method_abi.insert((class, method), abi);
    }

    pub fn record_class_ctor_abi(&mut self, class: MangledName, params: Vec<ValType>) {
        self.class_ctor_abi.insert(class, params);
    }

    pub fn record_class_field_narrowing_check(
        &mut self,
        class: MangledName,
        field: String,
        check: crate::FieldNarrowingCheck,
    ) {
        self.class_field_narrowing_check
            .insert((class, field), check);
    }

    pub fn record_class_field_declared_type(
        &mut self,
        class: MangledName,
        field: String,
        ty: Type,
    ) {
        self.class_field_declared_type.insert((class, field), ty);
    }

    pub fn record_class_field_slot(&mut self, class: MangledName, field: String, slot: u32) {
        self.class_field_slot.insert((class, field), slot);
    }

    pub fn record_class_abstract_guard_slots(
        &mut self,
        class: MangledName,
        mut fields: Vec<String>,
    ) {
        if !fields.is_empty() {
            fields.sort();
            fields.dedup();
            self.class_abstract_guard_slots.insert(class, fields);
        }
    }

    pub fn record_class_field_setup(&mut self, class: MangledName, setup: Vec<FieldSetup>) {
        self.class_field_setup.insert(class, setup);
    }

    pub fn record_vtable_global(&mut self, ty: Type, idx: u32) {
        self.vtable_global_idx.insert(ty, idx);
    }

    pub fn record_field_names_global(
        &mut self,
        field_names: Vec<super::field_names::FieldName>,
        idx: u32,
    ) {
        self.field_names_global_idx.insert(field_names, idx);
    }

    pub fn record_field_name_string_global(&mut self, name: String, idx: u32) {
        self.field_name_string_global_idx.insert(name, idx);
    }

    pub fn record_box_type(&mut self, value_type: ValType, idx: u32) {
        self.box_type_idx.insert(value_type, idx);
    }

    pub fn record_closure_func_type(&mut self, sig: ClosureSig, idx: u32) {
        self.closure_func_type_idx.insert(sig, idx);
    }

    pub fn record_closure_struct_type(&mut self, sig: ClosureSig, idx: u32) {
        self.closure_struct_type_idx.insert(sig, idx);
    }

    pub fn record_env_type(&mut self, expr_id: ExprId, idx: u32) {
        self.env_type_idx.insert(expr_id, idx);
    }

    pub fn record_closure_func_idx(&mut self, expr_id: ExprId, idx: u32) {
        self.closure_func_idx.insert(expr_id, idx);
    }

    pub fn set_closure_vtable_global(&mut self, idx: u32) {
        self.closure_vtable_global_idx = Some(idx);
    }

    // Kept as Option so call sites pattern-match consistently with other optional resources.
    pub fn error_tag_idx(&self) -> Option<u32> {
        self.error_tag_idx
    }

    pub fn set_error_tag_idx(&mut self, idx: u32) {
        self.error_tag_idx = Some(idx);
    }

    pub fn stack_guard(&self) -> Option<crate::codegen::stack_guard::StackGuardImports> {
        self.stack_guard
    }

    pub fn set_stack_guard(&mut self, stack_remaining_global: u32, throw_overflow_func: u32) {
        self.stack_guard = Some(crate::codegen::stack_guard::StackGuardImports {
            stack_remaining_global,
            throw_overflow_func,
        });
    }

    pub fn record_adapter(&mut self, mangled: MangledName, adapter: FunctionAdapter) {
        self.adapters.insert(mangled, adapter);
    }

    pub fn record_adapter_closure_global_idx(&mut self, mangled: MangledName, idx: u32) {
        self.adapter_closure_global_idx.insert(mangled, idx);
    }

    pub fn record_shared_closure_global_idx(&mut self, mangled: MangledName, idx: u32) {
        self.shared_closure_globals.insert(mangled.clone());
        self.adapter_closure_global_idx.insert(mangled, idx);
    }

    pub fn record_class_guard_layout(
        &mut self,
        class: MangledName,
        parent: Option<&MangledName>,
        named_len: u32,
        guarded: bool,
    ) -> Result<(), CompilerFailure> {
        let depth = match parent {
            Some(parent) => self
                .recorded_class_guard_layout(parent)?
                .inheritance_depth
                .checked_add(1)
                .ok_or_else(|| internal_failure("class inheritance depth overflowed"))?,
            None => 0,
        };
        self.class_guard_layout.insert(
            class,
            ClassGuardLayout {
                inheritance_depth: depth,
                named_payload_len: named_len,
                has_instance_guards: guarded,
            },
        );
        Ok(())
    }

    /// Defaults an unrecorded class to no guards. Only the field-guard emitters
    /// still rely on this until SUB-633 item 17; everything else uses
    /// [`Self::recorded_class_guard_layout`].
    pub fn class_guard_layout(&self, class: &MangledName) -> ClassGuardLayout {
        self.class_guard_layout
            .get(class)
            .copied()
            .unwrap_or_default()
    }

    /// Guard layout of a class this module lays out or reconstructs, which is
    /// recorded before any use.
    pub fn recorded_class_guard_layout(
        &self,
        class: &MangledName,
    ) -> Result<ClassGuardLayout, CompilerFailure> {
        self.class_guard_layout.get(class).copied().ok_or_else(|| {
            internal_failure(format!(
                "class `{}` has no recorded guard layout",
                class.as_str()
            ))
        })
    }

    pub fn record_instance_field_guard(
        &mut self,
        class: Type,
        declaration: MangledName,
        field: String,
        function: u32,
    ) {
        self.instance_field_guards
            .insert((class, declaration, field), function);
    }

    pub fn instance_field_guards<'a>(
        &'a self,
        class: &'a Type,
    ) -> impl Iterator<Item = (&'a MangledName, &'a str, u32)> + 'a {
        self.instance_field_guards
            .iter()
            .filter(move |((ty, _, _), _)| ty == class)
            .map(|((_, declaration, field), function)| (declaration, field.as_str(), *function))
    }

    pub fn record_runtime_validator(&mut self, key: Type, idx: u32) {
        if let Type::AliasRef { mangled, args, .. } | Type::InterfaceRef { mangled, args, .. } =
            &key
            && let Some(names) = generic_parameter_names(args)
        {
            self.generic_runtime_validators
                .insert(mangled.clone(), (names, idx));
        }
        self.runtime_validator_idx.insert(key, idx);
    }

    /// Function index of a recursive runtime validator keyed by an alias or
    /// interface back-edge.
    pub fn runtime_validator_idx(&self, key: &Type) -> Option<u32> {
        self.runtime_validator_idx
            .get(key)
            .copied()
            .or_else(|| self.generic_runtime_validator(key).map(|(_, idx)| idx))
    }

    pub fn generic_runtime_validator(&self, key: &Type) -> Option<(&[String], u32)> {
        let (Type::AliasRef {
            mangled: identity, ..
        }
        | Type::InterfaceRef {
            mangled: identity, ..
        }) = key.lowered()
        else {
            return None;
        };
        let (names, index) = self.generic_runtime_validators.get(identity)?;
        if self
            .runtime_validator_idx
            .get(key)
            .is_some_and(|exact| exact != index)
        {
            return None;
        }
        Some((names.as_slice(), *index))
    }

    pub fn record_func(&mut self, mangled: MangledName, idx: u32) {
        self.funcs.insert(mangled, idx);
    }

    pub fn record_global(&mut self, mangled: MangledName, idx: u32) {
        self.globals.insert(mangled, idx);
    }

    /// A guarded module global's initialization flag; see `init_guard`.
    pub fn record_init_guard(
        &mut self,
        global: MangledName,
        flag: crate::codegen::init_guard::InitFlag,
    ) {
        self.init_guards.insert(global, flag);
    }

    pub fn record_class_declaration_flag(&mut self, index: usize, flag_idx: u32) {
        self.class_declaration_flags
            .entry(index)
            .or_default()
            .push(flag_idx);
    }

    /// Language globals retain their declared type for checked narrowed reads.
    /// Runtime metadata globals only need an index.
    pub fn record_typed_global(&mut self, mangled: MangledName, idx: u32, ty: Type) {
        self.global_types.insert(mangled.clone(), ty);
        self.record_global(mangled, idx);
    }

    pub fn record_inherited_static(
        &mut self,
        mangled: MangledName,
        own_flag_global: u32,
        parent_static: MangledName,
    ) {
        self.inherited_static_parent
            .insert(mangled, (own_flag_global, parent_static));
    }

    /// Writes both the wasm function index and the static-call registry entry;
    /// splitting them invited callers to drop one half by accident.
    pub fn record_imported_fn(
        &mut self,
        mangled: MangledName,
        idx: u32,
        params: Vec<Type>,
        ret: Type,
        is_host: bool,
    ) {
        self.funcs.insert(mangled.clone(), idx);
        self.top_level_fns.insert(
            mangled,
            TopLevelFn {
                wasm_idx: idx,
                params,
                ret,
                is_host,
            },
        );
    }

    pub fn record_local_fn(
        &mut self,
        mangled: MangledName,
        idx: u32,
        params: Vec<Type>,
        ret: Type,
    ) -> Result<(), CompilerFailure> {
        // Guard against an accidental mangle/source-name swap.
        if !mangled.as_str().contains(crate::mangle::SEP) {
            return Err(internal_failure(format!(
                "local function `{}` has no mangled package prefix",
                mangled.as_str()
            )));
        }
        self.funcs.insert(mangled.clone(), idx);
        self.top_level_fns.insert(
            mangled,
            TopLevelFn {
                wasm_idx: idx,
                params,
                ret,
                is_host: false,
            },
        );
        Ok(())
    }

    pub fn top_level_fn(&self, mangled: &MangledName) -> Option<&TopLevelFn> {
        self.top_level_fns.get(mangled)
    }

    pub fn record_iface_dispatch(&mut self, iface: MangledName, dispatch: Dispatch) {
        self.iface_dispatch.insert(iface, dispatch);
    }

    pub fn record_static_value_tag(&mut self, iface: MangledName, tag: String) {
        self.static_value_tags.insert(iface, tag);
    }

    pub fn static_value_tag(&self, iface: &MangledName) -> Option<&str> {
        self.static_value_tags.get(iface).map(String::as_str)
    }

    pub fn record_static_binding_tag(&mut self, binding: MangledName, tag: String) {
        self.static_binding_tags.insert(binding, tag);
    }

    pub fn static_binding_tag(&self, binding: &MangledName) -> Option<&str> {
        self.static_binding_tags.get(binding).map(String::as_str)
    }

    pub fn iface_dispatch(&self, iface: &MangledName) -> Option<Dispatch> {
        self.iface_dispatch.get(iface).copied()
    }

    pub fn record_iface_method_abi(&mut self, method_key: MangledName, abi: MethodSlotAbi) {
        self.iface_method_abi.insert(method_key, abi);
    }

    pub fn iface_method_abi(&self, method_key: &MangledName) -> Option<&MethodSlotAbi> {
        self.iface_method_abi.get(method_key)
    }

    pub fn record_authored_fn_param_types(&mut self, mangled: MangledName, params: Vec<Type>) {
        self.authored_fn_param_types.insert(mangled, params);
    }

    pub fn authored_fn_param_types(&self, mangled: &MangledName) -> Option<&[Type]> {
        self.authored_fn_param_types.get(mangled).map(Vec::as_slice)
    }

    pub fn record_authored_closure_param_types(&mut self, id: crate::ExprId, params: Vec<Type>) {
        self.authored_closure_param_types.insert(id, params);
    }

    pub fn authored_closure_param_types(&self, id: crate::ExprId) -> Option<&[Type]> {
        self.authored_closure_param_types
            .get(&id)
            .map(Vec::as_slice)
    }

    pub fn record_intrinsic_member(&mut self, mangled: MangledName) {
        self.intrinsic_members.insert(mangled);
    }

    pub fn is_intrinsic_member(&self, mangled: &MangledName) -> bool {
        self.intrinsic_members.contains(mangled)
    }

    pub fn value_type(&self, ty: &Type) -> Result<ValType, crate::compiler_error::CompilerFailure> {
        let ty = ty.lowered();
        Ok(match ty {
            Type::Number | Type::NumberLiteral(_) => ValType::F64,
            Type::Boolean | Type::BooleanLiteral(_) => ValType::I32,
            Type::String | Type::StringLiteral(_) | Type::TemplateLiteral { .. } => {
                let idx = self.string_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::String requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::BigInt | Type::BigIntLiteral(_) => {
                let idx = self.bigint_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::BigInt requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Object { .. } => {
                // Structural views preserve built-in carriers as well as object shapes.
                let idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Array(_) => {
                let idx = self.array_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::Array requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Tuple(_) => {
                // Tuples lower to `$Array` — they are arrays at runtime; positional
                // element types are tracked by the typechecker only.
                let idx = self.array_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::Tuple requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Uint8Array => {
                let idx = self.uint8_array_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::Uint8Array requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::TypeVar(_)
            | Type::GenericParam { .. }
            | Type::KeyOf(_)
            | Type::IndexedAccess { .. }
            | Type::Mapped { .. }
            | Type::Conditional { .. }
            | Type::Intersection(_)
            | Type::Unknown
            | Type::NonPrimitive
            | Type::Void => {
                // Erased-generic and dynamic slots lower to nullable `(ref null $Object)`;
                // nullable so `null` literals can flow in via WasmGC subtyping.
                let object_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(object_idx),
                })
            }
            Type::Function { .. } => {
                let sig = crate::codegen::closures::classify(ty)?;
                let idx = self.closure_struct_type_idx(sig).ok_or_else(|| {
                    crate::codegen::internal_failure(format!(
                        "closure signature {sig:?} is not registered"
                    ))
                })?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Null => {
                let object_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(object_idx),
                })
            }
            Type::Undefined => {
                let intrinsic = self.intrinsic_type_indices().ok_or_else(|| {
                    crate::codegen::internal_failure("undefined intrinsic is not declared")
                })?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(intrinsic.undefined),
                })
            }
            Type::Error => {
                // `Error` only follows a reported typecheck failure.
                return Err(crate::codegen::internal_failure(
                    "error cannot occupy a value slot",
                ));
            }
            Type::Never => {
                // The surrounding expression always diverges, but a `: never` function's
                // result slot still needs a concrete Wasm type for the validator. Share
                // the `Unknown` lowering — the call always throws before any value reaches
                // the slot.
                let object_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(object_idx),
                })
            }
            Type::Union(members) => {
                let lowered: Vec<ValType> = members
                    .iter()
                    .map(|m| self.value_type(m))
                    .collect::<Result<_, _>>()?;
                let first_lowering = *lowered.first().ok_or_else(|| {
                    crate::codegen::internal_failure("Type::Union holds ≥2 members")
                })?;
                // Function members may accept a closure through an adapter (fewer
                // parameters, defaults, or a different return convention). Keep
                // the original closure in the universal slot until a call selects
                // its signature, even when every member has the same Wasm layout.
                let has_function = members
                    .iter()
                    .any(|member| matches!(member.lowered(), Type::Function { .. }));
                if !has_function && lowered.iter().all(|&lowering| lowering == first_lowering) {
                    return Ok(first_lowering);
                }
                // Structural members may carry built-ins, so unions share the universal slot.
                let heap_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                // Nullable iff some member *lowers* nullable, not iff one is
                // spelled `null`: a `TypeVar`, `GenericParam`, `unknown`, or an
                // unrecorded `ClassRef` can hold null after instantiation
                // without naming it, and a non-null slot would trap the write.
                let nullable = lowered.iter().copied().any(is_nullable_ref)
                    || members
                        .iter()
                        .any(|member| matches!(member.lowered(), Type::Undefined));
                ValType::Ref(RefType {
                    nullable,
                    heap_type: HeapType::Concrete(heap_idx),
                })
            }
            // ClassRef lowers to the universal `(ref null $Object)` in this
            // typecheck-only slice; the concrete `(ref $Foo)` lands with class
            // codegen (SUB-480).
            // A locally-known class lowers to its concrete `(ref $Foo)` (non-null);
            // `struct.new`/`struct.get`/`struct.set` need the concrete type. A class
            // not in this module's rec group (cross-package, SUB-488) falls back to
            // the universal `(ref null $Object)`.
            Type::ClassRef { mangled, .. } => match self.class_struct_type_idx(mangled) {
                Some(idx) => ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                }),
                None => ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(
                        self.intrinsic_type_indices()
                            .ok_or_else(|| {
                                crate::codegen::internal_failure(
                                    "intrinsics declared by codegen entry",
                                )
                            })?
                            .object,
                    ),
                }),
            },
            Type::InterfaceRef { .. } => {
                let object_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(object_idx),
                })
            }
            Type::AliasRef { .. } => {
                // A recursion back-edge's runtime value is a heap object
                // (object-shaped alias) or a boxed/erased union member —
                // both lower to the universal `(ref null $Object)`, the
                // same as `InterfaceRef`. The structural type is tracked
                // only at the typechecker layer.
                let object_idx = self
                    .intrinsic_type_indices()
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("intrinsics declared by codegen entry")
                    })?
                    .object;
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(object_idx),
                })
            }
            Type::NumberEnum { .. } => {
                let idx = self.boxed_number_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure(
                        "Type::NumberEnum requires the intrinsic types to be declared",
                    )
                })?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::StringEnum { .. } => {
                let idx = self.string_type_idx().ok_or_else(|| {
                    crate::codegen::internal_failure(
                        "Type::StringEnum requires the intrinsic types to be declared",
                    )
                })?;
                ValType::Ref(RefType {
                    nullable: false,
                    heap_type: HeapType::Concrete(idx),
                })
            }
            Type::Alias { .. } | Type::Refined { .. } | Type::Readonly(_) => {
                return Err(crate::codegen::internal_failure(
                    "unpeeled alias in value type lowering",
                ));
            }
        })
    }

    pub fn wasm_result(
        &self,
        ty: &Type,
    ) -> Result<Vec<ValType>, crate::compiler_error::CompilerFailure> {
        Ok(vec![self.value_type(ty)?])
    }

    /// Wasm value type of a class-method **vtable-slot** parameter or result,
    /// of a **constructor** parameter, or of a **box cell**'s payload.
    ///
    /// These slots erase every class type and type variable to the boxed
    /// object slot. [`value_type`](Self::value_type) cannot serve here because
    /// its `ClassRef` lowering is phase-dependent: it yields the concrete
    /// struct once that struct type is recorded, and imported classes are
    /// reconstructed *before* local slot signatures are built while local
    /// classes are reserved *after* — so one declaration would lower two ways.
    /// Erasing unconditionally keeps a slot's ABI stable across phases and
    /// identical between a producer and a cross-package consumer, and keeps it
    /// in step with the types recorded for each slot ([`MethodSlotAbi`] for a
    /// method, `class_ctor_abi` for a constructor).
    pub fn slot_value_type(
        &self,
        ty: &Type,
    ) -> Result<ValType, crate::compiler_error::CompilerFailure> {
        if is_erased(ty) {
            let object = self
                .intrinsic_type_indices()
                .ok_or_else(|| {
                    crate::codegen::internal_failure(
                        "intrinsics declared before class slot signatures",
                    )
                })?
                .object;
            return Ok(ValType::Ref(RefType {
                nullable: true,
                heap_type: HeapType::Concrete(object),
            }));
        }
        self.value_type(ty)
    }

    pub fn slot_wasm_result(
        &self,
        ty: &Type,
    ) -> Result<Vec<ValType>, crate::compiler_error::CompilerFailure> {
        Ok(vec![self.slot_value_type(ty)?])
    }

    pub fn host_value_type(
        &self,
        ty: &Type,
    ) -> Result<ValType, crate::compiler_error::CompilerFailure> {
        if matches!(
            ty,
            Type::String | Type::StringLiteral(_) | Type::TemplateLiteral { .. }
        ) {
            let idx = self.raw_string_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::String requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
            return Ok(ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::Concrete(idx),
            }));
        }
        if matches!(ty, Type::Uint8Array) {
            let idx = self.raw_uint8_array_type_idx().ok_or_else(|| crate::codegen::internal_failure("Type::Uint8Array requires the intrinsic types to be declared (declare_intrinsic_types)"))?;
            return Ok(ValType::Ref(RefType {
                nullable: false,
                heap_type: HeapType::Concrete(idx),
            }));
        }
        self.value_type(ty)
    }
}

/// Names of a validator key's type arguments when every one is a distinct
/// generic parameter, so one validator serves each instantiation.
fn generic_parameter_names(args: &[Type]) -> Option<Vec<String>> {
    if args.is_empty() {
        return None;
    }
    let mut seen = BTreeSet::new();
    args.iter()
        .map(|arg| match arg {
            Type::TypeVar(name) if seen.insert(name.as_str()) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn func_idx_round_trip_across_name_shapes() {
        let mut map = SymbolTable::default();
        map.record_local_fn(
            crate::mangle::package_symbol("main", "main"),
            10,
            Vec::new(),
            Type::Void,
        )
        .unwrap();
        let unmangled: MangledName = serde_json::from_str("\"main\"").unwrap();
        assert!(
            map.record_local_fn(unmangled.clone(), 13, Vec::new(), Type::Void)
                .is_err()
        );
        assert_eq!(map.func_idx(&unmangled), None);
        map.record_imported_fn(
            crate::mangle::prelude("string_concat"),
            11,
            vec![Type::String, Type::String],
            Type::String,
            false,
        );
        map.record_func(
            crate::mangle::extend(&crate::mangle::prelude("Number"), "toString"),
            12,
        );

        assert_eq!(
            map.func_idx(&crate::mangle::package_symbol("main", "main")),
            Some(10)
        );
        assert_eq!(map.prelude_func_idx("string_concat"), Some(11));
        assert_eq!(
            map.func_idx(&crate::mangle::extend(
                &crate::mangle::prelude("Number"),
                "toString",
            )),
            Some(12),
        );

        assert_eq!(
            map.func_idx(&crate::mangle::package_symbol("main", "string_concat")),
            None,
        );
        assert_eq!(map.prelude_func_idx("toString"), None);
    }
}
