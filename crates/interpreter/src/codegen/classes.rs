//! WasmGC type emission and body lowering for user `class` declarations.
//!
//! Each class becomes one rec group holding a struct type
//! `$Foo (sub $ObjectShape …)` and a vtable type `$Foo_vtable (sub $VTable …)`,
//! with subclasses subtyping their parent's pair. Alongside those: the
//! per-class singleton globals (vtable instance, field-names array), the
//! allocating constructor and its self-first init counterpart, real method
//! bodies, one closure-ABI adapter per vtable *slot* for
//! interface-typed dispatch (inherited slots included — a subclass reuses its
//! ancestor's adapter where one exists locally),
//! and the four universal vtable bodies (`toString`/`toJson`/`equals`/`hash`).
//!
//! Data fields live in the shared object-fields payload rather than as named
//! struct fields, so a class's struct only ever references its own vtable and
//! the intrinsics — which is what lets a cross-package consumer rebuild just
//! the classes it uses (see [`super::imported_classes`]).

use std::collections::{BTreeMap, BTreeSet};

use wasm_encoder::{
    BlockType, CodeSection, CompositeInnerType, CompositeType, ConstExpr, FieldType, Function,
    FunctionSection, GlobalSection, GlobalType, HeapType, Instruction, RefType, StorageType,
    StructType, SubType, TypeSection, ValType,
};

use crate::codegen::CodegenCtx;
use crate::codegen::closures::ClosureSig;
use crate::codegen::field_names::Privacy;
use crate::codegen::function_emitter::FunctionEmitter;
use crate::codegen::imported_classes::ImportedClassLayout;
use crate::codegen::intrinsics::IntrinsicTypeIndices;
use crate::codegen::symbol_table::{FieldSetup, MethodSlotAbi, SymbolTable, VtableThunkKey};
use crate::codegen::{GuardedBodies, internal_failure, next_index, parameter_local, wasm_u32};
use crate::compiler_error::CompilerFailure;
use crate::{MangledName, TypedAst, TypedClassDecl, TypedTypeDecl};

/// The four universal vtable slots (toString/toJson/equals/hash) every vtable
/// carries, each backed by a shared stub function.
pub(crate) const UNIVERSAL_STUB_COUNT: usize = 4;
/// `$ClassVTable` field index of the nominal-identity parent link.
pub(crate) const VTABLE_PARENT_SLOT: u32 = UNIVERSAL_STUB_COUNT as u32;
/// Whether JSON uses the runtime's default property serializer.
pub(crate) const VTABLE_DEFAULT_JSON_SLOT: u32 = VTABLE_PARENT_SLOT + 1;
/// Universal funcrefs, parent link and default-serializer marker precede methods.
pub(crate) const VTABLE_METHOD_SLOT_BASE: u32 = VTABLE_DEFAULT_JSON_SLOT + 1;

/// Active method or accessor half on a class. `name` is the method name;
/// `owner` is the most-derived class that supplies the body (the class itself
/// for an override, else the nearest ancestor). One entry exists per distinct
/// `(name, accessor)` in the inheritance chain.
struct MethodSlot {
    name: String,
    owner: MangledName,
    /// Declared parameter/return types of the body backing this slot (the
    /// *owner's*). Needed to pick the closure signature for the slot's payload
    /// adapter; its body uses the recorded ABI for physical representations.
    param_tys: Vec<crate::Type>,
    argument_metadata: Option<String>,
    ret_ty: crate::Type,
    /// Whether the slot was first declared by a generic method (or overridden
    /// by one), so it takes a trailing `$types` and its payload closure binds
    /// type arguments per call (`generic_binding`).
    generic: bool,
    /// Synthetic accessor half (`get <p>` / `set <p>`), as distinct from a user
    /// method whose string-literal key happens to start with `"get "` / `"set "`.
    accessor: Option<crate::AccessorKind>,
    /// True when nothing backs the slot on the prototype: this class (or an
    /// ancestor) redeclared only the *other* half of this accessor property,
    /// replacing the descriptor, or declared the member abstract with nothing
    /// inherited. See [`OwnMethodBody`].
    absent: bool,
}

/// Physical entry in a class's `$Foo_vtable` struct (after the universal
/// header). A method allocates one slot where it originates; an override with
/// the same [`MethodSlotAbi::same_convention`] reuses that slot, while an
/// override that changes arity, rest packing, or `$types` appends a new slot
/// for calls typed at the subclass and leaves inherited slots backed by
/// adapting thunks. An abstract redeclaration does the same with no body of
/// its own, so its new slot holds a thunk to the inherited body.
#[derive(Clone, Debug)]
pub struct VtableSlot {
    pub name: String,
    pub accessor: Option<crate::AccessorKind>,
    pub sig_idx: u32,
    pub abi: MethodSlotAbi,
    /// True for the single slot of this class's own convention for
    /// `(name, accessor)`, which static calls on this class dispatch through:
    /// an own body's, an abstract redeclaration's, or the inherited one.
    /// Whether it holds the body or a thunk is [`holds_owner_body`]'s question.
    pub active: bool,
}

pub(crate) struct OwnSlotCandidate<'a> {
    pub name: std::borrow::Cow<'a, str>,
    pub accessor: Option<crate::AccessorKind>,
    pub arity: usize,
    pub has_rest: bool,
    pub ret_ty: &'a crate::Type,
    pub generic: bool,
}

struct ClassLayout {
    /// The payload names along the chain whose privacy flag isn't public:
    /// TypeScript `private` fields and accessors, and private names (`#x`,
    /// `#m`, `get #p`), which no lookup by name finds.
    privacy: BTreeMap<String, Privacy>,
    generics: Vec<String>,
    mangled: MangledName,
    name: String,
    /// The class name's span, the declaration a constructor frame points at.
    name_span: crate::Span,
    parent: Option<MangledName>,
    /// Full field list (inherited prefix then own), in object payload order.
    fields: Vec<FieldLayout>,
    /// Unimplemented abstract properties on this class (declared here or
    /// inherited without a concrete field, method, or accessor implementation).
    abstract_fields: BTreeSet<String>,
    /// Narrowing guards carried by unimplemented abstract properties, kept so
    /// reads through this abstract class enforce its narrowing check and so
    /// `has_instance_guards` agrees with cross-package reconstruction.
    abstract_narrowing_checks: BTreeMap<String, crate::FieldNarrowingCheck>,
    /// Declared read types for unimplemented abstract properties.
    abstract_declared_types: BTreeMap<String, crate::Type>,
    /// Active methods/accessors (inherited prefix then own/new), one per
    /// `(name, accessor)`.
    methods: Vec<MethodSlot>,
    /// Physical vtable entries in `$Foo_vtable` field order, populated in
    /// [`ClassPlan::reserve_and_emit_types`].
    vtable_slots: Vec<VtableSlot>,
    /// Methods declared on *this* class (own or override) — each gets a real body.
    own_methods: Vec<OwnMethod>,
    /// Abstract members over an inherited slot: no body, but calls typed at
    /// this class take their calling convention.
    abstract_redeclarations: Vec<AbstractRedeclaration>,
    /// Indices into `methods` whose payload adapter *this* class emits. A slot
    /// inherited from a local ancestor reuses that ancestor's adapter (topo
    /// order guarantees it exists); an imported owner has no adapter in this
    /// module, so one is emitted here.
    adapter_slots: Vec<usize>,
    /// Indices into `vtable_slots` whose adapting thunk *this* class emits.
    vtable_thunks: Vec<usize>,
    /// `this`-class's own constructor params + body. `None` body = no declared
    /// constructor (synthesize a default that just allocates + returns).
    ctor_params: Vec<crate::TypedParam>,
    ctor_body: Option<crate::StmtId>,
    /// Parameter-property copies then own-field initializers, in execution order.
    /// Emitted at the post-`super()` field-setup point — after the parent is
    /// initialized, before the rest of the constructor body.
    field_setup: Vec<FieldSetup>,
    /// Accessor property names (own). These are not data fields, so they need a
    /// per-name `$string` global for the runtime property scan even though they
    /// never appear in any shape's field-names array.
    accessor_names: Vec<String>,
    struct_type_idx: u32,
    vtable_type_idx: u32,
    ctor_func_idx: u32,
    ctor_sig_idx: u32,
    /// Constructor *init* fn: self-first body that initializes fields on an
    /// already-allocated instance (`super(...)` calls it; the entry constructor
    /// delegates to it after allocation).
    ctor_init_func_idx: u32,
    ctor_init_sig_idx: u32,
    getter_func_idx: u32,
    setter_func_idx: u32,
    /// Per-class `equals` body (vtable universal slot 2): nominal exact-class
    /// guard + structural compare of the data-field payload slots.
    equals_func_idx: u32,
    /// Per-class universal slot 0 body: a user `toString(): string` method
    /// thunk, else the Error formatter (for Error subclasses) or the host object
    /// `toString` hook (calling an own `toString` function property if present,
    /// else returning `"[object Object]"`).
    to_string_func_idx: u32,
    /// Per-class universal slot 1 body: a user `toJson(): string` method
    /// thunk, else data-field JSON in canonical sorted-key order.
    to_json_func_idx: u32,
    /// Per-class universal slot 3 body: FNV-1a over the data-field payload
    /// slots, consistent with the `equals` contract.
    hash_func_idx: u32,
    guarded_bodies: GuardedBodies,
}

impl ClassLayout {
    /// The active vtable slots that enter the instance payload, in slot
    /// order — every live method and accessor half in the inheritance chain
    /// (excluding absent slots, which nothing backs on the prototype). An
    /// interface-typed receiver resolves a member by scanning this payload,
    /// and `implements` conformance may be satisfied by an inherited member,
    /// so a subclass instance has to carry the whole active chain.
    fn payload_slots(&self) -> impl Iterator<Item = &MethodSlot> {
        self.methods.iter().filter(|s| !s.absent)
    }

    /// Instance payload names: the full data fields (inherited prefix then own,
    /// folded in by [`ClassPlan::collect`]) followed by the payload method
    /// names. Single source of truth for the payload built in
    /// [`ClassPlan::emit_ctor_body`] and the field-names global that indexes it.
    fn payload_field_names(&self) -> Vec<super::field_names::FieldName> {
        let mut names: Vec<_> = self
            .fields
            .iter()
            .map(|f| super::field_names::FieldName {
                name: f.name.clone(),
                // An `over_prototype` or `starts_absent` field starts absent
                // (`flag = 0`) so accesses during `super()` and earlier field
                // initializers still see the base/prototype state; field setup
                // marks it present at its initialization point.
                optional: f.optional || f.over_prototype || f.starts_absent,
                is_accessor: false,
                is_method: false,
                privacy: if f.internal {
                    Privacy::Internal
                } else {
                    self.privacy(&f.name)
                },
            })
            .collect();
        names.extend(self.payload_slots().map(|s| {
            let is_accessor = s.accessor.is_some();
            super::field_names::FieldName {
                name: s.name.clone(),
                optional: false,
                is_accessor,
                is_method: !is_accessor,
                privacy: self.privacy(&s.name),
            }
        }));
        names
    }

    fn privacy(&self, name: &str) -> Privacy {
        self.privacy.get(name).copied().unwrap_or(Privacy::Public)
    }
}

#[derive(Clone)]
struct FieldLayout {
    name: String,
    optional: bool,
    over_prototype: bool,
    /// `true` when this slot implements an inherited `abstract_property` (or is
    /// inherited from a subclass that did): allocated absent so base
    /// constructors do not see the property before the defining subclass runs
    /// its field setup.
    starts_absent: bool,
    /// A built-in ancestor's internal slot (`[[MapData]]`), inherited along
    /// the layout prefix.
    internal: bool,
    /// Inherited along the layout prefix, so a subclass that does not redeclare
    /// still reads at the narrowed type. See [`crate::FieldNarrowingCheck`].
    narrowing_check: Option<Box<crate::FieldNarrowingCheck>>,
    /// Declared read type of this field on this class (expressed in terms of
    /// this class's own type parameters), populated only when a
    /// [`FieldNarrowingCheck`] guards the slot.
    declared_ty: Option<crate::Type>,
}

/// What an own method's Wasm body runs. The `Absent*` bodies back slots with
/// nothing on the prototype: an accessor half a single-half redeclaration
/// cleared, or an abstract member nothing inherited implements. A read or
/// write by name never reaches them (the payload leaves absent slots out);
/// only a call through the vtable does.
#[derive(Clone, Copy)]
enum OwnMethodBody {
    User(crate::StmtId),
    /// `this.m()` of an abstract method nothing implements: a `TypeError`, as
    /// JavaScript's call of `undefined`; for `toString`, the class's universal
    /// conversion, as JavaScript's `Object.prototype.toString`.
    AbsentMethod,
    AbsentGetter,
    AbsentSetter,
}

/// A method declared on the class itself (own or override) — gets a real Wasm body.
#[derive(Clone)]
struct OwnMethod {
    name: String,
    accessor: Option<crate::AccessorKind>,
    name_span: crate::Span,
    /// The backtrace name: `C.m`, or `get C.x` / `set C.x` for an accessor.
    frame_name: String,
    params: Vec<crate::TypedParam>,
    body: OwnMethodBody,
    return_type: crate::Type,
    /// The method's own type parameters, bound from the slot's `$types`.
    generics: crate::GenericParameters,
}

/// The signature of an abstract member redeclaring an inherited one. It adds
/// no body, but a vtable slot of its calling convention, which a thunk adapts
/// to the inherited body.
struct AbstractRedeclaration {
    name: String,
    accessor: Option<crate::AccessorKind>,
    arity: usize,
    has_rest: bool,
    return_type: crate::Type,
    generic: bool,
}

/// The class-emission plan, computed once and threaded through the codegen phases.
pub struct ClassPlan {
    package_name: String,
    classes: Vec<ClassLayout>,
    /// Shared `unreachable` stubs for the universal vtable slots. No vtable
    /// references them anymore (every class emits its own four real bodies);
    /// they're kept only so function numbering stays stable.
    universal_stubs: [u32; UNIVERSAL_STUB_COUNT],
}

impl ClassPlan {
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Phase 0: gather class declarations from the typed AST, topologically
    /// ordered by `extends` (parents before children), and resolve each class's
    /// full field + method slot layout across the inheritance chain.
    pub fn collect(
        ta: &TypedAst,
        imported: &BTreeMap<MangledName, ImportedClassLayout>,
        symbols: &SymbolTable,
        validator_bodies: Option<&super::recursive_validators::ValidatorBodies>,
    ) -> Result<Self, crate::compiler_error::CompilerFailure> {
        let by_mangled: BTreeMap<&MangledName, &TypedClassDecl> = ta
            .types
            .iter()
            .filter_map(|d| match d {
                TypedTypeDecl::Class(c) => Some((&c.mangled_name, c)),
                _ => None,
            })
            .collect();

        let order = topo_order(&by_mangled)?;
        let mut privacy: BTreeMap<MangledName, BTreeMap<String, Privacy>> = imported
            .iter()
            .map(|(name, layout)| (name.clone(), layout.privacy.clone()))
            .collect();

        // Build layouts in topo order so a parent's resolved layout is available
        // when its child is processed.
        let mut layouts: BTreeMap<MangledName, ResolvedLayout> = BTreeMap::new();
        let mut ordered: Vec<MangledName> = Vec::new();

        for mangled in &order {
            let decl = class_decl(&by_mangled, mangled)?;
            let inherited_privacy = match decl.parent() {
                Some(parent) => privacy
                    .get(parent)
                    .cloned()
                    .ok_or_else(|| unavailable_parent(parent))?,
                None => BTreeMap::new(),
            };
            let class_privacy = with_own_privacy(decl, inherited_privacy);
            // Parent prefix: a local parent (resolved earlier this pass) or an
            // imported parent (its full layout reconstructed in `imported_classes`).
            let ParentPrefix {
                fields: mut parent_fields,
                methods: parent_methods,
                abstract_fields: parent_abstract_fields,
                abstract_narrowing_checks: parent_abstract_narrowing_checks,
                abstract_declared_types: mut parent_abstract_declared_types,
            } = match decl.parent() {
                Some(parent) => parent_prefix(parent, &layouts, imported)?,
                None => ParentPrefix::default(),
            };
            if let Some(extends) = &decl.extends
                && !extends.args.is_empty()
            {
                let parent_params: &[String] = by_mangled
                    .get(&extends.parent)
                    .map(|p| p.generics.names.as_slice())
                    .or_else(|| imported.get(&extends.parent).map(|l| l.generics.as_slice()))
                    .unwrap_or(&[]);
                if !parent_params.is_empty() {
                    for field in &mut parent_fields {
                        if let Some(ty) = &field.declared_ty {
                            field.declared_ty = Some(super::substitute_type_params(
                                ty,
                                parent_params,
                                &extends.args,
                            )?);
                        }
                    }
                    for ty in parent_abstract_declared_types.values_mut() {
                        *ty = super::substitute_type_params(ty, parent_params, &extends.args)?;
                    }
                }
            }
            check_no_member_claims_a_hidden_slot(decl, &parent_fields, &class_privacy)?;
            privacy.insert(mangled.clone(), class_privacy);

            // Slot order is an internal ABI, not source order: own members sort
            // by name and append after the inherited prefix. A cross-package
            // consumer derives the identical order from the (sorted) public
            // `PackageDeclaration` maps, so no order metadata crosses the boundary.
            // Serialization sorts the full set itself (spec.md §JSON), so payload
            // order stays free.
            let mut own_fields: Vec<&crate::TypedClassField> = decl.fields.iter().collect();
            own_fields.sort_by(|a, b| a.name.name.cmp(&b.name.name));
            // Accessors lower to internal getter/setter methods here in codegen —
            // they are not methods in the typed AST or `PackageDeclaration`.
            let synth_methods = accessor_methods(decl);
            let mut sorted_methods: Vec<(
                &crate::TypedClassMethod,
                String,
                Option<crate::AccessorKind>,
            )> = decl
                .methods
                .iter()
                .map(|m| {
                    let name = super::private_names::source_name(&m.name.name, m.private_name);
                    (m, format!("{}.{name}", decl.name.name), None)
                })
                .chain(
                    synth_methods
                        .iter()
                        .map(|(m, frame, kind)| (m, frame.clone(), Some(*kind))),
                )
                .collect();
            sorted_methods
                .sort_by(|(a, _, ka), (b, _, kb)| (&a.name.name, *ka).cmp(&(&b.name.name, *kb)));

            let mut fields: Vec<FieldLayout> = parent_fields;
            let mut abstract_fields = parent_abstract_fields;
            let mut abstract_narrowing_checks = parent_abstract_narrowing_checks;
            let mut abstract_declared_types = parent_abstract_declared_types;
            for f in &own_fields {
                let declared_ty = || {
                    if f.optional {
                        crate::Type::union(vec![f.ty.clone(), crate::Type::Undefined])
                    } else {
                        f.ty.clone()
                    }
                };
                if f.abstract_property {
                    if let Some(slot) = fields.iter_mut().find(|e| e.name == f.name.name) {
                        if let Some(check) = f.narrowing_check.clone() {
                            slot.narrowing_check = Some(check);
                        }
                        if slot.narrowing_check.is_some() {
                            slot.declared_ty = Some(declared_ty());
                        }
                    } else {
                        abstract_fields.insert(f.name.name.clone());
                        if let Some(check) = &f.narrowing_check {
                            abstract_narrowing_checks
                                .insert(f.name.name.clone(), (**check).clone());
                        }
                        if abstract_narrowing_checks.contains_key(&f.name.name) {
                            abstract_declared_types.insert(f.name.name.clone(), declared_ty());
                        }
                    }
                    continue;
                }
                let shadows_parent = !f.method_signature
                    && has_prototype_member(
                        parent_methods
                            .iter()
                            .map(|slot| (slot.name.as_str(), slot.accessor)),
                        &f.name.name,
                    );
                // A redeclaration reuses the parent's slot. Its guard replaces the
                // inherited one only if it has its own: redeclaring at the *same*
                // type as the parent narrows nothing and records none, and the
                // guard the ancestor installed still describes this slot.
                if let Some(slot) = fields.iter_mut().find(|e| e.name == f.name.name) {
                    slot.optional = f.optional;
                    slot.over_prototype |= f.over_prototype || shadows_parent;
                    if let Some(check) = f.narrowing_check.clone() {
                        slot.narrowing_check = Some(check);
                    }
                    if slot.narrowing_check.is_some() {
                        slot.declared_ty = Some(declared_ty());
                    }
                    continue;
                }
                let implements_abstract = abstract_fields.remove(&f.name.name);
                let inherited_abstract_check = abstract_narrowing_checks.remove(&f.name.name);
                abstract_declared_types.remove(&f.name.name);
                let narrowing_check = f
                    .narrowing_check
                    .clone()
                    .or_else(|| inherited_abstract_check.map(Box::new));
                fields.push(FieldLayout {
                    name: f.name.name.clone(),
                    optional: f.optional,
                    over_prototype: f.over_prototype || shadows_parent,
                    starts_absent: implements_abstract,
                    internal: false,
                    declared_ty: narrowing_check.is_some().then(declared_ty),
                    narrowing_check,
                });
            }
            let field_setup = field_setup_steps(decl);
            // An abstract method or accessor implements nothing.
            for accessor in decl.accessors.iter().filter(|a| !a.abstract_member()) {
                abstract_fields.remove(&accessor.name().name);
                abstract_narrowing_checks.remove(&accessor.name().name);
                abstract_declared_types.remove(&accessor.name().name);
            }
            for method in decl.methods.iter().filter(|m| !m.abstract_member) {
                abstract_fields.remove(&method.name.name);
                abstract_narrowing_checks.remove(&method.name.name);
                abstract_declared_types.remove(&method.name.name);
            }

            // An abstract member defines nothing on the prototype. Over an
            // inherited slot it adds no body, so the class keeps the
            // ancestor's member (or the ancestor's absence), and only its
            // signature counts: calls typed at this class take its calling
            // convention. With no inherited slot it takes an absent slot of its
            // own, which `this.m()` dispatches through and a subclass's
            // override fills.
            let (redeclared, sorted_methods): (Vec<_>, Vec<_>) =
                sorted_methods.into_iter().partition(|(m, _, accessor)| {
                    m.abstract_member
                        && parent_methods
                            .iter()
                            .any(|s| s.name == m.name.name && s.accessor == *accessor)
                });
            let abstract_redeclarations: Vec<AbstractRedeclaration> = redeclared
                .into_iter()
                .map(|(m, _, accessor)| AbstractRedeclaration {
                    name: m.name.name.clone(),
                    accessor,
                    arity: m.params.len(),
                    has_rest: m.params.last().is_some_and(|p| p.rest),
                    return_type: m.return_type.clone(),
                    generic: !m.generics.is_empty(),
                })
                .collect();
            let mut methods: Vec<SlotDraft> = parent_methods;
            for (m, _, accessor) in &sorted_methods {
                let param_tys: Vec<crate::Type> = m.params.iter().map(|p| p.ty.clone()).collect();
                let argument_metadata = if accessor.is_none() {
                    let key = method_export_name(&decl.mangled_name, &m.name.name);
                    super::call_arguments::typed_metadata(
                        &m.params,
                        symbols.authored_fn_param_types(&key),
                        validator_bodies,
                    )?
                } else {
                    None
                };
                if let Some(slot) = methods
                    .iter_mut()
                    .find(|s| s.name == m.name.name && s.accessor == *accessor)
                {
                    // Override: same slot, body now supplied by this class — so
                    // the slot must describe *this* body, not the ancestor's.
                    slot.owner = decl.mangled_name.clone();
                    slot.param_tys = param_tys;
                    slot.argument_metadata = argument_metadata;
                    slot.ret_ty = m.return_type.clone();
                    slot.generic |= !m.generics.is_empty();
                    slot.absent = false;
                } else {
                    methods.push(SlotDraft {
                        name: m.name.name.clone(),
                        owner: decl.mangled_name.clone(),
                        param_tys,
                        argument_metadata,
                        ret_ty: m.return_type.clone(),
                        generic: !m.generics.is_empty(),
                        accessor: *accessor,
                        absent: m.abstract_member,
                    });
                }
            }
            let mut own_methods: Vec<OwnMethod> = sorted_methods
                .into_iter()
                .map(|(m, frame_name, accessor)| OwnMethod {
                    name: m.name.name.clone(),
                    accessor,
                    name_span: m.name.span,
                    frame_name,
                    params: m.params.clone(),
                    body: match (m.abstract_member, accessor) {
                        (false, _) => OwnMethodBody::User(m.body),
                        (true, None) => OwnMethodBody::AbsentMethod,
                        (true, Some(crate::AccessorKind::Get)) => OwnMethodBody::AbsentGetter,
                        (true, Some(crate::AccessorKind::Set)) => OwnMethodBody::AbsentSetter,
                    },
                    return_type: m.return_type.clone(),
                    generics: m.generics.clone(),
                })
                .collect();
            // Redeclaring one accessor half replaces the whole prototype
            // descriptor for that property, so any inherited complementary half
            // becomes absent on this class. An abstract half replaces nothing.
            let missing_halves = unpaired_accessor_halves(
                decl.accessors
                    .iter()
                    .filter(|acc| !acc.abstract_member())
                    .map(|acc| match acc {
                        crate::TypedClassAccessor::Getter { name, .. } => {
                            (name.name.as_str(), crate::AccessorKind::Get)
                        }
                        crate::TypedClassAccessor::Setter { name, .. } => {
                            (name.name.as_str(), crate::AccessorKind::Set)
                        }
                    }),
            );
            for (prop, missing) in missing_halves {
                let slot_name = match missing {
                    crate::AccessorKind::Get => accessor_getter_name(prop),
                    crate::AccessorKind::Set => accessor_setter_name(prop),
                };
                // The slot is already this class's own when it declares the
                // missing half abstract: it is absent already.
                if let Some(slot) = methods.iter_mut().find(|s| {
                    s.accessor == Some(missing)
                        && s.name == slot_name
                        && s.owner != decl.mangled_name
                }) {
                    slot.owner = decl.mangled_name.clone();
                    slot.absent = true;
                    let (frame_name, params, body, return_type) = match missing {
                        crate::AccessorKind::Get => (
                            format!("get {}.{prop}", decl.name.name),
                            Vec::new(),
                            OwnMethodBody::AbsentGetter,
                            crate::Type::Unknown,
                        ),
                        crate::AccessorKind::Set => (
                            format!("set {}.{prop}", decl.name.name),
                            vec![crate::TypedParam {
                                name: crate::Ident {
                                    name: "value".to_string(),
                                    span: decl.name.span,
                                },
                                ty: crate::Type::Unknown,
                                optional: false,
                                boxed: false,
                                rest: false,
                                default: None,
                            }],
                            OwnMethodBody::AbsentSetter,
                            crate::Type::Void,
                        ),
                    };
                    own_methods.push(OwnMethod {
                        name: slot_name,
                        accessor: Some(missing),
                        name_span: decl.name.span,
                        frame_name,
                        params,
                        body,
                        return_type,
                        generics: Default::default(),
                    });
                }
            }
            layouts.insert(
                mangled.clone(),
                ResolvedLayout {
                    fields,
                    methods,
                    own_methods,
                    abstract_redeclarations,
                    field_setup,
                    abstract_fields,
                    abstract_narrowing_checks,
                    abstract_declared_types,
                },
            );
            ordered.push(mangled.clone());
        }

        // Effective ctor params per class (topo order, parents first), so an
        // implicit constructor (no body, has a parent) inherits the nearest
        // ancestor's params — what the entry constructor takes and forwards.
        // Seeded with imported parents so a local subclass of one inherits its
        // params across the package boundary.
        let mut ctor_params_by_mangled: BTreeMap<MangledName, Vec<crate::TypedParam>> = imported
            .iter()
            .map(|(m, l)| (m.clone(), l.ctor_params.clone()))
            .collect();
        let mut classes: Vec<ClassLayout> = Vec::with_capacity(ordered.len());
        for mangled in ordered {
            let decl = class_decl(&by_mangled, &mangled)?;
            let ResolvedLayout {
                fields,
                methods: method_drafts,
                own_methods,
                abstract_redeclarations,
                field_setup,
                abstract_fields,
                abstract_narrowing_checks,
                abstract_declared_types,
            } = layouts
                .remove(&mangled)
                .ok_or_else(|| internal_failure("a class layout was resolved out of order"))?;
            // An inherited signature comes from the typed AST with the
            // `extends` clause's type arguments substituted, matching what the
            // declaration exports and a consumer imports; re-deriving the
            // parent's unsubstituted parameters here would emit a module that
            // cannot link.
            let ctor_params = decl.effective_ctor_params().to_vec();
            let ctor_body = decl.constructor.as_ref().map(|c| c.body);
            ctor_params_by_mangled.insert(mangled.clone(), ctor_params.clone());
            // get + set share a property name; dedup for the per-name string globals.
            let accessor_names: Vec<String> = decl
                .accessors
                .iter()
                .map(|a| a.name().name.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let privacy = privacy
                .remove(&mangled)
                .ok_or_else(|| internal_failure("a class's member privacy was not recorded"))?;
            classes.push(ClassLayout {
                privacy,
                generics: decl.generics.names.clone(),
                mangled: mangled.clone(),
                name: decl.name.name.clone(),
                name_span: decl.name.span,
                parent: decl.parent().cloned(),
                fields,
                abstract_fields,
                abstract_narrowing_checks,
                abstract_declared_types,
                field_setup,
                accessor_names,
                methods: method_drafts
                    .into_iter()
                    .map(|d| MethodSlot {
                        name: d.name,
                        owner: d.owner,
                        param_tys: d.param_tys,
                        argument_metadata: d.argument_metadata,
                        ret_ty: d.ret_ty,
                        generic: d.generic,
                        accessor: d.accessor,
                        absent: d.absent,
                    })
                    .collect(),
                vtable_slots: Vec::new(),
                own_methods,
                abstract_redeclarations,
                adapter_slots: Vec::new(),
                vtable_thunks: Vec::new(),
                ctor_params,
                ctor_body,
                struct_type_idx: 0,
                vtable_type_idx: 0,
                ctor_func_idx: 0,
                ctor_sig_idx: 0,
                ctor_init_func_idx: 0,
                ctor_init_sig_idx: 0,
                getter_func_idx: 0,
                setter_func_idx: 0,
                equals_func_idx: 0,
                to_string_func_idx: 0,
                to_json_func_idx: 0,
                hash_func_idx: 0,
                guarded_bodies: GuardedBodies::default(),
            });
        }

        Ok(ClassPlan {
            package_name: ta.package_name.to_string(),
            classes,
            universal_stubs: [0; UNIVERSAL_STUB_COUNT],
        })
    }

    /// The class's instance `Type::ClassRef`, for constructor return types.
    fn class_ref_ty(&self, class: &ClassLayout) -> crate::Type {
        crate::Type::class_ref(
            crate::Package(self.package_name.clone()),
            class.name.clone(),
            class.mangled.clone(),
            Vec::new(),
        )
    }

    /// The ordered list of class field-name vectors, for the shared
    /// field-names-array global emission (`field_names::emit`). Built from the
    /// same helper the instance payload is, so the two cannot drift.
    pub fn field_name_lists(&self) -> Vec<Vec<super::field_names::FieldName>> {
        self.classes
            .iter()
            .map(ClassLayout::payload_field_names)
            .collect()
    }

    /// Accessor property names across all classes. They need per-name `$string`
    /// globals for the runtime property scan, but are not data fields, so they're
    /// excluded from `field_name_lists` (no shape stores them).
    pub fn accessor_property_names(&self) -> Vec<String> {
        self.classes
            .iter()
            .flat_map(|c| c.accessor_names.iter().cloned())
            .collect()
    }

    /// Phase: emit standalone method fn-type sigs, then reserve struct/vtable type
    /// indices, then emit the class rec group. `types`/`next_type_idx` advance in
    /// lockstep with the wasm-encoder type section.
    pub fn reserve_and_emit_types(
        &mut self,
        imported: &BTreeMap<MangledName, ImportedClassLayout>,
        types: &mut TypeSection,
        next_type_idx: &mut u32,
        symbols: &mut SymbolTable,
        intrinsics: IntrinsicTypeIndices,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.classes.is_empty() {
            return Ok(());
        }
        // 1. Resolve physical vtable slots per class (parents before children)
        //    and emit standalone fn-type signatures whenever a method originates
        //    or an override introduces a new calling convention.
        let mut vtable_slots_by_class: BTreeMap<MangledName, Vec<VtableSlot>> = BTreeMap::new();
        for class in &mut self.classes {
            let mut vtable_slots = match &class.parent {
                Some(parent) => vtable_slots_by_class
                    .get(parent)
                    .cloned()
                    .or_else(|| imported.get(parent).map(|l| l.vtable_slots.clone()))
                    .ok_or_else(|| unavailable_parent(parent))?,
                None => Vec::new(),
            };
            let mut own_candidates: Vec<OwnSlotCandidate<'_>> = class
                .own_methods
                .iter()
                .map(|m| OwnSlotCandidate {
                    name: std::borrow::Cow::Borrowed(&m.name),
                    accessor: m.accessor,
                    arity: m.params.len(),
                    has_rest: m.params.last().is_some_and(|p| p.rest),
                    ret_ty: &m.return_type,
                    generic: !m.generics.is_empty(),
                })
                .chain(
                    class
                        .abstract_redeclarations
                        .iter()
                        .map(|r| OwnSlotCandidate {
                            name: std::borrow::Cow::Borrowed(&r.name),
                            accessor: r.accessor,
                            arity: r.arity,
                            has_rest: r.has_rest,
                            ret_ty: &r.return_type,
                            generic: r.generic,
                        }),
                )
                .collect();
            own_candidates
                .sort_by(|a, b| (a.name.as_ref(), a.accessor).cmp(&(b.name.as_ref(), b.accessor)));
            let class_name = &class.name;
            extend_vtable_slots(
                &mut vtable_slots,
                &own_candidates,
                intrinsics,
                symbols,
                types,
                next_type_idx,
                |method_name| format!("the method `{class_name}#{method_name}`"),
            )?;
            vtable_slots_by_class.insert(class.mangled.clone(), vtable_slots.clone());
            class.vtable_slots = vtable_slots;
        }

        // 2. Reserve struct + vtable type indices: one (vtable, struct) pair per
        //    class, interleaved, in topo order (parents precede children).
        for class in &mut self.classes {
            class.vtable_type_idx = next_index(next_type_idx)?;
            class.struct_type_idx = next_index(next_type_idx)?;
            symbols.record_class_vtable_type(class.mangled.clone(), class.vtable_type_idx);
            symbols.record_class_struct_type(class.mangled.clone(), class.struct_type_idx);
            let vtable_super = vtable_supertype_idx(class, intrinsics, symbols)?;
            let struct_super = struct_supertype_idx(class, intrinsics, symbols)?;
            symbols.record_struct_supertype(class.vtable_type_idx, vtable_super);
            symbols.record_struct_supertype(class.struct_type_idx, struct_super);
        }

        // 3. Emit one rec group per class: `(rec $Foo_vtable $Foo)`. A subclass's
        //    group references its parent's types from an earlier rec group — valid
        //    because there are no cross-class type cycles (single inheritance; a
        //    class's fields live in the object-fields payload, not as named struct
        //    fields, so the struct only references its own vtable + intrinsics).
        //    Per-class groups let a cross-package consumer reconstruct just the
        //    classes it uses, byte-identically.
        for class in &self.classes {
            let vtable = self.vtable_subtype(class, intrinsics, symbols)?;
            let strukt = self.struct_subtype(class, intrinsics, symbols)?;
            types.ty().rec([vtable, strukt]);
        }

        // Record each field's payload index inside ObjectShape.fields.
        for class in &self.classes {
            symbols
                .class_type_parameters
                .insert(class.mangled.clone(), class.generics.clone());
            let parent_guarded = match &class.parent {
                Some(parent) => {
                    symbols
                        .recorded_class_guard_layout(parent)?
                        .has_instance_guards
                }
                None => false,
            };
            symbols.record_class_guard_layout(
                class.mangled.clone(),
                class.parent.as_ref(),
                wasm_u32(class.payload_field_names().len())?,
                !class.generics.is_empty()
                    || parent_guarded
                    || class
                        .fields
                        .iter()
                        .any(|field| field.narrowing_check.is_some())
                    || !class.abstract_narrowing_checks.is_empty(),
            )?;
            for (i, f) in class.fields.iter().enumerate() {
                symbols.record_class_field_slot(
                    class.mangled.clone(),
                    f.name.clone(),
                    wasm_u32(i)?,
                );
                if let Some(declared_ty) = &f.declared_ty {
                    symbols.record_class_field_declared_type(
                        class.mangled.clone(),
                        f.name.clone(),
                        declared_ty.clone(),
                    );
                }
                if let Some(check) = &f.narrowing_check {
                    symbols.record_class_field_narrowing_check(
                        class.mangled.clone(),
                        f.name.clone(),
                        (**check).clone(),
                    );
                }
            }
            for (name, ty) in &class.abstract_declared_types {
                symbols.record_class_field_declared_type(
                    class.mangled.clone(),
                    name.clone(),
                    ty.clone(),
                );
            }
            let mut own_abstract_guards = Vec::new();
            for (name, check) in &class.abstract_narrowing_checks {
                symbols.record_class_field_narrowing_check(
                    class.mangled.clone(),
                    name.clone(),
                    check.clone(),
                );
                if check.declaration.as_ref() == Some(&class.mangled) {
                    own_abstract_guards.push(name.clone());
                }
            }
            symbols.record_class_abstract_guard_slots(class.mangled.clone(), own_abstract_guards);
            // Active vtable slot + sig + ABI for every method in the chain so a
            // receiver typed at this class dispatches through its own convention.
            for (i, vslot) in class.vtable_slots.iter().enumerate() {
                if !vslot.active {
                    continue;
                }
                if vslot.accessor.is_none() {
                    symbols.record_class_payload_method(class.mangled.clone(), vslot.name.clone());
                }
                symbols.record_class_method_slot(
                    class.mangled.clone(),
                    vslot.name.clone(),
                    method_vtable_slot(i)?,
                );
                symbols.record_class_method_sig(
                    class.mangled.clone(),
                    vslot.name.clone(),
                    vslot.sig_idx,
                );
                symbols.record_class_method_abi(
                    class.mangled.clone(),
                    vslot.name.clone(),
                    vslot.abi.clone(),
                );
            }
        }

        // 4. Constructor fn-type sigs — standalone, emitted *after* the rec group
        //    so they can reference `(ref $Foo)` (a rec-group type) as the return.
        //    Each class gets two: the allocating entry `(params) -> (ref $Foo)`,
        //    and the self-first init `((ref $Object), params) -> ()`. Parameters
        //    erase like method slots so a cross-package consumer reconstructs
        //    the same signature whatever order it rebuilds the classes in.
        let object_idx = intrinsics.object;
        for class in &mut self.classes {
            let params: Vec<ValType> = class
                .ctor_params
                .iter()
                .map(|p| symbols.slot_value_type(&p.ty))
                .collect::<Result<_, _>>()?;
            symbols.record_class_ctor_abi(class.mangled.clone(), params.clone());
            let ret = ref_to(class.struct_type_idx);
            let mut entry_params = params.clone();
            if symbols
                .recorded_class_guard_layout(&class.mangled)?
                .has_instance_guards
            {
                entry_params.push(ref_to(intrinsics.object_fields));
            }
            class.ctor_sig_idx = next_index(next_type_idx)?;
            types.ty().function(entry_params, vec![ret]);

            let declared = params.len();
            let mut init_params = vec![ref_to(object_idx)];
            init_params.extend(params);
            // The closure arity rule doesn't cover constructors, which keep
            // their own ABI; the engine's parameter limit still does. The
            // init function takes the receiver beside the declared
            // parameters, and the entry function at most one guard argument,
            // so checking the init function covers both.
            super::check_function_parameters(
                || {
                    format!(
                        "the constructor of `{}` ({declared} declared parameters and its receiver)",
                        class.name
                    )
                },
                &init_params,
            )
            .map_err(|failure| failure.with_span(class.name_span))?;
            class.ctor_init_sig_idx = next_index(next_type_idx)?;
            types.ty().function(init_params, Vec::new());
        }
        Ok(())
    }

    fn vtable_subtype(
        &self,
        class: &ClassLayout,
        intrinsics: IntrinsicTypeIndices,
        symbols: &SymbolTable,
    ) -> Result<SubType, CompilerFailure> {
        let supertype = vtable_supertype_idx(class, intrinsics, symbols)?;
        let mut fields: Vec<FieldType> = vec![
            fieldtype_ref(intrinsics.to_string_fn),
            fieldtype_ref(intrinsics.to_json_fn),
            fieldtype_ref(intrinsics.equals_fn),
            fieldtype_ref(intrinsics.hash_fn),
            fieldtype_ref_null(intrinsics.class_vtable),
            FieldType {
                element_type: StorageType::Val(ValType::I32),
                mutable: false,
            },
        ];
        for vslot in &class.vtable_slots {
            fields.push(fieldtype_ref(vslot.sig_idx));
        }
        Ok(substruct(fields, Some(supertype)))
    }

    fn struct_subtype(
        &self,
        class: &ClassLayout,
        intrinsics: IntrinsicTypeIndices,
        symbols: &SymbolTable,
    ) -> Result<SubType, CompilerFailure> {
        let supertype = struct_supertype_idx(class, intrinsics, symbols)?;
        // Header slots 0-2: vtable (refined to this class's vtable),
        // field-names, object-fields. Wasm requires the full supertype prefix
        // to be re-listed.
        let fields: Vec<FieldType> = vec![
            fieldtype_ref(class.vtable_type_idx),
            FieldType {
                mutable: true,
                ..fieldtype_ref(intrinsics.field_names)
            },
            FieldType {
                mutable: true,
                ..fieldtype_ref(intrinsics.object_fields)
            },
            FieldType {
                element_type: StorageType::Val(ValType::Ref(RefType::ANYREF)),
                mutable: true,
            },
            FieldType {
                element_type: StorageType::Val(ValType::I64),
                mutable: true,
            },
        ];
        Ok(substruct(fields, Some(supertype)))
    }

    /// Phase: reserve function indices — 4 shared universal stubs, then per-class
    /// method stubs (one per own method) + getter + setter.
    pub fn allocate_funcs(
        &mut self,
        next_func_idx: &mut u32,
        symbols: &mut SymbolTable,
    ) -> Result<(), CompilerFailure> {
        if self.classes.is_empty() {
            return Ok(());
        }
        self.universal_stubs = [
            next_index(next_func_idx)?,
            next_index(next_func_idx)?,
            next_index(next_func_idx)?,
            next_index(next_func_idx)?,
        ];
        // Borrow-checker: build the (mangled, ctor params, ret) tuples first so we
        // can call the `&self` helper `class_ref_ty` before the `&mut` loop.
        let ctor_infos: Vec<(MangledName, Vec<crate::Type>, crate::Type)> = self
            .classes
            .iter()
            .map(|c| {
                (
                    crate::mangle::extend(&c.mangled, "constructor"),
                    c.ctor_params.iter().map(|p| p.ty.clone()).collect(),
                    self.class_ref_ty(c),
                )
            })
            .collect();
        for (class, (ctor_mangled, ctor_param_tys, ret)) in self.classes.iter_mut().zip(ctor_infos)
        {
            // Constructor first (its index backs the `new Foo(...)` direct call),
            // then its init body (backs `super(...)` and the entry's delegation).
            class.ctor_func_idx = next_index(next_func_idx)?;
            symbols.record_local_fn(ctor_mangled, class.ctor_func_idx, ctor_param_tys, ret)?;
            class.ctor_init_func_idx = next_index(next_func_idx)?;
            symbols.record_class_ctor_init_func(class.mangled.clone(), class.ctor_init_func_idx);
            symbols.record_class_field_setup(class.mangled.clone(), class.field_setup.clone());
            for method in &class.own_methods {
                let idx = next_index(next_func_idx)?;
                symbols.record_class_method_func(class.mangled.clone(), method.name.clone(), idx);
            }
            // One closure-ABI adapter per *slot* — inherited ones
            // included, since an interface-typed receiver scans the instance
            // payload, which carries the whole chain. An override rewrites the
            // slot's owner to this class, so a declared method still allocates
            // here; a slot inherited from a local ancestor reuses that
            // ancestor's adapter, which is valid because the adapter takes its
            // receiver as `(ref $Object)` and casts.
            let mut adapter_slots: Vec<usize> = Vec::new();
            for (i, slot) in class.methods.iter().enumerate() {
                if slot.absent {
                    continue;
                }
                let reused = (slot.owner != class.mangled)
                    .then(|| symbols.class_method_adapter_func_idx(&slot.owner, &slot.name))
                    .flatten();
                let idx = match reused {
                    Some(idx) => idx,
                    None => next_index(next_func_idx)?,
                };
                if reused.is_none() {
                    adapter_slots.push(i);
                    // Also key it by the owner, so descendants of this class
                    // find it. Without this an import-owned slot re-emits an
                    // identical adapter at every level of a local chain: the
                    // owner is the imported class all the way down, and only
                    // the emitting class was ever recorded.
                    symbols.record_class_method_adapter_func(
                        slot.owner.clone(),
                        slot.name.clone(),
                        idx,
                    );
                }
                symbols.record_class_method_adapter_func(
                    class.mangled.clone(),
                    slot.name.clone(),
                    idx,
                );
            }
            class.adapter_slots = adapter_slots;
            let mut vtable_thunks: Vec<usize> = Vec::new();
            for (i, vslot) in class.vtable_slots.iter().enumerate() {
                let active = active_method_for_vtable_slot(&class.methods, vslot)?;
                if holds_owner_body(symbols, &active.owner, vslot) {
                    continue;
                }
                let key = vtable_thunk_key(&active.owner, vslot);
                if symbols.class_vtable_thunk_func_idx(&key).is_none() {
                    let idx = next_index(next_func_idx)?;
                    symbols.record_class_vtable_thunk_func(key, idx);
                    vtable_thunks.push(i);
                }
            }
            class.vtable_thunks = vtable_thunks;
            // Retained temporarily for stable function/global numbering while
            // class field dispatch migrates to the object-fields payload.
            class.getter_func_idx = next_index(next_func_idx)?;
            class.setter_func_idx = next_index(next_func_idx)?;
            class.equals_func_idx = next_index(next_func_idx)?;
            class.to_string_func_idx = next_index(next_func_idx)?;
            class.to_json_func_idx = next_index(next_func_idx)?;
            class.hash_func_idx = next_index(next_func_idx)?;
            // Field order is allocation order, which the body emission follows.
            class.guarded_bodies = GuardedBodies {
                equals: next_index(next_func_idx)?,
                to_json: next_index(next_func_idx)?,
                hash: next_index(next_func_idx)?,
            };
        }
        Ok(())
    }

    /// Phase: function-section entries for every emitted function, in the same
    /// order as `allocate_funcs` / `emit_bodies`.
    pub fn emit_function_entries(
        &self,
        functions: &mut FunctionSection,
        symbols: &SymbolTable,
        intrinsics: IntrinsicTypeIndices,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.classes.is_empty() {
            return Ok(());
        }
        functions.function(intrinsics.to_string_fn);
        functions.function(intrinsics.to_json_fn);
        functions.function(intrinsics.equals_fn);
        functions.function(intrinsics.hash_fn);
        for class in &self.classes {
            functions.function(class.ctor_sig_idx);
            functions.function(class.ctor_init_sig_idx);
            for method in &class.own_methods {
                let sig_idx = symbols
                    .class_method_sig(&class.mangled, &method.name)
                    .ok_or_else(|| internal_failure("a class's own method has no vtable slot"))?;
                functions.function(sig_idx);
            }
            for &i in &class.adapter_slots {
                let ty = symbols
                    .closure_func_type_idx(slot_closure_sig(class.methods.get(i).ok_or_else(
                        || {
                            crate::codegen::internal_failure(
                                "class adapter refers to a missing method slot",
                            )
                        },
                    )?)?)
                    .ok_or_else(|| {
                        crate::codegen::internal_failure(
                            "class method closure sig registered (closures::class_member_sigs)",
                        )
                    })?;
                functions.function(ty);
            }
            for &slot_index in &class.vtable_thunks {
                let vslot = class.vtable_slots.get(slot_index).ok_or_else(|| {
                    internal_failure("class vtable thunk refers to a missing vtable slot")
                })?;
                functions.function(vslot.sig_idx);
            }
            functions.function(intrinsics.field_getter);
            functions.function(intrinsics.field_setter);
            functions.function(intrinsics.equals_fn);
            functions.function(intrinsics.to_string_fn);
            functions.function(intrinsics.to_json_fn);
            functions.function(intrinsics.hash_fn);
            functions.function(intrinsics.equals_fn);
            functions.function(intrinsics.to_json_fn);
            functions.function(intrinsics.hash_fn);
        }
        Ok(())
    }

    /// Phase: vtable instance, getter, and setter globals (the field-names array
    /// global is emitted separately via `field_names::emit`).
    pub fn emit_globals(
        &self,
        globals: &mut GlobalSection,
        symbols: &mut SymbolTable,
        next_global_idx: &mut u32,
        intrinsics: IntrinsicTypeIndices,
    ) -> Result<(), CompilerFailure> {
        for class in &self.classes {
            // Vtable instance: the four per-class universal bodies + the
            // parent-vtable link + a ref.func per method slot (resolved to the
            // owning class's body), then struct.new $Foo_vtable. The parent
            // link is a global.get of the parent's singleton — an earlier
            // defined global (topo order, parents first) or an imported one
            // (cross-package / `Error`); both are valid in a const expr.
            let parent_link = match &class.parent {
                Some(p) => {
                    Instruction::GlobalGet(symbols.class_vtable_global_idx(p).ok_or_else(|| {
                        internal_failure("a parent vtable global was not recorded before its child")
                    })?)
                }
                None => Instruction::RefNull(HeapType::Concrete(intrinsics.class_vtable)),
            };
            let mut instrs: Vec<Instruction<'_>> = vec![
                Instruction::RefFunc(class.to_string_func_idx),
                Instruction::RefFunc(class.to_json_func_idx),
                Instruction::RefFunc(class.equals_func_idx),
                Instruction::RefFunc(class.hash_func_idx),
                parent_link,
                Instruction::I32Const(i32::from(
                    !class
                        .methods
                        .iter()
                        .any(|slot| slot.name == "toJson" && !slot.absent)
                        && prelude_ancestor(symbols, class.struct_type_idx, &HOST_CLASSES)
                            .is_none(),
                )),
            ];
            for vslot in &class.vtable_slots {
                let active = active_method_for_vtable_slot(&class.methods, vslot)?;
                let func = vtable_slot_func_idx(symbols, &active.owner, vslot)?;
                instrs.push(Instruction::RefFunc(func));
            }
            instrs.push(Instruction::StructNew(class.vtable_type_idx));
            globals.global(
                GlobalType {
                    val_type: ref_to(class.vtable_type_idx),
                    mutable: false,
                    shared: false,
                },
                &ConstExpr::extended(instrs),
            );
            symbols.record_class_vtable_global(class.mangled.clone(), next_index(next_global_idx)?);

            // Getter + setter globals are no longer part of ObjectShape, but keep
            // emitting them for now so existing numbering remains stable.
            globals.global(
                GlobalType {
                    val_type: ref_to(intrinsics.field_getter),
                    mutable: false,
                    shared: false,
                },
                &ConstExpr::extended([Instruction::RefFunc(class.getter_func_idx)]),
            );
            symbols.record_class_getter_global(class.mangled.clone(), next_index(next_global_idx)?);

            globals.global(
                GlobalType {
                    val_type: ref_to(intrinsics.field_setter),
                    mutable: false,
                    shared: false,
                },
                &ConstExpr::extended([Instruction::RefFunc(class.setter_func_idx)]),
            );
            symbols.record_class_setter_global(class.mangled.clone(), next_index(next_global_idx)?);
        }
        Ok(())
    }

    /// Phase: function bodies — constructor + init, method bodies and their
    /// closure adapters, then the retired getter/setter stubs (kept for stable
    /// numbering) and the four per-class universal vtable bodies
    /// (equals/toString/toJson/hash).
    pub fn emit_bodies(
        &self,
        code: &mut CodeSection,
        debug: &mut super::dwarf::DebugFunctions,
        ctx: &crate::codegen::CodegenCtx<'_>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if self.classes.is_empty() {
            return Ok(());
        }
        // The slot-2 stub is unreferenced (each class emits its own equals
        // body) but kept so function numbering stays in lockstep with
        // `allocate_funcs` / `emit_function_entries`.
        for _ in 0..UNIVERSAL_STUB_COUNT {
            code.function(&stub_body());
        }
        for class in &self.classes {
            code.function(&self.emit_ctor_body(class, ctx)?);
            // The constructor body and field initializers run in the init fn, so
            // that is the frame a failure in them names.
            debug.write(
                code,
                self.emit_ctor_init(class, ctx)?,
                format!("new {}", class.name),
                class.name_span,
            )?;
            for method in &class.own_methods {
                debug.write(
                    code,
                    self.emit_method_body(class, method, ctx)?,
                    method.frame_name.clone(),
                    method.name_span,
                )?;
            }
            for &i in &class.adapter_slots {
                code.function(&self.emit_method_adapter_body(
                    class.methods.get(i).ok_or_else(|| {
                        crate::codegen::internal_failure(
                            "class adapter refers to a missing method slot",
                        )
                    })?,
                    ctx,
                )?);
            }
            for &slot_index in &class.vtable_thunks {
                let vslot = class.vtable_slots.get(slot_index).ok_or_else(|| {
                    internal_failure("class vtable thunk refers to a missing vtable slot")
                })?;
                code.function(&emit_vtable_slot_thunk(class, vslot, ctx)?);
            }
            // getter, then setter.
            code.function(&stub_body());
            code.function(&stub_body());
            let intrinsics = ctx
                .symbols
                .intrinsic_type_indices()
                .ok_or_else(|| internal_failure("intrinsic types are not declared"))?;
            let bodies = class.guarded_bodies;
            code.function(&super::vtable_walk::guarded_body(
                bodies.equals,
                2,
                ValType::I32,
                ctx.symbols,
            )?);
            // A user `toString`/`toJson` method fills the universal slot (the
            // universal slots require strings even when the authored method's
            // physical return has widened to preserve live values).
            let user_method_thunk =
                |name: &str| -> Result<Option<Function>, crate::compiler_error::CompilerFailure> {
                    class
                        .methods
                        .iter()
                        .find(|s| s.accessor.is_none() && !s.absent && s.name == name)
                        .map(|slot| emit_universal_slot_thunk(ctx, &slot.name))
                        .transpose()
                };
            // A subclass of a built-in class inherits the universal slots the
            // host implements: `Error`'s `toString` and `hash` (its `equals` is
            // identity), and all four of a host class's (`Map`, `RegExp`).
            let error = prelude_ancestor(
                ctx.symbols,
                class.struct_type_idx,
                &[PreludeClass::Root("Error")],
            );
            let host = prelude_ancestor(ctx.symbols, class.struct_type_idx, &HOST_CLASSES);
            let inherited = error.as_ref().or(host.as_ref());
            let ancestor_slot = |ancestor: &MangledName, slot: u32, arity: u32, fn_type: u32| {
                emit_ancestor_slot_body(ctx.symbols, intrinsics, ancestor, slot, arity, fn_type)
            };
            let to_string = match (user_method_thunk("toString")?, inherited) {
                (Some(thunk), _) => thunk,
                (None, Some(ancestor)) => ancestor_slot(ancestor, 0, 1, intrinsics.to_string_fn)?,
                (None, None) => emit_object_vtable_slot_body(
                    ctx.symbols,
                    intrinsics,
                    0,
                    1,
                    intrinsics.to_string_fn,
                )?,
            };
            code.function(&to_string);
            code.function(&super::vtable_walk::guarded_body(
                bodies.to_json,
                1,
                ref_to(intrinsics.string),
                ctx.symbols,
            )?);
            code.function(&super::vtable_walk::guarded_body(
                bodies.hash,
                1,
                ValType::I32,
                ctx.symbols,
            )?);
            let field_count = wasm_u32(class.fields.len())?;
            let describe_class = || format!("the class `{}`", class.name);
            let equals = if error.is_some() {
                let mut equals = Function::new([]);
                equals.instruction(&Instruction::LocalGet(0));
                equals.instruction(&Instruction::LocalGet(1));
                equals.instruction(&Instruction::RefEq);
                equals.instruction(&Instruction::End);
                equals
            } else if let Some(host) = &host {
                ancestor_slot(host, 2, 2, intrinsics.equals_fn)?
            } else if !class.abstract_fields.is_empty() {
                // An unimplemented abstract property may be defined dynamically
                // via constructor write (`this.x = v`), appending slots past
                // `class.fields.len()`. Delegate to the host object vtable,
                // which checks exact class vtable identity and compares all
                // present own data fields (skipping methods and accessors).
                emit_object_vtable_slot_body(ctx.symbols, intrinsics, 2, 2, intrinsics.equals_fn)?
            } else {
                let equals = emit_class_equals_body(ctx.symbols, field_count, intrinsics);
                super::check_generated_body(&equals, "equals", describe_class)?;
                equals
            };
            code.function(&equals);
            let to_json = match (user_method_thunk("toJson")?, &host) {
                (Some(thunk), _) => thunk,
                (None, Some(host)) => ancestor_slot(host, 1, 1, intrinsics.to_json_fn)?,
                (None, None) => emit_class_to_json_body(ctx.symbols)?,
            };
            code.function(&to_json);
            let hash = if let Some(ancestor) = inherited {
                ancestor_slot(ancestor, 3, 1, intrinsics.hash_fn)?
            } else if !class.abstract_fields.is_empty() {
                emit_object_vtable_slot_body(ctx.symbols, intrinsics, 3, 1, intrinsics.hash_fn)?
            } else {
                let hash = emit_class_hash_body(ctx.symbols, field_count, intrinsics);
                super::check_generated_body(&hash, "hash", describe_class)?;
                hash
            };
            code.function(&hash);
        }
        Ok(())
    }

    /// Closure-ABI adapter for one vtable slot: forward the boxed args, call the
    /// body backing the slot (self-first), and box a primitive slot return. `env` (slot 0) is the receiver — cast it to `(ref $Object)` for
    /// the body's self param, which is why one adapter serves every subclass.
    /// Mirrors [`function_adapters::emit_bodies`].
    ///
    /// Every input comes from `slot`: the body's [`MethodSlotAbi`] is the one
    /// `slot.owner` emitted it at, which is why classes sharing an adapter
    /// share it. (A class's own active ABI can differ, where an abstract
    /// redeclaration gave it another calling convention.)
    fn emit_method_adapter_body(
        &self,
        slot: &MethodSlot,
        ctx: &crate::codegen::CodegenCtx<'_>,
    ) -> Result<Function, crate::compiler_error::CompilerFailure> {
        use crate::codegen::function_emitter::{FunctionEmitter, cast};

        slot_closure_sig(slot)?;
        let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
            crate::codegen::internal_failure("intrinsics declared by codegen entry")
        })?;
        let object_ref_null = ValType::Ref(RefType {
            nullable: true,
            heap_type: HeapType::Concrete(intrinsics.object),
        });
        let any_ref = ValType::Ref(RefType {
            nullable: false,
            heap_type: HeapType::ANY,
        });
        let mut wasm_params: Vec<(crate::Ident, ValType)> = vec![(
            crate::Ident {
                name: "$__env__".to_string(),
                span: crate::Span::at(ctx.file),
            },
            any_ref,
        )];
        for (i, _) in slot.param_tys.iter().enumerate() {
            wasm_params.push((
                crate::Ident {
                    name: format!("$__arg{i}__"),
                    span: crate::Span::at(ctx.file),
                },
                object_ref_null,
            ));
        }
        let mut emitter = FunctionEmitter::new(ctx, &wasm_params)?;
        // The owner supplies the body — a local ancestor's, or an imported
        // one's, both recorded under the owner's mangled name.
        let method_func = ctx
            .symbols
            .class_method_func_idx(&slot.owner, &slot.name)
            .ok_or_else(|| {
                crate::codegen::internal_failure("method body func allocated or imported")
            })?;

        // self = env, cast to the method body's `(ref $Object)` self param.
        // The callee's physical signature is the slot's. Arguments are boxed;
        // reference results already carry the value the closure ABI wants.
        let abi = ctx
            .symbols
            .class_method_abi(&slot.owner, &slot.name)
            .cloned()
            .ok_or_else(|| {
                crate::codegen::internal_failure("class method slot ABI is not registered")
            })?;
        if abi.params.len() != slot.param_tys.len() {
            return Err(crate::codegen::internal_failure(
                "class method slot ABI has the wrong parameter count",
            ));
        }
        emitter.instruction(Instruction::LocalGet(0));
        if slot.argument_metadata.is_some() {
            super::call_arguments::unwrap(&mut emitter, ctx)?;
        }
        // A generic slot's closure carries the call's type arguments around
        // its receiver; the slot takes them as its trailing `$types`.
        let types = if abi.types {
            Some(super::generic_binding::emit_split(&mut emitter, ctx)?)
        } else {
            None
        };
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.object,
        )));
        for (i, ty) in slot.param_tys.iter().enumerate() {
            emitter.instruction(Instruction::LocalGet(parameter_local(i)?));
            if abi.params.get(i) != Some(&object_ref_null) {
                crate::codegen::cast_check::emit_checked_parameter_cast_on_stack(
                    &mut emitter,
                    ctx,
                    &crate::Type::Unknown,
                    ty,
                )?;
            }
        }
        if let Some(types) = types {
            emitter.instruction(Instruction::LocalGet(types));
        }
        emitter.instruction(Instruction::Call(method_func));
        match abi.ret {
            Some(ValType::F64) => cast::emit_box(&mut emitter, ctx, &crate::Type::Number)?,
            Some(ValType::I32) => cast::emit_box(&mut emitter, ctx, &crate::Type::Boolean)?,
            // A never-returning override can inherit a void slot. Its closure
            // convention has a result, but the inherited call cannot return.
            None if matches!(slot.ret_ty.peel(), crate::Type::Never) => {
                emitter.instruction(Instruction::Unreachable);
            }
            _ => {}
        }
        emitter.build()
    }

    /// Method body: bind `this` (`local.get 0 ; ref.cast (ref $Foo)` — the vtable
    /// ABI's self param is `(ref $Object)`), then run the typed body. Returns the
    /// body's line rows with it.
    ///
    /// The function's Wasm signature is this class's active vtable slot for the
    /// method (reusing an ancestor's slot when calling conventions match, or a
    /// newly appended slot whose return convention stays the originator's). An
    /// override's declared parameter and return types may still differ from the
    /// erased slot representation in either direction, so each param binds
    /// through a shadow local cast to the body's own type, and each `return`
    /// coerces back into the slot.
    fn emit_method_body(
        &self,
        class: &ClassLayout,
        method: &OwnMethod,
        ctx: &crate::codegen::CodegenCtx<'_>,
    ) -> Result<(Function, Vec<(u64, crate::Span)>), crate::compiler_error::CompilerFailure> {
        use crate::codegen::function_emitter::{
            FunctionEmitter, ReturnTarget, emit_body_end, stmt,
        };

        let object_idx = ctx
            .symbols
            .intrinsic_type_indices()
            .ok_or_else(|| internal_failure("intrinsic types are not declared"))?
            .object;
        let abi = ctx
            .symbols
            .class_method_abi(&class.mangled, &method.name)
            .cloned()
            .ok_or_else(|| internal_failure("class method slot ABI is not registered"))?;
        let mut wasm_params: Vec<(crate::Ident, ValType)> = vec![(
            crate::Ident {
                name: "this".to_string(),
                span: crate::Span::at(ctx.file),
            },
            ref_to(object_idx),
        )];
        wasm_params.extend(slot_params(ctx, &method.params, &abi.params)?);
        if abi.types {
            wasm_params.push((
                crate::Ident {
                    name: "$types".to_string(),
                    span: crate::Span::at(ctx.file),
                },
                super::generic_binding::types_value_type(ctx.symbols)?,
            ));
        }
        let mut emitter = FunctionEmitter::new(ctx, &wasm_params)?;
        let body = match method.body {
            OwnMethodBody::AbsentGetter => {
                super::function_emitter::expr::emit_undefined(&mut emitter, ctx)?;
                return emitter.build_with_lines();
            }
            OwnMethodBody::AbsentSetter => {
                super::throw::emit_type_error_throw(
                    &mut emitter,
                    ctx,
                    super::throw::READ_ONLY_PROPERTY_MESSAGE,
                );
                emitter.instruction(Instruction::Unreachable);
                return emitter.build_with_lines();
            }
            // Below an abstract `toString`, JavaScript finds
            // `Object.prototype.toString` (or `Error`'s): the class's universal
            // conversion, which skips absent slots.
            OwnMethodBody::AbsentMethod if method.name == "toString" => {
                emitter.instruction(Instruction::LocalGet(0));
                super::function_emitter::expr::emit_vtable_dispatch_on_object_stack(
                    &mut emitter,
                    ctx,
                    0,
                );
                super::function_emitter::cast::emit_coerce_to_slot(
                    &mut emitter,
                    ctx,
                    &crate::Type::String,
                    &method.return_type,
                )?;
                return emitter.build_with_lines();
            }
            OwnMethodBody::AbsentMethod => {
                super::throw::emit_type_error_throw(
                    &mut emitter,
                    ctx,
                    &super::throw::absent_method_message(&method.name),
                );
                emitter.instruction(Instruction::Unreachable);
                return emitter.build_with_lines();
            }
            OwnMethodBody::User(body) => body,
        };
        if abi.types && !method.generics.is_empty() {
            let bound = wasm_u32(method.params.len())?
                .checked_add(1)
                .ok_or_else(|| internal_failure("method parameter index overflow"))?;
            let types = super::generic_binding::emit_known_types(
                &mut emitter,
                ctx,
                &method.generics.names,
                bound,
            )?;
            super::runtime_descriptors::bind(&mut emitter, &method.generics.names, types)?;
        }
        let param_slots = rebind_erased_params(&mut emitter, ctx, &method.params, &abi.params)?;
        emitter.prepare_parameter_initialization(Some(body))?;
        // Param prologue boxes captured-mutated method params.
        emitter.emit_boxed_param_prologue(&method.params, &param_slots)?;

        // `this` = ref.cast of the self param to the concrete class.
        let this_slot = emitter.add_anonymous_local(ref_to(class.struct_type_idx))?;
        emitter.instruction(Instruction::LocalGet(0));
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            class.struct_type_idx,
        )));
        emitter.instruction(Instruction::LocalSet(this_slot));
        emitter.set_this_local(this_slot)?;
        super::field_guards::bind_receiver(&mut emitter, ctx, this_slot, &class.mangled)?;

        {
            let (val, rest_function) = match abi.ret {
                Some(ty) => (ty, abi.ret_rest_function),
                None => (
                    ctx.symbols.slot_value_type(&method.return_type)?,
                    super::closure_coercions::is_rest_function(&method.return_type),
                ),
            };
            emitter.set_return_target(ReturnTarget::Slot { val, rest_function });
        }
        stmt::emit_statement(&mut emitter, ctx, body)?;
        emit_body_end(&mut emitter, ctx, &method.return_type)?;
        emitter.build_with_lines()
    }

    /// Entry constructor (`new Foo(...)`): `struct.new $Foo` (header globals +
    /// default field values + method closures) into a `this` local, delegate
    /// field initialization to the self-first init fn, then return the instance.
    /// Identical for base and derived classes — the struct is allocated once at
    /// the most-derived type, and `super(...)` chains run inside the init fns.
    fn emit_ctor_body(
        &self,
        class: &ClassLayout,
        ctx: &crate::codegen::CodegenCtx<'_>,
    ) -> Result<Function, crate::compiler_error::CompilerFailure> {
        use crate::codegen::function_emitter::FunctionEmitter;

        // Parameters stay at their (possibly erased) slot types: this body only
        // forwards them to the init fn, which takes the same slots.
        let ctor_slots = ctor_slot_types(ctx, &class.mangled)?;
        let mut wasm_params = slot_params(ctx, &class.ctor_params, &ctor_slots)?;
        let guarded = ctx
            .symbols
            .recorded_class_guard_layout(&class.mangled)?
            .has_instance_guards;
        if guarded {
            let intr = ctx
                .symbols
                .intrinsic_type_indices()
                .ok_or_else(|| crate::codegen::internal_failure("intrinsics declared"))?;
            wasm_params.push((
                crate::Ident {
                    name: "$field_guards".into(),
                    span: crate::Span::at(ctx.file),
                },
                ref_to(intr.object_fields),
            ));
        }
        let mut emitter = FunctionEmitter::new(ctx, &wasm_params)?;

        let this_slot = emitter.add_anonymous_local(ref_to(class.struct_type_idx))?;
        emitter.set_this_local(this_slot)?;

        // struct.new $Foo: vtable + field-names + object-fields payload. The
        // payload holds the data fields (slots `0..N_fields`, written by the init
        // fn) then one closure per method (slots `N_fields..`,
        // populated by the prologue below). The field-names list must match
        // `class_field_names` so the dynamic field-name scan resolves both.
        let dynamic_methods: Vec<&MethodSlot> = class.payload_slots().collect();
        let n_fields = wasm_u32(class.fields.len())?;
        let field_names = class.payload_field_names();
        let push_global =
            |em: &mut FunctionEmitter, idx: u32| em.instruction(Instruction::GlobalGet(idx));
        push_global(
            &mut emitter,
            ctx.symbols
                .class_vtable_global_idx(&class.mangled)
                .ok_or_else(|| crate::codegen::internal_failure("vtable global"))?,
        );
        super::field_names::emit_instance_names(&mut emitter, ctx, &field_names, |_| false)?;
        let intrinsics = ctx.symbols.intrinsic_type_indices().ok_or_else(|| {
            crate::codegen::internal_failure("intrinsics declared by codegen entry")
        })?;
        // Instance validators live after the named payload, indexed by data
        // slot. Keeping them out of field_names preserves object enumeration.
        let layout = ctx.symbols.recorded_class_guard_layout(&class.mangled)?;
        let named_len = wasm_u32(field_names.len())?;
        let guard_slots = if layout.has_instance_guards {
            guard_slot_count(layout.inheritance_depth, named_len)?
        } else {
            0
        };
        let payload_len = named_len
            .checked_add(guard_slots)
            .ok_or_else(|| internal_failure("a class instance payload is too large"))?;
        for slot in 0..payload_len {
            if slot < named_len {
                super::function_emitter::expr::emit_undefined(&mut emitter, ctx)?;
            } else {
                emitter.instruction(Instruction::RefNull(HeapType::Concrete(intrinsics.object)));
            }
        }
        emitter.instruction(Instruction::ArrayNewFixed {
            array_type_index: intrinsics.object_fields,
            array_size: payload_len,
        });
        emitter.instruction(Instruction::RefNull(HeapType::ANY));
        emitter.instruction(Instruction::I64Const(0));
        emitter.instruction(Instruction::StructNew(class.struct_type_idx));
        emitter.instruction(Instruction::LocalSet(this_slot));

        if layout.has_instance_guards {
            emitter.instruction(Instruction::LocalGet(this_slot));
            emitter.instruction(Instruction::StructGet {
                struct_type_index: class.struct_type_idx,
                field_index: 2,
            });
            emitter.instruction(Instruction::I32Const(named_len.cast_signed()));
            emitter.instruction(Instruction::LocalGet(wasm_u32(class.ctor_params.len())?));
            emitter.instruction(Instruction::I32Const(0));
            emitter.instruction(Instruction::I32Const(guard_slots.cast_signed()));
            emitter.instruction(Instruction::ArrayCopy {
                array_type_index_dst: intrinsics.object_fields,
                array_type_index_src: intrinsics.object_fields,
            });
        }

        // Method-closure prologue: store `$closure_<sig>{ closure_vtable, adapter,
        // this }` into each method's payload slot, so an interface-typed receiver
        // dispatches it through the shared field-name scan.
        if !dynamic_methods.is_empty() {
            let closure_vtable = ctx.symbols.closure_vtable_global_idx().ok_or_else(|| {
                crate::codegen::internal_failure(
                    "closure vtable global emitted when class methods exist",
                )
            })?;
            for (j, method) in dynamic_methods.iter().enumerate() {
                let method_slot = n_fields
                    .checked_add(wasm_u32(j)?)
                    .ok_or_else(|| internal_failure("a class instance payload is too large"))?;
                let closure_struct = ctx
                    .symbols
                    .closure_struct_type_idx(slot_closure_sig(method)?)
                    .ok_or_else(|| {
                        crate::codegen::internal_failure("class method closure struct registered")
                    })?;
                let adapter = ctx
                    .symbols
                    .class_method_adapter_func_idx(&class.mangled, &method.name)
                    .ok_or_else(|| {
                        crate::codegen::internal_failure(
                            "class method adapter allocated or reused from the owner",
                        )
                    })?;
                emitter.instruction(Instruction::LocalGet(this_slot));
                emitter.instruction(Instruction::StructGet {
                    struct_type_index: class.struct_type_idx,
                    field_index: 2,
                });
                emitter.instruction(Instruction::I32Const(method_slot.cast_signed()));
                emitter.instruction(Instruction::GlobalGet(closure_vtable));
                emitter.instruction(Instruction::RefFunc(adapter));
                emitter.instruction(Instruction::LocalGet(this_slot));
                if method.generic {
                    super::generic_binding::emit_creation_wrapper(&mut emitter, ctx)?;
                }
                if let Some(metadata) = &method.argument_metadata {
                    super::call_arguments::wrap(&mut emitter, ctx, metadata)?;
                }
                crate::codegen::closures::emit_property_state(&mut emitter, ctx)?;
                emitter.instruction(Instruction::I64Const(0));
                emitter.instruction(Instruction::StructNew(closure_struct));
                emitter.instruction(Instruction::ArraySet(intrinsics.object_fields));
                if method.accessor.is_none()
                    && let Some(field_slot) = class
                        .fields
                        .iter()
                        .position(|f| f.name == method.name && !f.over_prototype)
                {
                    emit_fill_optional_method(
                        &mut emitter,
                        (this_slot, class.struct_type_idx),
                        intrinsics.object_fields,
                        method_slot,
                        wasm_u32(field_slot)?,
                    );
                }
            }
        }

        // Delegate to the self-first init fn: `Foo#ctor_init(this, params...)`.
        // It runs the constructor body (or forwards to the parent for an implicit
        // constructor), where `super(...)` chains up to the parent init.
        emitter.instruction(Instruction::LocalGet(this_slot));
        for i in 0..wasm_u32(class.ctor_params.len())? {
            emitter.instruction(Instruction::LocalGet(i));
        }
        emitter.instruction(Instruction::Call(class.ctor_init_func_idx));

        // Implicit `return this`. (Explicit `return;` inside a constructor is not
        // supported in this slice — the fixtures don't use it.)
        emitter.instruction(Instruction::LocalGet(this_slot));
        emitter.build()
    }

    /// Constructor init fn: self-first ABI `((ref $Object), params...) -> ()` that
    /// initializes fields on an already-allocated instance. `super(...)` lowers to
    /// a direct call of the parent's init fn (see [`expr`] codegen). A class with
    /// no declared constructor but a parent (implicit constructor) forwards all
    /// params to the parent init. Returns the body's line rows with it.
    fn emit_ctor_init(
        &self,
        class: &ClassLayout,
        ctx: &crate::codegen::CodegenCtx<'_>,
    ) -> Result<(Function, Vec<(u64, crate::Span)>), crate::compiler_error::CompilerFailure> {
        use crate::codegen::function_emitter::{FunctionEmitter, cast, stmt};

        let object_idx = ctx
            .symbols
            .intrinsic_type_indices()
            .ok_or_else(|| internal_failure("intrinsic types are not declared"))?
            .object;
        let mut wasm_params: Vec<(crate::Ident, ValType)> = vec![(
            crate::Ident {
                name: "this".to_string(),
                span: crate::Span::at(ctx.file),
            },
            ref_to(object_idx),
        )];
        let ctor_slots = ctor_slot_types(ctx, &class.mangled)?;
        wasm_params.extend(slot_params(ctx, &class.ctor_params, &ctor_slots)?);
        let mut emitter = FunctionEmitter::new(ctx, &wasm_params)?;
        let param_slots = rebind_erased_params(&mut emitter, ctx, &class.ctor_params, &ctor_slots)?;
        emitter.prepare_parameter_initialization(class.ctor_body)?;
        // Box captured-mutated ctor params.
        emitter.emit_boxed_param_prologue(&class.ctor_params, &param_slots)?;

        // `this` = ref.cast of the self param to the concrete class.
        let this_slot = emitter.add_anonymous_local(ref_to(class.struct_type_idx))?;
        emitter.instruction(Instruction::LocalGet(0));
        emitter.instruction(Instruction::RefCastNonNull(HeapType::Concrete(
            class.struct_type_idx,
        )));
        emitter.instruction(Instruction::LocalSet(this_slot));
        emitter.set_this_local(this_slot)?;
        super::field_guards::bind_receiver(&mut emitter, ctx, this_slot, &class.mangled)?;
        emitter.set_ctor_class(class.mangled.clone());

        if let Some(body) = class.ctor_body {
            if class.parent.is_none() {
                super::function_emitter::expr::emit_class_field_setup_phase(
                    &mut emitter,
                    ctx,
                    &class.mangled,
                    super::function_emitter::expr::FieldSetupPhase::Initializers,
                )?;
            }
            let defaults = ctx
                .ta
                .parameter_default_prologues
                .get(&body)
                .copied()
                .unwrap_or(0);
            if class.parent.is_none() && defaults > 0 {
                let body = ctx.ta.try_stmt(body).map_err(super::arena_failure)?;
                let crate::TypedStmtKind::Block(statements) = &body.kind else {
                    return Err(internal_failure(
                        "constructor default prologue is not a block",
                    ));
                };
                let prologue = statements.get(..defaults).ok_or_else(|| {
                    internal_failure("constructor default prologue is incomplete")
                })?;
                let body = statements.get(defaults..).ok_or_else(|| {
                    internal_failure("constructor body is missing after defaults")
                })?;
                emitter.push_scope();
                for &statement in prologue {
                    stmt::emit_statement(&mut emitter, ctx, statement)?;
                }
                super::function_emitter::expr::emit_class_field_setup_phase(
                    &mut emitter,
                    ctx,
                    &class.mangled,
                    super::function_emitter::expr::FieldSetupPhase::ParameterProperties,
                )?;
                for &statement in body {
                    stmt::emit_statement(&mut emitter, ctx, statement)?;
                }
                emitter.pop_scope()?;
            } else {
                if class.parent.is_none() {
                    super::function_emitter::expr::emit_class_field_setup_phase(
                        &mut emitter,
                        ctx,
                        &class.mangled,
                        super::function_emitter::expr::FieldSetupPhase::ParameterProperties,
                    )?;
                }
                stmt::emit_statement(&mut emitter, ctx, body)?;
            }
        } else {
            // Implicit constructor: forward all params to the parent init (if
            // any), then run this class's field setup.
            if let Some(parent) = &class.parent {
                let parent_init =
                    ctx.symbols
                        .class_ctor_init_func_idx(parent)
                        .ok_or_else(|| {
                            internal_failure("a parent constructor init was not allocated")
                        })?;
                // This class's parameters carry the `extends` clause's
                // substituted types, while the parent's own signature may
                // still erase them, so each one is coerced on the way through.
                // Forward from the rebound local, whose Wasm type is `p.ty`'s —
                // what the coercion takes as its source.
                let parent_slots = ctor_slot_types(ctx, parent)?;
                let parent_param_tys = ctx.symbols.class_ctor_param_types(parent);
                emitter.instruction(Instruction::LocalGet(this_slot));
                if param_slots.len() != class.ctor_params.len() {
                    return Err(internal_failure(
                        "constructor parameters and their locals differ in number",
                    ));
                }
                for (i, (p, local)) in class.ctor_params.iter().zip(&param_slots).enumerate() {
                    emitter.instruction(Instruction::LocalGet(*local));
                    if let Some(slot) = parent_slots.get(i).copied() {
                        cast::emit_coerce_to_wasm_slot_with_rest(
                            &mut emitter,
                            ctx,
                            &p.ty,
                            slot,
                            parent_param_tys
                                .get(i)
                                .is_some_and(super::closure_coercions::is_rest_function),
                        )?;
                    }
                }
                emitter.instruction(Instruction::Call(parent_init));
            }
            crate::codegen::function_emitter::expr::emit_class_field_setup(
                &mut emitter,
                ctx,
                &class.mangled,
            )?;
        }
        emitter.build_with_lines()
    }

    /// `(export name, func index)` pairs for every class function a cross-package
    /// consumer may import: the entry constructor, the self-first ctor-init, and
    /// every method body. Restricted to classes the package actually exports
    /// (`is_exported`). Method bodies include private methods — Wasm-level
    /// visibility is wider than source so a cross-package subclass can fill its
    /// inherited vtable slots (docs/classes.md §2, §6). Generic methods are
    /// excluded (still emitted as stubs this slice).
    pub fn exported_funcs(
        &self,
        symbols: &SymbolTable,
        is_exported: impl Fn(&MangledName) -> bool,
    ) -> Result<Vec<(MangledName, u32)>, CompilerFailure> {
        let mut out: Vec<(MangledName, u32)> = Vec::new();
        for class in &self.classes {
            if !is_exported(&class.mangled) {
                continue;
            }
            out.push((
                crate::mangle::extend(&class.mangled, "constructor"),
                class.ctor_func_idx,
            ));
            out.push((
                crate::mangle::extend(&class.mangled, "constructor_init"),
                class.ctor_init_func_idx,
            ));
            for method in &class.own_methods {
                let idx = symbols
                    .class_method_func_idx(&class.mangled, &method.name)
                    .ok_or_else(|| internal_failure("a class method body was not allocated"))?;
                out.push((method_export_name(&class.mangled, &method.name), idx));
            }
        }
        Ok(out)
    }

    /// Each exported class's vtable-singleton global, for the export section —
    /// the class's nominal identity, imported by consumers for `instanceof`'s
    /// ref.eq comparison and as a local subclass's parent link.
    pub fn exported_vtable_globals(
        &self,
        symbols: &SymbolTable,
        is_exported: impl Fn(&MangledName) -> bool,
    ) -> Result<Vec<(MangledName, u32)>, CompilerFailure> {
        self.classes
            .iter()
            .filter(|class| is_exported(&class.mangled))
            .map(|class| {
                let global_idx = symbols
                    .class_vtable_global_idx(&class.mangled)
                    .ok_or_else(|| internal_failure("a class vtable global was not emitted"))?;
                Ok((vtable_global_export_name(&class.mangled), global_idx))
            })
            .collect()
    }

    /// Function indices that appear in a `ref.func` const-expr and so must be
    /// covered by the declarative element section.
    pub fn declared_funcs(&self, symbols: &SymbolTable) -> Vec<u32> {
        if self.classes.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<u32> = self.universal_stubs.to_vec();
        for class in &self.classes {
            // Every vtable slot funcref the vtable global stores — own bodies,
            // overrides, and inherited slots whose body lives on an ancestor
            // (possibly imported from another package).
            for vslot in &class.vtable_slots {
                if let Ok(active) = active_method_for_vtable_slot(&class.methods, vslot)
                    && let Ok(idx) = vtable_slot_func_idx(symbols, &active.owner, vslot)
                {
                    out.push(idx);
                }
            }
            // Method-closure adapters are `ref.func`'d in the constructor
            // prologue — one per payload slot, inherited ones included. The
            // dedup below absorbs the indices shared with an ancestor.
            for slot in class.payload_slots() {
                if let Some(idx) = symbols.class_method_adapter_func_idx(&class.mangled, &slot.name)
                {
                    out.push(idx);
                }
            }
            out.push(class.getter_func_idx);
            out.push(class.setter_func_idx);
            out.push(class.equals_func_idx);
            out.push(class.to_string_func_idx);
            out.push(class.to_json_func_idx);
            out.push(class.hash_func_idx);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Constructor field-setup steps for a class: parameter-property copies (in
/// constructor-param order) followed by own-field initializers (in declaration
/// order). Parameter-property fields are the auto-assigned own fields; their copy
/// reads the matching constructor param (init-fn local `position + 1`; self is 0).
///
/// Every non-abstract declared field without an initializer (other than a
/// parameter property or a bodyless optional method signature) contributes a
/// [`FieldSetup::Reset`], defining an own property holding `undefined` at field
/// setup time (`useDefineForClassFields: true`).
fn field_setup_steps(decl: &TypedClassDecl) -> Vec<FieldSetup> {
    let mut steps = Vec::new();
    if let Some(ctor) = &decl.constructor {
        for field in decl
            .fields
            .iter()
            .filter(|f| f.auto_assigned && !f.abstract_property)
        {
            if let Some(param) = ctor.params.iter().find(|p| p.name.name == field.name.name) {
                steps.push(FieldSetup::ParamCopy {
                    field: field.name.name.clone(),
                    param: Box::new(param.clone()),
                });
            }
        }
    }
    for field in &decl.fields {
        if field.abstract_property {
            continue;
        }
        if let Some(value) = field.initializer {
            steps.push(FieldSetup::Init {
                field: field.name.name.clone(),
                value,
            });
        } else if !field.auto_assigned && !field.method_signature {
            steps.push(FieldSetup::Reset {
                field: field.name.name.clone(),
            });
        }
    }
    steps
}

/// Whether `slots` carries a prototype method or accessor half for property
/// `name`. Shared by local and imported class layout builders so both agree on
/// which subclass fields shadow an ancestor prototype member.
pub(crate) fn has_prototype_member<'a>(
    slots: impl IntoIterator<Item = (&'a str, Option<crate::AccessorKind>)>,
    name: &str,
) -> bool {
    let getter = accessor_getter_name(name);
    let setter = accessor_setter_name(name);
    slots.into_iter().any(|(slot_name, accessor)| {
        (accessor.is_none() && slot_name == name)
            || (accessor == Some(crate::AccessorKind::Get) && slot_name == getter)
            || (accessor == Some(crate::AccessorKind::Set) && slot_name == setter)
    })
}

/// Complementary accessor halves absent on a class because it declared only one
/// half of the descriptor, returned in deterministic ABI order (missing setters
/// first, then missing getters, sorted by property name).
pub(crate) fn unpaired_accessor_halves<'a>(
    accessors: impl IntoIterator<Item = (&'a str, crate::AccessorKind)>,
) -> Vec<(&'a str, crate::AccessorKind)> {
    let mut own_getters: BTreeSet<&'a str> = BTreeSet::new();
    let mut own_setters: BTreeSet<&'a str> = BTreeSet::new();
    for (name, kind) in accessors {
        match kind {
            crate::AccessorKind::Get => {
                own_getters.insert(name);
            }
            crate::AccessorKind::Set => {
                own_setters.insert(name);
            }
        }
    }
    let mut missing = Vec::new();
    for prop in &own_getters {
        if !own_setters.contains(prop) {
            missing.push((*prop, crate::AccessorKind::Set));
        }
    }
    for prop in &own_setters {
        if !own_getters.contains(prop) {
            missing.push((*prop, crate::AccessorKind::Get));
        }
    }
    missing
}

/// Vtable field of the method in class slot `slot`, after the universal slots
/// and parent link.
pub(crate) fn method_vtable_slot(slot: usize) -> Result<u32, CompilerFailure> {
    VTABLE_METHOD_SLOT_BASE
        .checked_add(wasm_u32(slot)?)
        .ok_or_else(|| internal_failure("a class has too many vtable slots"))
}

/// Guard payload slots: one guard per named slot plus its receiver marker, for
/// each class level from this one to the root.
pub(super) fn guard_slot_count(
    inheritance_depth: u32,
    named_len: u32,
) -> Result<u32, CompilerFailure> {
    inheritance_depth
        .checked_add(1)
        .zip(named_len.checked_add(1))
        .and_then(|(levels, per_level)| levels.checked_mul(per_level))
        .ok_or_else(|| internal_failure("a class guard payload is too large"))
}

fn class_decl<'a>(
    by_mangled: &BTreeMap<&MangledName, &'a TypedClassDecl>,
    mangled: &MangledName,
) -> Result<&'a TypedClassDecl, CompilerFailure> {
    by_mangled
        .get(mangled)
        .copied()
        .ok_or_else(|| internal_failure("class order names an undeclared class"))
}

/// Export/linker field name of a class's vtable-singleton global. The space in
/// the suffix keeps it out of the member namespace (same trick as
/// `get foo`/`set foo`), so no user method can collide with it.
pub(crate) fn vtable_global_export_name(mangled: &MangledName) -> MangledName {
    crate::mangle::extend(mangled, "vtable global")
}

/// Export/linker name of a user/package class method body, kept in its own
/// `#method#` segment so methods named `constructor`, `constructor_init`,
/// `static`, or `vtable global` never collide with other class exports.
pub(crate) fn method_export_name(class: &MangledName, name: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::extend(class, "method"), name)
}

/// Internal name of the vtable method an accessor property's getter lowers to.
/// The space keeps it disjoint from any user identifier, so it never collides
/// with a real method; it is also the runtime key under which the getter closure
/// is stored in the object payload. Codegen-only — not a mangled symbol name.
pub(crate) fn accessor_getter_name(prop: &str) -> String {
    format!("get {prop}")
}

/// Internal name of the vtable method an accessor property's setter lowers to.
pub(crate) fn accessor_setter_name(prop: &str) -> String {
    format!("set {prop}")
}

/// The closure shape an accessor's payload slot holds: a getter takes no
/// argument and returns the property (never `void`), a setter takes one and
/// returns nothing. Producer (`analysis::note_shaped_property_access`, which
/// collects the sig) and consumer (`emit_accessor_slot_present`, which looks up
/// its struct index) must agree exactly, so they read it from here.
pub(crate) fn accessor_closure_sig(kind: crate::AccessorKind) -> ClosureSig {
    match kind {
        crate::AccessorKind::Get => ClosureSig {
            arity: 0,
            is_void: false,
        },
        crate::AccessorKind::Set => ClosureSig {
            arity: 1,
            is_void: true,
        },
    }
}

/// Whether an own data field redeclares one already in the inherited prefix —
/// a shadow, so it reuses the parent's slot rather than appending a second one.
/// The slot has to stay at the *parent's* index: a child's data region is a
/// prefix-compatible extension of its parent's, which is what lets a
/// parent-typed receiver read a child instance at all.
///
/// Both layout builders must agree on this rule, or the same class gets
/// different slot numbers on the two sides of a package boundary. This is the
/// `imported_classes` reconstruction's copy; [`ClassPlan::collect`] answers the
/// same question with `fields.iter_mut().find(…)`, because it also needs the
/// slot itself to carry the redeclaration's narrowing guard across.
pub(crate) fn shadows_inherited_field<'a>(
    inherited: impl IntoIterator<Item = &'a str>,
    name: &str,
) -> bool {
    inherited.into_iter().any(|f| f == name)
}

/// Internal getter/setter methods synthesized from a class's accessors. These
/// reuse the ordinary method machinery (vtable slots, closures, bodies, dynamic
/// dispatch) but exist only inside codegen — never in the typed AST or
/// `PackageDeclaration`. Their names (`get <p>` / `set <p>`) are the runtime ABI
/// key under which the getter/setter closure is stored in the object payload.
///
/// Each comes with its backtrace name, `get C.x` / `set C.x`. It is built here
/// rather than parsed back out of the internal name, which a method with a
/// string-literal key such as `"get x"()` can share.
fn accessor_methods(
    decl: &TypedClassDecl,
) -> Vec<(crate::TypedClassMethod, String, crate::AccessorKind)> {
    decl.accessors
        .iter()
        .map(|acc| {
            let (kind, accessor_kind, name, params, return_type) = match acc {
                crate::TypedClassAccessor::Getter { name, ret_ty, .. } => (
                    "get",
                    crate::AccessorKind::Get,
                    accessor_getter_name(&name.name),
                    Vec::new(),
                    ret_ty.clone(),
                ),
                crate::TypedClassAccessor::Setter { name, param, .. } => (
                    "set",
                    crate::AccessorKind::Set,
                    accessor_setter_name(&name.name),
                    vec![param.clone()],
                    crate::Type::Void,
                ),
            };
            let property = super::private_names::source_name(&acc.name().name, acc.private_name());
            let frame_name = format!("{kind} {}.{property}", decl.name.name);
            let method = crate::TypedClassMethod {
                name: crate::Ident {
                    name,
                    span: acc.name().span,
                },
                generics: Default::default(),
                params,
                return_type,
                body: acc.body(),
                visibility: acc.visibility(),
                doc: None,
                private_name: acc.private_name(),
                abstract_member: acc.abstract_member(),
            };
            (method, frame_name, accessor_kind)
        })
        .collect()
}

/// `inherited` with the privacy of `decl`'s own payload names added: a
/// private name's (`#x`, `#m`, `get #p`) is internal, a TypeScript `private`
/// field's or accessor's is private.
fn with_own_privacy(
    decl: &TypedClassDecl,
    mut inherited: BTreeMap<String, Privacy>,
) -> BTreeMap<String, Privacy> {
    for field in decl.fields.iter().filter(|field| !field.abstract_property) {
        if let Some(privacy) = Privacy::of_property(field.private_name, field.visibility) {
            inherited.insert(field.name.name.clone(), privacy);
        }
    }
    for accessor in &decl.accessors {
        if let Some(privacy) = Privacy::of_property(accessor.private_name(), accessor.visibility())
        {
            inherited.insert(accessor_getter_name(&accessor.name().name), privacy);
            inherited.insert(accessor_setter_name(&accessor.name().name), privacy);
        }
    }
    for method in decl.methods.iter().filter(|method| method.private_name) {
        inherited.insert(method.name.name.clone(), Privacy::Internal);
    }
    inherited
}

/// Refuses an own member of `decl` named like a slot the class or an ancestor
/// hides: a private name's storage key or a built-in's internal slot
/// (`[[MapData]]`). Codegen keys members by name, so the member would share
/// that slot.
fn check_no_member_claims_a_hidden_slot(
    decl: &TypedClassDecl,
    inherited_fields: &[FieldLayout],
    privacy: &BTreeMap<String, Privacy>,
) -> Result<(), CompilerFailure> {
    let hidden = |name: &str| {
        inherited_fields
            .iter()
            .any(|field| field.internal && field.name == name)
            || privacy.get(name) == Some(&Privacy::Internal)
    };
    let fields = decl
        .fields
        .iter()
        .filter(|field| !field.private_name)
        .map(|field| (&field.name, field.name.name.clone()));
    let methods = decl
        .methods
        .iter()
        .filter(|method| !method.private_name)
        .map(|method| (&method.name, method.name.name.clone()));
    let accessors = decl
        .accessors
        .iter()
        .filter(|accessor| !accessor.private_name())
        .map(|accessor| (accessor.name(), accessor_slot_name(accessor)));
    for (name, slot) in fields.chain(methods).chain(accessors) {
        if hidden(&slot) {
            return Err(CompilerFailure::Limit {
                stage: crate::compiler_error::CompilerStage::Codegen,
                span: Some(name.span),
                message: format!(
                    "the member `{}` of the class `{}` has the name a private name's slot or an internal slot is stored under",
                    name.name, decl.name.name
                ),
                help: vec!["rename the member".into()],
            });
        }
    }
    Ok(())
}

/// The payload name of an accessor half: `get x` or `set x`.
fn accessor_slot_name(accessor: &crate::TypedClassAccessor) -> String {
    match accessor {
        crate::TypedClassAccessor::Getter { name, .. } => accessor_getter_name(&name.name),
        crate::TypedClassAccessor::Setter { name, .. } => accessor_setter_name(&name.name),
    }
}

/// A method overriding an inherited optional method (`f?(): T;`, a data
/// field) also fills that field, so a read through the ancestor's type sees the
/// override. The field gets the same closure as the method's payload slot.
fn emit_fill_optional_method(
    emitter: &mut crate::codegen::function_emitter::FunctionEmitter<'_>,
    (this_slot, struct_type_index): (u32, u32),
    object_fields: u32,
    method_slot: u32,
    field_slot: u32,
) {
    let payload = |emitter: &mut crate::codegen::function_emitter::FunctionEmitter<'_>| {
        emitter.instruction(Instruction::LocalGet(this_slot));
        emitter.instruction(Instruction::StructGet {
            struct_type_index,
            field_index: 2,
        });
    };
    payload(emitter);
    emitter.instruction(Instruction::I32Const(field_slot.cast_signed()));
    payload(emitter);
    emitter.instruction(Instruction::I32Const(method_slot.cast_signed()));
    emitter.instruction(Instruction::ArrayGet(object_fields));
    emitter.instruction(Instruction::ArraySet(object_fields));
}

fn slot_closure_sig(
    slot: &MethodSlot,
) -> Result<crate::codegen::closures::ClosureSig, crate::compiler_error::CompilerFailure> {
    let sig = crate::Type::Function {
        generics: Default::default(),
        params: slot.param_tys.clone(),
        ret: Box::new(slot.ret_ty.clone()),
        predicate: None,
        optional: 0,
        has_rest: false,
    };
    crate::codegen::closures::classify(&sig)
}

#[derive(Clone)]
struct SlotDraft {
    name: String,
    owner: MangledName,
    param_tys: Vec<crate::Type>,
    argument_metadata: Option<String>,
    ret_ty: crate::Type,
    generic: bool,
    accessor: Option<crate::AccessorKind>,
    absent: bool,
}

/// A class's resolved fields, method slots, own methods, field setup, and
/// abstract properties during the inheritance-folding pass in [`ClassPlan::collect`].
struct ResolvedLayout {
    fields: Vec<FieldLayout>,
    methods: Vec<SlotDraft>,
    own_methods: Vec<OwnMethod>,
    abstract_redeclarations: Vec<AbstractRedeclaration>,
    field_setup: Vec<FieldSetup>,
    abstract_fields: BTreeSet<String>,
    abstract_narrowing_checks: BTreeMap<String, crate::FieldNarrowingCheck>,
    abstract_declared_types: BTreeMap<String, crate::Type>,
}

#[derive(Default)]
struct ParentPrefix {
    fields: Vec<FieldLayout>,
    methods: Vec<SlotDraft>,
    abstract_fields: BTreeSet<String>,
    abstract_narrowing_checks: BTreeMap<String, crate::FieldNarrowingCheck>,
    abstract_declared_types: BTreeMap<String, crate::Type>,
}

/// The inherited field, method-slot, and abstract-field prefix of a class whose
/// parent is `parent`: a local class laid out earlier in topological order, or
/// an imported one reconstructed before local classes.
fn parent_prefix(
    parent: &MangledName,
    layouts: &BTreeMap<MangledName, ResolvedLayout>,
    imported: &BTreeMap<MangledName, ImportedClassLayout>,
) -> Result<ParentPrefix, CompilerFailure> {
    if let Some(resolved) = layouts.get(parent) {
        return Ok(ParentPrefix {
            fields: resolved.fields.clone(),
            methods: resolved.methods.clone(),
            abstract_fields: resolved.abstract_fields.clone(),
            abstract_narrowing_checks: resolved.abstract_narrowing_checks.clone(),
            abstract_declared_types: resolved.abstract_declared_types.clone(),
        });
    }
    let layout = imported
        .get(parent)
        .ok_or_else(|| unavailable_parent(parent))?;
    let fields = layout
        .fields
        .iter()
        .map(|name| FieldLayout {
            name: name.clone(),
            optional: layout.optional_fields.contains(name),
            over_prototype: layout.over_prototype_fields.contains(name),
            starts_absent: layout.starts_absent_fields.contains(name),
            internal: layout.internal_slots.contains(name),
            narrowing_check: layout.narrowing_checks.get(name).cloned().map(Box::new),
            declared_ty: layout.field_types.get(name).cloned(),
        })
        .collect();
    let methods = layout
        .methods
        .iter()
        .map(|s| SlotDraft {
            name: s.name.clone(),
            owner: s.owner.clone(),
            param_tys: s.param_tys.clone(),
            argument_metadata: s.argument_metadata.clone(),
            ret_ty: s.ret_ty.clone(),
            generic: s.generic,
            accessor: s.accessor,
            absent: s.absent,
        })
        .collect();
    let abstract_narrowing_checks = layout
        .abstract_fields
        .iter()
        .filter_map(|name| {
            layout
                .narrowing_checks
                .get(name)
                .map(|check| (name.clone(), check.clone()))
        })
        .collect();
    let abstract_declared_types = layout
        .abstract_fields
        .iter()
        .filter_map(|name| {
            layout
                .field_types
                .get(name)
                .map(|ty| (name.clone(), ty.clone()))
        })
        .collect();
    Ok(ParentPrefix {
        fields,
        methods,
        abstract_fields: layout.abstract_fields.clone(),
        abstract_narrowing_checks,
        abstract_declared_types,
    })
}

fn unavailable_parent(parent: &MangledName) -> CompilerFailure {
    internal_failure(format!(
        "parent class `{parent}` was not laid out before its subclass"
    ))
}

/// Extend `slots` (inherited from the parent class, if any) with `own`
/// methods/accessors declared on a class, emitting a new standalone Wasm
/// function type whenever a method originates here or an override changes
/// [`MethodSlotAbi::same_convention`]. Shared by local and imported classes so
/// both assign identical vtable layouts across package boundaries.
pub(crate) fn extend_vtable_slots(
    slots: &mut Vec<VtableSlot>,
    own: &[OwnSlotCandidate<'_>],
    intrinsics: IntrinsicTypeIndices,
    symbols: &SymbolTable,
    types: &mut TypeSection,
    next_type_idx: &mut u32,
    describe_method: impl Fn(&str) -> String,
) -> Result<(), CompilerFailure> {
    let erased_param = symbols.value_type(&crate::Type::Unknown)?;
    for candidate in own {
        let name = candidate.name.as_ref();
        let inherited = slots
            .iter()
            .find(|s| s.active && s.name == name && s.accessor == candidate.accessor)
            .map(|s| (s.abi.ret, s.abi.ret_rest_function, s.abi.types));
        let abi = if let Some((origin_ret, origin_ret_rest, active_types)) = inherited {
            let abi = MethodSlotAbi {
                params: vec![erased_param; candidate.arity],
                rest_function_params: Vec::new(),
                has_rest: candidate.has_rest,
                has_non_rest_overload: false,
                ret: origin_ret,
                ret_rest_function: origin_ret_rest,
                types: active_types || candidate.generic,
            };
            for slot in slots
                .iter_mut()
                .filter(|s| s.name == name && s.accessor == candidate.accessor)
            {
                slot.active = false;
            }
            if let Some(reused) = slots.iter_mut().find(|s| {
                s.name == name && s.accessor == candidate.accessor && s.abi.same_convention(&abi)
            }) {
                reused.active = true;
                continue;
            }
            abi
        } else {
            // Getter vtable slots always return a boxed `(ref null $Object)` so
            // a subclass that redeclares only the setter can override the slot
            // with an absent-getter returning `undefined`.
            let results = if candidate.accessor == Some(crate::AccessorKind::Get) {
                vec![erased_param]
            } else {
                symbols.slot_wasm_result(candidate.ret_ty)?
            };
            MethodSlotAbi {
                params: vec![erased_param; candidate.arity],
                rest_function_params: Vec::new(),
                has_rest: candidate.has_rest,
                has_non_rest_overload: false,
                ret: results.first().copied(),
                ret_rest_function: candidate.accessor != Some(crate::AccessorKind::Get)
                    && super::closure_coercions::is_rest_function(candidate.ret_ty),
                types: candidate.generic,
            }
        };
        let sig_idx =
            emit_method_slot_fn_type(&abi, intrinsics, symbols, types, next_type_idx, || {
                describe_method(name)
            })?;
        slots.push(VtableSlot {
            name: name.to_owned(),
            accessor: candidate.accessor,
            sig_idx,
            abi,
            active: true,
        });
    }
    Ok(())
}

fn emit_method_slot_fn_type(
    abi: &MethodSlotAbi,
    intrinsics: IntrinsicTypeIndices,
    symbols: &SymbolTable,
    types: &mut TypeSection,
    next_type_idx: &mut u32,
    describe: impl FnOnce() -> String,
) -> Result<u32, CompilerFailure> {
    let mut wasm_params = Vec::with_capacity(1 + abi.params.len() + usize::from(abi.types));
    wasm_params.push(ref_to(intrinsics.object));
    wasm_params.extend_from_slice(&abi.params);
    if abi.types {
        wasm_params.push(super::generic_binding::types_value_type(symbols)?);
    }
    super::check_function_parameters(describe, &wasm_params)?;
    let sig_idx = next_index(next_type_idx)?;
    types.ty().function(wasm_params, abi.ret);
    Ok(sig_idx)
}

fn active_method_for_vtable_slot<'a>(
    methods: &'a [MethodSlot],
    vslot: &VtableSlot,
) -> Result<&'a MethodSlot, CompilerFailure> {
    methods
        .iter()
        .find(|m| m.name == vslot.name && m.accessor == vslot.accessor)
        .ok_or_else(|| internal_failure("a class vtable slot has no active method entry"))
}

fn vtable_thunk_key(owner: &MangledName, vslot: &VtableSlot) -> VtableThunkKey {
    VtableThunkKey {
        owner: owner.clone(),
        method: vslot.name.clone(),
        accessor: vslot.accessor,
        arity: vslot.abi.params.len(),
        has_rest: vslot.abi.has_rest,
        types: vslot.abi.types,
    }
}

/// Whether `vslot` is the slot the owner's body was emitted at, so it holds
/// that body. Any other slot holds a thunk adapting its calling convention to
/// the body's: an ancestor's slot an override left behind, or a slot an
/// abstract redeclaration added over an inherited body.
fn holds_owner_body(symbols: &SymbolTable, owner: &MangledName, vslot: &VtableSlot) -> bool {
    symbols.class_method_sig(owner, &vslot.name) == Some(vslot.sig_idx)
}

fn vtable_slot_func_idx(
    symbols: &SymbolTable,
    owner: &MangledName,
    vslot: &VtableSlot,
) -> Result<u32, CompilerFailure> {
    if holds_owner_body(symbols, owner, vslot) {
        return symbols
            .class_method_func_idx(owner, &vslot.name)
            .ok_or_else(|| internal_failure("a class method body was not allocated"));
    }
    symbols
        .class_vtable_thunk_func_idx(&vtable_thunk_key(owner, vslot))
        .ok_or_else(|| internal_failure("a class vtable slot thunk was not allocated"))
}

/// Adapts a call arriving through a vtable slot `vslot` that isn't the body's
/// own (an inherited slot typed at an ancestor's parameter list, or one an
/// abstract redeclaration added) to the active method owner's body:
/// fills omitted trailing parameters with `undefined` (triggering the override's
/// defaults), packs or unpacks rest `$Array` arguments, and forwards `$types`.
fn emit_vtable_slot_thunk(
    class: &ClassLayout,
    vslot: &VtableSlot,
    ctx: &CodegenCtx<'_>,
) -> Result<Function, CompilerFailure> {
    let owner = &active_method_for_vtable_slot(&class.methods, vslot)?.owner;
    let intrinsics = ctx
        .symbols
        .intrinsic_type_indices()
        .ok_or_else(|| internal_failure("intrinsic types are not declared"))?;
    let target_func = ctx
        .symbols
        .class_method_func_idx(owner, &vslot.name)
        .ok_or_else(|| internal_failure("method body func allocated or imported"))?;
    let owner_abi = ctx
        .symbols
        .class_method_abi(owner, &vslot.name)
        .ok_or_else(|| internal_failure("class method slot ABI is not registered"))?;
    if owner_abi.ret != vslot.abi.ret {
        return Err(internal_failure(
            "class vtable thunk return type differs from target method",
        ));
    }
    let undefined_global = ctx
        .symbols
        .prelude_global_idx(crate::runtime::prelude::undefined::GLOBAL_NAME)
        .ok_or_else(|| internal_failure("undefined global is not imported"))?;

    let slot_arity = vslot.abi.params.len();
    let slot_has_rest = vslot.abi.has_rest;
    let slot_fixed = if slot_has_rest {
        slot_arity
            .checked_sub(1)
            .ok_or_else(|| internal_failure("rest vtable slot has zero parameters"))?
    } else {
        slot_arity
    };
    let own_arity = owner_abi.params.len();
    let own_has_rest = owner_abi.has_rest;
    let own_fixed = if own_has_rest {
        own_arity
            .checked_sub(1)
            .ok_or_else(|| internal_failure("rest class method has zero parameters"))?
    } else {
        own_arity
    };
    let array_vtable = if own_has_rest {
        Some(
            ctx.symbols
                .prelude_global_idx("array_vtable")
                .ok_or_else(|| internal_failure("array_vtable global is not imported"))?,
        )
    } else {
        None
    };

    let object_ref_null = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.object),
    });
    let raw_array_null = ValType::Ref(RefType {
        nullable: true,
        heap_type: HeapType::Concrete(intrinsics.raw_array),
    });

    let first_local = wasm_u32(slot_arity)?
        .checked_add(1 + u32::from(vslot.abi.types))
        .ok_or_else(|| internal_failure("vtable thunk local index overflow"))?;
    let locals = if slot_has_rest {
        let mut decls = vec![(1, raw_array_null), (1, ValType::I32)];
        if own_has_rest {
            decls.push((1, raw_array_null));
            decls.push((1, ValType::I32));
        }
        decls
    } else {
        Vec::new()
    };
    let local_count: usize = locals.iter().map(|(n, _)| *n as usize).sum();
    let param_count = slot_arity
        .saturating_add(1)
        .saturating_add(usize::from(vslot.abi.types));
    let max_operands = own_fixed
        .max(slot_fixed)
        .saturating_add(usize::from(own_has_rest))
        .saturating_add(6);
    let mut f = Function::new(locals);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(
        &mut f,
        ctx.symbols,
        param_count,
        local_count,
        max_operands,
    );

    if slot_has_rest {
        let slot_raw = first_local;
        let slot_len = first_local + 1;
        let rest_param = parameter_local(slot_fixed)?;
        f.instruction(&Instruction::LocalGet(rest_param));
        f.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.array,
        )));
        f.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.array,
            field_index: 1,
        });
        f.instruction(&Instruction::LocalSet(slot_raw));
        f.instruction(&Instruction::LocalGet(rest_param));
        f.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
            intrinsics.array,
        )));
        f.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.array,
            field_index: 2,
        });
        f.instruction(&Instruction::LocalSet(slot_len));

        if own_has_rest {
            let out_raw = first_local + 2;
            let out_len = first_local + 3;
            if own_fixed <= slot_fixed {
                let prefix = wasm_u32(slot_fixed - own_fixed)?;
                f.instruction(&Instruction::I32Const(prefix.cast_signed()));
                f.instruction(&Instruction::LocalGet(slot_len));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::LocalTee(out_len));
                f.instruction(&Instruction::ArrayNewDefault(intrinsics.raw_array));
                f.instruction(&Instruction::LocalSet(out_raw));
                for (dst_idx, k) in (own_fixed..slot_fixed).enumerate() {
                    f.instruction(&Instruction::LocalGet(out_raw));
                    f.instruction(&Instruction::RefAsNonNull);
                    f.instruction(&Instruction::I32Const(wasm_u32(dst_idx)?.cast_signed()));
                    f.instruction(&Instruction::LocalGet(parameter_local(k)?));
                    f.instruction(&Instruction::ArraySet(intrinsics.raw_array));
                }
                f.instruction(&Instruction::LocalGet(out_raw));
                f.instruction(&Instruction::RefAsNonNull);
                f.instruction(&Instruction::I32Const(prefix.cast_signed()));
                f.instruction(&Instruction::LocalGet(slot_raw));
                f.instruction(&Instruction::RefAsNonNull);
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::LocalGet(slot_len));
                f.instruction(&Instruction::ArrayCopy {
                    array_type_index_dst: intrinsics.raw_array,
                    array_type_index_src: intrinsics.raw_array,
                });
            } else {
                let consumed = wasm_u32(own_fixed - slot_fixed)?.cast_signed();
                f.instruction(&Instruction::LocalGet(slot_len));
                f.instruction(&Instruction::I32Const(consumed));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                f.instruction(&Instruction::LocalGet(slot_len));
                f.instruction(&Instruction::I32Const(consumed));
                f.instruction(&Instruction::I32Sub);
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalTee(out_len));
                f.instruction(&Instruction::ArrayNewDefault(intrinsics.raw_array));
                f.instruction(&Instruction::LocalSet(out_raw));

                f.instruction(&Instruction::LocalGet(out_len));
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(out_raw));
                f.instruction(&Instruction::RefAsNonNull);
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::LocalGet(slot_raw));
                f.instruction(&Instruction::RefAsNonNull);
                f.instruction(&Instruction::I32Const(consumed));
                f.instruction(&Instruction::LocalGet(out_len));
                f.instruction(&Instruction::ArrayCopy {
                    array_type_index_dst: intrinsics.raw_array,
                    array_type_index_src: intrinsics.raw_array,
                });
                f.instruction(&Instruction::End);
            }
        }

        f.instruction(&Instruction::LocalGet(0));
        for i in 0..own_fixed {
            if i < slot_fixed {
                f.instruction(&Instruction::LocalGet(parameter_local(i)?));
            } else {
                let offset = wasm_u32(i - slot_fixed)?.cast_signed();
                f.instruction(&Instruction::I32Const(offset));
                f.instruction(&Instruction::LocalGet(slot_len));
                f.instruction(&Instruction::I32LtS);
                f.instruction(&Instruction::If(BlockType::Result(object_ref_null)));
                f.instruction(&Instruction::LocalGet(slot_raw));
                f.instruction(&Instruction::RefAsNonNull);
                f.instruction(&Instruction::I32Const(offset));
                f.instruction(&Instruction::ArrayGet(intrinsics.raw_array));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::GlobalGet(undefined_global));
                f.instruction(&Instruction::End);
            }
        }
        if let Some(array_vtable) = array_vtable {
            let out_raw = first_local + 2;
            let out_len = first_local + 3;
            f.instruction(&Instruction::GlobalGet(array_vtable));
            f.instruction(&Instruction::LocalGet(out_raw));
            f.instruction(&Instruction::RefAsNonNull);
            f.instruction(&Instruction::LocalGet(out_len));
            f.instruction(&Instruction::StructNew(intrinsics.array));
        }
    } else {
        f.instruction(&Instruction::LocalGet(0));
        for i in 0..own_fixed {
            if i < slot_fixed {
                f.instruction(&Instruction::LocalGet(parameter_local(i)?));
            } else {
                f.instruction(&Instruction::GlobalGet(undefined_global));
            }
        }
        if let Some(array_vtable) = array_vtable {
            let tail_count = slot_fixed.saturating_sub(own_fixed);
            let tail_u32 = wasm_u32(tail_count)?;
            f.instruction(&Instruction::GlobalGet(array_vtable));
            for i in own_fixed..slot_fixed {
                f.instruction(&Instruction::LocalGet(parameter_local(i)?));
            }
            f.instruction(&Instruction::ArrayNewFixed {
                array_type_index: intrinsics.raw_array,
                array_size: tail_u32,
            });
            f.instruction(&Instruction::I32Const(tail_u32.cast_signed()));
            f.instruction(&Instruction::StructNew(intrinsics.array));
        }
    }

    if owner_abi.types {
        if vslot.abi.types {
            f.instruction(&Instruction::LocalGet(parameter_local(slot_arity)?));
        } else {
            f.instruction(&Instruction::RefNull(HeapType::Concrete(
                intrinsics.object_fields,
            )));
        }
    }
    f.instruction(&Instruction::Call(target_func));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut f);
    }
    f.instruction(&Instruction::End);
    super::check_generated_body(&f, &vslot.name, || format!("the class `{}`", class.name))?;
    Ok(f)
}

/// Topological order of classes by `extends` (parents before children). Classes
/// whose parent is not in this module (cross-package) are treated as roots.
/// Chains are walked iteratively; a cycle is an internal failure because
/// inference rejects cyclic hierarchies.
fn topo_order(
    by_mangled: &BTreeMap<&MangledName, &TypedClassDecl>,
) -> Result<Vec<MangledName>, CompilerFailure> {
    let mut visited: BTreeSet<&MangledName> = BTreeSet::new();
    let mut out: Vec<MangledName> = Vec::new();
    for &start in by_mangled.keys() {
        let mut chain: Vec<&MangledName> = Vec::new();
        let mut next = Some(start);
        while let Some(mangled) = next {
            if visited.contains(mangled) {
                break;
            }
            let Some(decl) = by_mangled.get(mangled) else {
                break;
            };
            if chain.contains(&mangled) {
                return Err(internal_failure("class inheritance is cyclic"));
            }
            chain.push(mangled);
            next = decl.parent();
        }
        for mangled in chain.into_iter().rev() {
            visited.insert(mangled);
            out.push(mangled.clone());
        }
    }
    Ok(out)
}

/// The Wasm type of a body's parameter `i` — the recorded slot's, not the
/// declaration's own: an override shares the signature of the ancestor that
/// introduced the slot, and a constructor's signature erases class types so
/// producer and cross-package consumer agree.
fn slot_param_type(
    ctx: &CodegenCtx<'_>,
    slot_types: &[ValType],
    i: usize,
    p: &crate::TypedParam,
) -> Result<ValType, crate::compiler_error::CompilerFailure> {
    Ok(match slot_types.get(i) {
        Some(ty) => *ty,
        None => ctx.symbols.slot_value_type(&p.ty)?,
    })
}

/// The constructor parameter slots recorded when the class's ctor fn-types were
/// emitted — the same signature the entry ctor, the init fn, and every call site
/// must agree on. Local and imported classes both record it before any body is
/// emitted.
fn ctor_slot_types(
    ctx: &CodegenCtx<'_>,
    class: &MangledName,
) -> Result<Vec<ValType>, CompilerFailure> {
    ctx.symbols
        .class_ctor_abi(class)
        .map(<[ValType]>::to_vec)
        .ok_or_else(|| {
            internal_failure(format!(
                "class `{class}` has no recorded constructor signature"
            ))
        })
}

/// Named Wasm parameters for a method or constructor body, at their slot types.
fn slot_params(
    ctx: &CodegenCtx<'_>,
    params: &[crate::TypedParam],
    slot_types: &[ValType],
) -> Result<Vec<(crate::Ident, ValType)>, crate::compiler_error::CompilerFailure> {
    params
        .iter()
        .enumerate()
        .map(|(i, p)| Ok((p.name.clone(), slot_param_type(ctx, slot_types, i, p)?)))
        .collect::<Result<_, crate::compiler_error::CompilerFailure>>()
}

/// Unbox every param whose slot is erased but whose declared type is concrete
/// (an override of a generic method, a class-typed constructor param) into a
/// shadow local, and rebind the name to it so the body reads its own type.
/// Returns the local index backing each parameter, for the boxed-param
/// prologue. Every body this serves is self-first, so parameter `i` is local
/// `i + 1`.
fn rebind_erased_params(
    emitter: &mut FunctionEmitter<'_>,
    ctx: &CodegenCtx<'_>,
    params: &[crate::TypedParam],
    slot_types: &[ValType],
) -> Result<Vec<u32>, crate::compiler_error::CompilerFailure> {
    let mut param_slots = Vec::with_capacity(params.len());
    for (i, p) in params.iter().enumerate() {
        let param_local = parameter_local(i)?;
        let own_vt = ctx.symbols.value_type(&p.ty)?;
        if slot_param_type(ctx, slot_types, i, p)? == own_vt {
            param_slots.push(param_local);
            continue;
        }
        let shadow = emitter.add_anonymous_local(own_vt)?;
        emitter.instruction(Instruction::LocalGet(param_local));
        crate::codegen::cast_check::emit_checked_parameter_cast_on_stack(
            emitter,
            ctx,
            &crate::Type::Unknown,
            &p.ty,
        )?;
        emitter.instruction(Instruction::LocalSet(shadow));
        emitter.rebind_in_innermost_scope(&p.name.name, shadow, own_vt)?;
        param_slots.push(shadow);
    }
    Ok(param_slots)
}

fn stub_body() -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f
}

/// The built-in collection classes, whose checks validate their entries.
pub(crate) const BUILTIN_COLLECTIONS: [&str; 2] = ["Map", "Set"];

/// A prelude class identified structurally so namespaced entries (`Temporal.*`)
/// compose with [`crate::mangle::extend`] instead of embedding `#` in one segment.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PreludeClass {
    Root(&'static str),
    Member(&'static str, &'static str),
}

impl PreludeClass {
    pub(crate) fn mangled(self) -> MangledName {
        match self {
            Self::Root(name) => crate::mangle::prelude(name),
            Self::Member(parent, child) => {
                crate::mangle::extend(&crate::mangle::prelude(parent), child)
            }
        }
    }

    pub(crate) fn class_ref(self) -> crate::Type {
        match self {
            Self::Root(name) => crate::Type::prelude_class(name, Vec::new()),
            Self::Member(_, child) => {
                crate::Type::class_ref(crate::Package::prelude(), child, self.mangled(), Vec::new())
            }
        }
    }
}

/// The prelude classes the host implements (`runtime::host_class`). Their
/// state is an internal slot, not data fields, so a script subclass inherits
/// their universal slots rather than the structural ones, and their getters
/// (`Map#size`, `RegExp#source`, `Temporal.PlainDate#year`), which nothing
/// can shadow, are read through the vtable.
pub(crate) const HOST_CLASSES: [PreludeClass; 13] = [
    PreludeClass::Root("Map"),
    PreludeClass::Root("Set"),
    PreludeClass::Root("RegExp"),
    PreludeClass::Root("TextEncoder"),
    PreludeClass::Root("TextDecoder"),
    PreludeClass::Member("Temporal", "Instant"),
    PreludeClass::Member("Temporal", "Duration"),
    PreludeClass::Member("Temporal", "ZonedDateTime"),
    PreludeClass::Member("Temporal", "PlainDate"),
    PreludeClass::Member("Temporal", "PlainTime"),
    PreludeClass::Member("Temporal", "PlainDateTime"),
    PreludeClass::Member("Temporal", "PlainYearMonth"),
    PreludeClass::Member("Temporal", "PlainMonthDay"),
];

/// The prelude class among `candidates` that the class with struct
/// `struct_idx` is or extends.
pub(crate) fn prelude_ancestor(
    symbols: &SymbolTable,
    struct_idx: u32,
    candidates: &[PreludeClass],
) -> Option<MangledName> {
    candidates
        .iter()
        .map(|candidate| candidate.mangled())
        .find(|ancestor| {
            symbols
                .class_struct_type_idx(ancestor)
                .is_some_and(|ancestor_idx| {
                    symbols.ref_fits_slot(
                        RefType {
                            nullable: false,
                            heap_type: HeapType::Concrete(struct_idx),
                        },
                        RefType {
                            nullable: false,
                            heap_type: HeapType::Concrete(ancestor_idx),
                        },
                    )
                })
        })
}

/// A universal slot body that calls the same slot of `ancestor`'s vtable.
fn emit_ancestor_slot_body(
    symbols: &SymbolTable,
    intrinsics: IntrinsicTypeIndices,
    ancestor: &MangledName,
    slot: u32,
    arity: u32,
    slot_fn_type: u32,
) -> Result<Function, CompilerFailure> {
    let vtable = symbols.class_vtable_global_idx(ancestor).ok_or_else(|| {
        internal_failure(format!(
            "the vtable of `{ancestor}` is not imported for its subclass"
        ))
    })?;
    let mut body = Function::new([]);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(
        &mut body,
        symbols,
        arity as usize,
        0,
        (arity as usize).saturating_add(2),
    );
    for param in 0..arity {
        body.instruction(&Instruction::LocalGet(param));
    }
    body.instruction(&Instruction::GlobalGet(vtable));
    body.instruction(&Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: slot,
    });
    body.instruction(&Instruction::CallRef(slot_fn_type));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut body);
    }
    body.instruction(&Instruction::End);
    Ok(body)
}

/// The class's `equals` vtable body: nominal exact-class guard + structural
/// compare of the data-field payload slots.
///
/// The guard is a `ref.eq` of the two operands' vtable refs — self's vtable
/// *is* this class's singleton (only this class's vtable references this
/// body), so no `global.get` is needed, and any other operand (sibling,
/// subclass, structural shape, boxed primitive) fails it. Only slots
/// `0..n_fields` are compared: the payload's trailing slots hold per-instance
/// method closures, whose reference-identity equals would break field-equal
/// instances.
fn emit_class_equals_body(
    symbols: &SymbolTable,
    n_fields: u32,
    intrinsics: IntrinsicTypeIndices,
) -> Function {
    // Locals layout (after 2 params):
    //   2: $elem_a    (ref null $Object)
    //   3: $elem_b    (ref null $Object)
    //   4: $elem_a_nn (ref $Object)
    //   5: $eq_fn     (ref $equalsFn)
    //   6: $a_fields  (ref $objectFields)
    //   7: $b_fields  (ref $objectFields)
    let locals: Vec<(u32, ValType)> = if n_fields == 0 {
        Vec::new()
    } else {
        vec![
            (
                2,
                ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(intrinsics.object),
                }),
            ),
            (1, ref_to(intrinsics.object)),
            (1, ref_to(intrinsics.equals_fn)),
            (2, ref_to(intrinsics.object_fields)),
        ]
    };
    let mut f = Function::new(locals);
    let stack_guard = if n_fields == 0 {
        None
    } else {
        super::stack_guard::FrameGuard::emit_if_guarded(&mut f, symbols, 2, 6, 5)
    };
    let (a, b) = (0u32, 1u32);
    let (a_fields, b_fields) = (6u32, 7u32);

    f.instruction(&Instruction::LocalGet(a));
    f.instruction(&Instruction::LocalGet(b));
    f.instruction(&Instruction::RefEq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    super::stack_guard::emit_return(&mut f, stack_guard);
    f.instruction(&Instruction::End);

    for operand in [a, b] {
        f.instruction(&Instruction::LocalGet(operand));
        f.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.object,
            field_index: 0,
        });
    }
    f.instruction(&Instruction::RefEq);
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    super::stack_guard::emit_return(&mut f, stack_guard);
    f.instruction(&Instruction::End);

    if n_fields > 0 {
        // Casts are guaranteed: the guard passed, so both operands are
        // instances of this class.
        for (operand, dest) in [(a, a_fields), (b, b_fields)] {
            f.instruction(&Instruction::LocalGet(operand));
            f.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
                intrinsics.object_shape,
            )));
            f.instruction(&Instruction::StructGet {
                struct_type_index: intrinsics.object_shape,
                field_index: 2,
            });
            f.instruction(&Instruction::LocalSet(dest));
        }
        for slot in 0..n_fields {
            emit_payload_slot_equals(&mut f, slot, intrinsics, stack_guard);
        }
    }

    f.instruction(&Instruction::I32Const(1));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut f);
    }
    f.instruction(&Instruction::End);
    f
}

/// One payload-slot comparison for [`emit_class_equals_body`], null-aware
/// (optional fields store `null`): both null → equal, one null → return 0,
/// else dispatch the element's own `vtable.equals`. Uses the fixed locals
/// documented there.
fn emit_payload_slot_equals(
    f: &mut Function,
    slot: u32,
    intrinsics: IntrinsicTypeIndices,
    stack_guard: Option<super::stack_guard::FrameGuard>,
) {
    let (elem_a, elem_b, elem_a_nn, eq_fn) = (2u32, 3u32, 4u32, 5u32);
    let (a_fields, b_fields) = (6u32, 7u32);

    for (fields, dest) in [(a_fields, elem_a), (b_fields, elem_b)] {
        f.instruction(&Instruction::LocalGet(fields));
        f.instruction(&Instruction::I32Const(slot.cast_signed()));
        f.instruction(&Instruction::ArrayGet(intrinsics.object_fields));
        f.instruction(&Instruction::LocalSet(dest));
    }

    f.instruction(&Instruction::LocalGet(elem_a));
    f.instruction(&Instruction::RefIsNull);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(elem_b));
    f.instruction(&Instruction::RefIsNull);
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    super::stack_guard::emit_return(f, stack_guard);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(elem_b));
    f.instruction(&Instruction::RefIsNull);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    super::stack_guard::emit_return(f, stack_guard);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(elem_a));
    f.instruction(&Instruction::RefAsNonNull);
    f.instruction(&Instruction::LocalTee(elem_a_nn));
    f.instruction(&Instruction::StructGet {
        struct_type_index: intrinsics.object,
        field_index: 0,
    });
    f.instruction(&Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: 2,
    });
    f.instruction(&Instruction::LocalSet(eq_fn));

    f.instruction(&Instruction::LocalGet(elem_a_nn));
    f.instruction(&Instruction::LocalGet(elem_b));
    f.instruction(&Instruction::RefAsNonNull);
    f.instruction(&Instruction::LocalGet(eq_fn));
    f.instruction(&Instruction::CallRef(intrinsics.equals_fn));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    super::stack_guard::emit_return(f, stack_guard);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Bridge an authored conversion method to the universal string-returning slot.
/// Read its current payload so writes through structural aliases also affect
/// implicit conversions, including inherited methods with a different layout.
fn emit_universal_slot_thunk(
    ctx: &CodegenCtx,
    method: &str,
) -> Result<Function, crate::compiler_error::CompilerFailure> {
    let mut emitter = super::function_emitter::FunctionEmitter::new(
        ctx,
        &[(
            crate::Ident {
                name: "self".into(),
                span: crate::Span::at(crate::FileId(0)),
            },
            ctx.symbols.value_type(&crate::Type::Unknown)?,
        )],
    )?;
    emitter.instruction(Instruction::LocalGet(0));
    super::function_emitter::expr::emit_interface_method_via_shape_with_receiver_on_stack(
        &mut emitter,
        ctx,
        method,
        &[],
        &crate::Type::String,
        None,
    )?;
    emitter.build()
}

/// Forward a class's universal vtable slot (`toString`, `equals`, `hash`) to
/// the host `object_vtable`: used for default class `toString` (which invokes
/// an own `toString` field when present), or for `equals`/`hash` when an
/// unimplemented abstract property may be inserted dynamically at run time.
fn emit_object_vtable_slot_body(
    symbols: &SymbolTable,
    intrinsics: IntrinsicTypeIndices,
    slot: u32,
    arity: u32,
    slot_fn_type: u32,
) -> Result<Function, CompilerFailure> {
    let object_vtable = symbols
        .prelude_global_idx("object_vtable")
        .ok_or_else(|| internal_failure("object_vtable is not imported from the prelude"))?;
    let mut f = Function::new([]);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(
        &mut f,
        symbols,
        arity as usize,
        0,
        (arity as usize).saturating_add(2),
    );
    for param in 0..arity {
        f.instruction(&Instruction::LocalGet(param));
    }
    f.instruction(&Instruction::GlobalGet(object_vtable));
    f.instruction(&Instruction::StructGet {
        struct_type_index: intrinsics.vtable,
        field_index: slot,
    });
    f.instruction(&Instruction::CallRef(slot_fn_type));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut f);
    }
    f.instruction(&Instruction::End);
    Ok(f)
}

/// Class serialization reads the runtime property metadata, including visibility
/// and getters, so structural views and dynamically added fields use the same rules.
fn emit_class_to_json_body(symbols: &SymbolTable) -> Result<Function, CompilerFailure> {
    let serializer = symbols
        .prelude_member_idx("ObjectConstructor", "#toJson")
        .ok_or_else(|| internal_failure("the object serializer is not imported"))?;
    let mut f = Function::new([]);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(&mut f, symbols, 1, 0, 2);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(serializer));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut f);
    }
    f.instruction(&Instruction::End);
    Ok(f)
}

/// Default class `hash`: FNV-1a over the data-field payload slots, each value
/// hashed through its own `vtable.hash` (null slot → 0) — the same recipe as
/// the structural `emit_subtype_hash_body`, so the `equals`-implies-equal-hash
/// contract holds: `equals` compares exactly these slots by vtable dispatch.
fn emit_class_hash_body(
    symbols: &SymbolTable,
    n_fields: u32,
    intrinsics: IntrinsicTypeIndices,
) -> Function {
    const FNV_BASIS: i32 = 0x811c9dc5_u32.cast_signed();
    const FNV_PRIME: i32 = 0x01000193;

    if n_fields == 0 {
        let mut f = Function::new([]);
        f.instruction(&Instruction::I32Const(FNV_BASIS));
        f.instruction(&Instruction::End);
        return f;
    }

    // Locals (after 1 param self=0):
    //   1: $fields  (ref $objectFields)
    //   2: $hash    (i32)
    //   3: $elem    (ref null $Object)
    //   4: $elem_nn (ref $Object)
    //   5: $hash_fn (ref $hashFn)
    let locals: Vec<(u32, ValType)> = vec![
        (1, ref_to(intrinsics.object_fields)),
        (1, ValType::I32),
        (
            1,
            ValType::Ref(RefType {
                nullable: true,
                heap_type: HeapType::Concrete(intrinsics.object),
            }),
        ),
        (1, ref_to(intrinsics.object)),
        (1, ref_to(intrinsics.hash_fn)),
    ];
    let mut f = Function::new(locals);
    let stack_guard = super::stack_guard::FrameGuard::emit_if_guarded(&mut f, symbols, 1, 5, 4);
    let (fields_arr, hash, elem, elem_nn, hash_fn) = (1u32, 2u32, 3u32, 4u32, 5u32);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
        intrinsics.object_shape,
    )));
    f.instruction(&Instruction::StructGet {
        struct_type_index: intrinsics.object_shape,
        field_index: 2,
    });
    f.instruction(&Instruction::LocalSet(fields_arr));

    f.instruction(&Instruction::I32Const(FNV_BASIS));
    f.instruction(&Instruction::LocalSet(hash));

    for slot in 0..n_fields {
        f.instruction(&Instruction::LocalGet(fields_arr));
        f.instruction(&Instruction::I32Const(slot.cast_signed()));
        f.instruction(&Instruction::ArrayGet(intrinsics.object_fields));
        f.instruction(&Instruction::LocalSet(elem));

        f.instruction(&Instruction::LocalGet(elem));
        f.instruction(&Instruction::RefIsNull);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::LocalGet(elem));
        f.instruction(&Instruction::RefAsNonNull);
        f.instruction(&Instruction::LocalTee(elem_nn));
        f.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.object,
            field_index: 0,
        });
        f.instruction(&Instruction::StructGet {
            struct_type_index: intrinsics.vtable,
            field_index: 3,
        });
        f.instruction(&Instruction::LocalSet(hash_fn));
        f.instruction(&Instruction::LocalGet(elem_nn));
        f.instruction(&Instruction::LocalGet(hash_fn));
        f.instruction(&Instruction::CallRef(intrinsics.hash_fn));
        f.instruction(&Instruction::End);

        // hash = (hash XOR slot_hash) * FNV prime
        f.instruction(&Instruction::LocalGet(hash));
        f.instruction(&Instruction::I32Xor);
        f.instruction(&Instruction::I32Const(FNV_PRIME));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::LocalSet(hash));
    }

    f.instruction(&Instruction::LocalGet(hash));
    if let Some(guard) = stack_guard {
        guard.emit_epilogue(&mut f);
    }
    f.instruction(&Instruction::End);
    f
}

fn ref_to(idx: u32) -> ValType {
    ValType::Ref(RefType {
        nullable: false,
        heap_type: HeapType::Concrete(idx),
    })
}

fn fieldtype_ref(idx: u32) -> FieldType {
    FieldType {
        element_type: StorageType::Val(ref_to(idx)),
        mutable: false,
    }
}

fn fieldtype_ref_null(idx: u32) -> FieldType {
    FieldType {
        element_type: StorageType::Val(ValType::Ref(RefType {
            nullable: true,
            heap_type: HeapType::Concrete(idx),
        })),
        mutable: false,
    }
}

/// The Wasm supertype of a class's vtable: the parent class's vtable, or
/// `$ClassVTable` at the root of the chain.
fn vtable_supertype_idx(
    class: &ClassLayout,
    intrinsics: IntrinsicTypeIndices,
    symbols: &SymbolTable,
) -> Result<u32, CompilerFailure> {
    match &class.parent {
        Some(p) => symbols.class_vtable_type_idx(p).ok_or_else(|| {
            internal_failure("a parent vtable type was not reserved before its child")
        }),
        None => Ok(intrinsics.class_vtable),
    }
}

/// The Wasm supertype of a class's instance struct: the parent class's struct,
/// or `$ObjectShape` at the root of the chain.
fn struct_supertype_idx(
    class: &ClassLayout,
    intrinsics: IntrinsicTypeIndices,
    symbols: &SymbolTable,
) -> Result<u32, CompilerFailure> {
    match &class.parent {
        Some(p) => symbols.class_struct_type_idx(p).ok_or_else(|| {
            internal_failure("a parent struct type was not reserved before its child")
        }),
        None => Ok(intrinsics.object_shape),
    }
}

fn substruct(fields: Vec<FieldType>, supertype: Option<u32>) -> SubType {
    SubType {
        is_final: false,
        supertype_idx: supertype,
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: fields.into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::intrinsics::declare_intrinsic_types;
    use crate::runtime::intrinsic_types::build_intrinsic_types;
    use wasm_encoder::{
        ConstExpr, ExportKind, ExportSection, GlobalSection, GlobalType, HeapType, Module, RefType,
        TypeSection, ValType,
    };
    use wasmtime::Config;

    /// Seam guard for the intrinsic `(rec $Error_vtable $Error)` pair: this
    /// emitter's output for a parentless, method-less `{message, name}` class must
    /// canonicalize to the intrinsic types, so `class MyError extends Error`
    /// reconstructs the parent through the ordinary class path and WasmGC
    /// canonicalization unifies them.
    #[test]
    fn field_only_class_rec_group_canonicalizes_to_intrinsic_error() {
        let mut types = TypeSection::new();
        let intrinsics = declare_intrinsic_types(&mut types);
        let vtable_type_idx = crate::codegen::intrinsics::INTRINSIC_TYPE_COUNT;
        let struct_type_idx = vtable_type_idx + 1;
        let layout = ClassLayout {
            privacy: BTreeMap::new(),
            generics: Vec::new(),
            mangled: crate::mangle::prelude("ErrorWitness"),
            name: "ErrorWitness".to_string(),
            name_span: crate::Span::at(crate::FileId(0)),
            parent: None,
            fields: vec![
                FieldLayout {
                    name: "message".to_string(),
                    optional: false,
                    over_prototype: false,
                    starts_absent: false,
                    internal: false,
                    narrowing_check: None,
                    declared_ty: None,
                },
                FieldLayout {
                    name: "name".to_string(),
                    optional: false,
                    over_prototype: false,
                    starts_absent: false,
                    internal: false,
                    narrowing_check: None,
                    declared_ty: None,
                },
            ],
            abstract_fields: BTreeSet::new(),
            abstract_narrowing_checks: BTreeMap::new(),
            abstract_declared_types: BTreeMap::new(),
            methods: Vec::new(),
            vtable_slots: Vec::new(),
            own_methods: Vec::new(),
            abstract_redeclarations: Vec::new(),
            adapter_slots: Vec::new(),
            vtable_thunks: Vec::new(),
            ctor_params: Vec::new(),
            ctor_body: None,
            field_setup: Vec::new(),
            accessor_names: Vec::new(),
            struct_type_idx,
            vtable_type_idx,
            ctor_func_idx: 0,
            ctor_sig_idx: 0,
            ctor_init_func_idx: 0,
            ctor_init_sig_idx: 0,
            getter_func_idx: 0,
            setter_func_idx: 0,
            equals_func_idx: 0,
            to_string_func_idx: 0,
            to_json_func_idx: 0,
            hash_func_idx: 0,
            guarded_bodies: GuardedBodies::default(),
        };
        let plan = ClassPlan {
            package_name: "witness".to_string(),
            classes: Vec::new(),
            universal_stubs: [0; UNIVERSAL_STUB_COUNT],
        };
        let symbols = SymbolTable::default();
        let vtable = plan.vtable_subtype(&layout, intrinsics, &symbols).unwrap();
        let strukt = plan.struct_subtype(&layout, intrinsics, &symbols).unwrap();
        types.ty().rec([vtable, strukt]);

        let mut module = Module::new();
        module.section(&types);
        let mut globals = GlobalSection::new();
        let mut exports = ExportSection::new();
        for (name, idx) in [("vtable", vtable_type_idx), ("struct", struct_type_idx)] {
            globals.global(
                GlobalType {
                    val_type: ValType::Ref(RefType {
                        nullable: true,
                        heap_type: HeapType::Concrete(idx),
                    }),
                    mutable: false,
                    shared: false,
                },
                &ConstExpr::ref_null(HeapType::Concrete(idx)),
            );
            exports.export(name, ExportKind::Global, idx - vtable_type_idx);
        }
        module.section(&globals);
        module.section(&exports);

        let mut config = Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let intr = build_intrinsic_types(&engine).unwrap();
        let module = wasmtime::Module::new(&engine, module.finish()).unwrap();
        let recovered = |name: &str| {
            module
                .get_export(name)
                .unwrap()
                .global()
                .unwrap()
                .content()
                .as_ref()
                .map(|r| r.heap_type().clone())
                .unwrap()
                .as_concrete_struct()
                .unwrap()
                .clone()
        };
        assert!(wasmtime::StructType::eq(
            &intr.error_vtable,
            &recovered("vtable")
        ));
        assert!(wasmtime::StructType::eq(&intr.error, &recovered("struct")));
    }
}

#[cfg(test)]
mod closure_adapter_invariant_tests {
    use super::*;
    use crate::codegen::invariant_tests::{assert_internal, with_context};

    #[test]
    fn class_closure_adapter_requires_registered_method_and_slot_abi() {
        let (ta, diagnostics) = crate::compile::typecheck_to_typed_ast(
            "class C { f(a: number): number { return a; } } function main(): number { return new C().f(1); }",
            crate::FileId(0),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let plan =
            ClassPlan::collect(&ta, &BTreeMap::new(), &SymbolTable::default(), None).unwrap();
        let class = &plan.classes[0];
        let slot = &class.methods[0];
        let mut symbols = crate::codegen::tests::mock_symbols_with_intrinsics();
        with_context(&ta, &symbols, |ctx| {
            assert_internal(plan.emit_method_adapter_body(slot, ctx).unwrap_err());
        });
        symbols.record_class_method_func(slot.owner.clone(), slot.name.clone(), 1);
        with_context(&ta, &symbols, |ctx| {
            assert_internal(plan.emit_method_adapter_body(slot, ctx).unwrap_err());
        });
        symbols.record_class_method_abi(
            slot.owner.clone(),
            slot.name.clone(),
            MethodSlotAbi {
                types: false,
                has_rest: false,
                has_non_rest_overload: false,
                params: vec![],
                rest_function_params: vec![],
                ret: Some(ValType::F64),
                ret_rest_function: false,
            },
        );
        with_context(&ta, &symbols, |ctx| {
            assert_internal(plan.emit_method_adapter_body(slot, ctx).unwrap_err());
        });
    }
}

#[cfg(test)]
mod layout_invariant_tests {
    use super::*;
    use crate::compiler_error::CompilerFailure;

    fn typed(source: &str) -> TypedAst {
        let (ta, diagnostics) = crate::compile::typecheck_to_typed_ast(source, crate::FileId(0));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        ta
    }

    fn class_mut<'a>(ta: &'a mut TypedAst, name: &str) -> &'a mut TypedClassDecl {
        ta.types
            .iter_mut()
            .find_map(|decl| match decl {
                TypedTypeDecl::Class(class) if class.name.name == name => Some(class),
                _ => None,
            })
            .unwrap()
    }

    fn assert_internal(result: Result<ClassPlan, CompilerFailure>) {
        assert!(
            matches!(result, Err(CompilerFailure::Internal { .. })),
            "expected an internal failure"
        );
    }

    #[test]
    fn missing_or_cyclic_parents_stop_layout_instead_of_dropping_the_prefix() {
        let source = "class A { x: number = 1 } class B extends A { y: number = 2 } \
                      function main(): number { return new B().x; }";
        let intact = typed(source);
        let plan =
            ClassPlan::collect(&intact, &BTreeMap::new(), &SymbolTable::default(), None).unwrap();
        let b = plan.classes.iter().find(|class| class.name == "B").unwrap();
        assert_eq!(b.fields.len(), 2, "B inherits A's field prefix");

        // An orphaned subclass must fail rather than lose its parent's prefix.
        let mut orphan = intact.clone();
        orphan
            .types
            .retain(|decl| !matches!(decl, TypedTypeDecl::Class(class) if class.name.name == "A"));
        assert_internal(ClassPlan::collect(
            &orphan,
            &BTreeMap::new(),
            &SymbolTable::default(),
            None,
        ));

        let mut cyclic = intact;
        let b_name = class_mut(&mut cyclic, "B").mangled_name.clone();
        class_mut(&mut cyclic, "A").extends = Some(crate::ClassExtends::plain(b_name));
        assert_internal(ClassPlan::collect(
            &cyclic,
            &BTreeMap::new(),
            &SymbolTable::default(),
            None,
        ));
    }

    #[test]
    fn guard_payload_arithmetic_is_checked() {
        assert_eq!(guard_slot_count(0, 0).unwrap(), 1);
        assert_eq!(guard_slot_count(2, 3).unwrap(), 12);
        assert!(guard_slot_count(u32::MAX, 0).is_err());
        assert!(guard_slot_count(1, u32::MAX).is_err());
        assert!(guard_slot_count(u32::MAX / 2, 3).is_err());
    }

    #[test]
    fn deep_generic_inheritance_without_narrowing_checks_skips_declared_type_substitution() {
        let mut source = String::from("class C0<T> { x?: T; }\n");
        for i in 1..=12 {
            source.push_str(&format!("class C{i}<T> extends C{}<[T, T]> {{}}\n", i - 1));
        }
        source.push_str("function main(): void {}\n");
        let ta = typed(&source);
        let plan = ClassPlan::collect(&ta, &BTreeMap::new(), &SymbolTable::default(), None)
            .expect("unguarded generic chain should not expand declared field types");
        let leaf = plan
            .classes
            .iter()
            .find(|class| class.name == "C12")
            .unwrap();
        assert_eq!(leaf.fields.len(), 1);
        assert!(leaf.fields[0].declared_ty.is_none());

        // Guarded substitution is still bounded by TypeLimits rather than OOMing.
        let pair = crate::Type::Tuple(
            vec![
                crate::Type::TypeVar("T".to_string()),
                crate::Type::TypeVar("T".to_string()),
            ]
            .into(),
        );
        let mut ty = pair.clone();
        let mut hit_limit = false;
        for _ in 0..25 {
            match super::super::substitute_type_params(
                &ty,
                &["T".to_string()],
                std::slice::from_ref(&pair),
            ) {
                Ok(next) => ty = next,
                Err(CompilerFailure::Limit { .. }) => {
                    hit_limit = true;
                    break;
                }
                Err(other) => panic!("unexpected failure: {other:?}"),
            }
        }
        assert!(
            hit_limit,
            "bounded type substitution must stop with CompilerFailure::Limit"
        );
    }
}
