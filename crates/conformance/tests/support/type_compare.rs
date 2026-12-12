//! Structural type comparison for TypeScript conformance.
//!
//! Both `tsc`'s `.types` baseline text and Submilli's contract [`Type`] are
//! lowered into one canonical [`ComparableType`] representation and compared as
//! types rather than as formatted strings.
//!
//! Comparing as types eliminates formatting-only differences:
//! - Parameter names, destructured patterns, and tuple element labels are dropped.
//! - Bound type parameters in generic signatures, mapped types, and conditional
//!   `infer` clauses are alpha-renamed by binding position (`BoundParam`).
//! - Shadowed free type parameters (`T_1` in `Type::TypeVar` / `Type::GenericParam`)
//!   drop their disambiguation suffix without affecting nominal names like `Foo_2`.
//! - Object property keys compare by unquoted name (`{ 0: number }` == `{ "0": number }`),
//!   and method signatures read as function-typed fields.
//! - Union/intersection order, redundant `never`, literals beside their base type,
//!   disjoint object intersections, and distribution of `&` over `|` are canonicalized.
//! - Known `tsc`-only spellings (`NonNullable<T>`, `Record<K, V>`, `NoInfer<T>`,
//!   `Uint8Array<ArrayBuffer[Like]>`, `ArrayIterator<T>`, `globalThis.*`,
//!   single-quoted/template string literals, rest-of-tuple spreads, type predicates)
//!   canonicalize to the same representation.

use submilli_front_end::Type;
use submilli_front_end::local_type_names::{display_type_name, written_type_args};
use submilli_front_end::types::{LiteralF64, MappedModifier};

/// Maximum recursion depth when parsing `tsc` type text or converting `Type`.
/// Past this bound, `parse_type` falls back to `ComparableType::Raw`.
const MAX_NESTING: usize = 512;

/// Maximum union product size when distributing `&` over `|`.
const MAX_DISTRIBUTED_MEMBERS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ComparableType {
    Primitive(PrimitiveKind),
    Literal(LiteralKind),
    /// Alpha-renamed bound type parameter (generic signature, mapped key, conditional `infer`).
    BoundParam(usize),
    Named {
        name: String,
        args: Vec<ComparableType>,
    },
    Array(Box<ComparableType>),
    Readonly(Box<ComparableType>),
    Tuple(Vec<TupleSlot>),
    Object(ObjectShape),
    Function(FunctionShape),
    Union(Vec<ComparableType>),
    Intersection(Vec<ComparableType>),
    KeyOf(Box<ComparableType>),
    IndexedAccess {
        object: Box<ComparableType>,
        index: Box<ComparableType>,
    },
    Conditional {
        check: Box<ComparableType>,
        extends: Box<ComparableType>,
        infer_constraints: Vec<Option<ComparableType>>,
        when_true: Box<ComparableType>,
        when_false: Box<ComparableType>,
    },
    Unique(Box<ComparableType>),
    TemplateLiteral {
        parts: Vec<String>,
        substitutions: Vec<ComparableType>,
    },
    /// Fallback when `tsc`'s type text uses syntax outside this parser or exceeds `MAX_NESTING`.
    Raw(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PrimitiveKind {
    Number,
    BigInt,
    String,
    Boolean,
    Null,
    Undefined,
    Void,
    Never,
    Unknown,
    Any,
    NonPrimitive,
    Symbol,
    This,
    Uint8Array,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum LiteralKind {
    Number(String),
    BigInt(String),
    String(String),
    Boolean(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TupleSlot {
    pub ty: ComparableType,
    pub optional: bool,
    pub rest: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ObjectShape {
    pub fields: Vec<FieldShape>,
    pub indexes: Vec<IndexShape>,
    pub mapped: Vec<MappedShape>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FieldShape {
    pub name: String,
    pub ty: ComparableType,
    pub optional: bool,
    pub readonly: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct IndexShape {
    pub key: ComparableType,
    pub value: ComparableType,
    pub readonly: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct MappedShape {
    pub constraint: ComparableType,
    pub name: Option<ComparableType>,
    pub template: ComparableType,
    pub optional: MappedMod,
    pub readonly: MappedMod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MappedMod {
    Keep,
    Add,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FunctionShape {
    pub type_params: Vec<Option<ComparableType>>,
    pub params: Vec<ParamShape>,
    pub ret: Box<ComparableType>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ParamShape {
    pub ty: ComparableType,
    pub optional: bool,
    pub rest: bool,
}

#[derive(Default)]
struct BindEnv {
    scopes: Vec<Vec<(String, usize)>>,
    infer_constraints: Vec<Option<ComparableType>>,
    next_id: usize,
}

impl BindEnv {
    fn push_scope(&mut self, names: &[String]) -> usize {
        let base = self.next_id;
        let bindings = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), base + i))
            .collect();
        self.next_id += names.len();
        self.infer_constraints.resize(self.next_id, None);
        self.scopes.push(bindings);
        base
    }

    fn pop_scope(&mut self) -> Vec<Option<ComparableType>> {
        if let Some(popped) = self.scopes.pop() {
            self.next_id -= popped.len();
            self.infer_constraints.split_off(self.next_id)
        } else {
            Vec::new()
        }
    }

    fn set_infer_constraint(&mut self, id: usize, constraint: ComparableType) {
        if let Some(slot) = self.infer_constraints.get_mut(id) {
            *slot = Some(constraint);
        }
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|scope| {
            scope
                .iter()
                .rev()
                .find_map(|(n, id)| (n == name).then_some(*id))
        })
    }
}

/// Whether `tsc`'s baseline type text and Submilli's contract [`Type`] for the
/// expression `text` represent the same type.
pub(super) fn same_contract_type(text: &str, tsc_ty: &str, our_ty: &Type) -> bool {
    same_contract_type_or_slot(text, tsc_ty, our_ty, false)
}

/// Like [`same_contract_type`], also accepting `tsc_ty | undefined` when `slot`
/// is true (uninitialized `let` or defaulted-parameter storage slots).
pub(super) fn same_contract_type_or_slot(
    text: &str,
    tsc_ty: &str,
    our_ty: &Type,
    slot: bool,
) -> bool {
    if text == "this" && tsc_ty == "this" && is_class_contract_type(our_ty) {
        return true;
    }
    let tsc = parse_type(tsc_ty);
    let unexpanded = convert_contract_type(
        our_ty,
        ConvertMode {
            expand_aliases: false,
            error_as_any: false,
        },
    );
    if matches_target_or_slot(&unexpanded.ty, &tsc, slot) {
        return true;
    }
    // When our `Type` wraps an inline `Type::Alias` whose body `tsc` printed
    // expanded (or vice versa), compare with inline aliases expanded too.
    if unexpanded.saw_alias {
        let expanded = convert_contract_type(
            our_ty,
            ConvertMode {
                expand_aliases: true,
                error_as_any: false,
            },
        );
        if matches_target_or_slot(&expanded.ty, &tsc, slot) {
            return true;
        }
    }
    false
}

/// Whether `our_ty` contains [`Type::Error`] anywhere within its structure
/// (including inside an inline `Type::Alias` body).
pub(super) fn contains_error_type(ty: &Type) -> bool {
    let unexpanded = convert_contract_type(
        ty,
        ConvertMode {
            expand_aliases: false,
            error_as_any: false,
        },
    );
    if unexpanded.saw_error {
        return true;
    }
    unexpanded.saw_alias
        && convert_contract_type(
            ty,
            ConvertMode {
                expand_aliases: true,
                error_as_any: false,
            },
        )
        .saw_error
}

/// In a program with `tsc` errors, `tsc` prints its error type as `any` wherever
/// it appears; our `Type::Error` at the same position is the same recovery.
pub(super) fn is_error_recovery_match(tsc_ty: &str, our_ty: &Type, slot: bool) -> bool {
    let unexpanded = convert_contract_type(
        our_ty,
        ConvertMode {
            expand_aliases: false,
            error_as_any: true,
        },
    );
    if !unexpanded.saw_error && !unexpanded.saw_alias {
        return false;
    }
    let tsc = parse_type(tsc_ty);
    if unexpanded.saw_error && matches_target_or_slot(&unexpanded.ty, &tsc, slot) {
        return true;
    }
    if unexpanded.saw_alias {
        let expanded = convert_contract_type(
            our_ty,
            ConvertMode {
                expand_aliases: true,
                error_as_any: true,
            },
        );
        if expanded.saw_error && matches_target_or_slot(&expanded.ty, &tsc, slot) {
            return true;
        }
    }
    false
}

fn matches_target_or_slot(ours: &ComparableType, tsc: &ComparableType, slot: bool) -> bool {
    ours == tsc
        || (slot
            && ours
                == &canonical_union(vec![
                    tsc.clone(),
                    ComparableType::Primitive(PrimitiveKind::Undefined),
                ]))
}

/// Whether `tsc`'s type text and a second type text (for string-based unit tests)
/// represent the same type.
#[cfg(test)]
pub(super) fn same_type_text(text: &str, tsc_ty: &str, our_ty: &str) -> bool {
    if text == "this" && tsc_ty == "this" && names_a_class(our_ty) {
        return true;
    }
    parse_type(tsc_ty) == parse_type(our_ty)
}

/// Canonical [`ComparableType`] parsed from type text.
pub(super) fn parse_type(ty: &str) -> ComparableType {
    let text = collapse_type_whitespace(ty);
    let mut env = BindEnv::default();
    let mut reader = TypeReader {
        text: &text,
        pos: 0,
        depth: 0,
        env: &mut env,
    };
    match reader.parse_union() {
        Some(parsed) if reader.pos == text.len() => parsed,
        _ => ComparableType::Raw(text),
    }
}

#[derive(Clone, Copy)]
struct ConvertMode {
    expand_aliases: bool,
    error_as_any: bool,
}

struct ConvertedType {
    ty: ComparableType,
    saw_alias: bool,
    saw_error: bool,
}

struct ConvertState {
    expand_aliases: bool,
    error_as_any: bool,
    saw_alias: bool,
    saw_error: bool,
}

fn convert_contract_type(ty: &Type, mode: ConvertMode) -> ConvertedType {
    let mut env = BindEnv::default();
    let mut state = ConvertState {
        expand_aliases: mode.expand_aliases,
        error_as_any: mode.error_as_any,
        saw_alias: false,
        saw_error: false,
    };
    let ty = convert_type(ty, &mut env, &mut state, 0);
    ConvertedType {
        ty,
        saw_alias: state.saw_alias,
        saw_error: state.saw_error,
    }
}

fn is_class_contract_type(ty: &Type) -> bool {
    match ty {
        Type::ClassRef { .. } | Type::InterfaceRef { .. } | Type::AliasRef { .. } => true,
        Type::Alias { name, .. } => names_a_class(display_type_name(name)),
        _ => false,
    }
}

fn convert_type(
    ty: &Type,
    env: &mut BindEnv,
    state: &mut ConvertState,
    depth: usize,
) -> ComparableType {
    if depth >= MAX_NESTING {
        return ComparableType::Raw(collapse_type_whitespace(&ty.to_string()));
    }
    let next = depth + 1;
    match ty {
        Type::Number => ComparableType::Primitive(PrimitiveKind::Number),
        Type::NumberLiteral(_) => {
            ComparableType::Literal(LiteralKind::Number(canonical_number_text(&ty.to_string())))
        }
        Type::BigInt => ComparableType::Primitive(PrimitiveKind::BigInt),
        Type::BigIntLiteral(digits) => {
            ComparableType::Literal(LiteralKind::BigInt(format!("{digits}n")))
        }
        Type::String => ComparableType::Primitive(PrimitiveKind::String),
        Type::StringLiteral(value) => ComparableType::Literal(LiteralKind::String(value.clone())),
        Type::TemplateLiteral {
            parts,
            substitutions,
        } => {
            if substitutions.is_empty() && parts.len() == 1 {
                ComparableType::Literal(LiteralKind::String(parts[0].clone()))
            } else {
                ComparableType::TemplateLiteral {
                    parts: parts.clone(),
                    substitutions: substitutions
                        .iter()
                        .map(|s| convert_type(s, env, state, next))
                        .collect(),
                }
            }
        }
        Type::Uint8Array => ComparableType::Primitive(PrimitiveKind::Uint8Array),
        Type::Boolean => ComparableType::Primitive(PrimitiveKind::Boolean),
        Type::BooleanLiteral(value) => ComparableType::Literal(LiteralKind::Boolean(*value)),
        Type::Null => ComparableType::Primitive(PrimitiveKind::Null),
        Type::Undefined => ComparableType::Primitive(PrimitiveKind::Undefined),
        Type::Void => ComparableType::Primitive(PrimitiveKind::Void),
        Type::Unknown => ComparableType::Primitive(PrimitiveKind::Unknown),
        Type::Never => ComparableType::Primitive(PrimitiveKind::Never),
        Type::Error => {
            state.saw_error = true;
            ComparableType::Primitive(if state.error_as_any {
                PrimitiveKind::Any
            } else {
                PrimitiveKind::Error
            })
        }
        Type::NonPrimitive => ComparableType::Primitive(PrimitiveKind::NonPrimitive),
        Type::TypeVar(name) | Type::GenericParam { name, .. } => {
            if let Some(id) = env.lookup(name) {
                ComparableType::BoundParam(id)
            } else {
                ComparableType::Named {
                    name: strip_disambiguation_suffix(name),
                    args: Vec::new(),
                }
            }
        }
        Type::Refined { original, ty } => {
            let lhs = convert_type(original, env, state, next);
            let rhs = convert_type(ty, env, state, next);
            convert_intersection(vec![lhs, rhs], state.error_as_any)
        }
        Type::InterfaceRef { name, args, .. }
        | Type::ClassRef { name, args, .. }
        | Type::AliasRef { name, args, .. } => {
            let display = display_type_name(name);
            let args: Vec<ComparableType> = written_type_args(name, args)
                .iter()
                .map(|arg| convert_type(arg, env, state, next))
                .collect();
            canonical_named(display, args)
        }
        Type::Alias { name, args, ty, .. } => {
            state.saw_alias = true;
            if state.expand_aliases {
                return convert_type(ty, env, state, next);
            }
            let display = display_type_name(name);
            let args: Vec<ComparableType> = written_type_args(name, args)
                .iter()
                .map(|arg| convert_type(arg, env, state, next))
                .collect();
            canonical_named(display, args)
        }
        Type::NumberEnum { name, member, .. } => {
            let display = display_type_name(name);
            ComparableType::Named {
                name: match member {
                    Some(m) => format!("{display}.{}", m.name),
                    None => display.to_string(),
                },
                args: Vec::new(),
            }
        }
        Type::StringEnum { name, member, .. } => {
            let display = display_type_name(name);
            ComparableType::Named {
                name: match member {
                    Some(m) => format!("{display}.{}", m.name),
                    None => display.to_string(),
                },
                args: Vec::new(),
            }
        }
        Type::Array(elem) => ComparableType::Array(Box::new(convert_type(elem, env, state, next))),
        Type::Readonly(inner) => match inner.as_ref() {
            // Submilli represents `ReadonlyMap<K, V>` and `ReadonlySet<T>` as
            // `Type::Readonly(ClassRef/InterfaceRef { name, args })`, matching
            // `type_rendering.rs`.
            Type::InterfaceRef { name, args, .. } | Type::ClassRef { name, args, .. } => {
                let display = format!("Readonly{}", display_type_name(name));
                let args: Vec<ComparableType> = written_type_args(name, args)
                    .iter()
                    .map(|arg| convert_type(arg, env, state, next))
                    .collect();
                canonical_named(&display, args)
            }
            _ => ComparableType::Readonly(Box::new(convert_type(inner, env, state, next))),
        },
        Type::Tuple(tuple) => {
            let fixed_prefix = tuple.fixed_prefix_len();
            let required_prefix = tuple.required_prefix_len();
            let mut slots =
                Vec::with_capacity(tuple.elements.len() + usize::from(tuple.variadic.is_some()));
            for (idx, elem) in tuple.elements[..fixed_prefix].iter().enumerate() {
                let optional = idx >= required_prefix;
                let ty = convert_type(elem, env, state, next);
                let ty = if optional {
                    strip_optional_undefined(ty)
                } else {
                    ty
                };
                slots.push(TupleSlot {
                    ty,
                    optional,
                    rest: false,
                });
            }
            if let Some(variadic) = &tuple.variadic {
                slots.push(TupleSlot {
                    ty: convert_type(&variadic.ty, env, state, next),
                    optional: false,
                    rest: true,
                });
            }
            for elem in &tuple.elements[fixed_prefix..] {
                slots.push(TupleSlot {
                    ty: convert_type(elem, env, state, next),
                    optional: false,
                    rest: false,
                });
            }
            ComparableType::Tuple(slots)
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            let mut out_fields: Vec<FieldShape> = fields
                .iter()
                .map(|(name, field)| {
                    let ty = convert_type(&field.ty, env, state, next);
                    let ty = if field.optional {
                        strip_optional_undefined(ty)
                    } else {
                        ty
                    };
                    FieldShape {
                        name: name.clone(),
                        ty,
                        optional: field.optional,
                        readonly: field.readonly,
                    }
                })
                .collect();
            out_fields.sort();
            let mut out_indexes: Vec<IndexShape> = index
                .iter()
                .chain(more_indexes)
                .map(|sig| IndexShape {
                    key: convert_type(&sig.key, env, state, next),
                    value: convert_type(&sig.value, env, state, next),
                    readonly: sig.readonly,
                })
                .collect();
            out_indexes.sort();
            out_indexes.dedup();
            ComparableType::Object(ObjectShape {
                fields: out_fields,
                indexes: out_indexes,
                mapped: Vec::new(),
            })
        }
        Type::Function {
            generics,
            params,
            optional,
            ret,
            predicate,
            has_rest,
        } => {
            env.push_scope(&generics.names);
            let type_params: Vec<Option<ComparableType>> = generics
                .names
                .iter()
                .map(|name| {
                    generics
                        .constraints
                        .get(name)
                        .map(|c| convert_type(c, env, state, next))
                })
                .collect();
            let fixed_count = if *has_rest {
                params.len().saturating_sub(1)
            } else {
                params.len()
            };
            let required_count = fixed_count.saturating_sub(*optional);
            let mut out_params = Vec::with_capacity(params.len());
            for (idx, param) in params.iter().enumerate() {
                let is_rest = *has_rest && idx + 1 == params.len();
                let is_optional = !is_rest && idx >= required_count;
                let ty = convert_type(param, env, state, next);
                let ty = if is_optional {
                    strip_optional_undefined(ty)
                } else {
                    ty
                };
                out_params.push(ParamShape {
                    ty,
                    optional: is_optional,
                    rest: is_rest,
                });
            }
            let out_params = spread_tuple_rest_params(out_params);
            let out_ret = match predicate {
                Some(pred) => {
                    if pred.kind.is_assertion() {
                        ComparableType::Primitive(PrimitiveKind::Void)
                    } else {
                        ComparableType::Primitive(PrimitiveKind::Boolean)
                    }
                }
                None => convert_type(ret, env, state, next),
            };
            env.pop_scope();
            ComparableType::Function(FunctionShape {
                type_params,
                params: out_params,
                ret: Box::new(out_ret),
            })
        }
        Type::Union(members) => {
            let converted: Vec<ComparableType> = members
                .iter()
                .map(|m| convert_type(m, env, state, next))
                .collect();
            if state.error_as_any
                && converted
                    .iter()
                    .any(|m| matches!(m, ComparableType::Primitive(PrimitiveKind::Any)))
            {
                return ComparableType::Primitive(PrimitiveKind::Any);
            }
            canonical_union(converted)
        }
        Type::Intersection(operands) => {
            let converted: Vec<ComparableType> = operands
                .iter()
                .map(|o| convert_type(o, env, state, next))
                .collect();
            convert_intersection(converted, state.error_as_any)
        }
        Type::KeyOf(inner) => {
            ComparableType::KeyOf(Box::new(convert_type(inner, env, state, next)))
        }
        Type::IndexedAccess { object, index } => ComparableType::IndexedAccess {
            object: Box::new(convert_type(object, env, state, next)),
            index: Box::new(convert_type(index, env, state, next)),
        },
        Type::Mapped {
            key,
            constraint,
            name,
            template,
            optional,
            readonly,
        } => {
            let constraint = convert_type(constraint, env, state, next);
            env.push_scope(std::slice::from_ref(key));
            let name = name.as_ref().map(|n| convert_type(n, env, state, next));
            let template = convert_type(template, env, state, next);
            env.pop_scope();
            ComparableType::Object(ObjectShape {
                fields: Vec::new(),
                indexes: Vec::new(),
                mapped: vec![MappedShape {
                    constraint,
                    name,
                    template,
                    optional: convert_mapped_mod(*optional),
                    readonly: convert_mapped_mod(*readonly),
                }],
            })
        }
        Type::Conditional {
            check,
            extends,
            infers,
            infer_constraints,
            true_ty,
            false_ty,
        } => {
            let check = convert_type(check, env, state, next);
            let when_false = convert_type(false_ty, env, state, next);
            env.push_scope(infers);
            let extends = convert_type(extends, env, state, next);
            let constraints = (0..infers.len())
                .map(|i| {
                    infer_constraints
                        .get(i)
                        .and_then(Option::as_ref)
                        .map(|c| convert_type(c, env, state, next))
                })
                .collect();
            let when_true = convert_type(true_ty, env, state, next);
            env.pop_scope();
            ComparableType::Conditional {
                check: Box::new(check),
                extends: Box::new(extends),
                infer_constraints: constraints,
                when_true: Box::new(when_true),
                when_false: Box::new(when_false),
            }
        }
    }
}

fn convert_intersection(operands: Vec<ComparableType>, error_as_any: bool) -> ComparableType {
    if error_as_any {
        if operands
            .iter()
            .any(|o| matches!(o, ComparableType::Primitive(PrimitiveKind::Never)))
        {
            return ComparableType::Primitive(PrimitiveKind::Never);
        }
        if operands
            .iter()
            .any(|o| matches!(o, ComparableType::Primitive(PrimitiveKind::Any)))
        {
            return ComparableType::Primitive(PrimitiveKind::Any);
        }
    }
    canonical_intersection(operands)
}

fn convert_mapped_mod(modifier: MappedModifier) -> MappedMod {
    match modifier {
        MappedModifier::Keep => MappedMod::Keep,
        MappedModifier::Add => MappedMod::Add,
        MappedModifier::Remove => MappedMod::Remove,
    }
}

/// Drops redundant `undefined` (and `never`, which leaves only `undefined`) from
/// an optional property, parameter, or tuple slot when `exactOptionalPropertyTypes`
/// is off.
fn strip_optional_undefined(ty: ComparableType) -> ComparableType {
    match ty {
        ComparableType::Union(mut members) => {
            members.retain(|m| {
                !matches!(
                    m,
                    ComparableType::Primitive(PrimitiveKind::Undefined | PrimitiveKind::Never)
                )
            });
            if members.is_empty() {
                ComparableType::Primitive(PrimitiveKind::Undefined)
            } else {
                canonical_union(members)
            }
        }
        ComparableType::Primitive(PrimitiveKind::Never) => {
            ComparableType::Primitive(PrimitiveKind::Undefined)
        }
        other => other,
    }
}

/// Spreads a trailing rest parameter of a fixed tuple (`...arg: [A, B?]`) into
/// individual parameters `(A, B?)`, matching `tsc`'s printing.
fn spread_tuple_rest_params(mut params: Vec<ParamShape>) -> Vec<ParamShape> {
    let can_spread = params.last().is_some_and(|last| {
        last.rest
            && matches!(&last.ty, ComparableType::Tuple(slots) if slots.iter().all(|s| !s.rest))
    });
    if !can_spread {
        return params;
    }
    let Some(ParamShape {
        ty: ComparableType::Tuple(slots),
        ..
    }) = params.pop()
    else {
        return params;
    };
    params.extend(slots.into_iter().map(|slot| ParamShape {
        ty: if slot.optional {
            strip_optional_undefined(slot.ty)
        } else {
            slot.ty
        },
        optional: slot.optional,
        rest: false,
    }));
    params
}

/// Canonicalizes a named (possibly generic) type reference.
fn canonical_named(raw_name: &str, mut args: Vec<ComparableType>) -> ComparableType {
    let name = raw_name.strip_prefix("globalThis.").unwrap_or(raw_name);
    if args.is_empty() {
        return match name {
            "number" => ComparableType::Primitive(PrimitiveKind::Number),
            "bigint" => ComparableType::Primitive(PrimitiveKind::BigInt),
            "string" => ComparableType::Primitive(PrimitiveKind::String),
            "boolean" => ComparableType::Primitive(PrimitiveKind::Boolean),
            "null" => ComparableType::Primitive(PrimitiveKind::Null),
            "undefined" => ComparableType::Primitive(PrimitiveKind::Undefined),
            "void" => ComparableType::Primitive(PrimitiveKind::Void),
            "never" => ComparableType::Primitive(PrimitiveKind::Never),
            "unknown" => ComparableType::Primitive(PrimitiveKind::Unknown),
            "any" => ComparableType::Primitive(PrimitiveKind::Any),
            "object" => ComparableType::Primitive(PrimitiveKind::NonPrimitive),
            "symbol" => ComparableType::Primitive(PrimitiveKind::Symbol),
            "this" => ComparableType::Primitive(PrimitiveKind::This),
            "Uint8Array" => ComparableType::Primitive(PrimitiveKind::Uint8Array),
            "true" => ComparableType::Literal(LiteralKind::Boolean(true)),
            "false" => ComparableType::Literal(LiteralKind::Boolean(false)),
            _ => ComparableType::Named {
                name: name.to_string(),
                args: Vec::new(),
            },
        };
    }
    match (name, args.as_slice()) {
        ("Uint8Array", [ComparableType::Named { name: buf, args }])
            if args.is_empty() && matches!(buf.as_str(), "ArrayBuffer" | "ArrayBufferLike") =>
        {
            ComparableType::Primitive(PrimitiveKind::Uint8Array)
        }
        ("ArrayIterator", _) => ComparableType::Named {
            name: "Iterator".to_string(),
            args,
        },
        ("ReadonlyArray", [_]) => {
            let elem = args.pop().unwrap();
            ComparableType::Readonly(Box::new(ComparableType::Array(Box::new(elem))))
        }
        ("NoInfer", [_]) => args.pop().unwrap(),
        // `NonNullable<T>` for a single type parameter/name `T` is `T & {}`.
        ("NonNullable", [arg])
            if matches!(arg, ComparableType::BoundParam(_))
                || matches!(arg, ComparableType::Named { args, .. } if args.is_empty()) =>
        {
            let target = args.pop().unwrap();
            canonical_intersection(vec![target, empty_object()])
        }
        (
            "Record",
            [
                ComparableType::Primitive(PrimitiveKind::String | PrimitiveKind::Number),
                _,
            ],
        ) => {
            let value = args.pop().unwrap();
            let key = args.pop().unwrap();
            ComparableType::Object(ObjectShape {
                fields: Vec::new(),
                indexes: vec![IndexShape {
                    key,
                    value,
                    readonly: false,
                }],
                mapped: Vec::new(),
            })
        }
        ("Record", [_, _]) => {
            let value = args.pop().unwrap();
            let key = args.pop().unwrap();
            ComparableType::Object(ObjectShape {
                fields: Vec::new(),
                indexes: Vec::new(),
                mapped: vec![MappedShape {
                    constraint: key,
                    name: None,
                    template: value,
                    optional: MappedMod::Keep,
                    readonly: MappedMod::Keep,
                }],
            })
        }
        _ => ComparableType::Named {
            name: name.to_string(),
            args,
        },
    }
}

fn empty_object() -> ComparableType {
    ComparableType::Object(ObjectShape {
        fields: Vec::new(),
        indexes: Vec::new(),
        mapped: Vec::new(),
    })
}

fn is_empty_object(ty: &ComparableType) -> bool {
    matches!(
        ty,
        ComparableType::Object(ObjectShape {
            fields,
            indexes,
            mapped,
        }) if fields.is_empty() && indexes.is_empty() && mapped.is_empty()
    )
}

fn canonical_union(members: Vec<ComparableType>) -> ComparableType {
    let mut flat = Vec::with_capacity(members.len());
    for member in members {
        match member {
            ComparableType::Union(inner) => flat.extend(inner),
            other => flat.push(other),
        }
    }
    flat.sort();
    flat.dedup();
    if flat.len() > 1 {
        flat.retain(|m| !matches!(m, ComparableType::Primitive(PrimitiveKind::Never)));
    }
    let has_true = flat.contains(&ComparableType::Literal(LiteralKind::Boolean(true)));
    let has_false = flat.contains(&ComparableType::Literal(LiteralKind::Boolean(false)));
    if has_true && has_false {
        flat.retain(|m| !matches!(m, ComparableType::Literal(LiteralKind::Boolean(_))));
        flat.push(ComparableType::Primitive(PrimitiveKind::Boolean));
        flat.sort();
        flat.dedup();
    }
    let has_string = flat.contains(&ComparableType::Primitive(PrimitiveKind::String));
    let has_number = flat.contains(&ComparableType::Primitive(PrimitiveKind::Number));
    let has_bigint = flat.contains(&ComparableType::Primitive(PrimitiveKind::BigInt));
    let has_boolean = flat.contains(&ComparableType::Primitive(PrimitiveKind::Boolean));
    flat.retain(|m| {
        !matches!(
            m,
            ComparableType::Literal(LiteralKind::String(_)) if has_string
        ) && !matches!(
            m,
            ComparableType::Literal(LiteralKind::Number(_)) if has_number
        ) && !matches!(
            m,
            ComparableType::Literal(LiteralKind::BigInt(_)) if has_bigint
        ) && !matches!(
            m,
            ComparableType::Literal(LiteralKind::Boolean(_)) if has_boolean
        )
    });
    // `T | (T & X)` holds `T`'s values: drop the intersection member.
    let snapshot = flat.clone();
    flat.retain(|m| {
        !matches!(
            m,
            ComparableType::Intersection(ops) if ops.iter().any(|op| snapshot.contains(op))
        )
    });
    // `object | {}` holds `{}`'s values, matching `Type::union`.
    if flat.iter().any(is_empty_object) {
        flat.retain(|m| !matches!(m, ComparableType::Primitive(PrimitiveKind::NonPrimitive)));
    }
    if flat.len() == 1 {
        flat.pop().unwrap()
    } else if flat.is_empty() {
        ComparableType::Primitive(PrimitiveKind::Never)
    } else {
        ComparableType::Union(flat)
    }
}

fn canonical_intersection(operands: Vec<ComparableType>) -> ComparableType {
    let mut flat = Vec::with_capacity(operands.len());
    for operand in operands {
        match operand {
            ComparableType::Intersection(inner) => flat.extend(inner),
            other => flat.push(other),
        }
    }
    // Distribute `&` over `|` when bounded, matching `tsc` / `Type::intersection`.
    if let Some(union_pos) = flat
        .iter()
        .position(|op| matches!(op, ComparableType::Union(_)))
    {
        let product: usize = flat
            .iter()
            .map(|op| match op {
                ComparableType::Union(m) => m.len(),
                _ => 1,
            })
            .fold(1usize, usize::saturating_mul);
        if product <= MAX_DISTRIBUTED_MEMBERS {
            let ComparableType::Union(branches) = flat.remove(union_pos) else {
                unreachable!("checked position is Union");
            };
            let distributed = branches
                .into_iter()
                .map(|branch| {
                    let mut ops = flat.clone();
                    ops.push(branch);
                    canonical_intersection(ops)
                })
                .collect();
            return canonical_union(distributed);
        }
    }
    flat.sort();
    flat.dedup();
    if let Some(merged) = merge_object_operands(&flat) {
        return merged;
    }
    if flat.len() == 1 {
        flat.pop().unwrap()
    } else {
        ComparableType::Intersection(flat)
    }
}

/// Merges an intersection of plain object literal types when no property name
/// repeats and none carry index or mapped signatures.
fn merge_object_operands(operands: &[ComparableType]) -> Option<ComparableType> {
    if operands.len() < 2 {
        return None;
    }
    let mut fields: Vec<FieldShape> = Vec::new();
    for operand in operands {
        let ComparableType::Object(shape) = operand else {
            return None;
        };
        if !shape.indexes.is_empty() || !shape.mapped.is_empty() {
            return None;
        }
        fields.extend(shape.fields.iter().cloned());
    }
    fields.sort();
    for pair in fields.windows(2) {
        if pair[0].name == pair[1].name {
            return None;
        }
    }
    Some(ComparableType::Object(ObjectShape {
        fields,
        indexes: Vec::new(),
        mapped: Vec::new(),
    }))
}

fn strip_disambiguation_suffix(name: &str) -> String {
    match name.rsplit_once('_') {
        Some((base, number))
            if is_identifier(base)
                && !number.is_empty()
                && number.chars().all(|c| c.is_ascii_digit()) =>
        {
            base.to_string()
        }
        _ => name.to_string(),
    }
}

fn canonical_number_text(raw: &str) -> String {
    let cleaned = raw.replace('_', "");
    let cleaned = cleaned
        .strip_prefix('+')
        .map_or(cleaned.as_str(), str::trim_start);
    let cleaned = match cleaned.strip_prefix('-') {
        Some(rest) => format!("-{}", rest.trim_start()),
        None => cleaned.to_string(),
    };
    if let Ok(parsed) = cleaned.parse::<f64>()
        && parsed.is_finite()
    {
        if parsed == 0.0 {
            return "0".to_string();
        }
        return Type::NumberLiteral(LiteralF64(parsed)).to_string();
    }
    cleaned
}

fn canonical_bigint_text(raw: &str) -> String {
    let cleaned = raw.replace('_', "");
    let cleaned = cleaned
        .strip_prefix('+')
        .map_or(cleaned.as_str(), str::trim_start);
    let (neg, body) = match cleaned.strip_prefix('-') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, cleaned),
    };
    let body = body.strip_suffix('n').unwrap_or(body);
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        i128::from_str_radix(oct, 8).ok()
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).ok()
    } else {
        body.parse::<i128>().ok()
    };
    if let Some(val) = parsed {
        let val = if neg { val.wrapping_neg() } else { val };
        return format!("{val}n");
    }
    if neg {
        format!("-{body}n")
    } else {
        format!("{body}n")
    }
}

/// Recursive-descent parser from TypeScript type text into [`ComparableType`].
struct TypeReader<'a, 'e> {
    text: &'a str,
    pos: usize,
    depth: usize,
    env: &'e mut BindEnv,
}

impl TypeReader<'_, '_> {
    fn bounded<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= MAX_NESTING {
            return None;
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;
        result
    }

    fn parse_union(&mut self) -> Option<ComparableType> {
        self.bounded(Self::parse_conditional)
    }

    fn parse_conditional(&mut self) -> Option<ComparableType> {
        let check = self.parse_plain_union()?;
        if !self.eat(" extends ") {
            return Some(check);
        }
        let extends_start = self.pos;
        let infers = scan_infer_names(&self.text[extends_start..]);
        self.env.push_scope(&infers);
        let extends = self.parse_plain_union();
        let Some(extends) = extends else {
            self.env.pop_scope();
            return None;
        };
        if !self.eat(" ? ") {
            self.env.pop_scope();
            return None;
        }
        let when_true = self.parse_union();
        let infer_constraints = self.env.pop_scope();
        let when_true = when_true?;
        if !self.eat(" : ") {
            return None;
        }
        let when_false = self.parse_union()?;
        Some(ComparableType::Conditional {
            check: Box::new(check),
            extends: Box::new(extends),
            infer_constraints,
            when_true: Box::new(when_true),
            when_false: Box::new(when_false),
        })
    }

    fn parse_plain_union(&mut self) -> Option<ComparableType> {
        let mut members = vec![self.parse_intersection()?];
        while self.eat(" | ") {
            members.push(self.parse_intersection()?);
        }
        Some(if members.len() == 1 {
            members.pop().unwrap()
        } else {
            canonical_union(members)
        })
    }

    fn parse_intersection(&mut self) -> Option<ComparableType> {
        let first = self.parse_postfix()?;
        if !self.rest().starts_with(" & ") {
            return Some(first);
        }
        let mut operands = vec![first];
        while self.eat(" & ") {
            operands.push(self.parse_postfix()?);
        }
        Some(canonical_intersection(operands))
    }

    fn parse_postfix(&mut self) -> Option<ComparableType> {
        self.bounded(Self::parse_postfix_unbounded)
    }

    fn parse_postfix_unbounded(&mut self) -> Option<ComparableType> {
        if self.eat("readonly ") {
            let operand = self.parse_postfix()?;
            return Some(ComparableType::Readonly(Box::new(operand)));
        }
        if self.eat("keyof ") {
            let operand = self.parse_postfix()?;
            return Some(ComparableType::KeyOf(Box::new(operand)));
        }
        if self.eat("unique ") {
            let operand = self.parse_postfix()?;
            return Some(ComparableType::Unique(Box::new(operand)));
        }
        if self.eat("infer ") {
            let name = self.word()?;
            let lookup_id = self.env.lookup(&name);
            let bound = if let Some(id) = lookup_id {
                ComparableType::BoundParam(id)
            } else {
                ComparableType::Named {
                    name,
                    args: Vec::new(),
                }
            };
            if self.eat(" extends ") {
                let constraint = self.parse_plain_union()?;
                if let Some(id) = lookup_id {
                    self.env.set_infer_constraint(id, constraint);
                }
            }
            return Some(bound);
        }
        let mut ty = self.parse_primary()?;
        loop {
            if self.eat("[]") {
                ty = ComparableType::Array(Box::new(ty));
            } else if self.eat("[") {
                let index = self.parse_union()?;
                if !self.eat("]") {
                    return None;
                }
                ty = ComparableType::IndexedAccess {
                    object: Box::new(ty),
                    index: Box::new(index),
                };
            } else {
                return Some(ty);
            }
        }
    }

    fn parse_primary(&mut self) -> Option<ComparableType> {
        if self.rest().starts_with('(') {
            return self.parse_function_or_group();
        }
        if self.eat("{") {
            return self.parse_object();
        }
        if self.eat("[") {
            let slots = self.list("]", Self::parse_tuple_slot)?;
            return Some(ComparableType::Tuple(slots));
        }
        if self.rest().starts_with(['"', '\'']) {
            return self
                .parse_string_literal()
                .map(|s| ComparableType::Literal(LiteralKind::String(s)));
        }
        if self.rest().starts_with('`') {
            return self.parse_template_literal();
        }
        if self.eat("<error>") {
            return Some(ComparableType::Primitive(PrimitiveKind::Error));
        }
        if self.eat("<") {
            return self.parse_generic_signature(" => ");
        }
        let raw = self.word()?;
        if is_signed_number_literal(&raw) {
            if raw.ends_with('n') {
                return Some(ComparableType::Literal(LiteralKind::BigInt(
                    canonical_bigint_text(&raw),
                )));
            }
            return Some(ComparableType::Literal(LiteralKind::Number(
                canonical_number_text(&raw),
            )));
        }
        if self.eat("<") {
            let args = self.list(">", Self::parse_union)?;
            return Some(canonical_named(&raw, args));
        }
        if let Some(id) = self.env.lookup(&raw) {
            return Some(ComparableType::BoundParam(id));
        }
        Some(canonical_named(&raw, Vec::new()))
    }

    fn parse_function_or_group(&mut self) -> Option<ComparableType> {
        let start = self.pos;
        self.eat("(");
        if let Some(sig) = self.parse_signature_tail(Vec::new(), " => ") {
            return Some(sig);
        }
        self.pos = start + 1;
        let inner = self.parse_union()?;
        self.eat(")").then_some(inner)
    }

    /// Parses `<T extends C, ...>(params)<ret_sep>ReturnType` after `<`.
    fn parse_generic_signature(&mut self, ret_sep: &str) -> Option<ComparableType> {
        let raw_params = self.parse_type_param_list()?;
        if !self.eat("(") {
            return None;
        }
        let names: Vec<String> = raw_params.iter().map(|(n, _)| n.clone()).collect();
        self.env.push_scope(&names);
        let mut type_params = Vec::with_capacity(raw_params.len());
        for (_, constraint_text) in raw_params {
            let constraint = match constraint_text {
                Some(text) => {
                    let mut sub = TypeReader {
                        text: &text,
                        pos: 0,
                        depth: self.depth + 1,
                        env: self.env,
                    };
                    match sub.parse_union() {
                        Some(ty) if sub.pos == text.len() => Some(ty),
                        _ => {
                            self.env.pop_scope();
                            return None;
                        }
                    }
                }
                None => None,
            };
            type_params.push(constraint);
        }
        let result = self.parse_signature_tail(type_params, ret_sep);
        self.env.pop_scope();
        result
    }

    /// Parses `params)<ret_sep>ReturnType` after `(`.
    fn parse_signature_tail(
        &mut self,
        type_params: Vec<Option<ComparableType>>,
        ret_sep: &str,
    ) -> Option<ComparableType> {
        let params = self.list(")", Self::parse_param)?;
        if !self.eat(ret_sep) {
            return None;
        }
        let params = spread_tuple_rest_params(params);
        let ret = self.parse_return_type()?;
        Some(ComparableType::Function(FunctionShape {
            type_params,
            params,
            ret: Box::new(ret),
        }))
    }

    /// Reads `<T extends C = D, ...>` after the leading `<`, returning each
    /// parameter's raw name and optional constraint text.
    fn parse_type_param_list(&mut self) -> Option<Vec<(String, Option<String>)>> {
        let mut out = Vec::new();
        if self.eat(">") {
            return Some(out);
        }
        loop {
            self.eat("const ");
            let name = self.word()?;
            let constraint = if self.eat(" extends ") {
                Some(self.scan_balanced_type(&[", ", " = ", ">"])?)
            } else {
                None
            };
            if self.eat(" = ") {
                let _default = self.scan_balanced_type(&[", ", ">"])?;
            }
            out.push((name, constraint));
            if self.eat(">") {
                return Some(out);
            }
            if !self.eat(", ") {
                return None;
            }
        }
    }

    fn scan_balanced_type(&mut self, stops: &[&str]) -> Option<String> {
        let (end, _) = find_balanced_stop(self.rest(), stops)?;
        let slice = self.rest()[..end].to_string();
        self.pos += end;
        Some(slice)
    }

    fn parse_return_type(&mut self) -> Option<ComparableType> {
        let start = self.pos;
        if self.eat("asserts ") && self.word().is_some() {
            if self.eat(" is ") {
                self.parse_union()?;
            }
            return Some(ComparableType::Primitive(PrimitiveKind::Void));
        }
        self.pos = start;
        if self.word().is_some() && self.eat(" is ") {
            self.parse_union()?;
            return Some(ComparableType::Primitive(PrimitiveKind::Boolean));
        }
        self.pos = start;
        self.parse_union()
    }

    fn parse_param(&mut self) -> Option<ParamShape> {
        let rest = self.eat("...");
        if !self.eat_binding_pattern() {
            self.word()?;
        }
        let optional = self.eat("?");
        if !self.eat(": ") {
            return None;
        }
        let ty = self.parse_union()?;
        let ty = if optional {
            strip_optional_undefined(ty)
        } else {
            ty
        };
        Some(ParamShape { ty, optional, rest })
    }

    fn parse_tuple_slot(&mut self) -> Option<TupleSlot> {
        let rest = self.eat("...");
        let start = self.pos;
        let labeled_optional = match self.word() {
            Some(_) if self.eat("?: ") => true,
            Some(_) if self.eat(": ") => false,
            _ => {
                self.pos = start;
                false
            }
        };
        let ty = self.parse_union()?;
        let trailing_optional = self.eat("?");
        let optional = labeled_optional || trailing_optional;
        let ty = if optional {
            strip_optional_undefined(ty)
        } else {
            ty
        };
        Some(TupleSlot { ty, optional, rest })
    }

    fn parse_object(&mut self) -> Option<ComparableType> {
        let mut fields = Vec::new();
        let mut indexes = Vec::new();
        let mut mapped = Vec::new();
        self.eat(" ");
        while !self.eat("}") {
            let readonly_mod = if self.eat("-readonly ") {
                MappedMod::Remove
            } else if self.eat("+readonly ") || self.eat("readonly ") {
                MappedMod::Add
            } else {
                MappedMod::Keep
            };
            if self.eat("[") {
                let param = self.word()?;
                if self.eat(" in ") {
                    let constraint = self.parse_union()?;
                    self.env.push_scope(std::slice::from_ref(&param));
                    let parsed = (|| {
                        let name = if self.eat(" as ") {
                            Some(self.parse_union()?)
                        } else {
                            None
                        };
                        if !self.eat("]") {
                            return None;
                        }
                        let optional_mod = if self.eat("-?") {
                            MappedMod::Remove
                        } else if self.eat("+?") || self.eat("?") {
                            MappedMod::Add
                        } else {
                            MappedMod::Keep
                        };
                        if !self.eat(": ") {
                            return None;
                        }
                        let template = self.parse_union()?;
                        Some(MappedShape {
                            constraint,
                            name,
                            template,
                            optional: optional_mod,
                            readonly: readonly_mod,
                        })
                    })();
                    self.env.pop_scope();
                    mapped.push(parsed?);
                } else {
                    if !self.eat(": ") {
                        return None;
                    }
                    let key = self.parse_union()?;
                    if !self.eat("]") || !self.eat(": ") {
                        return None;
                    }
                    let value = self.parse_union()?;
                    indexes.push(IndexShape {
                        key,
                        value,
                        readonly: readonly_mod == MappedMod::Add,
                    });
                }
            } else {
                let name = self.parse_property_name()?;
                let optional = self.eat("?");
                let ty = self.parse_member_type(optional)?;
                fields.push(FieldShape {
                    name,
                    ty,
                    optional,
                    readonly: readonly_mod == MappedMod::Add,
                });
            }
            let separated = self.eat(";") || self.eat(",");
            self.eat(" ");
            if !separated && !self.rest().starts_with('}') {
                return None;
            }
        }
        fields.sort();
        indexes.sort();
        indexes.dedup();
        mapped.sort();
        Some(ComparableType::Object(ObjectShape {
            fields,
            indexes,
            mapped,
        }))
    }

    fn parse_property_name(&mut self) -> Option<String> {
        if self.rest().starts_with(['"', '\'']) {
            return self.parse_string_literal();
        }
        self.word()
    }

    fn parse_member_type(&mut self, is_optional: bool) -> Option<ComparableType> {
        if self.eat("<") {
            return self.parse_generic_signature(": ");
        }
        if self.eat("(") {
            return self.parse_signature_tail(Vec::new(), ": ");
        }
        if !self.eat(": ") {
            return None;
        }
        let ty = self.parse_union()?;
        if is_optional {
            Some(strip_optional_undefined(ty))
        } else {
            Some(ty)
        }
    }

    fn parse_string_literal(&mut self) -> Option<String> {
        let rest = self.rest();
        let quote = rest.chars().next()?;
        let close = closing_quote(&rest[1..], quote)?;
        let value = unescape_string_literal(&rest[1..1 + close]);
        self.pos += 1 + close + 1;
        Some(value)
    }

    fn parse_template_literal(&mut self) -> Option<ComparableType> {
        if !self.eat("`") {
            return None;
        }
        let mut parts = Vec::new();
        let mut substitutions = Vec::new();
        let mut current = String::new();
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return None;
            }
            if rest.starts_with('`') {
                self.pos += 1;
                parts.push(current);
                break;
            }
            if rest.starts_with("${") {
                self.pos += 2;
                parts.push(std::mem::take(&mut current));
                let sub = self.parse_union()?;
                if !self.eat("}") {
                    return None;
                }
                substitutions.push(sub);
                continue;
            }
            if rest.starts_with('\\') {
                let mut chars = rest.chars();
                chars.next();
                match chars.next()? {
                    esc @ ('`' | '\\' | '$') => {
                        current.push(esc);
                        self.pos += 1 + esc.len_utf8();
                    }
                    'n' => {
                        current.push('\n');
                        self.pos += 2;
                    }
                    'r' => {
                        current.push('\r');
                        self.pos += 2;
                    }
                    't' => {
                        current.push('\t');
                        self.pos += 2;
                    }
                    other => {
                        current.push('\\');
                        current.push(other);
                        self.pos += 1 + other.len_utf8();
                    }
                }
                continue;
            }
            let ch = rest.chars().next()?;
            current.push(ch);
            self.pos += ch.len_utf8();
        }
        if substitutions.is_empty() && parts.len() == 1 {
            Some(ComparableType::Literal(LiteralKind::String(
                parts.pop().unwrap(),
            )))
        } else {
            Some(ComparableType::TemplateLiteral {
                parts,
                substitutions,
            })
        }
    }

    fn list<T>(
        &mut self,
        close: &str,
        mut item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        let mut items = Vec::new();
        if self.eat(close) {
            return Some(items);
        }
        loop {
            items.push(item(self)?);
            if self.eat(close) {
                return Some(items);
            }
            if !self.eat(", ") {
                return None;
            }
        }
    }

    fn word(&mut self) -> Option<String> {
        let rest = self.rest();
        // Signed number with space after sign: `- 10`
        if let Some(sign) = rest.chars().next().filter(|c| matches!(c, '-' | '+')) {
            let after_sign = &rest[1..];
            let trimmed = after_sign.trim_start();
            if trimmed.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
                let ws_len = after_sign.len() - trimmed.len();
                let num_len = scan_word_len(trimmed);
                if num_len > 0 {
                    let word = format!("{sign}{}", &trimmed[..num_len]);
                    self.pos += 1 + ws_len + num_len;
                    return Some(word);
                }
            }
        }
        let len = scan_word_len(rest);
        if len == 0 {
            return None;
        }
        let word = rest[..len].to_string();
        self.pos += len;
        Some(word)
    }

    fn eat_binding_pattern(&mut self) -> bool {
        let rest = self.rest();
        if !rest.starts_with(['[', '{']) {
            return false;
        }
        let mut depth = 0usize;
        for (i, c) in rest.char_indices() {
            match c {
                '[' | '{' => depth += 1,
                ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        self.pos += i + 1;
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn eat(&mut self, token: &str) -> bool {
        let matched = self.rest().starts_with(token);
        if matched {
            self.pos += token.len();
        }
        matched
    }

    fn rest(&self) -> &str {
        &self.text[self.pos..]
    }
}

/// Length of a word or numeric literal token (including `+` inside a
/// scientific-notation exponent such as `1e+21`).
fn scan_word_len(s: &str) -> usize {
    let mut len = s.find(|c| !is_word_char(c)).unwrap_or(s.len());
    if len > 0
        && s.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
        && s[..len].ends_with(['e', 'E'])
        && s[len..].starts_with('+')
    {
        let exp_rest = &s[len + 1..];
        let exp_len = exp_rest
            .find(|c| !is_word_char(c))
            .unwrap_or(exp_rest.len());
        if exp_len > 0 {
            len += 1 + exp_len;
        }
    }
    len
}

/// Tracks nesting depth across brackets, quoted literals, template literal
/// `${...}` interpolations, and `=>` function arrows during linear type scans.
#[derive(Default)]
struct BalancedScanState {
    depth: i32,
    quoted: Option<char>,
    template_braces: Vec<i32>,
    escaped: bool,
}

impl BalancedScanState {
    fn is_in_literal(&self) -> bool {
        self.quoted.is_some()
    }

    fn step(&mut self, text: &str, i: usize) -> usize {
        let ch = text[i..].chars().next().unwrap();
        if let Some(q) = self.quoted {
            if self.escaped {
                self.escaped = false;
            } else if ch == '\\' {
                self.escaped = true;
            } else if q == '`' && text[i..].starts_with("${") {
                self.template_braces.push(self.depth);
                self.depth += 1;
                self.quoted = None;
                return i + 2;
            } else if ch == q {
                self.quoted = None;
            }
            return i + ch.len_utf8();
        }
        match ch {
            '"' | '\'' | '`' => self.quoted = Some(ch),
            '(' | '[' | '{' | '<' => self.depth += 1,
            ')' | ']' => self.depth -= 1,
            '}' => {
                self.depth -= 1;
                if self.template_braces.last() == Some(&self.depth) {
                    self.template_braces.pop();
                    self.quoted = Some('`');
                }
            }
            '>' if !text[..i].ends_with('=') => self.depth -= 1,
            _ => {}
        }
        i + ch.len_utf8()
    }
}

/// Finds the byte offset and matched stop index of the first top-level
/// occurrence of any string in `stops` before an unmatched closing delimiter.
fn find_balanced_stop(rest: &str, stops: &[&str]) -> Option<(usize, usize)> {
    let mut scan = BalancedScanState::default();
    let mut i = 0;
    while i < rest.len() {
        if !scan.is_in_literal()
            && scan.depth == 0
            && let Some(stop_idx) = stops
                .iter()
                .position(|&s| rest[i..].starts_with(s) && !(s == ">" && rest[..i].ends_with('=')))
        {
            return Some((i, stop_idx));
        }
        i = scan.step(rest, i);
        if scan.depth < 0 {
            return None;
        }
    }
    None
}

/// Scans the `extends` clause of a conditional type (up to its top-level ` ? `)
/// for `infer <Name>` declarations so they can be bound consistently in `extends`
/// and `when_true`. Descends into template literal `${...}` interpolations and
/// ignores `infer` clauses belonging to nested conditional types.
fn scan_infer_names(rest: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut scan = BalancedScanState::default();
    // Depth of any enclosing group (`(...)`, `[...]`, `{...}`, `<...>`) that
    // started a nested conditional (`... extends ... ? ...`), so its `infer`
    // bindings stay local to the inner conditional.
    let mut nested_conditional_depth: Option<i32> = None;
    let mut i = 0;
    while i < rest.len() {
        if !scan.is_in_literal() {
            if scan.depth == 0 && rest[i..].starts_with(" ? ") {
                break;
            }
            if nested_conditional_depth == Some(scan.depth)
                && (rest[i..].starts_with(" ? ")
                    || rest[i..].starts_with(',')
                    || rest[i..].starts_with(';'))
            {
                nested_conditional_depth = None;
            }
            if scan.depth > 0
                && nested_conditional_depth.is_none()
                && rest[i..].starts_with(" extends ")
                && has_matching_question_before_close(&rest[i + " extends ".len()..])
            {
                nested_conditional_depth = Some(scan.depth);
            }
            if nested_conditional_depth.is_none()
                && rest[i..].starts_with("infer ")
                && (i == 0 || !is_word_char(rest[..i].chars().next_back().unwrap()))
            {
                let after = &rest[i + "infer ".len()..];
                let len = after.find(|c| !is_word_char(c)).unwrap_or(after.len());
                if len > 0 {
                    let candidate = &after[..len];
                    if is_identifier(candidate) && !names.iter().any(|n| n == candidate) {
                        names.push(candidate.to_string());
                    }
                }
            }
        }
        i = scan.step(rest, i);
        if nested_conditional_depth.is_some_and(|d| scan.depth < d) {
            nested_conditional_depth = None;
        }
    }
    names
}

/// Whether `rest` (immediately after ` extends ` inside a nested group) hits a
/// matching ` ? ` before a sibling separator (`,` / `;` / ` = `) or closing
/// delimiter — distinguishing a nested conditional type from a type-parameter
/// constraint (`<T extends C = D>`) or a constrained `infer` (`infer U extends C`).
fn has_matching_question_before_close(rest: &str) -> bool {
    matches!(
        find_balanced_stop(rest, &[" ? ", ",", ";", " = "]),
        Some((_, 0))
    )
}

fn unescape_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(esc @ ('"' | '\'' | '\\')) => out.push(esc),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('0') => out.push('\0'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `ty` is a single named type, `Name` or `Name<…>`, that isn't a
/// built-in one: what we print for a class.
fn names_a_class(ty: &str) -> bool {
    let (name, arguments_close) = match ty.split_once('<') {
        Some((name, arguments)) => (name, closes_at_end(arguments)),
        None => (ty, true),
    };
    let is_builtin = matches!(
        name,
        "unknown"
            | "never"
            | "null"
            | "undefined"
            | "void"
            | "any"
            | "object"
            | "symbol"
            | "this"
            | "number"
            | "string"
            | "boolean"
            | "bigint"
    );
    is_identifier(name) && !is_builtin && arguments_close
}

fn closes_at_end(arguments: &str) -> bool {
    let mut depth = 1usize;
    let mut previous = None;
    for (i, c) in arguments.char_indices() {
        let is_arrow = previous == Some('=');
        previous = Some(c);
        match c {
            '<' => depth += 1,
            '>' if !is_arrow => {
                depth -= 1;
                if depth == 0 {
                    return i + 1 == arguments.len();
                }
            }
            _ => {}
        }
    }
    false
}

pub(super) fn is_literal(text: &str) -> bool {
    matches!(text, "true" | "false" | "null")
        || is_signed_number_literal(text)
        || is_string_literal(text)
}

fn is_signed_number_literal(text: &str) -> bool {
    is_number_literal(text.strip_prefix(['-', '+']).map_or(text, str::trim_start))
}

fn is_number_literal(text: &str) -> bool {
    if !text
        .strip_prefix('.')
        .unwrap_or(text)
        .starts_with(|c: char| c.is_ascii_digit())
    {
        return false;
    }
    let rest = text.strip_suffix('n').unwrap_or(text);
    for prefix in ["0x", "0X", "0o", "0O", "0b", "0B"] {
        if let Some(body) = rest.strip_prefix(prefix) {
            let radix = match prefix.as_bytes()[1].to_ascii_lowercase() {
                b'x' => 16,
                b'o' => 8,
                _ => 2,
            };
            let (len, after) = digits(body, radix);
            return len > 0 && after.is_empty();
        }
    }
    let (whole, rest) = digits(rest, 10);
    let (fraction, rest) = match rest.strip_prefix('.') {
        Some(after_dot) => digits(after_dot, 10),
        None => (0, rest),
    };
    if whole + fraction == 0 {
        return false;
    }
    let Some(exponent) = rest.strip_prefix(['e', 'E']) else {
        return rest.is_empty();
    };
    let (len, after) = digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent), 10);
    len > 0 && after.is_empty()
}

fn digits(s: &str, radix: u32) -> (usize, &str) {
    let end = s
        .find(|c: char| !(c.is_digit(radix) || c == '_'))
        .unwrap_or(s.len());
    (end, &s[end..])
}

fn is_string_literal(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(quote @ ('"' | '\'' | '`')) = chars.next() else {
        return false;
    };
    let body = chars.as_str();
    let Some(close) = closing_quote(body, quote) else {
        return false;
    };
    close + quote.len_utf8() == body.len() && !(quote == '`' && body.contains("${"))
}

fn closing_quote(body: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            c if c == quote => return Some(i),
            _ => {}
        }
    }
    None
}

pub(super) fn is_identifier(text: &str) -> bool {
    text.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | '-')
}

pub(super) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collapses runs of whitespace outside string/template literals into single
/// spaces, preserving whitespace inside `"..."`, `'...'`, and `` `...` `` so
/// quoted property keys and string literal types keep their exact text.
fn collapse_type_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quoted: Option<char> = None;
    let mut template_expr_depth: usize = 0;
    let mut template_stack: Vec<usize> = Vec::new();
    let mut escaped = false;
    let mut pending_space = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quoted {
            if escaped {
                out.push(c);
                escaped = false;
                continue;
            }
            if c == '\\' {
                out.push(c);
                escaped = true;
                continue;
            }
            if q == '`' && c == '$' && chars.peek() == Some(&'{') {
                out.push('$');
                out.push(chars.next().unwrap());
                template_stack.push(template_expr_depth);
                template_expr_depth = 0;
                quoted = None;
                continue;
            }
            out.push(c);
            if c == q {
                quoted = None;
            }
            continue;
        }
        if c.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        if !template_stack.is_empty() {
            if c == '{' {
                template_expr_depth += 1;
            } else if c == '}' {
                if template_expr_depth == 0 {
                    out.push('}');
                    template_expr_depth = template_stack.pop().unwrap_or(0);
                    quoted = Some('`');
                    continue;
                }
                template_expr_depth -= 1;
            }
        }
        if matches!(c, '"' | '\'' | '`') {
            quoted = Some(c);
        }
        out.push(c);
    }
    out
}
