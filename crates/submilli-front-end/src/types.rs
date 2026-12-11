use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::mangle::MangledName;
use serde::{Deserialize, Serialize};

/// One member of an enum, as the member literal type `E.A` names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EnumMember<V> {
    pub name: String,
    pub value: V,
    /// How many members the enum has, so a union naming them all folds into
    /// the enum, as TypeScript reduces `E.A | E.B` to `E`.
    pub member_count: usize,
}

impl<V> EnumMember<V> {
    pub fn new(name: &str, value: V, member_count: usize) -> Self {
        EnumMember {
            name: name.to_string(),
            value,
            member_count,
        }
    }
}

/// The value an enum member holds.
#[derive(Clone, Debug, PartialEq)]
pub enum EnumValue {
    Number(LiteralF64),
    String(String),
}

impl EnumValue {
    /// The plain literal type of this value: `1` or `"a"`.
    pub fn literal_type(&self) -> Type {
        match self {
            EnumValue::Number(value) => Type::NumberLiteral(*value),
            EnumValue::String(value) => Type::StringLiteral(value.clone()),
        }
    }
}

/// `f64` wrapper for total ordering and bit-pattern equality — bare `f64` lacks `Eq`/`Ord`,
/// which would break the derived impls on [`Type`]. Construction must canonicalize `-0.0 → 0.0`;
/// NaN can't appear from source literals so bit-pattern equality is safe.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct LiteralF64(#[serde(with = "crate::artifact_f64")] pub f64);

impl PartialEq for LiteralF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for LiteralF64 {}

impl PartialOrd for LiteralF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LiteralF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl std::hash::Hash for LiteralF64 {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

/// Owning package of a by-name [`Type`] reference (`InterfaceRef`, `AliasRef`, `Alias`,
/// `NumberEnum`, `StringEnum`). Carried so *structural* resolution of an already-typed
/// value can find the symbol by FQN in a global registry, independent of what the current
/// module imported.
///
/// **Excluded from identity:** `Eq`/`Ord`/`Hash` treat every `Package` as equal, so the
/// owning package never drives a by-name type's identity. Identity is the sibling
/// `mangled` field (the declaring symbol's mangled name, which already encodes the
/// package and module); `package` only keeps *structural* registry lookup robust to
/// which construction site stamped it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package(pub String);

impl Package {
    pub fn prelude() -> Self {
        Self(crate::mangle::PRELUDE_PACKAGE.to_string())
    }

    pub fn user() -> Self {
        Self(crate::mangle::USER_PACKAGE.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for Package {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Package {}

impl PartialOrd for Package {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Package {
    fn cmp(&self, _: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

impl std::hash::Hash for Package {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

/// `optional: true` means reads widen to `ty | undefined` and construction may omit the field.
/// Distinct from a value-nullable field (`ty: T | null, optional: false`): must be present
/// but can be null.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObjectField {
    pub ty: Type,
    pub optional: bool,
    /// `readonly` forbids writes through the field; assignability treats a writable
    /// target field invariantly (see `assignable.rs`). Inferred object literals and
    /// freshly-synthesized shapes are writable (`false`); only an explicit `readonly`
    /// modifier on an object-type/interface property sets this.
    pub readonly: bool,
    /// A method rather than a function-typed property. Both compare their
    /// parameters contravariantly, though `tsc` compares a method's both ways.
    #[serde(default)]
    pub method: bool,
}

impl ObjectField {
    pub fn required(ty: Type) -> Self {
        Self {
            ty,
            optional: false,
            readonly: false,
            method: false,
        }
    }
    pub fn optional(ty: Type) -> Self {
        Self {
            ty,
            optional: true,
            readonly: false,
            method: false,
        }
    }

    /// The type a *read* of this field yields: an optional field widens to
    /// `T | undefined`, since an absent property reads as undefined. Every field
    /// read — object type, interface property, class field, union member, and
    /// codegen's mirror of all four — goes through this, so the widening rule
    /// has one definition.
    pub fn read_ty(&self) -> Type {
        Self::widen_optional(self.optional, self.ty.clone())
    }

    /// [`read_ty`](Self::read_ty) for callers holding the two facts separately
    /// (an interface `PropertySig`, a class `FieldSig`).
    pub fn widen_optional(optional: bool, ty: Type) -> Type {
        if optional {
            Type::union(vec![ty, Type::Undefined])
        } else {
            ty
        }
    }
}

/// Values available under arbitrary string property names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct IndexSignature {
    #[serde(default)]
    pub string_keyof_includes_number: bool,
    #[serde(default = "string_index_key")]
    pub key: Box<Type>,
    pub value: Box<Type>,
    pub readonly: bool,
}

fn string_index_key() -> Box<Type> {
    Box::new(Type::String)
}

impl IndexSignature {
    pub fn map_types(&self, mut transform: impl FnMut(&Type) -> Type) -> Self {
        Self {
            string_keyof_includes_number: self.string_keyof_includes_number,
            key: Box::new(transform(&self.key)),
            value: Box::new(transform(&self.value)),
            readonly: self.readonly,
        }
    }

    /// [`map_types`](Self::map_types) with a transform that can fail.
    pub fn try_map_types<E>(
        &self,
        mut transform: impl FnMut(&Type) -> Result<Type, E>,
    ) -> Result<Self, E> {
        Ok(Self {
            string_keyof_includes_number: self.string_keyof_includes_number,
            key: Box::new(transform(&self.key)?),
            value: Box::new(transform(&self.value)?),
            readonly: self.readonly,
        })
    }

    /// The type a read through the signature gives: the value type, as in
    /// tsc's `--strict`. A key the object doesn't have is a missing value,
    /// which a check at the read or a place that holds `undefined` decides
    /// (see `typechecker::infer::missing_reads`); anywhere else it throws
    /// `MissingValueError`.
    pub fn read_ty(&self) -> Type {
        (*self.value).clone()
    }

    /// Whether this is the `string` signature, which TypeScript applies to a
    /// key only when no other signature does.
    pub fn is_string(&self) -> bool {
        matches!(self.key.peel(), Type::String)
    }
}

/// Every index signature of an object type or interface: `index`, then
/// `more_indexes`.
pub fn stored_index_signatures<'a>(
    index: &'a Option<IndexSignature>,
    more_indexes: &'a [IndexSignature],
) -> impl Iterator<Item = &'a IndexSignature> + Clone {
    index.iter().chain(more_indexes)
}

/// `signatures` as an object type stores them (ts-rust contract CD-013): the
/// `string` signature, else the first, as `index`, and the rest, in order, as
/// `more_indexes`. Equal signatures collapse to one.
pub fn split_index_signatures(
    mut signatures: Vec<IndexSignature>,
) -> (Option<IndexSignature>, Vec<IndexSignature>) {
    signatures.sort();
    signatures.dedup();
    if signatures.is_empty() {
        return (None, signatures);
    }
    let first = signatures
        .iter()
        .position(IndexSignature::is_string)
        .unwrap_or(0);
    let index = signatures.remove(first);
    (Some(index), signatures)
}

/// What a function says about one of its parameters or its receiver (`this`):
/// a type guard (`x is T`, `this is T`) or an assertion (`asserts x is T`,
/// `asserts x`, `asserts this is T`, `asserts this`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypePredicate {
    /// Parameter index when `subject` is [`PredicateSubject::Parameter`];
    /// ignored (written `0`) when `subject` is [`PredicateSubject::This`].
    pub parameter_index: u32,
    pub asserted_type: Type,
    #[serde(default, skip_serializing_if = "PredicateKind::is_guard")]
    pub kind: PredicateKind,
    #[serde(default, skip_serializing_if = "PredicateSubject::is_parameter")]
    pub subject: PredicateSubject,
}

impl TypePredicate {
    fn comparison_key(&self) -> (PredicateSubject, Option<u32>, PredicateKind, &Type) {
        (
            self.subject,
            self.subject.is_parameter().then_some(self.parameter_index),
            self.kind,
            &self.asserted_type,
        )
    }
}

impl PartialEq for TypePredicate {
    fn eq(&self, other: &Self) -> bool {
        self.comparison_key() == other.comparison_key()
    }
}

impl Eq for TypePredicate {}

impl PartialOrd for TypePredicate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TypePredicate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.comparison_key().cmp(&other.comparison_key())
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum PredicateSubject {
    /// Names parameter `parameter_index`.
    #[default]
    Parameter,
    /// Names the receiver (`this`); `parameter_index` is ignored (written `0`).
    This,
}

impl PredicateSubject {
    // `&self` because serde's `skip_serializing_if` passes a reference.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn is_parameter(&self) -> bool {
        matches!(self, Self::Parameter)
    }

    pub fn is_this(self) -> bool {
        matches!(self, Self::This)
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum PredicateKind {
    /// `x is T`: returns `boolean`, and narrows where it returns `true`.
    #[default]
    Guard,
    /// `asserts x is T`: returns `void`; the argument is `T` where a call
    /// returns.
    Asserts,
    /// `asserts x`: returns `void`; the argument is truthy where a call
    /// returns. `asserted_type` is `Type::Unknown`.
    AssertsTruthy,
}

impl PredicateKind {
    // `&self` because serde's `skip_serializing_if` passes a reference.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn is_guard(&self) -> bool {
        matches!(self, Self::Guard)
    }

    pub fn is_assertion(self) -> bool {
        !self.is_guard()
    }

    /// What a call returns: a guard's `boolean`, an assertion's `void`.
    pub fn return_type(self) -> Type {
        if self.is_guard() {
            Type::Boolean
        } else {
            Type::Void
        }
    }
}

/// A variadic spread element `...ty` inside a [`TupleType`], standing at
/// position `at` between `elements[..at]` and `elements[at..]`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Variadic {
    pub at: usize,
    pub ty: Box<Type>,
}

/// Tuple positions, the number of trailing prefix positions that may be
/// omitted, and an optional variadic spread element.
/// Optional positions include `Undefined` in their element type.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TupleType {
    pub elements: Vec<Type>,
    pub optional: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variadic: Option<Variadic>,
}

impl TupleType {
    pub fn required_len(&self) -> usize {
        if self.has_suffix() {
            self.elements.len()
        } else {
            self.elements.len().saturating_sub(self.optional)
        }
    }

    pub fn is_variadic(&self) -> bool {
        self.variadic.is_some()
    }

    /// Number of fixed elements before the variadic spread (or all elements
    /// when non-variadic).
    pub fn fixed_prefix_len(&self) -> usize {
        match &self.variadic {
            Some(variadic) => variadic.at.min(self.elements.len()),
            None => self.elements.len(),
        }
    }

    /// Number of trailing fixed elements after the variadic spread (0 when
    /// non-variadic or when the variadic spread is at the end).
    pub fn suffix_len(&self) -> usize {
        self.elements.len().saturating_sub(self.fixed_prefix_len())
    }

    /// Whether this tuple has trailing fixed elements after a variadic spread.
    pub fn has_suffix(&self) -> bool {
        self.suffix_len() > 0
    }

    /// Number of guaranteed (non-optional) elements in the fixed prefix.
    pub fn required_prefix_len(&self) -> usize {
        if self.has_suffix() {
            self.fixed_prefix_len()
        } else {
            self.required_len()
        }
    }

    /// Whether `index` names an optional position in the fixed prefix.
    pub fn is_optional_prefix(&self, index: usize) -> bool {
        index >= self.required_prefix_len() && index < self.fixed_prefix_len()
    }

    /// The fixed element at `index`, only when `index` falls in the fixed
    /// prefix before any variadic spread.
    pub fn fixed_element(&self, index: usize) -> Option<&Type> {
        (index < self.fixed_prefix_len())
            .then(|| self.elements.get(index))
            .flatten()
    }

    /// The type of reading this tuple at `index`: the fixed prefix element if
    /// before the variadic spread, otherwise the variadic/suffix read type.
    pub fn element_at(&self, index: usize) -> Option<Type> {
        self.fixed_element(index)
            .cloned()
            .or_else(|| self.variadic_read_type())
    }

    /// Every direct child type of this tuple: all fixed elements plus the
    /// variadic spread type, if any.
    pub fn all_types(&self) -> impl Iterator<Item = &Type> {
        self.elements
            .iter()
            .chain(self.variadic.iter().map(|variadic| variadic.ty.as_ref()))
    }

    /// The union of every element type this tuple can hold when read as an
    /// array (for `Array` method routing, `for...of`, and array-like unions).
    pub fn element_union(&self) -> Type {
        let mut members = self.elements.clone();
        if let Some(variadic) = &self.variadic {
            members.push(variadic_element_type(&variadic.ty));
        }
        Type::union(members)
    }

    /// The type of an index read at or past the variadic spread: the variadic
    /// element's element type unioned with any trailing fixed elements.
    pub fn variadic_read_type(&self) -> Option<Type> {
        let variadic = self.variadic.as_ref()?;
        let at = self.fixed_prefix_len();
        let mut members =
            Vec::with_capacity(self.elements.len().saturating_sub(at).saturating_add(1));
        members.push(variadic_element_type(&variadic.ty));
        if let Some(suffix) = self.elements.get(at..) {
            members.extend(suffix.iter().cloned());
        }
        Some(Type::union(members))
    }

    /// Extracts the middle portion of `self` after dropping `prefix` leading
    /// elements and `suffix` trailing elements, for matching against a target
    /// tuple's variadic spread. Returns `None` when `self` has fewer fixed
    /// elements than required by `prefix`/`suffix`.
    pub fn slice_middle(&self, prefix: usize, suffix: usize) -> Option<Type> {
        match &self.variadic {
            None => {
                let mid_end = self.elements.len().checked_sub(suffix)?;
                if suffix > 0 && prefix > mid_end {
                    return None;
                }
                let mid_start = prefix.min(mid_end);
                let mid_elements = self.elements.get(mid_start..mid_end)?.to_vec();
                let mid_optional = if suffix == 0 {
                    self.optional.min(mid_elements.len())
                } else {
                    0
                };
                Some(Type::Tuple(Self {
                    elements: mid_elements,
                    optional: mid_optional,
                    variadic: None,
                }))
            }
            Some(variadic) => {
                let self_prefix = self.fixed_prefix_len();
                let self_suffix = self.suffix_len();
                if self_prefix < prefix || self_suffix < suffix {
                    return None;
                }
                if self_prefix == prefix && self_suffix == suffix {
                    return Some(variadic.ty.as_ref().clone());
                }
                let mid_prefix = self.elements.get(prefix..self_prefix)?;
                let mid_suffix_end = self.elements.len().checked_sub(suffix)?;
                let mid_suffix = self.elements.get(self_prefix..mid_suffix_end)?;
                let mut mid_elements =
                    Vec::with_capacity(mid_prefix.len().saturating_add(mid_suffix.len()));
                mid_elements.extend(mid_prefix.iter().cloned());
                mid_elements.extend(mid_suffix.iter().cloned());
                let mid_optional = if suffix == 0 && mid_suffix.is_empty() {
                    self.optional.min(mid_elements.len())
                } else {
                    0
                };
                Some(Type::Tuple(Self {
                    elements: mid_elements,
                    optional: mid_optional,
                    variadic: Some(Variadic {
                        at: mid_prefix.len(),
                        ty: variadic.ty.clone(),
                    }),
                }))
            }
        }
    }

    /// Normalizes a variadic tuple after substitution, matching TypeScript's
    /// `createNormalizedTupleType`:
    /// - `[...never]` / `[A, ...never, B]` -> `never`
    /// - `[A, ...(X | Y), B]` -> `[A, ...X, B] | [A, ...Y, B]`
    /// - `[...T[]]` / `[...readonly T[]]` -> `T[]`
    /// - `[A, ...[X, Y], B]` -> `[A, X, Y, B]`
    pub fn normalize(self) -> Type {
        crate::type_size::normalize_tuple_unbudgeted(self)
    }

    pub fn map(&self, mut transform: impl FnMut(&Type) -> Type) -> Self {
        Self {
            elements: self.elements.iter().map(&mut transform).collect(),
            optional: self.optional,
            variadic: self.variadic.as_ref().map(|variadic| Variadic {
                at: variadic.at,
                ty: Box::new(transform(&variadic.ty)),
            }),
        }
    }

    pub fn try_map<E>(
        &self,
        mut transform: impl FnMut(&Type) -> Result<Type, E>,
    ) -> Result<Self, E> {
        Ok(Self {
            elements: self
                .elements
                .iter()
                .map(&mut transform)
                .collect::<Result<_, _>>()?,
            optional: self.optional,
            variadic: self
                .variadic
                .as_ref()
                .map(|variadic| {
                    Ok(Variadic {
                        at: variadic.at,
                        ty: Box::new(transform(&variadic.ty)?),
                    })
                })
                .transpose()?,
        })
    }
}

/// The element type of a variadic spread operand `ty`.
pub fn variadic_element_type(ty: &Type) -> Type {
    let mut stack = vec![ty];
    let mut members = Vec::new();
    let mut steps: usize = 0;
    while let Some(current) = stack.pop() {
        steps = steps.saturating_add(1);
        if steps > 64 {
            members.push(Type::Unknown);
            break;
        }
        match current.peel() {
            Type::Array(elem) => members.push((**elem).clone()),
            Type::Tuple(tuple) => {
                members.extend(tuple.elements.iter().cloned());
                if let Some(variadic) = &tuple.variadic {
                    stack.push(&variadic.ty);
                }
            }
            Type::Union(union_members) => {
                for member in union_members {
                    stack.push(member);
                }
            }
            Type::Never => {}
            _ => members.push(Type::IndexedAccess {
                object: Box::new(current.clone()),
                index: Box::new(Type::Number),
            }),
        }
    }
    Type::union(members)
}

impl From<Vec<Type>> for TupleType {
    fn from(elements: Vec<Type>) -> Self {
        Self {
            elements,
            optional: 0,
            variadic: None,
        }
    }
}

impl std::ops::Deref for TupleType {
    type Target = [Type];
    fn deref(&self) -> &Self::Target {
        &self.elements
    }
}

impl IntoIterator for TupleType {
    type Item = Type;
    type IntoIter = std::vec::IntoIter<Type>;
    fn into_iter(self) -> Self::IntoIter {
        self.elements.into_iter()
    }
}

impl<'a> IntoIterator for &'a TupleType {
    type Item = &'a Type;
    type IntoIter = std::slice::Iter<'a, Type>;
    fn into_iter(self) -> Self::IntoIter {
        self.elements.iter()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Type {
    Number,
    /// No distinct runtime representation — codegen widens to `f64` at every emission site.
    NumberLiteral(LiteralF64),
    BigInt,
    /// A bigint literal type: `123n`, `-1n`. Holds the value in decimal, with a
    /// leading `-` when negative, so each value has one spelling. Like the other
    /// literal types it lowers exactly as its base, `bigint`.
    BigIntLiteral(String),
    String,
    StringLiteral(String),
    TemplateLiteral {
        parts: Vec<String>,
        substitutions: Vec<Type>,
    },
    Uint8Array,
    Boolean,
    /// `true` or `false`. Like the other literal types it has no runtime
    /// representation of its own: it lowers exactly as `boolean`. `Type::union`
    /// folds `true | false` into `boolean`, which is what `boolean` means.
    BooleanLiteral(bool),
    Null,
    /// The single undefined value, distinct from language null and Wasm null.
    Undefined,
    Void,
    /// Unlike TypeScript's `any`, requires explicit narrowing before use.
    /// `Unknown | T` collapses to `Unknown`.
    Unknown,
    /// `generics` are the function type's own type parameters (`<T>(x: T) =>
    /// T`), empty for an ordinary function type. Each name appears in
    /// `params`, `ret` and `predicate` as `Type::TypeVar(name)`. Like a mapped
    /// type's key, the names differ from every type parameter in scope (a
    /// front end renames them if needed). Substitution treats the own names
    /// as bound: it never replaces them inside the function type, and it
    /// replaces outer names there without capture. A value of a generic
    /// function type receives its type arguments by position: from a call
    /// through a generic function type with the same type parameters
    /// (`CallClosure.type_args`), or bound once by `InstantiateFunction`
    /// where it converts to a function type without them. A front end
    /// rejects every other conversion of it; reached anyway (through
    /// `unknown`), its type parameters are poisoned (`codegen::generic_binding`
    /// in the engine).
    Function {
        #[serde(default, skip_serializing_if = "crate::GenericParameters::is_empty")]
        generics: crate::GenericParameters,
        params: Vec<Type>,
        /// Number of trailing fixed parameters callers may omit.
        optional: usize,
        ret: Box<Type>,
        /// Boxed to break the `Type → Function → TypePredicate → Type` cycle. Guards are
        /// assignable to plain functions but not vice versa.
        predicate: Option<Box<TypePredicate>>,
        /// When true, the last `params` entry holds the rest array type.
        has_rest: bool,
    },
    /// `BTreeMap` gives structural `==`, deterministic iteration, and canonical field order for codegen.
    /// An object's index signatures (ts-rust contract CD-013): `index` is the
    /// `string` signature if there is one, otherwise the first;
    /// `more_indexes` holds the others, each with its own key, value and
    /// `readonly`, in `IndexSignature` order. One signature leaves
    /// `more_indexes` empty. See [`index_signatures`].
    Object {
        fields: BTreeMap<String, ObjectField>,
        index: Option<IndexSignature>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        more_indexes: Vec<IndexSignature>,
    },
    Array(Box<Type>),
    /// Parser rejects empty tuples. Index access requires an integer literal; out-of-range and
    /// non-literal indices are rejected at typecheck time. Lowers to `(ref $Array)` at runtime.
    Tuple(TupleType),
    /// `readonly T[]` (also spelled `ReadonlyArray<T>`) or `readonly [A, B]`. The inner
    /// type is always a [`Type::Array`] or [`Type::Tuple`], or the prelude `Map` or
    /// `Set` class (`ReadonlyMap`, `ReadonlySet`): the wrapper only forbids
    /// writes, so [`Type::peel`] strips it and every read path sees the plain array.
    /// Write paths (index assignment, mutating methods) must ask
    /// [`Type::is_readonly_array`] before peeling. `Eq`/`Ord` keep it distinct from the
    /// mutable type because a readonly array is not assignable to a mutable one.
    Readonly(Box<Type>),
    /// Diagnostic already reported; downstream code must not emit cascading errors.
    Error,
    /// No Wasm representation — never values never reach codegen.
    Never,
    /// Signature-form generic parameter. Never appears in function bodies — body inference
    /// replaces each TypeVar with a fresh [`GenericParam`](Type::GenericParam) at body entry.
    TypeVar(String),
    /// Body-internal generic placeholder. Identity by `id` — two GPs with different ids are
    /// distinct even when they share a name, preventing collisions across nested generic scopes.
    GenericParam {
        id: u32,
        name: String,
    },
    /// A generic value with a proven runtime shape. Member access and lowering
    /// use `ty`; assignability also preserves the original generic identity.
    Refined {
        original: Box<Type>,
        ty: Box<Type>,
    },
    /// `args` carries already-substituted type arguments; empty for non-generic interfaces.
    /// `mangled` is the declaring symbol's mangled name — the **nominal identity** (two
    /// modules' same-named interfaces have distinct mangled names). `package`/`name` are
    /// kept for diagnostics and import-independent *structural* resolution (see [`Package`]);
    /// they do not drive identity. `mangled` is listed first so derived `Ord` keys on it.
    InterfaceRef {
        mangled: MangledName,
        package: Package,
        name: String,
        args: Vec<Type>,
    },
    /// Nominal reference to a `class` declaration. Identity is `mangled` (two modules'
    /// same-named classes are distinct); `package`/`name` are for diagnostics and
    /// import-independent structural resolution, mirroring [`Type::InterfaceRef`].
    /// `args` instantiates the class's type parameters; empty for a
    /// non-generic class.
    ClassRef {
        mangled: MangledName,
        package: Package,
        name: String,
        args: Vec<Type>,
    },
    /// Distinct from `StringEnum` so codegen knows the `i32` representation without consulting the type namespace.
    ///
    /// `member` narrows the enum to one member's literal type, `E.A`, which is
    /// what a member read has, as in TypeScript. It shares the enum's runtime
    /// representation; [`Type::widen_literal`] drops it back to the enum.
    NumberEnum {
        mangled: MangledName,
        package: Package,
        name: String,
        member: Option<EnumMember<LiteralF64>>,
    },
    StringEnum {
        mangled: MangledName,
        package: Package,
        name: String,
        member: Option<EnumMember<String>>,
    },
    /// Canonical union: sorted, deduplicated, no nested unions, no `Error` members, always ≥2
    /// members. Build *only* via [`Type::union`].
    Union(Vec<Type>),
    /// Every pattern-match site must call [`Type::peel`] first; sole exception is
    /// [`Display`](fmt::Display). `Eq`/`Ord`/`Hash` are nominal: `Alias { "ID", Number }` ≠
    /// `Number` at the raw level. `args` carries already-substituted type arguments.
    Alias {
        mangled: MangledName,
        package: Package,
        name: String,
        args: Vec<Type>,
        ty: Box<Type>,
    },
    /// Lazy by-name reference to a type alias, used **only at a
    /// recursion back-edge** — the inner `Json` in
    /// `type Json = number | string | Json[]`, or the `Node` in
    /// `type Node = { next: Node | null }`. Unlike [`Type::Alias`] it
    /// carries no inline body; the body lives in the type namespace and
    /// is resolved by name on demand (mirroring [`Type::InterfaceRef`]).
    /// This keeps a recursive alias a *finite* `Type` value — a cyclic
    /// inline body would infinitely recurse the derived `Eq`/`Ord` and
    /// [`Type::peel`]. `peel` does **not** expand it (it stops here, the
    /// same as `InterfaceRef`); the few sites that need the alias's
    /// structure resolve it by name with cycle-safety.
    AliasRef {
        mangled: MangledName,
        package: Package,
        name: String,
        args: Vec<Type>,
    },
    /// `object`: any value that isn't a primitive, `null` or `undefined`, as in
    /// TypeScript. Every object, array, function and class instance is one. It
    /// has `{}`'s members and, like `{}`, lowers as `unknown`.
    NonPrimitive,
    /// `keyof T` while its operand mentions a type parameter (tsc's
    /// IndexType). A concrete operand resolves to the union of its keys, so
    /// this only appears in generic signatures and bodies, and lowers like a
    /// type parameter.
    KeyOf(Box<Type>),
    /// `T[K]` while an operand mentions a type parameter (tsc's
    /// IndexedAccessType). Concrete operands resolve to the property type, so
    /// this only appears in generic signatures and bodies, and lowers like a
    /// type parameter.
    IndexedAccess {
        object: Box<Type>,
        index: Box<Type>,
    },
    /// `{ [K in C as N]: X }` while its constraint `C` mentions a type
    /// parameter (tsc's MappedType). A concrete constraint resolves to an
    /// object type, so this only appears in generic signatures and bodies,
    /// and lowers like a type parameter. `name` and `template` refer to the
    /// key as `Type::TypeVar(key)`. The key's name differs from every type
    /// parameter in scope (a front end renames it if needed), so substituting
    /// those passes through it.
    Mapped {
        key: String,
        constraint: Box<Type>,
        /// The `as` clause.
        name: Option<Box<Type>>,
        template: Box<Type>,
        optional: MappedModifier,
        readonly: MappedModifier,
    },
    /// `C extends E ? X : Y` while `C` mentions a type parameter (tsc's
    /// ConditionalType). A concrete check type resolves to one branch, so
    /// this only appears in generic signatures and bodies, and lowers like a
    /// type parameter. Each name in `infers` is declared by `infer N` in
    /// `extends`, and is a `Type::TypeVar` there and in `true_ty`. Like a
    /// mapped type's key, these names differ from every type parameter in
    /// scope.
    ///
    /// `infer_constraints` holds the constraint of each name in `infers`, by
    /// position (`infer N extends C`): a candidate that isn't assignable to
    /// it fails the match, and the conditional takes its false branch. It may
    /// name the conditional's own `infer` names and the type parameters in
    /// scope. It is empty when no name has a constraint, and otherwise as
    /// long as `infers`.
    Conditional {
        check: Box<Type>,
        extends: Box<Type>,
        infers: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        infer_constraints: Vec<Option<Type>>,
        true_ty: Box<Type>,
        false_ty: Box<Type>,
    },
    /// `A & B` that normalizes to neither an object type nor a refinement:
    /// `T & U`, `string & { brand: true }`. At least two members, flat,
    /// deduplicated in operand order; build it with
    /// [`Type::intersection`]. One with a primitive member is used as that
    /// primitive: [`Type::peel`] reads it as the primitive, so a cast to
    /// `string & { brand: true }` checks for a string. Any other lowers like
    /// a type parameter.
    Intersection(Vec<Type>),
}

/// How a [`Type::Mapped`] changes each property's `?` or `readonly`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MappedModifier {
    /// Keeps the modifier of the property it maps (none, over a non-`keyof`
    /// constraint).
    Keep,
    /// `?` or `readonly`, also spelled `+?` or `+readonly`.
    Add,
    /// `-?` or `-readonly`.
    Remove,
}

impl Type {
    pub fn tuple(elements: Vec<Type>) -> Self {
        Self::Tuple(elements.into())
    }

    pub fn is_regexp_match_array(&self) -> bool {
        matches!(self.peel(), Self::InterfaceRef { mangled, .. }
            if *mangled == crate::mangle::prelude("RegExpMatchArray")
                || *mangled == crate::mangle::prelude("RegExpExecArray"))
    }

    /// Whether a value of this type can be `undefined` at run time: a member
    /// is `undefined`, `void` or `unknown`. A missing read of such a type
    /// gives `undefined`, since the type already allows it; any other missing
    /// read is decided at a check, or throws `MissingValueError`. A type
    /// parameter does not count: it may be instantiated with a type that has
    /// no room for `undefined`.
    pub fn holds_undefined(&self) -> bool {
        match self.peel() {
            Type::Undefined | Type::Void | Type::Unknown => true,
            Type::Union(members) => members.iter().any(Type::holds_undefined),
            _ => false,
        }
    }

    /// Whether a member is a type parameter, or a form over one (`T[K]`),
    /// whose instantiation may hold `undefined` though the type itself
    /// doesn't name it.
    pub fn has_type_parameter_member(&self) -> bool {
        match self.peel() {
            Type::GenericParam { .. } | Type::TypeVar(_) => true,
            form if form.is_type_operator() => true,
            Type::Union(members) => members.iter().any(Type::has_type_parameter_member),
            _ => false,
        }
    }

    /// Whether this type names `undefined`: a member is `undefined` or `void`,
    /// as a `| undefined` union, an optional parameter or an optional field
    /// is. A type with `unknown` in it does not count, optional or not: a
    /// missing read passed to `String(value?: unknown)` throws, while one
    /// passed to an optional parameter of another type, such as `Number`'s,
    /// takes `undefined`.
    pub fn names_undefined(&self) -> bool {
        fn has_unknown(ty: &Type) -> bool {
            match ty.peel() {
                Type::Unknown => true,
                Type::Union(members) => members.iter().any(has_unknown),
                _ => false,
            }
        }
        fn names(ty: &Type) -> bool {
            match ty.peel() {
                Type::Undefined | Type::Void => true,
                Type::Union(members) => members.iter().any(names),
                _ => false,
            }
        }
        names(self) && !has_unknown(self)
    }

    pub fn regexp_element() -> Type {
        Type::union(vec![Type::String, Type::Undefined])
    }

    /// tsc's `object[index]`, while an operand mentions a type parameter.
    pub fn indexed_access(object: Type, index: Type) -> Type {
        Type::IndexedAccess {
            object: Box::new(object),
            index: Box::new(index),
        }
    }

    /// Whether `receiver[key]` reads and writes the property by name at run
    /// time: a structural object, a class instance, or an erased generic
    /// receiver (`T`, whose `o[k]` is tsc's `T[K]`).
    pub fn indexes_by_name(&self) -> bool {
        // A narrowed parameter (`T & ({} | null)` after `value !==
        // undefined`, `(T | undefined) & object` after `?.`) indexes as `T`
        // does. A bound's shape (`T & number[]`) keeps its own
        // representation.
        let refined = match self.without_aliases() {
            Type::Refined { original, ty } => {
                let erased = match original.without_aliases() {
                    Type::Union(members) => members.iter().all(|member| {
                        member.lowers_to_erased_slot()
                            || matches!(member.peel(), Type::Null | Type::Undefined)
                    }),
                    original => original.lowers_to_erased_slot(),
                };
                erased && !ty.indexes_by_element()
            }
            _ => false,
        };
        refined
            || self.is_structural_object()
            || matches!(self.peel(), Type::ClassRef { .. })
            || self.lowers_to_erased_slot()
    }

    /// Whether every value of `self` is a string, array, tuple or byte array,
    /// read by element.
    fn indexes_by_element(&self) -> bool {
        match self.peel() {
            Type::Union(members) => members.iter().all(Type::indexes_by_element),
            Type::Array(_)
            | Type::Tuple(_)
            | Type::Uint8Array
            | Type::String
            | Type::StringLiteral(_)
            | Type::TemplateLiteral { .. } => true,
            _ => false,
        }
    }

    /// A receiver whose computed string keys use the object property carrier.
    pub fn is_structural_object(&self) -> bool {
        if self.is_regexp_match_array() {
            return false;
        }
        match self.peel() {
            Self::Object { .. } | Self::InterfaceRef { .. } => true,
            Self::Union(members) => members.iter().all(Self::is_structural_object),
            _ => false,
        }
    }

    /// Build an [`Type::InterfaceRef`]. `mangled` is the declaring symbol's mangled
    /// name (its nominal identity) — pass the symbol's own `mangled_name`, never a
    /// value recomputed from `package`/`name`, so two construction sites for the same
    /// type always agree.
    pub fn interface_ref(
        package: Package,
        name: impl Into<String>,
        mangled: MangledName,
        args: Vec<Type>,
    ) -> Type {
        Type::InterfaceRef {
            mangled,
            package,
            name: name.into(),
            args,
        }
    }

    /// Build a [`Type::ClassRef`]. `mangled` is the class symbol's nominal identity;
    /// pass the symbol's own `mangled_name`, never one recomputed from `package`/`name`.
    pub fn class_ref(
        package: Package,
        name: impl Into<String>,
        mangled: MangledName,
        args: Vec<Type>,
    ) -> Type {
        Type::ClassRef {
            mangled,
            package,
            name: name.into(),
            args,
        }
    }

    pub fn number_enum(package: Package, name: impl Into<String>, mangled: MangledName) -> Type {
        Type::NumberEnum {
            mangled,
            package,
            name: name.into(),
            member: None,
        }
    }

    pub fn string_enum(package: Package, name: impl Into<String>, mangled: MangledName) -> Type {
        Type::StringEnum {
            mangled,
            package,
            name: name.into(),
            member: None,
        }
    }

    /// The member literal type `E.A` of the enum type `self`, which has
    /// `member_count` members. `self` must be a `NumberEnum` holding a number
    /// or a `StringEnum` holding a string. As in TypeScript, the one member of
    /// an enum has the enum's own type.
    pub fn with_enum_member(
        &self,
        member_name: &str,
        value: EnumValue,
        member_count: usize,
    ) -> Type {
        if member_count < 2 {
            return self.without_enum_member();
        }
        match (self.clone(), value) {
            (
                Type::NumberEnum {
                    mangled,
                    package,
                    name,
                    ..
                },
                EnumValue::Number(value),
            ) => Type::NumberEnum {
                mangled,
                package,
                name,
                member: Some(EnumMember::new(member_name, value, member_count)),
            },
            (
                Type::StringEnum {
                    mangled,
                    package,
                    name,
                    ..
                },
                EnumValue::String(value),
            ) => Type::StringEnum {
                mangled,
                package,
                name,
                member: Some(EnumMember::new(member_name, value, member_count)),
            },
            (ty, _) => ty,
        }
    }

    /// The enum a member literal type `E.A` belongs to; any other type unchanged.
    pub fn without_enum_member(&self) -> Type {
        match self {
            Type::NumberEnum {
                mangled,
                package,
                name,
                member: Some(_),
            } => Type::number_enum(package.clone(), name.clone(), mangled.clone()),
            Type::StringEnum {
                mangled,
                package,
                name,
                member: Some(_),
            } => Type::string_enum(package.clone(), name.clone(), mangled.clone()),
            _ => self.clone(),
        }
    }

    /// Whether this is one literal type, what TypeScript calls a unit type:
    /// `1`, `"a"`, `true`, `1n` or an enum member `E.A`.
    pub fn is_literal_type(&self) -> bool {
        matches!(
            self,
            Type::NumberLiteral(_)
                | Type::StringLiteral(_)
                | Type::BooleanLiteral(_)
                | Type::BigIntLiteral(_)
        ) || self.is_enum_member()
    }

    /// Whether this is an enum member literal type `E.A`.
    pub fn is_enum_member(&self) -> bool {
        self.enum_member_name().is_some()
    }

    /// The enum, member name and member count of an enum member literal type `E.A`.
    pub fn enum_member_name(&self) -> Option<(&MangledName, &str, usize)> {
        match self {
            Type::NumberEnum {
                mangled,
                member: Some(member),
                ..
            } => Some((mangled, &member.name, member.member_count)),
            Type::StringEnum {
                mangled,
                member: Some(member),
                ..
            } => Some((mangled, &member.name, member.member_count)),
            _ => None,
        }
    }

    /// The value an enum member literal type `E.A` holds.
    pub fn enum_member_value(&self) -> Option<EnumValue> {
        match self.peel() {
            Type::NumberEnum {
                member: Some(member),
                ..
            } => Some(EnumValue::Number(member.value)),
            Type::StringEnum {
                member: Some(member),
                ..
            } => Some(EnumValue::String(member.value.clone())),
            _ => None,
        }
    }

    pub fn alias_ref(
        package: Package,
        name: impl Into<String>,
        mangled: MangledName,
        args: Vec<Type>,
    ) -> Type {
        Type::AliasRef {
            mangled,
            package,
            name: name.into(),
            args,
        }
    }

    pub fn alias_ty(
        package: Package,
        name: impl Into<String>,
        mangled: MangledName,
        args: Vec<Type>,
        ty: Box<Type>,
    ) -> Type {
        Type::Alias {
            mangled,
            package,
            name: name.into(),
            args,
            ty,
        }
    }

    /// Convenience for a non-namespaced prelude interface (`Error`, `Response`, …):
    /// the prelude registers these with `mangled_name = prelude(name)`, so this is
    /// the matching identity. Namespaced prelude types (`Temporal.*`) must instead
    /// use [`Type::interface_ref`] with `extend(prelude("Temporal"), local)`.
    pub fn prelude_interface(name: impl Into<String>, args: Vec<Type>) -> Type {
        let name = name.into();
        let mangled = crate::mangle::prelude(&name);
        Type::interface_ref(Package::prelude(), name, mangled, args)
    }

    /// A non-namespaced prelude class (`Map<K, V>`, `Set<T>`): the prelude
    /// registers these with `mangled_name = prelude(name)`, as it does its
    /// interfaces (see [`Type::prelude_interface`]).
    pub fn prelude_class(name: impl Into<String>, args: Vec<Type>) -> Type {
        let name = name.into();
        let mangled = crate::mangle::prelude(&name);
        Type::class_ref(Package::prelude(), name, mangled, args)
    }

    /// The built-in `Error` class reference — the type of `throw`/`catch` values
    /// and the root of user error subclasses.
    pub fn prelude_error_class() -> Type {
        Type::class_ref(
            Package::prelude(),
            "Error",
            crate::mangle::prelude("Error"),
            Vec::new(),
        )
    }

    /// The built-in `RangeError` class reference — the host-implemented
    /// `Error` subclass for out-of-range failures.
    pub fn prelude_range_error_class() -> Type {
        Type::class_ref(
            Package::prelude(),
            "RangeError",
            crate::mangle::prelude("RangeError"),
            Vec::new(),
        )
    }

    /// Whether a value of this type sits in the erased generic slot, as a
    /// type parameter's does: a type parameter itself, `keyof T`, `T[K]`, a
    /// mapped, conditional or intersection type over one, or a utility
    /// application over a type parameter (`Partial<T>`).
    pub fn lowers_to_erased_slot(&self) -> bool {
        let ty = self.peel();
        matches!(ty, Type::TypeVar(_) | Type::GenericParam { .. }) || ty.is_type_operator()
    }

    /// Whether this is an application of a built-in utility type (`Partial<…>`),
    /// over a type parameter or over the concrete type codegen substituted for
    /// one.
    pub fn is_utility_application(&self) -> bool {
        matches!(self, Type::AliasRef { mangled, .. }
            if crate::utility_names::utility(mangled).is_some())
    }

    /// Whether this is `keyof T`, `T[K]`, a mapped, conditional or
    /// intersection type, or a utility application over a type parameter: a
    /// type computed from type parameters, known only once a call
    /// instantiates them. Concrete callable overload intersections are excluded.
    /// An intersection with a primitive member counts, which [`Type::peel`] reads as that primitive, so a
    /// caller asking of a peeled type never sees it.
    pub fn is_type_operator(&self) -> bool {
        if self.is_callable_intersection() {
            return false;
        }
        matches!(
            self,
            Type::KeyOf(_)
                | Type::IndexedAccess { .. }
                | Type::Mapped { .. }
                | Type::Conditional { .. }
                | Type::Intersection(_)
        ) || crate::utility_names::deferred_application(self).is_some()
    }

    /// Remove display aliases while retaining generic guard identity.
    pub fn without_aliases(&self) -> &Type {
        match self {
            Type::Alias { ty, .. } => ty.without_aliases(),
            _ => self,
        }
    }

    /// Whether this holds every value: `unknown`, or a union of `{}`, `null`
    /// and `undefined` (and possibly more). Through aliases only: a refinement
    /// like `T & unknown` holds only `T`'s values.
    pub fn holds_every_value(&self) -> bool {
        let members: &[Type] = match self.without_aliases() {
            Type::Unknown => return true,
            Type::Union(members) => members,
            _ => return false,
        };
        // Through aliases only: `T & undefined` holds `undefined` only when `T`
        // does.
        members.iter().any(Type::is_empty_object)
            && members
                .iter()
                .any(|m| matches!(m.without_aliases(), Type::Null))
            && members
                .iter()
                .any(|m| matches!(m.without_aliases(), Type::Undefined))
    }

    /// The pieces of a refinement whose shape is a union: `T & ({} | null)`
    /// is `T & {}` and `null`. `None` for any other type.
    pub fn refinement_pieces(&self) -> Option<Vec<Type>> {
        let Type::Refined { original, ty } = self.without_aliases() else {
            return None;
        };
        let Type::Union(parts) = ty.peel() else {
            return None;
        };
        Some(
            parts
                .iter()
                .map(|part| match part.peel() {
                    Type::Null | Type::Undefined | Type::Void => part.clone(),
                    _ => Type::Refined {
                        original: original.clone(),
                        ty: Box::new(part.clone()),
                    },
                })
                .collect(),
        )
    }

    /// Whether this is a narrowed type parameter, like `T & {}`.
    pub fn refines_type_parameter(&self) -> bool {
        matches!(self.without_aliases(), Type::Refined { original, .. }
            if matches!(original.peel(), Type::GenericParam { .. }))
    }

    /// The type a value is used at: through aliases, refinements, `readonly`,
    /// and an intersection with a primitive member, which is that primitive
    /// (`string & { brand: true }` is a `string`).
    pub fn peel(&self) -> &Type {
        let mut t = self;
        loop {
            t = match t {
                Type::Alias { ty, .. } | Type::Refined { ty, .. } | Type::Readonly(ty) => ty,
                Type::Intersection(members) if let Some(primitive) = primitive_member(members) => {
                    primitive
                }
                _ => return t,
            };
        }
    }

    /// `{ [key: string]: unknown }`: any object, interface or class instance,
    /// for host declarations that read a value as an object. Not `{}`, which
    /// also holds primitives that have no object representation.
    pub fn any_object() -> Type {
        Type::Object {
            more_indexes: Vec::new(),
            index: Some(IndexSignature {
                string_keyof_includes_number: false,
                key: Box::new(crate::Type::String),
                value: Box::new(Type::Unknown),
                readonly: false,
            }),
            fields: BTreeMap::new(),
        }
    }

    /// `{}`, the object type with no fields.
    pub fn empty_object() -> Type {
        Type::Object {
            fields: BTreeMap::new(),
            index: None,
            more_indexes: Vec::new(),
        }
    }

    /// Whether this is `{}`: the object type with no fields and no index
    /// signature. As in TypeScript, it holds every value but `null` and
    /// `undefined`, primitives included, so codegen lowers it as `unknown`.
    /// A refinement such as `T & {}` is not `{}`: it holds only `T`'s values.
    pub fn is_empty_object(&self) -> bool {
        let mut t = self;
        while let Type::Alias { ty, .. } | Type::Readonly(ty) = t {
            t = ty;
        }
        matches!(t, Type::Object { fields, index: None, .. } if fields.is_empty())
    }

    /// [`peel`](Self::peel), with `{}` and `object` read as `unknown`: the type whose
    /// representation and run-time operations a value of this type uses.
    /// Codegen matches on this rather than on `peel`, so a `{}` holding a
    /// number is never treated as an object struct. `peel` reads a refinement
    /// as its shape, so `T & {}` lowers as `unknown`, like `T` itself.
    pub fn lowered(&self) -> &Type {
        let peeled = self.peel();
        if peeled.is_empty_object() || matches!(peeled, Type::NonPrimitive) {
            return &Type::Unknown;
        }
        peeled
    }

    /// [`peel`](Self::peel), but stopping at a [`Type::Readonly`] wrapper, for
    /// sites that carry a type onward and must not drop its readonly-ness.
    pub fn peel_preserving_readonly(&self) -> &Type {
        let mut t = self;
        while let Type::Alias { ty, .. } | Type::Refined { ty, .. } = t {
            t = ty;
        }
        t
    }

    /// Whether writes through a value of this type are forbidden because it is a
    /// `readonly` array or tuple, looking through aliases and refinements.
    pub fn is_readonly_array(&self) -> bool {
        matches!(self.peel_preserving_readonly(), Type::Readonly(_))
    }

    /// The element type of a rest parameter's array: `T` for `T[]` or
    /// `readonly T[]`. Not peeled through aliases, since rest lowering matches the
    /// parameter type as written.
    pub fn rest_element(&self) -> Option<&Type> {
        match self {
            Type::Array(element) => Some(element),
            Type::Readonly(inner) => match inner.as_ref() {
                Type::Array(element) => Some(element),
                _ => None,
            },
            _ => None,
        }
    }

    /// A rest parameter's type with any `readonly` removed. Each call packs a
    /// fresh array for the rest, so whether the callee may write to it is the
    /// callee's own concern: two function types relate on their rest elements,
    /// as in tsc.
    pub fn rest_array_ignoring_readonly(&self) -> &Type {
        match self {
            Type::Readonly(inner) if matches!(inner.as_ref(), Type::Array(_)) => inner,
            _ => self,
        }
    }

    /// Whether this is the type of an array that holds no element at any
    /// depth: `never[]`, `never[][]`, as an empty literal is typed.
    pub fn holds_no_element(&self) -> bool {
        match self.peel() {
            Type::Array(element) => {
                matches!(element.peel(), Type::Never) || element.holds_no_element()
            }
            _ => false,
        }
    }

    /// Whether this is a union of only arrays and tuples, which share the `$Array`
    /// representation.
    pub fn is_array_like_union(&self) -> bool {
        match self.peel() {
            Type::Union(members) => members
                .iter()
                .all(|member| matches!(member.peel(), Type::Array(_) | Type::Tuple(_))),
            _ => false,
        }
    }

    /// The element of a union of arrays and tuples read as one array: any
    /// member's element. `None` for any other type. Only reads may go through
    /// it; writing a member's element through the joined type could store
    /// another member's element type.
    pub fn array_like_union_element(&self) -> Option<Type> {
        let Type::Union(members) = self.peel() else {
            return None;
        };
        let elements = members
            .iter()
            .map(|member| match member.peel() {
                Type::Array(element) => Some((**element).clone()),
                Type::Tuple(positions) => Some(positions.element_union()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Type::union(elements))
    }

    /// The arrays and tuples of a union of strings with arrays or tuples, and
    /// nothing else, as their own union. Such a union has no shared
    /// representation, so each use tests `typeof` and takes the string's or the
    /// array's path.
    pub fn string_or_array_union_arrays(&self) -> Option<Type> {
        let Type::Union(members) = self.peel() else {
            return None;
        };
        let (strings, arrays): (Vec<Type>, Vec<Type>) = members
            .iter()
            .cloned()
            .partition(|member| member.peel().is_string_shaped());
        let all_arrays = arrays
            .iter()
            .all(|member| matches!(member.peel(), Type::Array(_) | Type::Tuple(_)));
        (!strings.is_empty() && !arrays.is_empty() && all_arrays).then(|| Type::union(arrays))
    }

    /// The array a union of arrays and tuples reads as: see
    /// [`Self::array_like_union_element`].
    pub fn array_like_union_view(&self) -> Option<Type> {
        self.array_like_union_element()
            .map(|element| Type::Array(Box::new(element)))
    }

    /// Whether this type is `void`, through any depth of alias.
    ///
    /// `void` is the one type with no value slot at all, so a gate that tests
    /// for it decides between "one Wasm result" and "none". Every such gate —
    /// in the typechecker *and* in codegen — must answer the same way for
    /// `type V = void` as for `void`: a bare `matches!(ty, Type::Void)` hands an
    /// aliased `void` a value slot that
    /// codegen's `SymbolTable::value_type`
    /// then refuses to lower. A typecheck gate must not start peeling ahead of
    /// its codegen counterpart, which turns a clean diagnostic into a panic.
    pub fn is_void(&self) -> bool {
        matches!(self.peel(), Type::Void)
    }

    /// Whether a function taking `actual` parameters can stand where one taking
    /// `expected` is called. As in TypeScript, it may declare fewer and ignore
    /// the rest of the arguments; a closure adapter drops them at runtime. Rest
    /// functions keep an exact arity, since their packed array has a slot of its
    /// own.
    pub fn function_arity_fits(actual: usize, expected: usize, has_rest: bool) -> bool {
        actual == expected || (!has_rest && actual < expected)
    }

    /// Whether a value of this type would need a `void` slot at runtime:
    /// `void` itself, or a union that lists it.
    ///
    /// Deliberately one level deep — it does **not** descend into a function's
    /// return type, where `void` is legitimate (`() => void`). Every gate that
    /// refuses `void` in a value or comparison position wants this, not the
    /// bare [`is_void`](Self::is_void). `cond ? f() : 1` and `a ?? f()` are
    /// plain `void`, so no expression builds the union form; a gate that asks
    /// this still refuses one that did, rather than letting it reach codegen.
    pub fn carries_void(&self) -> bool {
        match self.peel() {
            Type::Void => true,
            Type::Union(members) => members.iter().any(|m| matches!(m.peel(), Type::Void)),
            _ => false,
        }
    }

    /// Primitive operations shared by enums and homogeneous literal unions,
    /// without widening their type identity or changing assignability.
    pub fn primitive_behavior(&self) -> &Type {
        match self.peel() {
            Type::NumberEnum { .. } => &Type::Number,
            Type::StringEnum { .. } | Type::TemplateLiteral { .. } => &Type::String,
            Type::BooleanLiteral(_) => &Type::Boolean,
            Type::BigIntLiteral(_) => &Type::BigInt,
            Type::Union(members)
                if !members.is_empty()
                    && members.iter().all(|member| {
                        matches!(
                            member.primitive_behavior(),
                            Type::Number | Type::NumberLiteral(_)
                        )
                    }) =>
            {
                &Type::Number
            }
            Type::Union(members)
                if !members.is_empty()
                    && members
                        .iter()
                        .all(|member| matches!(member.primitive_behavior(), Type::BigInt)) =>
            {
                &Type::BigInt
            }
            Type::Union(members)
                if !members.is_empty() && members.iter().all(Type::is_string_shaped) =>
            {
                &Type::String
            }
            ty => ty,
        }
    }

    /// Whether every value of this type is a bigint: `bigint`, a bigint literal
    /// type, or a union or alias of those.
    pub fn is_bigint(&self) -> bool {
        matches!(self.primitive_behavior(), Type::BigInt)
    }

    /// This type with literal types replaced by the primitive they are a literal of.
    ///
    /// A literal type is only sound where the value cannot change, so inference keeps
    /// it at a `const` binding and widens here at every position that is mutable or
    /// whose type is inferred from its contents — a `let` binding, an array element,
    /// an object-literal property, a generic argument. `const a = 1` is `1`, but
    /// `let b = a` is `number`, matching TypeScript.
    ///
    /// An enum member literal type `E.A` widens to its enum `E`, not to the
    /// enum's primitive: the enum is a nominal type whose identity its members
    /// are checked against. Use [`primitive_behavior`](Self::primitive_behavior)
    /// for the primitive.
    pub fn widen_literal(&self) -> Type {
        match self {
            Type::NumberLiteral(_) => Type::Number,
            Type::StringLiteral(_) => Type::String,
            Type::BooleanLiteral(_) => Type::Boolean,
            Type::BigIntLiteral(_) => Type::BigInt,
            _ if self.is_enum_member() => self.without_enum_member(),
            // A union widens memberwise, which also collapses it when the members
            // share a base: `1 | 2` is `number`, not `number | number`, because
            // `Type::union` deduplicates.
            Type::Union(members) => Type::union(without_members_of_empty_object(
                members.iter().map(Type::widen_literal).collect(),
            )),
            _ => self.clone(),
        }
    }

    /// The primitive this literal type, or union of literals of one
    /// primitive, is a literal of: `number` for `1 | 2`, `None` for
    /// `1 | "a"` or a type that is no literal.
    pub fn literal_base(&self) -> Option<Type> {
        let widened = self.widen_literal();
        (widened != *self && matches!(widened, Type::Number | Type::String | Type::Boolean))
            .then_some(widened)
    }

    /// The unboxed primitive (`Type::Number` for `f64`, `Type::Boolean` for `i32`)
    /// a homogeneous union collapses to in Wasm value lowering, if any.
    ///
    /// Must agree with codegen's `SymbolTable::value_type`, which lowers a
    /// union whose members share one lowering to that lowering, so typecheck-time
    /// box/cast gates and JSON/output encoders match signature lowering. Members
    /// are compared after `lowered()`, as `value_type` does. Numeric enums stay
    /// excluded because they lower to `(ref $BoxedNumber)`, not `f64`.
    pub fn unboxed_union_primitive(&self) -> Option<&'static Type> {
        let Type::Union(members) = self.lowered() else {
            return None;
        };
        if members.is_empty() {
            return None;
        }
        if Self::all_lowered_members(members, &|member| {
            matches!(member, Type::Number | Type::NumberLiteral(_))
        }) {
            Some(&Type::Number)
        } else if Self::all_lowered_members(members, &|member| {
            matches!(member, Type::Boolean | Type::BooleanLiteral(_))
        }) {
            Some(&Type::Boolean)
        } else {
            None
        }
    }

    /// Whether this union lowers to a reference slot (`$Object` and friends)
    /// rather than an unboxed scalar.
    pub fn is_boxed_union(&self) -> bool {
        matches!(self.peel(), Type::Union(_)) && self.unboxed_union_primitive().is_none()
    }

    fn all_lowered_members(members: &[Type], leaf: &dyn Fn(&Type) -> bool) -> bool {
        members.iter().all(|member| match member.lowered() {
            Type::Union(inner) => Self::all_lowered_members(inner, leaf),
            lowered => leaf(lowered),
        })
    }

    /// Whether every part of this type is a string — a `string`, a
    /// string-literal type, or a union of those.
    ///
    /// The typechecker, the import collector, and codegen must agree on this
    /// exactly: a shape accepted by one and not the others emits a `$string`
    /// into an `f64` slot, which fails Wasm validation rather than type
    /// checking. Contrast [`contains_string`](Self::contains_string), which
    /// asks the `any` question.
    pub fn is_string_shaped(&self) -> bool {
        match self.peel() {
            Type::String
            | Type::TemplateLiteral { .. }
            | Type::StringLiteral(_)
            | Type::StringEnum { .. } => true,
            Type::Union(members) => members.iter().all(Type::is_string_shaped),
            _ => false,
        }
    }

    /// Whether *some* part of this type is a string. Diagnostics-only: it is
    /// what decides whether a rejected operand still deserves the "convert
    /// first" help, so `string | null` gets it.
    pub fn contains_string(&self) -> bool {
        match self.peel() {
            Type::String
            | Type::TemplateLiteral { .. }
            | Type::StringLiteral(_)
            | Type::StringEnum { .. } => true,
            Type::Union(members) => members.iter().any(Type::contains_string),
            _ => false,
        }
    }

    /// Whether any member, through unions, satisfies `leaf`, which sees peeled
    /// types. Syntactic: an alias reference is a leaf, not expanded; the
    /// typechecker's `any_resolved_member` follows alias bodies through its
    /// resolver.
    pub fn any_member(&self, leaf: &dyn Fn(&Type) -> bool) -> bool {
        match self.peel() {
            Type::Union(members) => members.iter().any(|member| member.any_member(leaf)),
            member => leaf(member),
        }
    }

    /// Whether every member, through unions, satisfies `leaf`. Syntactic,
    /// like [`Type::any_member`].
    pub fn all_members(&self, leaf: &dyn Fn(&Type) -> bool) -> bool {
        !self.any_member(&|member| !leaf(member))
    }

    /// Whether `null` is spelled among the members. Syntactic, unlike the
    /// typechecker's `type_admits_null`: `unknown` doesn't count.
    pub fn spells_null(&self) -> bool {
        self.any_member(&|member| matches!(member, Type::Null))
    }

    /// Whether `undefined`, or an erased `void` result, is spelled among the
    /// members. `unknown` and type parameters don't count.
    pub fn spells_undefined(&self) -> bool {
        self.any_member(&|member| matches!(member, Type::Undefined | Type::Void))
    }

    /// Whether a value of the member type `leaf` has no JSON text at the
    /// document root, so `JSON.stringify` would return `undefined` for it.
    /// The call is typed `string`; that missing text is a missing read.
    /// Objects and arrays holding such values still produce a document.
    pub fn stringifies_to_undefined(leaf: &Type) -> bool {
        // `{}` may hold a function, as `unknown` may.
        matches!(
            leaf.lowered(),
            Type::Undefined
                | Type::Void
                | Type::Unknown
                | Type::GenericParam { .. }
                | Type::TypeVar(_)
                | Type::IndexedAccess { .. }
                | Type::Conditional { .. }
                | Type::Intersection(_)
                | Type::Function { .. }
        )
    }

    /// This function type with `generics` as its own type parameters; any
    /// other type unchanged.
    /// This function type with its own type parameters renamed by position
    /// (`$0`, `$1`, …) in their bounds, defaults, its parameters, its return
    /// type and its predicate, so two generic function types that differ only
    /// in those names are equal. Any other type is returned as it is.
    pub fn with_positional_type_parameters(&self) -> Type {
        let Type::Function {
            generics,
            params,
            optional,
            ret,
            predicate,
            has_rest,
        } = self
        else {
            return self.clone();
        };
        if generics.is_empty() {
            return self.clone();
        }
        let positional: Vec<String> = (0..generics.len())
            .map(|position| format!("${position}"))
            .collect();
        let renames: BTreeMap<&str, Type> = generics
            .names
            .iter()
            .map(String::as_str)
            .zip(positional.iter().cloned().map(Type::TypeVar))
            .collect();
        let rename = |ty: &Type| {
            crate::type_size::substitute_type_vars(ty, &|name| renames.get(name).cloned())
        };
        let mut constraints = BTreeMap::new();
        let mut defaults = BTreeMap::new();
        for (name, renamed) in generics.names.iter().zip(&positional) {
            if let Some(bound) = generics.constraints.get(name) {
                constraints.insert(renamed.clone(), rename(bound));
            }
            if let Some(default) = generics.defaults.get(name) {
                defaults.insert(renamed.clone(), rename(default));
            }
        }
        Type::Function {
            generics: crate::GenericParameters {
                names: positional,
                constraints: Box::new(constraints),
                defaults: Box::new(defaults),
            },
            params: params.iter().map(rename).collect(),
            optional: *optional,
            ret: Box::new(rename(ret)),
            predicate: predicate.as_ref().map(|predicate| {
                Box::new(TypePredicate {
                    asserted_type: rename(&predicate.asserted_type),
                    ..(**predicate).clone()
                })
            }),
            has_rest: *has_rest,
        }
    }

    /// Whether this is a function type with its own type parameters
    /// (through aliases and `readonly`).
    pub fn is_generic_function(&self) -> bool {
        matches!(self.peel(), Type::Function { generics, .. } if !generics.is_empty())
    }

    pub fn with_type_parameters(self, generics: crate::GenericParameters) -> Type {
        match self {
            Type::Function {
                params,
                optional,
                ret,
                predicate,
                has_rest,
                ..
            } => Type::Function {
                generics,
                params,
                optional,
                ret,
                predicate,
                has_rest,
            },
            other => other,
        }
    }

    /// Normalizes to a flat member list that is unique *by peeled type*.
    ///
    /// Both halves peel because a nominal key is unsound here: an alias whose
    /// body is a union is a nested union in disguise, and every downstream
    /// per-member probe (`value_type`'s nullability test, narrowing's member
    /// walk) reads it as one opaque member. Deduping nominally leaves
    /// `N | number` as a two-member union that no operator is defined on.
    ///
    /// The alias label a union displays therefore survives only where it is
    /// still a single member: an alias of a union is replaced by its members,
    /// and among duplicates the alias-labelled spelling wins regardless of
    /// source order, so `N | number` and `number | N` both keep `N`.
    ///
    /// `peel` stops at a *recursive* alias (it is a name, not a body), so a
    /// recursive alias never dedups against its own expansion. Both spellings
    /// lower the same way, so this costs a redundant member, not correctness.
    pub fn union(members: Vec<Type>) -> Type {
        if members.iter().any(|m| matches!(m.peel(), Type::Error)) {
            return Type::Error;
        }
        // `unknown | T` → `unknown`; peels aliases so `type Dyn = unknown` still collapses.
        if members.iter().any(|m| matches!(m.peel(), Type::Unknown)) {
            return Type::Unknown;
        }
        // `T | never` → `T`. After Error/Unknown checks so cascading-silence wins.
        let members: Vec<Type> = members
            .into_iter()
            .filter(|m| !matches!(m.peel(), Type::Never))
            .collect();
        let mut flat: Vec<Type> = Vec::new();
        for m in members {
            match m.without_aliases() {
                Type::Union(inner) => flat.extend(inner.iter().cloned()),
                _ => flat.push(m),
            }
        }
        sort_and_dedup_members(&mut flat);
        fold_boolean_literals(&mut flat);
        fold_enum_members(&mut flat);
        // `T | (T & {})` holds `T`'s values: the refinement adds nothing.
        let refines_a_member = |member: &Type| {
            matches!(member, Type::Refined { original, .. }
                if flat.iter().any(|other| other.without_aliases() == original.without_aliases()))
        };
        let kept: Vec<Type> = flat
            .iter()
            .filter(|member| !refines_a_member(member))
            .cloned()
            .collect();
        flat = kept;
        // `object | {}` holds `{}`'s values: `object` adds nothing.
        if flat.iter().any(Type::is_empty_object) {
            flat.retain(|member| !matches!(member.peel(), Type::NonPrimitive));
        }
        if flat.len() > 1 {
            return Type::Union(flat);
        }
        match flat.into_iter().next() {
            Some(member) => member,
            None => Type::Never,
        }
    }

    /// The concrete function intersection used for an overload set, whose
    /// values are callable and cannot be nullish despite the erased ABI.
    #[doc(hidden)]
    pub fn is_callable_intersection(&self) -> bool {
        matches!(self.peel(), Type::Intersection(members) if members.len() >= 2 && members.iter().all(|member| matches!(member.peel(), Type::Function { .. })))
    }

    /// The canonical [`Type::Intersection`] of `members`: nested
    /// intersections flattened and members deduplicated through aliases,
    /// preserving operand order for overload resolution. `unknown` members add nothing, nor
    /// does a primitive another member narrows (`"a" & string` is `"a"`). A
    /// `never` member makes it `never`, as do two different primitives
    /// (`number & string`, `string & null`) or literals (`"a" & "b"`). One
    /// member left is that member.
    ///
    /// It doesn't otherwise evaluate: object members aren't merged, an
    /// intersection with a union isn't distributed, and other empty
    /// intersections (`null & { a: 1 }`, `E.A & E.B`) are kept. A front end
    /// builds one only where the intersection stays generic or keeps a
    /// primitive.
    pub fn intersection(members: Vec<Type>) -> Type {
        if members.iter().any(|m| matches!(m.peel(), Type::Error)) {
            return Type::Error;
        }
        if members.iter().any(|m| matches!(m.peel(), Type::Never)) {
            return Type::Never;
        }
        let mut flat: Vec<Type> = Vec::new();
        for member in members {
            match member.without_aliases() {
                Type::Intersection(inner) => flat.extend(inner.iter().cloned()),
                Type::Unknown => {}
                _ => flat.push(member),
            }
        }
        if has_no_common_value(&flat) {
            return Type::Never;
        }
        // `"a" & string` is `"a"`. Only a bare base goes: a refinement or a
        // branded primitive that peels to it carries more than the base.
        let narrowed: BTreeSet<Type> = flat
            .iter()
            .filter_map(|member| narrowed_base(member.peel()))
            .collect();
        flat.retain(|member| !narrowed.contains(member.without_aliases()));
        // Callable intersections resolve overloads from left to right. Keep
        // the first occurrence of a member instead of sorting away that order.
        let mut seen = BTreeSet::new();
        flat.retain(|member| seen.insert(member.without_aliases().clone()));
        if flat.len() > 1 {
            return Type::Intersection(flat);
        }
        flat.into_iter().next().unwrap_or(Type::Unknown)
    }

    /// The members of a union of two or more interface instances, such as
    /// `Iterator<number> | Iterator<string>`; `None` for any other type.
    #[doc(hidden)]
    pub fn interface_instance_union_members(&self) -> Option<&[Type]> {
        let Type::Union(members) = self.peel() else {
            return None;
        };
        (members.len() > 1
            && members
                .iter()
                .all(|member| matches!(member.peel(), Type::InterfaceRef { .. })))
        .then_some(members.as_slice())
    }

    /// The distinct primitive receiver types of a union, if every member is
    /// primitive. Literal members share their base type's methods.
    #[doc(hidden)]
    pub fn primitive_union_members(&self) -> Option<Vec<Type>> {
        let Type::Union(members) = self.peel() else {
            return None;
        };
        let mut primitives = std::collections::BTreeSet::new();
        for member in members {
            primitives.insert(match member.primitive_behavior() {
                Type::Number | Type::NumberLiteral(_) => Type::Number,
                Type::String | Type::StringLiteral(_) => Type::String,
                Type::Boolean => Type::Boolean,
                Type::BigInt => Type::BigInt,
                _ => return None,
            });
        }
        (!primitives.is_empty()).then(|| primitives.into_iter().collect())
    }

    /// For method dispatch. Erased generics route to `Object`. Aliases peel. Returns `None`
    /// for function, void, null, and error. The first tuple element is the owning package
    /// for diagnostics; the mangled name is the structural lookup key. Built-in
    /// interfaces (`Number`, `Array`, `Object`, …) live in the prelude package.
    pub fn interface_routing(&self) -> Option<(MangledName, &str, &str, Vec<Type>)> {
        let prelude = crate::mangle::PRELUDE_PACKAGE;
        match self.primitive_behavior() {
            // A literal type routes to its base's interface: `"abc".at(0)` resolves the
            // same members a `string` receiver does. The prelude `Number`/`String`
            // interfaces expose no mutating members, so routing a literal there cannot
            // invalidate it.
            Type::Number | Type::NumberLiteral(_) => Some((
                crate::mangle::prelude("Number"),
                prelude,
                "Number",
                Vec::new(),
            )),
            Type::BigInt => Some((
                crate::mangle::prelude("BigInt"),
                prelude,
                "BigInt",
                Vec::new(),
            )),
            Type::Boolean => Some((
                crate::mangle::prelude("Boolean"),
                prelude,
                "Boolean",
                Vec::new(),
            )),
            Type::String | Type::StringLiteral(_) => Some((
                crate::mangle::prelude("String"),
                prelude,
                "String",
                Vec::new(),
            )),
            Type::Uint8Array => Some((
                crate::mangle::prelude("Uint8Array"),
                prelude,
                "Uint8Array",
                Vec::new(),
            )),
            Type::Array(elem) => Some((
                crate::mangle::prelude("Array"),
                prelude,
                "Array",
                vec![(**elem).clone()],
            )),
            // Tuples are arrays at runtime; route to `Array` with the positions'
            // union as the element type so reads (`length`, `map`, `at`, …) flow
            // through. Mutating methods are rejected separately at the call site.
            Type::Tuple(elements) => Some((
                crate::mangle::prelude("Array"),
                prelude,
                "Array",
                vec![elements.element_union()],
            )),
            Type::Object { .. }
            | Type::NonPrimitive
            | Type::TypeVar(_)
            | Type::GenericParam { .. } => Some((
                crate::mangle::prelude("Object"),
                prelude,
                "Object",
                Vec::new(),
            )),
            Type::InterfaceRef {
                mangled,
                package,
                name,
                args,
                ..
            }
            | Type::ClassRef {
                mangled,
                package,
                name,
                args,
                ..
            } => Some((
                mangled.clone(),
                package.as_str(),
                name.as_str(),
                args.clone(),
            )),
            // Enum values route to Object (not Number/String) to keep the API surface minimal.
            Type::NumberEnum { .. } | Type::StringEnum { .. } => Some((
                crate::mangle::prelude("Object"),
                prelude,
                "Object",
                Vec::new(),
            )),
            // `unknown` routes to Object so vtable methods work.
            Type::Unknown => Some((
                crate::mangle::prelude("Object"),
                prelude,
                "Object",
                Vec::new(),
            )),
            _ => None,
        }
    }
}

/// `ty` as written beside a `?` marker, which already admits `undefined`: without
/// its `undefined` member. A type that is only `undefined` stays as it is.
/// Every renderer of optional parameters shows them through this, except
/// `type_rendering`'s `Frame::Optional`, which applies the same rule to
/// borrowed members.
#[doc(hidden)]
pub fn shown_beside_optional_marker(ty: &Type) -> Type {
    match ty.peel() {
        Type::Union(members) => Type::union(
            members
                .iter()
                .filter(|member| !matches!(member.peel(), Type::Undefined))
                .cloned()
                .collect(),
        ),
        _ => ty.clone(),
    }
}

/// `s` escaped for a double-quoted string the way `tsc` prints a string literal
/// type (`escapeString` in TypeScript's `utilities.ts`): `"G\"HI"`, `"a\nb"`.
#[doc(hidden)]
pub fn escape_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = crate::literal_units::literal_chars(s).peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            Ok(c) => c,
            Err(lone) => {
                out.push_str(&format!("\\u{lone:04X}"));
                continue;
            }
        };
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            '\u{c}' => out.push_str("\\f"),
            // `\0` before a digit would read as an octal escape.
            '\0' if chars
                .peek()
                .is_some_and(|next| next.is_ok_and(|d| d.is_ascii_digit())) =>
            {
                out.push_str("\\x00");
            }
            '\0' => out.push_str("\\0"),
            '\u{0}'..='\u{1f}' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push_str(&format!("\\u{:04X}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// The [`Type::BigIntLiteral`] of a bigint literal's decimal digits, as the
/// lexer writes them.
pub fn bigint_literal_type(digits: &str) -> Type {
    Type::BigIntLiteral(canonical_bigint_digits(digits))
}

/// `digits` negated, in [`Type::BigIntLiteral`]'s spelling: `-0n` is `0n`.
pub fn negate_bigint_digits(digits: &str) -> String {
    let canonical = canonical_bigint_digits(digits);
    if canonical == "0" {
        return canonical;
    }
    match canonical.strip_prefix('-') {
        Some(magnitude) => magnitude.to_string(),
        None => format!("-{canonical}"),
    }
}

/// `digits` without leading zeros, keeping a sign, and `0` for zero.
fn canonical_bigint_digits(digits: &str) -> String {
    let (sign, magnitude) = match digits.strip_prefix('-') {
        Some(magnitude) => ("-", magnitude),
        None => ("", digits),
    };
    match magnitude.trim_start_matches('0') {
        "" => "0".to_string(),
        trimmed => format!("{sign}{trimmed}"),
    }
}

/// Drops the members a `{}` among `members` already holds: every one that
/// cannot be `null` or `undefined` and is no bare type parameter. TypeScript
/// reduces a union this way when it widens a literal, joins flow types and
/// types `a ?? b`.
pub fn without_members_of_empty_object(members: Vec<Type>) -> Vec<Type> {
    if !members.iter().any(Type::is_empty_object) {
        return members;
    }
    members
        .into_iter()
        .filter(|member| member.is_empty_object() || may_hold_values_outside_empty_object(member))
        .collect()
}

/// Whether `ty` may hold a value `{}` does not: `null` or `undefined` (as
/// `T & ({} | undefined)` may), or any value of a type parameter.
fn may_hold_values_outside_empty_object(ty: &Type) -> bool {
    match ty.peel() {
        Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Unknown
        | Type::GenericParam { .. }
        | Type::TypeVar(_) => true,
        Type::Union(members) => members.iter().any(may_hold_values_outside_empty_object),
        _ => false,
    }
}

/// `boolean` is `true | false`: a union holding both literals, or `boolean`
/// and either literal, holds exactly `boolean`. `members` is sorted and
/// deduplicated, and stays so.
fn fold_boolean_literals(members: &mut Vec<Type>) {
    let is_boolean = |m: &Type| matches!(m.without_aliases(), Type::Boolean);
    let is_literal = |m: &Type| matches!(m.without_aliases(), Type::BooleanLiteral(_));
    let literals = members.iter().filter(|m| is_literal(m)).count();
    let has_boolean = members.iter().any(is_boolean);
    if literals == 0 || (literals == 1 && !has_boolean) {
        return;
    }
    members.retain(|m| !is_literal(m));
    if !has_boolean {
        let at = members.partition_point(|m| m.without_aliases() < &Type::Boolean);
        members.insert(at, Type::Boolean);
    }
}

/// Reduces enum types as TypeScript does: a member beside its enum is absorbed
/// by it, members naming every member of their enum are the enum, and an enum
/// or member beside its primitive (`E | number`) is absorbed by the primitive.
/// Leaves `members` sorted and deduplicated.
fn fold_enum_members(members: &mut Vec<Type>) {
    absorb_enums_into_primitives(members);
    let complete = complete_enums(members);
    if complete.is_empty() {
        return;
    }
    for member in members.iter_mut() {
        if let Type::NumberEnum { mangled, .. } | Type::StringEnum { mangled, .. } =
            member.without_aliases()
            && complete.contains(mangled)
        {
            *member = member.without_aliases().without_enum_member();
        }
    }
    members.sort_by(|a, b| a.without_aliases().cmp(b.without_aliases()));
    members.dedup_by(|a, b| a.without_aliases() == b.without_aliases());
}

/// Drops every enum type and member beside the primitive it holds.
fn absorb_enums_into_primitives(members: &mut Vec<Type>) {
    let has = |base: &Type| members.iter().any(|m| m.without_aliases() == base);
    let (has_number, has_string) = (has(&Type::Number), has(&Type::String));
    members.retain(|m| match m.without_aliases() {
        Type::NumberEnum { .. } => !has_number,
        Type::StringEnum { .. } => !has_string,
        _ => true,
    });
}

/// The enums `members` holds whole: as the enum itself, or by naming every
/// one of its members.
fn complete_enums(members: &[Type]) -> BTreeSet<MangledName> {
    struct NamedMembers<'a> {
        member_count: usize,
        names: BTreeSet<&'a str>,
    }
    let mut named: BTreeMap<&MangledName, NamedMembers> = BTreeMap::new();
    let mut whole: BTreeSet<&MangledName> = BTreeSet::new();
    for member in members {
        let ty = member.without_aliases();
        if let Some((mangled, name, member_count)) = ty.enum_member_name() {
            named
                .entry(mangled)
                .or_insert_with(|| NamedMembers {
                    member_count,
                    names: BTreeSet::new(),
                })
                .names
                .insert(name);
        } else if let Type::NumberEnum { mangled, .. } | Type::StringEnum { mangled, .. } = ty {
            whole.insert(mangled);
        }
    }
    named
        .into_iter()
        .filter(|(mangled, named)| {
            whole.contains(mangled) || named.names.len() >= named.member_count
        })
        .map(|(mangled, _)| mangled.clone())
        .collect()
}

impl Type {
    pub fn render_checked(
        &self,
        limits: crate::rendering::RenderLimits,
    ) -> Result<crate::rendering::RenderedText, crate::rendering::RenderError> {
        crate::type_rendering::render(self, limits)
    }
}

/// A union's members in the order they are printed. Members are stored in
/// canonical order, which puts `null` and `undefined` first; they print last,
/// as TypeScript prints them: `string | null | undefined`.
pub fn union_display_order(members: &[Type]) -> Vec<&Type> {
    let mut ordered: Vec<&Type> = members.iter().collect();
    ordered.sort_by_key(|m| match m {
        Type::Null => 1,
        Type::Undefined => 2,
        _ => 0,
    });
    ordered
}

/// Sorts union members by their peeled key, which groups
/// alias-labelled duplicates next to their body, and drops the duplicates.
/// Aliases rank first within a group, so `dedup_by` keeps the earlier
/// element: the name the user wrote.
fn sort_and_dedup_members(members: &mut Vec<Type>) {
    let alias_rank = |t: &Type| u8::from(!matches!(t, Type::Alias { .. }));
    members.sort_by(|a, b| {
        a.without_aliases()
            .cmp(b.without_aliases())
            .then_with(|| alias_rank(a).cmp(&alias_rank(b)))
    });
    members.dedup_by(|a, b| a.without_aliases() == b.without_aliases());
}

/// The primitive an intersection's `members` are used as, peeled: `string`
/// in `string & { brand: true }`. A literal, template or enum member is
/// preferred to its base, since it is the narrower of the two. Each member
/// is peeled once, so nested intersections cost linear time.
fn primitive_member(members: &[Type]) -> Option<&Type> {
    let mut base_member = None;
    for member in members {
        let peeled = member.peel();
        if narrowed_base(peeled).is_some() {
            return Some(peeled);
        }
        if primitive_base(peeled).is_some() {
            base_member = base_member.or(Some(peeled));
        }
    }
    base_member
}

/// The base primitive a peeled literal, template or enum type narrows:
/// `string` for `"a"`. `None` for a base primitive itself and for any other
/// type.
fn narrowed_base(ty: &Type) -> Option<Type> {
    primitive_base(ty).filter(|base| base != ty)
}

/// Whether no value is in every one of `members`: two of them hold
/// different primitives (`null` and `undefined` included), or different
/// literals.
fn has_no_common_value(members: &[Type]) -> bool {
    let peeled: Vec<&Type> = members.iter().map(Type::peel).collect();
    let kind = |ty: &Type| match ty {
        Type::Null => Some(Type::Null),
        Type::Undefined | Type::Void => Some(Type::Undefined),
        ty => primitive_base(ty),
    };
    let mut kinds = peeled.iter().filter_map(|ty| kind(ty));
    if let Some(first) = kinds.next()
        && kinds.any(|other| other != first)
    {
        return true;
    }
    let literals: BTreeSet<&Type> = peeled
        .into_iter()
        .filter(|ty| {
            matches!(
                ty,
                Type::NumberLiteral(_)
                    | Type::StringLiteral(_)
                    | Type::BooleanLiteral(_)
                    | Type::BigIntLiteral(_)
            )
        })
        .collect();
    literals.len() > 1
}

/// The primitive whose values a peeled type holds: its base type for a
/// literal, template or enum. Unlike [`Type::primitive_behavior`], a union of
/// literals has none: an intersection's member gives the intersection a
/// primitive representation only when it is one primitive type.
fn primitive_base(ty: &Type) -> Option<Type> {
    Some(match ty {
        Type::Number | Type::NumberLiteral(_) | Type::NumberEnum { .. } => Type::Number,
        Type::BigInt | Type::BigIntLiteral(_) => Type::BigInt,
        Type::String
        | Type::StringLiteral(_)
        | Type::TemplateLiteral { .. }
        | Type::StringEnum { .. } => Type::String,
        Type::Boolean | Type::BooleanLiteral(_) => Type::Boolean,
        _ => return None,
    })
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.render_checked(crate::rendering::RenderLimits::default()) {
            Ok(rendered) => f.write_str(&rendered.text),
            Err(_) => f.write_str("[diagnostic type unavailable]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{IndexSignature, Package, PredicateKind, PredicateSubject, Type, TypePredicate};

    fn signature(key: Type, value: Type) -> IndexSignature {
        IndexSignature {
            string_keyof_includes_number: true,
            key: Box::new(key),
            value: Box::new(value),
            readonly: false,
        }
    }

    fn pattern(prefix: &str) -> Type {
        Type::TemplateLiteral {
            parts: vec![prefix.into(), String::new()],
            substitutions: vec![Type::String],
        }
    }

    #[test]
    fn several_index_signatures_keep_the_string_one_first() {
        let (index, more) = super::split_index_signatures(vec![
            signature(pattern("b"), Type::Number),
            signature(Type::String, Type::Unknown),
            signature(Type::Number, Type::Number),
            signature(pattern("b"), Type::Number),
        ]);
        assert_eq!(index, Some(signature(Type::String, Type::Unknown)));
        assert_eq!(more.len(), 2, "equal signatures collapse: {more:?}");
        let (index, more) = super::split_index_signatures(vec![
            signature(pattern("b"), Type::String),
            signature(pattern("a"), Type::Number),
        ]);
        assert_eq!(index, Some(signature(pattern("a"), Type::Number)));
        assert_eq!(more, vec![signature(pattern("b"), Type::String)]);
    }

    #[test]
    fn more_indexes_are_serialized_only_when_present() {
        let one = Type::Object {
            fields: Default::default(),
            index: Some(signature(Type::String, Type::Number)),
            more_indexes: Vec::new(),
        };
        let json = serde_json::to_string(&one).unwrap();
        assert!(!json.contains("more_indexes"), "{json}");
        assert_eq!(serde_json::from_str::<Type>(&json).unwrap(), one);
        let two = Type::Object {
            fields: Default::default(),
            index: Some(signature(pattern("a"), Type::Number)),
            more_indexes: vec![signature(pattern("b"), Type::String)],
        };
        let json = serde_json::to_string(&two).unwrap();
        assert!(json.contains("more_indexes"), "{json}");
        assert_eq!(serde_json::from_str::<Type>(&json).unwrap(), two);
        assert_eq!(
            two.to_string(),
            "{ [key: `a${string}`]: number; [key: `b${string}`]: string }"
        );
    }

    #[test]
    fn predicate_kind_is_serialized_only_for_an_assertion() {
        let guard = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::String,
            kind: PredicateKind::Guard,
            subject: PredicateSubject::Parameter,
        };
        let json = serde_json::to_string(&guard).unwrap();
        assert_eq!(json, r#"{"parameter_index":0,"asserted_type":"String"}"#);
        assert_eq!(serde_json::from_str::<TypePredicate>(&json).unwrap(), guard);
        for kind in [PredicateKind::Asserts, PredicateKind::AssertsTruthy] {
            let assertion = TypePredicate {
                kind,
                ..guard.clone()
            };
            let json = serde_json::to_string(&assertion).unwrap();
            assert!(json.contains(r#""kind""#), "{json}");
            assert!(!json.contains(r#""subject""#), "{json}");
            assert_eq!(
                serde_json::from_str::<TypePredicate>(&json).unwrap(),
                assertion
            );
        }
    }

    #[test]
    fn predicate_subject_this_serializes_and_roundtrips() {
        let this_guard = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::String,
            kind: PredicateKind::Guard,
            subject: PredicateSubject::This,
        };
        let json = serde_json::to_string(&this_guard).unwrap();
        assert_eq!(
            json,
            r#"{"parameter_index":0,"asserted_type":"String","subject":"This"}"#
        );
        assert_eq!(
            serde_json::from_str::<TypePredicate>(&json).unwrap(),
            this_guard
        );
        for (kind, asserted_type) in [
            (PredicateKind::Asserts, Type::String),
            (PredicateKind::AssertsTruthy, Type::Unknown),
        ] {
            let predicate = TypePredicate {
                parameter_index: 0,
                asserted_type,
                kind,
                subject: PredicateSubject::This,
            };
            let json = serde_json::to_string(&predicate).unwrap();
            assert!(json.contains(r#""subject":"This""#), "{json}");
            assert!(json.contains(r#""kind""#), "{json}");
            assert_eq!(
                serde_json::from_str::<TypePredicate>(&json).unwrap(),
                predicate
            );
        }
    }

    #[test]
    fn this_predicates_compare_equal_regardless_of_parameter_index() {
        let a = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::String,
            kind: PredicateKind::Guard,
            subject: PredicateSubject::This,
        };
        let b = TypePredicate {
            parameter_index: 5,
            ..a.clone()
        };
        let param = TypePredicate {
            subject: PredicateSubject::Parameter,
            ..a.clone()
        };
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), std::cmp::Ordering::Equal);
        assert_ne!(a, param);
        assert_ne!(a.cmp(&param), std::cmp::Ordering::Equal);

        let fn_of = |predicate: TypePredicate| Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::Boolean),
            predicate: Some(Box::new(predicate)),
            has_rest: false,
            optional: 0,
        };
        assert_eq!(Type::union(vec![fn_of(a.clone()), fn_of(b)]), fn_of(a));
    }

    #[test]
    fn tuple_mapping_preserves_optional_positions() {
        let tuple = super::TupleType {
            elements: vec![Type::NumberLiteral(super::LiteralF64(1.0)), Type::Undefined],
            optional: 1,
            variadic: None,
        };
        let mapped = tuple.map(Type::widen_literal);
        assert_eq!(mapped.optional, 1);
        assert_eq!(mapped.required_len(), 1);
        assert_eq!(mapped.elements, vec![Type::Number, Type::Undefined]);
    }

    #[test]
    fn variadic_tuple_serde_preserves_existing_json_and_roundtrips() {
        let fixed = super::TupleType::from(vec![Type::Number, Type::String]);
        let fixed_json = serde_json::to_string(&fixed).expect("serializes");
        assert!(!fixed_json.contains("variadic"), "{fixed_json}");
        let legacy = r#"{"elements":["Number","String"],"optional":0}"#;
        assert_eq!(
            serde_json::from_str::<super::TupleType>(legacy).expect("deserializes legacy"),
            fixed
        );

        let variadic = super::TupleType {
            elements: vec![Type::String, Type::Boolean],
            optional: 0,
            variadic: Some(super::Variadic {
                at: 1,
                ty: Box::new(Type::TypeVar("U".into())),
            }),
        };
        let variadic_json = serde_json::to_string(&variadic).expect("serializes variadic");
        assert!(variadic_json.contains("variadic"), "{variadic_json}");
        assert_eq!(
            serde_json::from_str::<super::TupleType>(&variadic_json).expect("roundtrips"),
            variadic
        );
    }

    #[test]
    fn variadic_tuple_normalization_matches_typescript() {
        let num_lit = |n: f64| Type::NumberLiteral(super::LiteralF64(n));
        let num_arr = || Type::Array(Box::new(Type::Number));
        let str_arr = || Type::Array(Box::new(Type::String));
        let bool_arr = || Type::Array(Box::new(Type::Boolean));
        let variadic_of = |elements: Vec<Type>, optional: usize, at: usize, ty: Type| {
            super::TupleType {
                elements,
                optional,
                variadic: Some(super::Variadic {
                    at,
                    ty: Box::new(ty),
                }),
            }
            .normalize()
        };

        // [...[1, 2]] -> [1, 2]
        let pair = Type::Tuple(vec![num_lit(1.0), num_lit(2.0)].into());
        assert_eq!(variadic_of(vec![], 0, 0, pair.clone()), pair);

        // [...number[]] -> number[]
        assert_eq!(variadic_of(vec![], 0, 0, num_arr()), num_arr());

        // [...readonly [1, 2]] -> [1, 2]
        assert_eq!(
            variadic_of(vec![], 0, 0, Type::Readonly(Box::new(pair.clone()))),
            pair
        );

        // [...readonly number[]] -> number[]
        assert_eq!(
            variadic_of(vec![], 0, 0, Type::Readonly(Box::new(num_arr()))),
            num_arr()
        );

        // [string, ...[number], boolean] -> [string, number, boolean]
        assert_eq!(
            variadic_of(
                vec![Type::String, Type::Boolean],
                0,
                1,
                Type::Tuple(vec![Type::Number].into())
            ),
            Type::Tuple(vec![Type::String, Type::Number, Type::Boolean].into())
        );

        // [string, ...[], boolean] -> [string, boolean]
        assert_eq!(
            variadic_of(
                vec![Type::String, Type::Boolean],
                0,
                1,
                Type::Tuple(vec![].into())
            ),
            Type::Tuple(vec![Type::String, Type::Boolean].into())
        );

        // [string, ...number[], boolean] stays variadic
        let mid_arr = variadic_of(vec![Type::String, Type::Boolean], 0, 1, num_arr());
        assert_eq!(mid_arr.to_string(), "[string, ...number[], boolean]");

        // [string, number?, ...[boolean]] -> [string, number | undefined, boolean] (optional = 0)
        let opt_num = Type::union(vec![Type::Number, Type::Undefined]);
        assert_eq!(
            variadic_of(
                vec![Type::String, opt_num.clone()],
                1,
                2,
                Type::Tuple(vec![Type::Boolean].into())
            ),
            Type::Tuple(super::TupleType {
                elements: vec![Type::String, opt_num.clone(), Type::Boolean],
                optional: 0,
                variadic: None,
            })
        );

        // [string, number?, ...boolean[]] keeps optional = 1
        assert_eq!(
            variadic_of(vec![Type::String, opt_num.clone()], 1, 2, bool_arr()),
            Type::Tuple(super::TupleType {
                elements: vec![Type::String, opt_num.clone()],
                optional: 1,
                variadic: Some(super::Variadic {
                    at: 2,
                    ty: Box::new(bool_arr()),
                }),
            })
        );

        // [string, ...[number, boolean?]] keeps optional = 1
        let opt_bool = Type::union(vec![Type::Boolean, Type::Undefined]);
        let inner_opt = Type::Tuple(super::TupleType {
            elements: vec![Type::Number, opt_bool.clone()],
            optional: 1,
            variadic: None,
        });
        assert_eq!(
            variadic_of(vec![Type::String], 0, 1, inner_opt.clone()),
            Type::Tuple(super::TupleType {
                elements: vec![Type::String, Type::Number, opt_bool.clone()],
                optional: 1,
                variadic: None,
            })
        );

        // [...[number, boolean?], string] forces optional = 0
        assert_eq!(
            variadic_of(vec![Type::String], 0, 0, inner_opt),
            Type::Tuple(super::TupleType {
                elements: vec![Type::Number, opt_bool, Type::String],
                optional: 0,
                variadic: None,
            })
        );

        // [string, ...never, boolean] -> never; [...never] -> never
        assert_eq!(
            variadic_of(vec![Type::String, Type::Boolean], 0, 1, Type::Never),
            Type::Never
        );
        assert_eq!(variadic_of(vec![], 0, 0, Type::Never), Type::Never);

        // [string, ...(number[] | string[]), boolean] distributes
        assert_eq!(
            variadic_of(
                vec![Type::String, Type::Boolean],
                0,
                1,
                Type::union(vec![num_arr(), str_arr()])
            ),
            Type::union(vec![
                Type::Tuple(super::TupleType {
                    elements: vec![Type::String, Type::Boolean],
                    optional: 0,
                    variadic: Some(super::Variadic {
                        at: 1,
                        ty: Box::new(num_arr()),
                    }),
                }),
                Type::Tuple(super::TupleType {
                    elements: vec![Type::String, Type::Boolean],
                    optional: 0,
                    variadic: Some(super::Variadic {
                        at: 1,
                        ty: Box::new(str_arr()),
                    }),
                }),
            ])
        );

        // [...(number[] | [string])] -> number[] | [string]
        assert_eq!(
            variadic_of(
                vec![],
                0,
                0,
                Type::union(vec![num_arr(), Type::Tuple(vec![Type::String].into())])
            ),
            Type::union(vec![num_arr(), Type::Tuple(vec![Type::String].into())])
        );

        // [string, ...[number, ...boolean[]], boolean] -> [string, number, ...boolean[], boolean]
        let nested_variadic = Type::Tuple(super::TupleType {
            elements: vec![Type::Number],
            optional: 0,
            variadic: Some(super::Variadic {
                at: 1,
                ty: Box::new(bool_arr()),
            }),
        });
        assert_eq!(
            variadic_of(vec![Type::String, Type::Boolean], 0, 1, nested_variadic),
            Type::Tuple(super::TupleType {
                elements: vec![Type::String, Type::Number, Type::Boolean],
                optional: 0,
                variadic: Some(super::Variadic {
                    at: 2,
                    ty: Box::new(bool_arr()),
                }),
            })
        );
    }

    #[test]
    fn optional_fields_read_as_undefined() {
        let field = super::ObjectField::optional(Type::String);
        assert_eq!(
            field.read_ty(),
            Type::union(vec![Type::String, Type::Undefined])
        );
    }

    #[test]
    fn optional_function_and_tuple_display_preserve_omission() {
        let ty = Type::Function {
            generics: Default::default(),
            params: vec![Type::union(vec![Type::String, Type::Undefined])],
            optional: 1,
            ret: Box::new(Type::Void),
            predicate: None,
            has_rest: false,
        };
        // An optional parameter admits `undefined` already, as `tsc` prints it.
        assert_eq!(ty.to_string(), "(arg0?: string) => void");
        let tuple = Type::Tuple(super::TupleType {
            elements: vec![
                Type::Number,
                Type::union(vec![Type::String, Type::Undefined]),
            ],
            optional: 1,
            variadic: None,
        });
        assert_eq!(tuple.to_string(), "[number, (string | undefined)?]");
    }

    #[test]
    fn atomic_display() {
        assert_eq!(Type::Number.to_string(), "number");
        assert_eq!(Type::String.to_string(), "string");
        assert_eq!(Type::Boolean.to_string(), "boolean");
        assert_eq!(Type::Null.to_string(), "null");
        assert_eq!(Type::Void.to_string(), "void");
        assert_eq!(Type::Error.to_string(), "<error>");
    }

    #[test]
    fn readonly_display_matches_typescript() {
        let numbers = Type::Array(Box::new(Type::Number));
        let readonly = Type::Readonly(Box::new(numbers.clone()));
        assert_eq!(readonly.to_string(), "readonly number[]");
        assert_eq!(
            Type::Array(Box::new(readonly.clone())).to_string(),
            "(readonly number[])[]"
        );
        assert_eq!(
            Type::Readonly(Box::new(Type::Array(Box::new(numbers)))).to_string(),
            "readonly number[][]"
        );
        assert_eq!(
            Type::Readonly(Box::new(Type::Tuple(
                vec![Type::Number, Type::String].into()
            )))
            .to_string(),
            "readonly [number, string]"
        );
        assert!(readonly.is_readonly_array());
        assert_eq!(readonly.peel(), &Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn string_literal_display_escapes_like_typescript() {
        // Each expectation is what `tsc` 5.9 prints for the same literal type.
        let cases = [
            ("G\"HI\\", r#""G\"HI\\""#),
            ("a\nb\r\t", r#""a\nb\r\t""#),
            ("\u{8}\u{b}\u{c}", r#""\b\v\f""#),
            ("\0x", r#""\0x""#),
            ("\u{0}1", r#""\x001""#),
            ("\u{7}\u{1b}", r#""\u0007\u001B""#),
            ("\u{85}\u{2028}\u{2029}", r#""\u0085\u2028\u2029""#),
            ("\u{7f}é", "\"\u{7f}é\""),
        ];
        for (value, printed) in cases {
            assert_eq!(Type::StringLiteral(value.into()).to_string(), printed);
        }
    }

    #[test]
    fn structural_equality() {
        assert_eq!(Type::Number, Type::Number);
        assert_ne!(Type::Number, Type::String);

        let a = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number, Type::String],
            ret: Box::new(Type::Boolean),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        let b = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number, Type::String],
            ret: Box::new(Type::Boolean),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        let c = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number],
            ret: Box::new(Type::Boolean),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn function_display_no_params() {
        let t = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::Number),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(t.to_string(), "() => number");
    }

    #[test]
    fn function_display_one_param() {
        let t = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number],
            ret: Box::new(Type::Boolean),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(t.to_string(), "(arg0: number) => boolean");
    }

    #[test]
    fn function_display_multi_param() {
        let t = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number, Type::String],
            ret: Box::new(Type::Void),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(t.to_string(), "(arg0: number, arg1: string) => void");
    }

    #[test]
    fn function_display_nested() {
        let inner = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::Number),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        let outer = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(inner),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(outer.to_string(), "() => () => number");
    }

    #[test]
    fn clone_roundtrip() {
        let t = Type::Function {
            generics: Default::default(),
            params: vec![Type::Number, Type::String],
            ret: Box::new(Type::Boolean),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(t.clone(), t);
    }

    fn point_type() -> Type {
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("x".to_string(), crate::ObjectField::required(Type::Number));
        fields.insert("y".to_string(), crate::ObjectField::required(Type::Number));
        Type::Object {
            more_indexes: Vec::new(),
            index: None,
            fields,
        }
    }

    #[test]
    fn object_structural_equality_ignores_field_insertion_order() {
        let mut a = std::collections::BTreeMap::new();
        a.insert("y".to_string(), crate::ObjectField::required(Type::Number));
        a.insert("x".to_string(), crate::ObjectField::required(Type::Number));

        let mut b = std::collections::BTreeMap::new();
        b.insert("x".to_string(), crate::ObjectField::required(Type::Number));
        b.insert("y".to_string(), crate::ObjectField::required(Type::Number));

        assert_eq!(
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: a
            },
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: b
            }
        );
    }

    #[test]
    fn object_inequality_on_different_field_set() {
        let mut a = std::collections::BTreeMap::new();
        a.insert("x".to_string(), crate::ObjectField::required(Type::Number));
        let mut b = std::collections::BTreeMap::new();
        b.insert("y".to_string(), crate::ObjectField::required(Type::Number));
        assert_ne!(
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: a
            },
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: b
            }
        );
    }

    #[test]
    fn object_display() {
        assert_eq!(point_type().to_string(), "{ x: number; y: number }");
        let empty = Type::Object {
            more_indexes: Vec::new(),
            index: None,
            fields: std::collections::BTreeMap::new(),
        };
        assert_eq!(empty.to_string(), "{}");
    }

    #[test]
    fn object_display_with_optional_field() {
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("x".to_string(), crate::ObjectField::required(Type::Number));
        fields.insert("y".to_string(), crate::ObjectField::optional(Type::String));
        let t = Type::Object {
            more_indexes: Vec::new(),
            index: None,
            fields,
        };
        assert_eq!(t.to_string(), "{ x: number; y?: string }");
    }

    #[test]
    fn object_inequality_required_vs_optional() {
        let mut a = std::collections::BTreeMap::new();
        a.insert("x".to_string(), crate::ObjectField::required(Type::Number));
        let mut b = std::collections::BTreeMap::new();
        b.insert("x".to_string(), crate::ObjectField::optional(Type::Number));
        assert_ne!(
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: a
            },
            Type::Object {
                more_indexes: Vec::new(),
                index: None,
                fields: b
            }
        );
    }

    #[test]
    fn array_equality() {
        assert_eq!(
            Type::Array(Box::new(Type::Number)),
            Type::Array(Box::new(Type::Number))
        );
        assert_ne!(
            Type::Array(Box::new(Type::Number)),
            Type::Array(Box::new(Type::String))
        );
    }

    #[test]
    fn array_display() {
        assert_eq!(Type::Array(Box::new(Type::Number)).to_string(), "number[]");
        assert_eq!(
            Type::Array(Box::new(Type::Array(Box::new(Type::Number)))).to_string(),
            "number[][]"
        );
    }

    #[test]
    fn nested_object_in_array_display() {
        let arr = Type::Array(Box::new(point_type()));
        assert_eq!(arr.to_string(), "{ x: number; y: number }[]");
    }

    #[test]
    fn type_var_display_uses_source_name() {
        assert_eq!(Type::TypeVar("T".to_string()).to_string(), "T");
        assert_eq!(Type::TypeVar("Key".to_string()).to_string(), "Key");
    }

    #[test]
    fn type_var_structural_equality_by_name() {
        let t = Type::TypeVar("T".to_string());
        let t2 = Type::TypeVar("T".to_string());
        let u = Type::TypeVar("U".to_string());
        assert_eq!(t, t2);
        assert_ne!(t, u);
        assert_ne!(t, Type::Number);
    }

    #[test]
    fn type_var_inside_array_and_function_displays_through() {
        let arr = Type::Array(Box::new(Type::TypeVar("T".to_string())));
        assert_eq!(arr.to_string(), "T[]");
        let func = Type::Function {
            generics: Default::default(),
            params: vec![Type::TypeVar("T".to_string())],
            ret: Box::new(Type::TypeVar("U".to_string())),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        assert_eq!(func.to_string(), "(arg0: T) => U");
    }

    #[test]
    fn generic_param_display_uses_name_not_id() {
        let gp = Type::GenericParam {
            id: 42,
            name: "T".to_string(),
        };
        assert_eq!(gp.to_string(), "T");
    }

    #[test]
    fn generic_param_equality_by_id() {
        let a = Type::GenericParam {
            id: 5,
            name: "T".to_string(),
        };
        let b = Type::GenericParam {
            id: 5,
            name: "T".to_string(),
        };
        assert_eq!(a, b);

        let c = Type::GenericParam {
            id: 6,
            name: "T".to_string(),
        };
        assert_ne!(a, c);
    }

    #[test]
    fn union_canonical_dedup() {
        let t = Type::union(vec![Type::Number, Type::Null, Type::Number]);
        let Type::Union(members) = t else {
            panic!("expected Union, got {t:?}");
        };
        assert_eq!(members, vec![Type::Number, Type::Null]);
    }

    #[test]
    fn union_canonical_order_independent() {
        let a = Type::union(vec![Type::Number, Type::Null]);
        let b = Type::union(vec![Type::Null, Type::Number]);
        assert_eq!(a, b);
    }

    #[test]
    fn union_collapses_to_single_member() {
        let t = Type::union(vec![Type::Number, Type::Number]);
        assert_eq!(t, Type::Number);
    }

    #[test]
    fn union_flattens_nested() {
        let inner = Type::union(vec![Type::String, Type::Null]);
        let outer = Type::union(vec![Type::Number, inner]);
        let expected = Type::union(vec![Type::Number, Type::String, Type::Null]);
        assert_eq!(outer, expected);
    }

    #[test]
    fn union_error_member_collapses_to_error() {
        let t = Type::union(vec![Type::Number, Type::Error]);
        assert_eq!(t, Type::Error);
    }

    #[test]
    fn union_display_basic() {
        let t = Type::union(vec![Type::Number, Type::String]);
        assert_eq!(t.to_string(), "number | string");
    }

    #[test]
    fn union_display_with_null() {
        let t = Type::union(vec![Type::Number, Type::Null]);
        assert_eq!(t.to_string(), "number | null");
        let t2 = Type::union(vec![Type::Null, Type::Number]);
        assert_eq!(t2.to_string(), "number | null");
    }

    #[test]
    fn union_display_wraps_function_member() {
        let fn_ty = Type::Function {
            generics: Default::default(),
            params: vec![],
            ret: Box::new(Type::String),
            predicate: None,
            has_rest: false,
            optional: 0,
        };
        let t = Type::union(vec![fn_ty, Type::Boolean]);
        assert_eq!(t.to_string(), "boolean | (() => string)");
    }

    use super::LiteralF64;

    #[test]
    fn string_literal_display_is_quoted() {
        let t = Type::StringLiteral("north".to_string());
        assert_eq!(t.to_string(), "\"north\"");
    }

    #[test]
    fn number_literal_display_is_unquoted_with_whole_number_shape() {
        let whole = Type::NumberLiteral(LiteralF64(42.0));
        assert_eq!(whole.to_string(), "42");
        let frac = Type::NumberLiteral(LiteralF64(4.5));
        assert_eq!(frac.to_string(), "4.5");
    }

    #[test]
    fn string_literal_equality_by_value() {
        let a = Type::StringLiteral("hi".to_string());
        let b = Type::StringLiteral("hi".to_string());
        let c = Type::StringLiteral("bye".to_string());
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn number_literal_equality_by_value() {
        let a = Type::NumberLiteral(LiteralF64(42.0));
        let b = Type::NumberLiteral(LiteralF64(42.0));
        let c = Type::NumberLiteral(LiteralF64(43.0));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn union_sorts_literals_next_to_base_types() {
        // NumberLiteral sorts after Number, StringLiteral after String per variant order.
        let t = Type::union(vec![
            Type::String,
            Type::StringLiteral("hi".to_string()),
            Type::Number,
            Type::NumberLiteral(LiteralF64(42.0)),
        ]);
        assert_eq!(t.to_string(), "number | 42 | string | \"hi\"");
    }

    #[test]
    fn widen_literal_replaces_a_literal_with_its_base() {
        assert_eq!(
            Type::NumberLiteral(LiteralF64(1.0)).widen_literal(),
            Type::Number
        );
        assert_eq!(
            Type::StringLiteral("hi".to_string()).widen_literal(),
            Type::String
        );
    }

    /// A union widens memberwise, and `Type::union` then deduplicates — so a union of
    /// literals over one base collapses to that base rather than repeating it.
    #[test]
    fn widen_literal_collapses_a_union_of_literals() {
        let t = Type::union(vec![
            Type::NumberLiteral(LiteralF64(1.0)),
            Type::NumberLiteral(LiteralF64(2.0)),
        ]);
        assert_eq!(t.widen_literal(), Type::Number);
    }

    /// Enums are nominal, not literal: widening one would discard the identity its
    /// members are checked against. `primitive_behavior` is the enum-aware accessor.
    #[test]
    fn widen_literal_leaves_everything_else_alone() {
        assert_eq!(Type::Number.widen_literal(), Type::Number);
        assert_eq!(Type::Boolean.widen_literal(), Type::Boolean);
        let arr = Type::Array(Box::new(Type::NumberLiteral(LiteralF64(1.0))));
        assert_eq!(arr.widen_literal(), arr);
    }

    #[test]
    fn union_of_two_string_literals_sorts_by_value() {
        let t = Type::union(vec![
            Type::StringLiteral("south".to_string()),
            Type::StringLiteral("north".to_string()),
        ]);
        assert_eq!(t.to_string(), "\"north\" | \"south\"");
    }

    #[test]
    fn literal_f64_equality_distinguishes_negative_zero_at_bit_level() {
        // Bit-pattern equality distinguishes -0.0 and +0.0; parser canonicalizes -0.0→0.0 so
        // this case won't appear in practice.
        let pos = LiteralF64(0.0);
        let neg = LiteralF64(-0.0);
        assert_ne!(pos, neg);
    }

    #[test]
    fn type_var_and_generic_param_are_distinct_types() {
        // TypeVar is signature form; GenericParam is body form.
        // Even with the same name they're different variants.
        let tv = Type::TypeVar("T".to_string());
        let gp = Type::GenericParam {
            id: 0,
            name: "T".to_string(),
        };
        assert_ne!(tv, gp);
    }

    #[test]
    fn alias_display_renders_name_not_body() {
        let ty = user_alias("Circle", point_type());
        assert_eq!(ty.to_string(), "Circle");
    }

    #[test]
    fn peel_walks_through_alias_to_underlying() {
        let inner = Type::Number;
        let aliased = user_alias("ID", inner.clone());
        assert_eq!(aliased.peel(), &inner);
    }

    #[test]
    fn peel_is_idempotent_through_nested_aliases() {
        let nested = user_alias("A", user_alias("B", Type::Number));
        assert_eq!(nested.peel(), &Type::Number);
        assert_eq!(nested.peel().peel(), &Type::Number);
    }

    #[test]
    fn alias_is_not_structurally_equal_to_underlying() {
        let aliased = user_alias("ID", Type::Number);
        assert_ne!(aliased, Type::Number);
        assert_eq!(aliased.peel(), &Type::Number);
    }

    #[test]
    fn alias_routes_to_underlying_interface() {
        let aliased = user_alias("ID", Type::Number);
        let (_mangled, _pkg, iface, _args) = aliased.interface_routing().expect("number routes");
        assert_eq!(iface, "Number");
    }

    #[test]
    fn union_of_error_alias_collapses_to_error() {
        let alias_err = user_alias("Bad", Type::Error);
        let t = Type::union(vec![Type::Number, alias_err]);
        assert_eq!(t, Type::Error);
    }

    #[test]
    fn union_preserves_distinct_alias_members_for_display() {
        let circle = user_alias("Circle", point_type());
        let rect = user_alias("Rectangle", Type::Number);
        let t = Type::union(vec![circle, rect]);
        // Ordered by the peeled bodies, which puts `Number` before the object
        // shape — not by the order the members were written.
        assert_eq!(t.to_string(), "Rectangle | Circle");
    }

    #[test]
    fn union_dedups_an_alias_against_its_own_body_keeping_the_label() {
        let n = user_alias("N", Type::Number);
        assert_eq!(Type::union(vec![n.clone(), Type::Number]), n);
        assert_eq!(Type::union(vec![Type::Number, n.clone()]), n);
    }

    #[test]
    fn union_dedups_aliases_that_share_one_body() {
        let circle = user_alias("Circle", point_type());
        let rect = user_alias("Rectangle", point_type());
        assert_eq!(Type::union(vec![circle.clone(), rect]), circle);
    }

    #[test]
    fn union_flattens_an_alias_whose_body_is_a_union() {
        let nullable = user_alias("MN", Type::union(vec![Type::Number, Type::Null]));
        assert_eq!(
            Type::union(vec![nullable, Type::Number]),
            Type::union(vec![Type::Number, Type::Null])
        );
    }

    #[test]
    fn generic_alias_display_includes_args() {
        let ty = user_alias_args("Box", vec![Type::Number], Type::Number);
        assert_eq!(ty.to_string(), "Box<number>");
    }

    fn iface(package: &str, name: &str) -> Type {
        Type::interface_ref(
            Package(package.to_string()),
            name,
            crate::mangle::package_symbol(package, name),
            Vec::new(),
        )
    }

    fn user_alias(name: &str, ty: Type) -> Type {
        user_alias_args(name, Vec::new(), ty)
    }

    fn user_alias_args(name: &str, args: Vec<Type>, ty: Type) -> Type {
        Type::alias_ty(
            Package::user(),
            name,
            crate::mangle::package_symbol(crate::mangle::USER_PACKAGE, name),
            args,
            Box::new(ty),
        )
    }

    #[test]
    fn mangled_name_keys_type_identity() {
        // Identity is the mangled name. Same `(package, name)` ⇒ same mangled ⇒ equal;
        // a different owning package ⇒ different mangled ⇒ distinct (the multi-file
        // property: two same-named interfaces in different packages/modules are not
        // conflated).
        assert_eq!(iface("main", "Response"), iface("main", "Response"));
        let http = iface("submilli:http", "Response");
        let main = iface("main", "Response");
        assert_ne!(
            http, main,
            "different package ⇒ different mangled ⇒ distinct"
        );
        assert_ne!(
            http.cmp(&main),
            std::cmp::Ordering::Equal,
            "Ord must distinguish distinct mangled names"
        );
        assert_ne!(
            iface("main", "Response"),
            iface("main", "Other"),
            "different names stay distinct"
        );
    }

    #[test]
    fn same_name_different_module_not_equal_nor_assignable() {
        // The core multi-file guarantee: a sibling module's `Logger`
        // (`mod:main#util#Logger`) is a distinct type from the root's `Logger`
        // (`main#Logger`), even though the bare name matches.
        let root = iface("main", "Logger");
        let sibling = Type::InterfaceRef {
            mangled: crate::mangle::package_module_symbol("main", "util", "Logger"),
            package: Package::user(),
            name: "Logger".to_string(),
            args: Vec::new(),
        };
        assert_ne!(root, sibling);
        // Same mangled ⇒ equal.
        let root2 = iface("main", "Logger");
        assert_eq!(root, root2);
    }

    #[test]
    fn union_dedups_interface_refs_by_mangled() {
        // Same mangled collapses to one member; different mangled stays a 2-member union.
        let same = Type::union(vec![iface("main", "Response"), iface("main", "Response")]);
        assert!(
            !matches!(same, Type::Union(_)),
            "identical refs collapse to one member, got {same:?}"
        );
        let distinct = Type::union(vec![
            iface("submilli:http", "Response"),
            iface("main", "Response"),
        ]);
        assert!(
            matches!(distinct, Type::Union(ref ms) if ms.len() == 2),
            "distinct-package refs stay a 2-member union, got {distinct:?}"
        );
    }

    #[test]
    fn generic_alias_display_multiple_args() {
        let ty = user_alias_args("Pair", vec![Type::String, Type::Number], Type::Number);
        assert_eq!(ty.to_string(), "Pair<string, number>");
    }

    #[test]
    fn with_positional_type_parameters_renames_defaults() {
        use std::collections::BTreeMap;

        let make = |a: &str, b: &str, with_default: bool| Type::Function {
            generics: crate::GenericParameters {
                names: vec![a.into(), b.into()],
                constraints: Box::new(BTreeMap::from([(a.into(), Type::String)])),
                defaults: Box::new(if with_default {
                    BTreeMap::from([
                        (a.into(), Type::StringLiteral("x".into())),
                        (b.into(), Type::TypeVar(a.into())),
                    ])
                } else {
                    BTreeMap::new()
                }),
            },
            params: vec![Type::TypeVar(a.into()), Type::TypeVar(b.into())],
            optional: 0,
            ret: Box::new(Type::TypeVar(b.into())),
            predicate: None,
            has_rest: false,
        };
        assert_eq!(
            make("T", "U", true).with_positional_type_parameters(),
            make("A", "B", true).with_positional_type_parameters(),
        );
        assert_ne!(
            make("T", "U", true).with_positional_type_parameters(),
            make("T", "U", false).with_positional_type_parameters(),
        );
    }
}
