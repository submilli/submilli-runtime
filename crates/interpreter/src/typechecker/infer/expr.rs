//! Expression inference — `infer_expr` and its many subroutines (binary,
//! unary, call, intrinsic call, coercion, toString/array.join, object
//! / array literals, field / index access, arrow). Includes the
//! `unify_returns` helper used by arrow-with-block bodies and the
//! `to_string_intrinsic_for` dispatcher used by both
//! `.toString()` and `String(x)` paths.

use crate::compiler_error::CompilerFailure;
use crate::lower_local_types::display_type_name;

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    ArrowBody, BinOp, ChainPart, ClosureBody, Diagnostic, ExprId, ExprKind, Ident, Intrinsic,
    MangledName, MethodSig, ParamDecl, Severity, Span, Type, TypeAnnotation, TypedChainPart,
    TypedExpr, TypedExprKind, TypedParam, UnOp, ValueKind, ValueSymbol,
};

use super::assignable::{TypeResolver, strict_subtype};
use super::diagnostics::with_fact;
use super::format_signature::SignatureKind;
use super::mismatch::{MismatchSite, properties_missing_message};
use super::missing_reads::PendingRead;
use super::namespace_symbol;
use super::reserved::{is_reserved_object_field, override_field_signature, reserved_field_message};
use super::stmt::StaticWrite;
use super::value_operand::ValueOperand;
use crate::did_you_mean;
use crate::lower_patterns::OBJECT_PROTOTYPE_MEMBERS;
use crate::type_size::{TypeBudget, TypeTooLarge, map_children};
use crate::types::{EnumValue, LiteralF64};
use crate::typescript_messages as ts;

use super::type_aliases::alias_ref_body;
use super::{Inferer, assignable, narrowing, object_normalization};

/// Typed field initializers and whether their own diagnostics explain an error.
pub(super) type InferredObjectFields = std::collections::BTreeMap<ExprId, (ExprId, Type, bool)>;

pub(super) struct StaticCallTarget<'a> {
    pub(super) package: &'a str,
    pub(super) symbol: &'a str,
    pub(super) mangled: crate::MangledName,
}

/// What a use of a class's constructor does, for the help a private one gets.
#[derive(Clone, Copy)]
pub(super) enum ConstructorUse {
    New,
    Extend,
}

/// How [`Inferer::bind_param_call_args`] names the callee in its arity
/// diagnostic and which signature shape it lifts into the `help:` block.
#[derive(Clone, Copy)]
pub(super) enum CallLift<'a> {
    Constructor {
        class_ty: &'a Type,
    },
    /// A named callee — `http.get`, `Cls.make`, a top-level function.
    Function {
        name: &'a str,
    },
    /// An unnamed function-typed callee (a closure held in a field or
    /// local); lifts the anonymous `(T, U) => R` form.
    Anon {
        ty: &'a Type,
    },
    /// A method, lifted against the receiver it resolved on so interface
    /// generics render substituted.
    Method {
        receiver_ty: &'a Type,
        member: crate::MemberKey<'a>,
        sig: &'a MethodSig,
    },
}

/// A method resolved by a `Field` step of an optional chain, carried to the
/// `Call` step that follows it. The step's own type is a `Type::Function`,
/// which drops parameter names, defaults, and the rest slot's element type
/// — everything argument binding needs — so the signature travels alongside.
struct ChainMethod {
    /// The receiver the method resolved against, for the arity lift.
    receiver_ty: Type,
    /// The declaration as written, for the arity lift.
    sig: MethodSig,
    /// `sig.params` with the receiver's interface generics substituted.
    params: Vec<crate::Param>,
    /// The member name — `MethodSig` doesn't carry one.
    name: String,
    /// Where the method was named, so a reference that never gets its `Call`
    /// is reported at the member rather than at the whole chain.
    span: Span,
}

/// What a `Field` step of an optional chain resolved to.
struct ChainField {
    ty: Type,
    /// `Some` when the step lifts to `InterfaceProperty` — the mangled name
    /// of the interface or class that owns the member.
    iface: Option<crate::MangledName>,
    /// `Some` when `ty` is a *method*'s function type rather than a
    /// function-typed property's.
    method: Option<ChainMethod>,
}

impl ChainField {
    fn plain(ty: Type) -> Self {
        Self {
            ty,
            iface: None,
            method: None,
        }
    }

    fn property(ty: Type, iface: crate::MangledName) -> Self {
        Self {
            ty,
            iface: Some(iface),
            method: None,
        }
    }
}

/// The type of `typeof x` read as a value: the tags `typeof` can return, as
/// TypeScript types it, whatever `x` is.
pub(super) fn typeof_result_type() -> Type {
    Type::union(
        [
            "string",
            "number",
            "bigint",
            "boolean",
            "symbol",
            "undefined",
            "object",
            "function",
        ]
        .into_iter()
        .map(|tag| Type::StringLiteral(tag.into()))
        .collect(),
    )
}

/// Whether `expected` asks for a literal type: it is one `is_literal` accepts,
/// or a union with such a member. Decides whether a literal expression keeps
/// its literal type or widens to its primitive. Peels through aliases so
/// `type Status = "a" | "b"` and a plain `"a" | "b"` hint behave identically.
fn expects_literal(expected: Option<&Type>, is_literal: fn(&Type) -> bool) -> bool {
    match expected.map(crate::types::Type::peel) {
        Some(Type::Union(ms)) => ms.iter().any(|m| is_literal_context(m, is_literal)),
        Some(_) => expected.is_some_and(|ty| is_literal_context(ty, is_literal)),
        None => false,
    }
}

/// Whether `ty` keeps a literal `is_literal` accepts: a literal type, and, as
/// in tsc, a template literal type, a string mapping (`Uppercase<string>`)
/// for strings, and `keyof T` for strings and numbers.
fn is_literal_context(ty: &Type, is_literal: fn(&Type) -> bool) -> bool {
    let string = || is_literal(&Type::StringLiteral(String::new()));
    if super::utility_types::symbolic_chain(ty).is_some() {
        return string();
    }
    match ty.peel() {
        Type::TemplateLiteral { .. } => string(),
        Type::KeyOf(_) => {
            string() || is_literal(&Type::NumberLiteral(crate::types::LiteralF64(0.0)))
        }
        peeled => names_literal(peeled, is_literal),
    }
}

/// Whether `ty` is a literal type `is_literal` accepts, counting `boolean` as
/// the `true | false` it is, as TypeScript does: `[s, true]` against
/// `[string, boolean]` is `[string, true]`.
fn names_literal(ty: &Type, is_literal: fn(&Type) -> bool) -> bool {
    is_literal(ty) || (matches!(ty, Type::Boolean) && is_literal(&Type::BooleanLiteral(true)))
}

/// Whether an object literal providing exactly `lit_names` could only be
/// constructing the variant whose fields are `fields`: every required field
/// is present and no provided field is foreign to the variant.
fn variant_matches(
    fields: &std::collections::BTreeMap<String, crate::ObjectField>,
    lit_names: &std::collections::BTreeSet<&str>,
) -> bool {
    let required_satisfied = fields
        .iter()
        .all(|(name, field)| field.optional || lit_names.contains(name.as_str()));
    let no_excess = lit_names.iter().all(|name| fields.contains_key(*name));
    required_satisfied && no_excess
}

/// An object type of `fields` alone.
fn plain_object_type(fields: BTreeMap<String, crate::ObjectField>) -> Type {
    Type::Object {
        fields,
        index: None,
        more_indexes: Vec::new(),
    }
}

/// Whether `ty` is a primitive or a unit type: it has no fields an object
/// literal could provide.
fn is_primitive(ty: &Type) -> bool {
    matches!(
        ty.peel(),
        Type::Null
            | Type::Undefined
            | Type::String
            | Type::Number
            | Type::Boolean
            | Type::StringLiteral(_)
            | Type::NumberLiteral(_)
            | Type::BooleanLiteral(_)
            | Type::BigInt
            | Type::BigIntLiteral(_)
    )
}

/// Whether a field typed `ty` can tell union members apart. As in tsc, it
/// must be a unit type (a literal, `boolean`, `null` or `undefined`) or a
/// union made only of them: `"a" | "b"` is a tag, `string | null` isn't.
fn is_tag_type(ty: &Type) -> bool {
    fn is_unit(ty: &Type) -> bool {
        let ty = ty.peel();
        matches!(
            ty,
            Type::StringLiteral(_)
                | Type::NumberLiteral(_)
                | Type::BooleanLiteral(_)
                | Type::Boolean
                | Type::Null
                | Type::Undefined
        ) || ty.is_enum_member()
    }
    match ty.peel() {
        Type::Union(members) => members.iter().all(is_unit),
        _ => is_unit(ty),
    }
}

/// Whether a field typed `ty` can hold `value`. A type this doesn't decide
/// holds it, so a member is ruled out only when it certainly can't.
fn tag_fits(ty: &Type, value: &narrowing::LiteralValue) -> bool {
    use narrowing::LiteralValue;
    match (ty.peel(), value) {
        (Type::Union(members), _) => members.iter().any(|m| tag_fits(m, value)),
        (Type::Null, LiteralValue::Null)
        | (Type::Undefined, LiteralValue::Undefined)
        | (Type::String, LiteralValue::String(_))
        | (Type::Number, LiteralValue::Number(_))
        | (Type::Boolean, LiteralValue::Boolean(_)) => true,
        (Type::StringLiteral(s), LiteralValue::String(v)) => s == v,
        (Type::NumberLiteral(n), LiteralValue::Number(v)) => n == v,
        (Type::BooleanLiteral(b), LiteralValue::Boolean(v)) => b == v,
        (member, _) if member.is_enum_member() => {
            LiteralValue::of_enum_member(member).as_ref() == Some(value)
        }
        (other, _) => !is_primitive(other),
    }
}

/// What `typeof` can give, as TypeScript lists it.
const TYPEOF_RESULTS: &str = "\"bigint\" | \"boolean\" | \"function\" | \"number\" | \
     \"object\" | \"string\" | \"symbol\" | \"undefined\"";

/// TypeScript's sentence for a static member a class doesn't have.
fn static_miss_message(member: &str, class_name: &str, suggestion: Option<&str>) -> String {
    let class = format!("typeof {class_name}");
    match did_you_mean::typescript_suggestion(member, suggestion) {
        Some(suggestion) => ts::property_does_not_exist_did_you_mean(member, class, suggestion),
        None => ts::property_does_not_exist(member, class),
    }
}

/// TypeScript's sentence for a member an enum doesn't have.
pub(super) fn enum_member_miss_message<'a>(
    member: &str,
    enum_name: &str,
    variants: impl Iterator<Item = &'a String>,
) -> String {
    static_miss_message(
        member,
        display_type_name(enum_name),
        did_you_mean::closest_match(member, variants.map(String::as_str)),
    )
}

/// Whether `ty` is a union of functions exactly one of which is generic. tsc
/// gives such a union the generic member's signature.
fn has_one_generic_function(ty: &Type) -> bool {
    let Type::Union(members) = ty.peel() else {
        return false;
    };
    let is_function = |member: &Type| matches!(member.peel(), Type::Function { .. });
    members.iter().all(is_function)
        && members.iter().filter(|m| m.is_generic_function()).count() == 1
}

/// Whether some value of `ty` is a bigint.
fn may_be_bigint(ty: &Type) -> bool {
    match ty.peel() {
        Type::Union(members) => members.iter().any(may_be_bigint),
        other => other.is_bigint(),
    }
}

/// Why `ty` can't be called, as TypeScript puts it under "This expression is
/// not callable."
fn not_callable_reason(ty: &Type) -> String {
    let Type::Union(members) = ty.peel() else {
        return ts::no_call_signatures(ty);
    };
    let callable = members
        .iter()
        .filter(|member| matches!(member.peel(), Type::Function { .. }))
        .count();
    if callable == members.len() {
        ts::union_signatures_incompatible(ty)
    } else if callable > 0 {
        ts::union_partly_callable(ty)
    } else {
        ts::no_call_signatures(ty)
    }
}

/// TypeScript's sentence for a chain step on a receiver with nothing left to
/// read once `null` and `undefined` are gone; `receiver` is what is left and
/// `index` the type of an index step's index. `None` when that isn't known.
fn chain_step_miss_message(
    part: &ChainPart,
    receiver: &str,
    index: Option<&str>,
) -> Option<String> {
    match part {
        ChainPart::Field { name, .. } => Some(ts::property_does_not_exist(&name.name, receiver)),
        ChainPart::Call { .. } => Some(ts::not_callable()),
        ChainPart::Index { .. } | ChainPart::NonNull { .. } => {
            index.map(|index| ts::implicit_any_index(index, receiver))
        }
    }
}

fn valid_fields_help(fields: &std::collections::BTreeMap<String, crate::ObjectField>) -> String {
    let rendered = fields
        .keys()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("valid fields: {rendered}")
}

fn excess_field_fix_help(
    field_name: &str,
    fields: &std::collections::BTreeMap<String, crate::ObjectField>,
) -> String {
    let candidates = fields.keys().map(String::as_str);
    if let Some(suggestion) = did_you_mean::closest_match(field_name, candidates) {
        format!("remove `{field_name}` or rename it to `{suggestion}`")
    } else {
        format!("remove `{field_name}` or rename it to a valid field")
    }
}

/// Array methods that mutate the receiver. Rejected on tuple-typed and `readonly`
/// receivers: tuples are fixed-length, so mutation would break their arity and
/// per-position types, and a `readonly` array only permits reading.
pub(super) fn is_mutating_array_method(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "shift"
            | "unshift"
            | "splice"
            | "reverse"
            | "sort"
            | "fill"
            | "copyWithin"
    )
}

/// `"Map"` or `"Set"` for a `ReadonlyMap` or `ReadonlySet` receiver, or a
/// union with one as a member.
fn readonly_collection(ty: &Type) -> Option<&'static str> {
    if let Type::Union(members) = ty.peel() {
        return members.iter().find_map(readonly_collection);
    }
    if !ty.is_readonly_array() {
        return None;
    }
    match ty.peel() {
        Type::ClassRef { mangled, .. } if *mangled == crate::mangle::prelude("Map") => Some("Map"),
        Type::ClassRef { mangled, .. } if *mangled == crate::mangle::prelude("Set") => Some("Set"),
        _ => None,
    }
}

/// The copying counterpart of a mutating array method, where the prelude has one.
fn non_mutating_alternative(name: &str) -> Option<&'static str> {
    match name {
        "push" | "unshift" => Some("concat"),
        "sort" => Some("toSorted"),
        "reverse" => Some("toReversed"),
        "splice" => Some("toSpliced"),
        _ => None,
    }
}

/// Whether `null` is one of the values `ty` can hold. `unknown` counts: it may
/// be null and nothing about it is known until it is narrowed, and a recursion
/// back-edge counts once resolved — see [`alias_ref_body`] for why the name
/// alone cannot answer.
pub(super) fn type_admits_null(ty: &Type, types: TypeResolver<'_>) -> bool {
    any_resolved_member(ty, types, &|member| {
        matches!(member, Type::Null | Type::Unknown)
    })
}

/// Whether a value may be null or undefined, including an erased void result
/// and a type parameter, which a caller may instantiate with either.
pub(super) fn type_admits_nullish(ty: &Type, types: TypeResolver<'_>) -> bool {
    type_admits_null(ty, types) || type_admits_undefined(ty, types)
}

/// [`type_admits_nullish`], with a `T[K]` member nullish where its base
/// constraint is (an optional property among `K`'s, or an unbounded `T`).
pub(super) fn may_be_nullish(ty: &Type, types: TypeResolver<'_>) -> bool {
    type_admits_nullish(ty, types)
        || any_resolved_member(ty, types, &|member| {
            matches!(member, Type::IndexedAccess { .. })
                && type_admits_nullish(&super::assignable::base_constraint(member, types), types)
        })
}

/// The `typeof` result a tag names, for each tag narrowing understands.
pub(super) fn typeof_tag_kind(tag: &str) -> Option<crate::TypeofTagKind> {
    Some(match tag {
        "number" => crate::TypeofTagKind::Number,
        "string" => crate::TypeofTagKind::String,
        "boolean" => crate::TypeofTagKind::Boolean,
        "object" => crate::TypeofTagKind::Object,
        "function" => crate::TypeofTagKind::Function,
        "undefined" => crate::TypeofTagKind::Undefined,
        "bigint" => crate::TypeofTagKind::BigInt,
        _ => return None,
    })
}

/// Whether `undefined` is one of the values `ty` can hold: `void` results,
/// `unknown`, and type parameters, which a caller may instantiate with it, count.
pub(super) fn type_admits_undefined(ty: &Type, types: TypeResolver<'_>) -> bool {
    any_resolved_member(ty, types, &admits_undefined_leaf)
}

fn admits_undefined_leaf(member: &Type) -> bool {
    matches!(
        member,
        Type::Undefined | Type::Void | Type::Unknown | Type::GenericParam { .. } | Type::TypeVar(_)
    )
}

/// Whether `JSON.stringify` of a `ty` may have no JSON text. The call is still
/// typed `string`; that missing text is a missing read.
fn stringify_arg_may_omit_json_text(ty: &Type, types: TypeResolver<'_>) -> bool {
    any_resolved_member(ty, types, &|member| {
        Type::stringifies_to_undefined(member)
            || is_constructor_binding(member, types)
            || super::assignable::interface_has_signature(member, types)
            || assignable::hybrid_parts(member).is_some()
            || super::assignable::interface_may_hold_function(member, types)
    })
}

/// Whether `ty` types a constructor binding used as a value (`Number`,
/// `Map`), which is a function at run time. The prelude names these
/// static-dispatch interfaces `…Constructor`, as TypeScript's lib does.
/// Codegen tells them apart by binding name instead (`static_value_tag` in
/// codegen/mod.rs): every prelude constructor interface is bound to a
/// capitalized name.
pub(super) fn is_constructor_binding(ty: &Type, types: TypeResolver<'_>) -> bool {
    let Type::InterfaceRef { mangled, name, .. } = ty.peel() else {
        return false;
    };
    types.lookup(mangled, name).is_some_and(|symbol| {
        symbol.name.ends_with("Constructor")
            && matches!(
                symbol.kind,
                crate::TypeKind::Interface {
                    dispatch: crate::Dispatch::Static,
                    ..
                }
            )
    })
}

/// Whether any member of `ty`, through unions and alias bodies, satisfies
/// `leaf`. Leaves see peeled types. Unlike the syntactic [`Type::any_member`],
/// this expands alias references through the resolver.
fn any_resolved_member(ty: &Type, types: TypeResolver<'_>, leaf: &dyn Fn(&Type) -> bool) -> bool {
    fn walk(
        ty: &Type,
        types: TypeResolver<'_>,
        leaf: &dyn Fn(&Type) -> bool,
        open: &mut BTreeSet<MangledName>,
    ) -> bool {
        match ty.peel() {
            Type::Union(members) => members.iter().any(|m| walk(m, types, leaf, open)),
            // Cycle guard: an alias already on this path adds nothing new, and
            // following it again would not terminate.
            Type::AliasRef {
                mangled,
                name,
                args,
                ..
            } => {
                if !open.insert(mangled.clone()) {
                    return false;
                }
                let body = alias_ref_body(mangled, name, args, types);
                let found = walk(&body, types, leaf, open);
                open.remove(mangled);
                found
            }
            member => leaf(member),
        }
    }
    walk(ty, types, leaf, &mut BTreeSet::new())
}

/// What to tell someone who wrote `?.` on a namespace when there is no fix to
/// spell: an index step has none, since index signatures are out of scope and
/// `Number[…]` would not compile either.
const NAMESPACE_DROP_HELP: &str = "drop the `?` — a namespace is never null";

/// The first chain step spelled without its `?` and as the source wrote it, for
/// the namespace rejection's fix line. Naming both sides makes the help a
/// literal find/replace, which stays exact on a chain that continues past the
/// first step. `None` when no rewrite is legal — see [`NAMESPACE_DROP_HELP`].
fn namespace_fix_forms(
    written: &str,
    first: &ChainPart,
) -> Result<Option<(String, String)>, CompilerFailure> {
    Ok(match first {
        ChainPart::Field { name, .. } => Some((
            format!("{written}.{}", name.name),
            format!("{written}?.{}", name.name),
        )),
        ChainPart::Call { .. } => Some((format!("{written}(…)"), format!("{written}?.(…)"))),
        ChainPart::Index { .. } => None,
        // The rejection runs only when the first step is optional, and `!`
        // never is.
        ChainPart::NonNull { .. } => {
            return Err(super::inference_failure(
                "non-null assertion is not an optional namespace step",
            ));
        }
    })
}

/// How a chain step is spelled in a diagnostic, so a message reads as the
/// operation the source actually wrote. `optional_form` is the same step
/// rewritten with `?.`, which is the fix for a nullable receiver.
struct ChainStepPhrasing {
    action: String,
    optional_form: String,
    span: Span,
}

fn chain_step_phrasing(part: &ChainPart) -> Result<ChainStepPhrasing, CompilerFailure> {
    let (action, optional_form, span) = match part {
        ChainPart::Field { name, span, .. } => (
            format!("read `{}` on", name.name),
            format!("?.{}", name.name),
            *span,
        ),
        ChainPart::Index { span, .. } => ("index into".to_string(), "?.[…]".to_string(), *span),
        ChainPart::Call { span, .. } => ("call".to_string(), "?.()".to_string(), *span),
        // Every rejection site runs after the `NonNull` step is handled, so a
        // `!` never needs phrasing.
        ChainPart::NonNull { .. } => {
            return Err(super::inference_failure(
                "non-null assertion reached receiver rejection",
            ));
        }
    };
    Ok(ChainStepPhrasing {
        action,
        optional_form,
        span,
    })
}

/// Whether `++`/`--` takes an operand of `ty`: a number or a bigint, or
/// `never`, which tsc accepts as it does in arithmetic.
fn takes_postfix(ty: &Type) -> bool {
    matches!(
        ty.primitive_behavior(),
        Type::Number | Type::NumberLiteral(_) | Type::BigInt | Type::Never | Type::Error
    )
}

fn postfix_result_ty(operand_ty: &Type) -> Type {
    if operand_ty.is_bigint() {
        Type::BigInt
    } else {
        Type::Number
    }
}

/// The type an array literal reads its hint as: peeled, and narrowed to the sole
/// array-like member of a union.
pub(super) fn array_literal_hint_shape(hint: &Type) -> &Type {
    let peeled = hint.peel();
    sole_array_like_member(peeled).unwrap_or(peeled)
}

/// The one `Array`/`Tuple` member of a union hint, when it has exactly one. An array
/// literal can be none of a union's other members, so that member pins its shape —
/// `[number, number] | null` is still a tuple hint, and `new Map<string, number>([["x",
/// 7]])` reaches its literal through the constructor's `entries: [K, V][] | Iterable<[K,
/// V]> | …`. Peels aliases, at the union and at each member.
fn sole_array_like_member(hint: &Type) -> Option<&Type> {
    let Type::Union(members) = hint.peel() else {
        return None;
    };
    let mut array_like = members
        .iter()
        .map(Type::peel)
        .filter(|m| matches!(m, Type::Array(_) | Type::Tuple(_)));
    match (array_like.next(), array_like.next()) {
        (Some(sole), None) => Some(sole),
        _ => None,
    }
}

/// The element type `...src` contributes to an array literal, or `None` when `src` is
/// not spreadable. A tuple spreads as the union of its positions, and a union of
/// arrays and tuples as any member's element: both are arrays at runtime.
pub(super) fn spread_element_type(peeled_source: &Type) -> Option<Type> {
    match peeled_source {
        ty if ty.is_regexp_match_array() => Some(Type::regexp_element()),
        Type::Array(elem) => Some((**elem).clone()),
        Type::Tuple(elements) => Some(elements.element_union()),
        Type::Union(_) => peeled_source.array_like_union_element(),
        _ => None,
    }
}

/// Whether `ty` carries `Type::Error` anywhere in its structure.
pub(super) fn type_contains_error(ty: &Type) -> bool {
    let mut stack = vec![ty];
    while let Some(current) = stack.pop() {
        if matches!(current, Type::Error) {
            return true;
        }
        crate::type_size::for_each_child(current, |child| stack.push(child));
    }
    false
}

/// Does `ty` carry an unresolved `TypeVar` anywhere in its structure? Used to spot
/// a generic receiver (e.g. `new Map()` with no resolvable element types) whose
/// parameters must be pinned by the enclosing call — from its arguments or its
/// expected type — rather than at the receiver in isolation.
pub(crate) fn type_contains_type_var(ty: &Type) -> bool {
    mentions_type_var(ty, &|_| true)
}

/// Whether a value expected as `hint` is in a type parameter's position, which
/// doesn't ask for a literal type: a fresh literal there widens before it
/// binds anything, as in tsc. `h({ k: c })` with `h<K>(o: { k: K }): K` and
/// `const c = "a"` binds `string`, and `new Map([[c, 1]])` is a
/// `Map<string, number>`.
pub(super) fn is_type_parameter_position(hint: &Type) -> bool {
    matches!(hint.peel(), Type::TypeVar(_) | Type::GenericParam { .. })
}

/// Whether `ty` holds `keyof T`, `T[K]` or a utility over a type parameter.
fn contains_type_operator(ty: &Type) -> bool {
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        if ty.is_type_operator() {
            return true;
        }
        crate::type_size::for_each_child(ty, |child| pending.push(child));
    }
    false
}

/// Whether every value of `ty` is a string, array, byte array or primitive,
/// which `o[k]` indexes as its own type rather than by name.
fn is_builtin_value(ty: &Type) -> bool {
    match ty.peel() {
        Type::Union(members) => members.iter().all(is_builtin_value),
        other => super::utility_types::apparent_interface(other).is_some(),
    }
}

/// The type parameter (or form over one) a generic `o[k]` indexes: `T` for
/// a narrowed `T & {}`, whose keys are `T`'s.
pub(super) fn generic_receiver(receiver: &Type) -> &Type {
    let Type::Refined { original, .. } = receiver.without_aliases() else {
        return receiver.without_aliases();
    };
    // `o?.[k]` on `T | undefined` refines it to `(T | undefined) & {}`,
    // which holds only `T`'s values.
    if let Type::Union(members) = original.without_aliases() {
        let mut erased = members
            .iter()
            .filter(|member| member.lowers_to_erased_slot());
        if let (Some(only), None) = (erased.next(), erased.next())
            && members.iter().all(|member| {
                member == only || matches!(member.peel(), Type::Null | Type::Undefined)
            })
        {
            return only.without_aliases();
        }
    }
    original.without_aliases()
}

/// Does `ty` mention a `TypeVar` whose name `wanted` accepts?
pub(crate) fn mentions_type_var(ty: &Type, wanted: &impl Fn(&str) -> bool) -> bool {
    mentions_type_var_where(ty, wanted)
}

fn mentions_type_var_where(ty: &Type, wanted: &dyn Fn(&str) -> bool) -> bool {
    let recurse = |ty: &Type| mentions_type_var_where(ty, wanted);
    match ty {
        Type::TypeVar(name) => wanted(name),
        Type::Array(elem) | Type::Readonly(elem) | Type::KeyOf(elem) => recurse(elem),
        Type::IndexedAccess { object, index } => recurse(object) || recurse(index),
        Type::Tuple(elems) => elems.all_types().any(recurse),
        // A generic function type's own type parameters are bound inside it.
        Type::Function {
            generics,
            params,
            ret,
            ..
        } => {
            let free = |name: &str| !generics.names.iter().any(|own| own == name) && wanted(name);
            params
                .iter()
                .any(|param| mentions_type_var_where(param, &free))
                || mentions_type_var_where(ret, &free)
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            crate::stored_index_signatures(index, more_indexes).any(|i| recurse(&i.value))
                || fields.values().any(|f| recurse(&f.ty))
        }
        Type::InterfaceRef { args, .. }
        | Type::ClassRef { args, .. }
        | Type::AliasRef { args, .. } => args.iter().any(recurse),
        Type::Alias {
            args, ty: inner, ..
        } => args.iter().any(recurse) || recurse(inner),
        Type::Union(members) => members.iter().any(recurse),
        Type::Mapped { .. } | Type::Conditional { .. } | Type::Intersection(_) => {
            let mut found = false;
            crate::type_size::for_each_child(ty, |child| found = found || recurse(child));
            found
        }
        _ => false,
    }
}

/// Replace a class type's fully-undetermined arguments with bare type
/// variables, which `assignable` treats as wildcards. Used only to ask whether
/// *some* instantiation could relate.
fn wildcard_undetermined_args(ty: &Type) -> Type {
    match ty.peel() {
        Type::ClassRef {
            mangled,
            package,
            name,
            args,
        } if !args.is_empty() && args.iter().all(|a| matches!(a, Type::Unknown)) => {
            Type::ClassRef {
                mangled: mangled.clone(),
                package: package.clone(),
                name: name.clone(),
                args: args
                    .iter()
                    .enumerate()
                    .map(|(i, _)| Type::TypeVar(format!("?{i}")))
                    .collect(),
            }
        }
        other => other.clone(),
    }
}

/// Whether `kind` is `JSON.parse(…)`.
fn parses_json(kind: &TypedExprKind) -> bool {
    matches!(
        kind,
        TypedExprKind::IntrinsicCall {
            kind: Intrinsic::JsonParse,
            ..
        }
    )
}

/// Whether a parsed JSON value can pass `as target`, so the cast is worth
/// suggesting. JSON holds no function, `bigint`, byte array or `undefined`.
fn json_can_fill(target: &Type, depth: u32) -> bool {
    // A type this deep is too large to judge; offer the cast.
    if depth > 32 {
        return true;
    }
    let fits = |ty: &Type| json_can_fill(ty, depth + 1);
    match target.peel() {
        Type::Void
        | Type::Undefined
        | Type::Never
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::Uint8Array
        | Type::Function { .. } => false,
        Type::Union(members) => members.iter().any(fits),
        Type::Array(element) => fits(element),
        Type::Tuple(tuple) => tuple.elements.iter().take(tuple.required_len()).all(fits),
        Type::Object { fields, .. } => fields
            .values()
            .all(|field| field.optional || fits(&field.ty)),
        _ => true,
    }
}

/// A type's union members, or the type itself — the set a runtime class test
/// has to consider one at a time.
fn class_members(ty: &Type) -> Vec<Type> {
    match ty.peel() {
        Type::Union(members) => members.clone(),
        other => vec![other.clone()],
    }
}

impl Inferer<'_> {
    // --------------------------------------------------------------------
    // Expression inference
    // --------------------------------------------------------------------

    /// [`Self::infer_expr`], keeping the literal type `expr_id` produces or
    /// passes through when `keep_literals` is set.
    pub(super) fn infer_expr_keeping_literals(
        &mut self,
        expr_id: ExprId,
        expected: Option<&Type>,
        keep_literals: bool,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        self.keeps_literal_types = keep_literals;
        self.infer_expr(expr_id, expected)
    }

    pub(super) fn infer_expr(
        &mut self,
        expr_id: ExprId,
        expected: Option<&Type>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        // The syntactic pass cannot resolve a user binding named JSON. Keep
        // that call's original contextual typing, including generic inference.
        let expr_id = if let Some(original) = self.ast.implicit_json_casts.get(&expr_id)
            && self.shadows_namespace("JSON")
        {
            *original
        } else {
            expr_id
        };
        let inferred = match self.deferred_constraint_literals(expr_id)? {
            None => self.infer_expr_inner(expr_id, expected)?,
            Some(context) => {
                self.constraint_literal_scopes.push(context);
                let result = self.infer_expr_inner(expr_id, expected);
                self.constraint_literal_scopes.pop();
                result?
            }
        };
        let expression = self.ast.try_expr(expr_id).map_err(super::arena_failure)?;
        if matches!(expression.kind, ExprKind::New { .. }) {
            self.invalidate_globals_after_call(expression.span);
        }
        self.instantiate_generic_value(inferred, expected)
    }

    fn infer_expr_inner(
        &mut self,
        expr_id: ExprId,
        expected: Option<&Type>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        // A limit recorded before this expression belongs to an enclosing
        // check, whose own checkpoint reports it.
        let limit_was_pending = self.type_limits.limit_reached();
        // Only this expression keeps its literal type; whatever it infers
        // inside starts out widening again, unless it passes the request on.
        let keeps_literal = std::mem::take(&mut self.keeps_literal_types);
        let keeps_returned_literals =
            std::mem::take(&mut self.next_function_keeps_returned_literals);
        // A hint is read structurally — an object literal takes its per-field
        // hints from the expected type's fields — and `peel` stops at a
        // recursion back-edge, which carries no body to read. Rehydrating first
        // is what lets the hint reach the second level of a recursive shape.
        let rehydrated_hint = expected.and_then(|want| {
            (super::type_aliases::type_has_alias_ref(want)
                || super::utility_types::has_evaluable_application(want))
            .then(|| {
                self.type_limits
                    .type_or_error(self.rehydrate_and_evaluate(want))
            })
        });
        let expected = rehydrated_hint.as_ref().or(expected);
        let mut held_argument = match self.held_arguments.get(&expr_id) {
            Some(&held) => Some(
                self.typed_ast
                    .try_expr(held)
                    .map_err(crate::typechecker::arena_failure)?
                    .clone(),
            ),
            None => None,
        };
        if held_argument.is_none()
            && let ExprKind::FunctionExpression {
                name,
                function,
                this_type,
            } = self
                .ast
                .try_expr(expr_id)
                .map_err(super::arena_failure)?
                .kind
                .clone()
        {
            return self.infer_function_expression(
                name,
                function,
                this_type,
                expected,
                keeps_returned_literals,
            );
        }
        let expr = self
            .ast
            .try_expr(expr_id)
            .map_err(super::arena_failure)?
            .clone();
        let span = expr.span;
        // An arrow or object literal whose own errors explain its mismatch
        // with `expected` isn't reported again as a whole.
        let mut reported_in_parts = false;
        // A read nested inside notes itself to its own `infer_expr`; what is
        // pending now belongs to no node.
        self.pending_read = None;
        // Propagate once after dispatch: per-arm `?` creates large temporary
        // results that inflate every recursive frame in debug builds.
        let (kind, ty) = (match expr.kind {
            // An argument already evaluated into a temporary reads it again,
            // and is checked against this signature's parameter below.
            _ if let Some(held) = held_argument.take() => Ok((held.kind, held.ty)),
            // narrow primitive literals to their literal type
            // when the expected hint (directly or as a member of an
            // expected union) calls for it. Without the hint, widen
            // to the base primitive — `let x = "hi"` stays
            // `x: string`, not `x: "hi"`.
            ExprKind::Number(v) => {
                let canonical = if v == 0.0 { 0.0 } else { v };
                let literal = Type::NumberLiteral(crate::types::LiteralF64(canonical));
                // A numeric enum member type takes a number literal of its value.
                let ty = self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(
                        t,
                        Type::NumberLiteral(_)
                            | Type::NumberEnum {
                                member: Some(_),
                                ..
                            }
                    )
                });
                Ok((TypedExprKind::Number(v), ty))
            }
            ExprKind::BigInt(digits) => {
                let literal = crate::types::bigint_literal_type(&digits);
                let ty = self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(t, Type::BigIntLiteral(_))
                });
                Ok((TypedExprKind::BigInt(digits), ty))
            }
            ExprKind::String(s) => {
                let literal = Type::StringLiteral(s.clone());
                let ty = self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(t, Type::StringLiteral(_))
                });
                Ok((TypedExprKind::String(s), ty))
            }
            ExprKind::Boolean(b) => {
                let literal = Type::BooleanLiteral(b);
                let ty = self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(t, Type::BooleanLiteral(_))
                });
                Ok((TypedExprKind::Boolean(b), ty))
            }
            ExprKind::Null => Ok((TypedExprKind::Null, Type::Null)),
            ExprKind::Void { operand } => self.infer_void(operand, span),
            ExprKind::Identifier(_) if self.ast.synthetic_undefined.contains(&expr_id) => {
                Ok((TypedExprKind::Undefined, Type::Undefined))
            }
            ExprKind::Identifier(ident) => self.infer_identifier(ident, span),
            ExprKind::Binary { op, lhs, rhs } => self.infer_binary(op, lhs, rhs, expected, span),
            ExprKind::Unary { op, operand } => {
                self.infer_unary_keeping_literals(op, operand, expected, keeps_literal, span)
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.infer_call_running_invoked_body(callee, type_args, args, expected, span),
            ExprKind::Paren(inner) => {
                self.next_function_keeps_returned_literals = keeps_returned_literals;
                return self.infer_expr_keeping_literals(inner, expected, keeps_literal);
            }
            ExprKind::ObjectLiteral { members }
                if expected.is_none() && self.ast.object_pattern_sources.contains_key(&expr_id) =>
            {
                self.infer_pattern_object_literal(expr_id, members, span)
            }
            ExprKind::ObjectLiteral { members } => {
                let errors_before = self.error_count();
                let inferred = self.infer_object_literal_expr(expr_id, members, expected, span);
                reported_in_parts = expected.is_some() && self.error_count() > errors_before;
                inferred
            }
            ExprKind::ArrayLiteral { elements }
                if expected.is_none() && self.ast.tuple_pattern_sources.contains(&expr_id) =>
            {
                self.infer_pattern_tuple_literal(expr_id, elements, span)
            }
            ExprKind::ArrayLiteral { elements } => {
                self.infer_array_literal(expr_id, elements, expected, span)
            }
            ExprKind::FieldAccess { receiver, name } => {
                self.note_uninitialized_member_read(receiver, &name, span)?;
                self.infer_field_access(receiver, name, span)
            }
            ExprKind::IndexAccess { receiver, index } => {
                self.infer_index_access(receiver, index, span, expr_id)
            }
            ExprKind::FunctionExpression { .. } => {
                return Err(super::inference_failure(
                    "handled before ordinary expressions",
                ));
            }
            ExprKind::Arrow {
                generics,
                params,
                return_type,
                type_predicate,
                body,
            } if !generics.is_empty() => self.infer_generic_arrow(
                &generics,
                params,
                return_type,
                type_predicate,
                body,
                keeps_returned_literals,
                span,
            ),
            ExprKind::Arrow {
                generics: _,
                params,
                return_type,
                type_predicate,
                body,
            } => {
                let (kind, ty, reported) = self.infer_arrow(
                    params,
                    return_type,
                    type_predicate,
                    body,
                    expected,
                    keeps_returned_literals,
                    span,
                )?;
                reported_in_parts = reported;
                Ok((kind, ty))
            }
            ExprKind::Delete { operand } => self.reject_delete(operand, span),
            ExprKind::Typeof { operand } => self.infer_typeof_value(operand, span),
            ExprKind::New {
                callee,
                type_args,
                args,
            } => self.infer_new(callee, type_args, args, expected, span),
            ExprKind::TemplateLiteral {
                parts,
                exprs,
                substitution_spans,
            } => self.lower_template_literal(parts, exprs, substitution_spans, expected, span),
            ExprKind::Ternary { cond, then_, else_ } => {
                self.infer_ternary(cond, then_, else_, expected, span)
            }
            ExprKind::OptionalChain { base, parts } => {
                self.infer_optional_chain(base, parts, expected, span)
            }
            ExprKind::PostfixUnary { op, operand } => self.infer_postfix_unary(op, operand, span),
            ExprKind::Assign {
                target,
                op,
                op_span,
                value,
            } => self.infer_assign_expr(target, op.map(|op| (op, op_span)), value, span),
            ExprKind::As { expr: inner, ty } => self.infer_as(inner, ty, span),
            ExprKind::InstanceOf { value, ty } => self.infer_instanceof(value, ty, span),
            ExprKind::Regex { source, flags } => Ok(self.infer_regex(source, flags, span)),
            ExprKind::ThisOutsideReceiver {
                in_function_declaration,
            } => {
                let fact =
                    "`this` is only valid inside a class method or constructor body".to_string();
                let repair =
                    "reference `this` from within a class method or `constructor`".to_string();
                let sentence = in_function_declaration.then(ts::this_has_no_type);
                self.error_with_fact(span, sentence, fact, vec![repair]);
                Ok((TypedExprKind::Null, Type::Error))
            }
            ExprKind::This => Ok(if let Some(ty) = &self.function_this {
                (TypedExprKind::This, ty.clone())
            } else if let Some(ty) = self.current_class.clone() {
                self.note_read_before_super(span, false);
                (TypedExprKind::This, ty)
            } else if let Some((class, member)) = self.current_static.clone() {
                self.error_with_help(
                    span,
                    "`this` is not available in a static member".to_string(),
                    vec![format!(
                        "`{class}.{member}` runs without an instance; take the instance as \
                         a parameter, or make it an instance method. To use another static, \
                         qualify it: `{class}.<member>`"
                    )],
                );
                (TypedExprKind::Null, Type::Error)
            } else {
                self.error_with_help(
                    span,
                    ts::this_has_no_type(),
                    vec![
                        "`this` is only valid inside a class method or constructor body"
                            .to_string(),
                    ],
                );
                (TypedExprKind::Null, Type::Error)
            }),
            ExprKind::Super { names_member } => {
                // TypeScript also reads a member without calling it.
                let message = if names_member {
                    "`super` is only valid as `super(...)` or `super.method(...)`".to_string()
                } else {
                    ts::super_needs_arguments_or_member()
                };
                self.error_with_help(
                    span,
                    message,
                    vec![
                        "call the parent constructor with `super(...)`, or a parent method with `super.method(...)`"
                            .to_string(),
                    ],
                );
                Ok((TypedExprKind::Null, Type::Error))
            }
        })?;
        let static_receiver = self.pending_static_receiver.take();
        let pending_read = self.pending_read.take();
        // an expression's type must be free of bare recursion
        // back-edges — codegen lowers `AliasRef` to the universal
        // `$Object`, but the equivalent inline alias-to-object peels to
        // the narrower `$ObjectShape`, and the two can't share a slot.
        // Rehydrate any `AliasRef` (read out of a recursive alias's body
        // via field / index / call) back to the inline `Alias` form.
        let ty = self
            .rehydrate_and_evaluate(&ty)
            .map_err(super::type_limit_at(span))?;
        // The expression's own type may compose several values of the
        // largest size.
        crate::type_size::check(&ty).map_err(super::type_limit_at(span))?;
        // `assignable` treats `TypeVar` (signature form) as a
        // wildcard, so hints flowing through generic call sites
        // (`(T) => U` shaped) don't fire false errors here. Real
        // binding / conflict-detection happens at the call site via
        // `TypeParamSubstitution::unify`. `GenericParam` (body form)
        // is strict, so `let n: number = x` (where x is GP) does
        // reject as expected.
        if let Some(want) = expected
            && !reported_in_parts
            && !self.arguments_with_replaceable_hints.contains(&expr_id)
            && !assignable(&ty, want, self.resolver())
            && !self.widens_candidate(expr_id, want, &ty)
            // A generic function value instantiated to `want` at this
            // conversion (`infer_expr` wraps it in `InstantiateFunction`).
            && self.instantiation(&ty, want, span)?.is_none()
        {
            let has_structural_diff = self
                .render_optional_help(super::type_diff::format_type_diff(want, &ty))
                .is_some();
            let mut help = self.render_help_list(self.type_mismatch_help(want, &ty));
            // No structural diff to show (e.g. `number` vs an interface): lift
            // the expected interface's shape so the fix is visible in-place. Keyed
            // on the structural half alone — a lossy-rendering note is not a
            // description of the shape, so it must not stand in for one.
            if !has_structural_diff && matches!(want.peel(), Type::InterfaceRef { .. }) {
                help.push(self.format_definition(want));
            }
            // A value that reads at its declared type where a guard should have
            // narrowed it lands here (a `return`/assignment mismatch rather
            // than a field access), so explain the refused narrowing too.
            if let Some((narrow_help, _)) = self.narrowing_refusal_hint(&kind, &ty, want)? {
                help.extend(narrow_help);
            }
            // `JSON.parse(text)` and other untyped reads land here: name the
            // checked cast, which is the usual fix, when `as` accepts the target.
            if matches!(ty.peel(), Type::Unknown) && self.is_legal_cast_target(&ty, want) {
                if parses_json(&kind) {
                    help.extend(self.parsed_json_cast_help(span, want)?);
                } else {
                    help.push(self.checked_cast_help(expr_id, span, want)?);
                }
            }
            let shown = self.reported_result_type(&kind, &ty, want)?;
            self.report_mismatch(self.mismatch_site(expr_id), span, want, &shown, help);
        }
        self.note_tested_read_after_inference(expr_id, &ty)?;
        self.check_and_left_operand(expr_id)?;
        let id = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span,
                ty: ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        if let Some(receiver) = static_receiver {
            self.typed_ast
                .inherited_static_receivers
                .insert(id, receiver);
        }
        self.record_pending_read(pending_read, id)?;
        self.record_narrowed_read_freshness(id)?;
        self.record_constraint_literal_freshness(id, &ty, span);
        self.record_runtime_type_test(&ty)
            .map_err(|failure| failure.with_span(span))?;
        // Report an oversized type met while inferring or checking this
        // expression at the innermost expression that met it.
        if !limit_was_pending {
            self.type_size_checkpoint(Some(span))?;
        }
        let id = self.as_object_for(id, &ty, expected, span)?;
        Ok((id, ty))
    }

    /// `id`, a value of type `ty`, as the object an `expected` object type
    /// reads. `{}` (or `{}` that may be nullish, or `T & {}`) holds any value, and
    /// TypeScript lets it into an object type whose fields are all optional
    /// or that has an index signature, whose slot holds only an object. A
    /// plain object or class instance passes as it is; another value becomes
    /// a copy of the fields JavaScript would read from it (a string's or
    /// array's indices), so later writes to either are not shared.
    fn as_object_for(
        &mut self,
        id: ExprId,
        ty: &Type,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<ExprId, CompilerFailure> {
        let Some(want) = expected else {
            return Ok(id);
        };
        if !is_possibly_nullish_empty_object(ty)
            || !reads_object_fields(want)
            || !assignable(&super::narrowing::strip_nullish(ty), want, self.resolver())
        {
            return Ok(id);
        }
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    kind: Intrinsic::ToObject,
                    args: vec![id],
                },
                span,
                ty: ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)
    }

    /// Whether `expr_id`, a literal argument slot's value, widens the earlier
    /// candidate `want` it was hinted with rather than mismatching it: the
    /// candidate fits the value's type `ty`, or one of them is `null`, which
    /// only makes the binding nullable, as tsc sets a `null` candidate aside.
    fn widens_candidate(&self, expr_id: ExprId, want: &Type, ty: &Type) -> bool {
        self.values_widening_candidates.contains(&expr_id)
            && (matches!(want.peel(), Type::Null)
                || matches!(ty.peel(), Type::Null)
                || assignable(want, ty, self.resolver()))
    }

    /// A primitive literal's type: the literal itself where it is kept or the
    /// expected type names a literal of its kind, else its base primitive.
    fn literal_or_base(
        &self,
        span: Span,
        keeps_literal: bool,
        expected: Option<&Type>,
        literal: Type,
        is_literal: fn(&Type) -> bool,
    ) -> Type {
        let keeps_literal = keeps_literal || self.constraint_literal_kinds(span).keeps(&literal);
        if self.keeps_literal_type(keeps_literal, expected, &literal)
            || expects_literal(expected, is_literal)
        {
            return literal;
        }
        literal.widen_literal()
    }

    /// Whether a literal asked to keep its literal type does. One that its
    /// expected type rejects reports at its base type, as TypeScript does:
    /// `o.x = "a"` with `x: number` is "got `string`".
    fn keeps_literal_type(
        &self,
        keeps_literal: bool,
        expected: Option<&Type>,
        literal: &Type,
    ) -> bool {
        keeps_literal && expected.is_none_or(|want| assignable(literal, want, self.resolver()))
    }

    /// Whether `name` reads the global `undefined`, which no binding shadows.
    pub(super) fn names_global_undefined(&self, name: &str) -> bool {
        name == "undefined"
            && self.scopes.get("undefined").is_none()
            && !self.top_symbols.contains_key("undefined")
    }

    pub(super) fn resolve_ident(
        &mut self,
        ident: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // Another clause's declaration hides every binding and namespace of the
        // name from outside the `switch`.
        if self
            .declaration_in_another_case_clause(&ident.name)
            .is_some()
        {
            self.report_unresolved_identifier(&ident.name, span);
            return Ok(unresolved_ref(ident));
        }
        if self.names_global_undefined(&ident.name) {
            return Ok((TypedExprKind::Undefined, Type::Undefined));
        }
        if self.report_unassigned_local_read(&ident, span) {
            return Ok(unresolved_ref(ident));
        }
        if let Some(entry) = self.scopes.get(&ident.name) {
            // Plan 75.8: consult the active narrow-scope stack. If
            // this binding has been narrowed in an enclosing branch,
            // return a `LocalRef` pointing at the shadow's synthetic
            // binding (`#narrow_<N>`) with the narrowed type. The
            // shadow lives in codegen's local-name map; this rewrite
            // is how in-region references find it.
            let path = super::narrowing::ReferencePath::root(super::narrowing::BindingId::Local {
                name: ident.name.clone(),
                decl_scope: entry.decl_scope,
            });
            let narrowed = self.narrowed_read(path);
            let read_ty = match narrowed {
                Some(read) if entry.missing_read.is_none() => return Ok(read),
                // A narrowing never proves a maybe-missing local present: the
                // read keeps the narrowed type but still checks the value. A
                // narrowing that rules out every value leaves the local's type.
                Some((_, ty)) if !super::narrowing::is_ruled_out(&ty) => ty,
                _ => entry.read_type().clone(),
            };
            if entry.missing_read.is_some() {
                self.pending_read = Some(PendingRead::MaybeMissingLocal);
            }
            return Ok((
                TypedExprKind::LocalRef {
                    ident: ident.clone(),
                    boxed: false,
                },
                read_ty,
            ));
        }
        // `JSON` is a compiler-intrinsic namespace
        // recognised only as the head of a member call
        // (`JSON.stringify(x)` / `JSON.parse(s)`). Bare `JSON` and
        // partial `JSON.stringify` / `JSON.parse` references fall here
        // because the member-access expression infers its receiver via
        // `infer_expr` first. A top-level `JSON` of the user's own is an
        // ordinary value and resolves below.
        if ident.name == "JSON"
            && !self.top_symbols.contains_key("JSON")
            && !self.is_later_global("JSON")
        {
            self.error_with_help(
                span,
                "`JSON` is a compiler intrinsic, not a value".to_string(),
                vec![
                    "call it directly: `JSON.stringify(x)` or \
                     `JSON.parse(s)` — `JSON` itself cannot be \
                     referenced or assigned"
                        .to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        let visible = !self.hides_later_global(&ident.name, span)?;
        let global = self.top_symbols.get(&ident.name).filter(|_| visible);
        if let Some(entry) = global {
            let mangled = entry.mangled_name.clone();
            // Plan 75.8: globals narrow too (TS-compatible — TS
            // narrows non-exported module-level lets and all consts).
            // When narrowing is active, rewrite to `LocalRef` against
            // the synthetic shadow binding — same mechanism as for
            // locals.
            let global_path = super::narrowing::ReferencePath::root(
                super::narrowing::BindingId::Global(mangled.clone()),
            );
            if let Some(read) = self.narrowed_read(global_path) {
                return Ok(read);
            }
            if let ValueKind::Function { overloads, .. } = &entry.kind
                && !overloads.is_empty()
            {
                self.error(
                    span,
                    format!(
                        "cannot bind overloaded function `{}` to a value; \
                         call it directly instead",
                        ident.name,
                    ),
                );
                return Ok((
                    TypedExprKind::FunctionRef {
                        mangled,
                        name: ident.clone(),
                    },
                    Type::Error,
                ));
            }
            // A generic function read as a value has a generic function
            // type. A checked host call is the exception: its type gate runs
            // at the call, which a value would skip.
            if let ValueKind::Function { generics, .. } = &entry.kind
                && !generics.is_empty()
                && crate::stdlib::checked_call::checked_call(&mangled).is_some()
            {
                self.error(
                    span,
                    format!(
                        "cannot bind generic function `{}` to a value; \
                         call it directly instead",
                        ident.name,
                    ),
                );
                return Ok((
                    TypedExprKind::FunctionRef {
                        mangled,
                        name: ident.clone(),
                    },
                    Type::Error,
                ));
            }
            if let ValueKind::Function { params, ret, .. } = &entry.kind
                && self.is_virtual_package(&entry.package_name)
            {
                let (package, symbol) = (entry.package_name.clone(), entry.symbol_name.clone());
                let (params, ret) = (params.clone(), ret.clone());
                let adapter =
                    self.virtual_function_value(&package, &symbol, &mangled, &params, &ret, span)?;
                return Ok((
                    TypedExprKind::FunctionRef {
                        mangled: adapter,
                        name: ident,
                    },
                    function_value_type(&params, &ret, None),
                ));
            }
            let (kind, ty) = match &entry.kind {
                ValueKind::Function {
                    generics,
                    params,
                    ret,
                    type_predicate,
                    ..
                } => {
                    let ty = function_value_type(params, ret, type_predicate.as_ref());
                    let generics = generics.clone();
                    let ty = self.with_function_generics(ty, &generics);
                    (
                        TypedExprKind::FunctionRef {
                            mangled,
                            name: ident,
                        },
                        ty,
                    )
                }
                ValueKind::Let { ty, .. } | ValueKind::Const { ty, .. } => (
                    TypedExprKind::GlobalRef {
                        mangled,
                        name: ident,
                    },
                    ty.clone(),
                ),
            };
            return Ok((kind, ty));
        }
        // namespace symbol (`Math`, `Temporal`, …) — sourced
        // from any loaded `PackageDeclaration` — used as a bare value, e.g.
        // `let x = Math;`. Same shape as the namespace-not-
        // a-value error, with a help block pointing at member-access.
        // A later declaration of the name shadows the namespace, but isn't
        // declared yet: report the name as unresolved.
        if self.namespace_symbols.contains_key(&ident.name) && !self.is_later_global(&ident.name) {
            return Ok(self.reject_bare_namespace_symbol(ident, span));
        }

        // namespace import used as a bare value. The
        // binding resolves but a namespace isn't a first-class
        // runtime object — point at the named-import alternative
        // so an LLM can apply the fix in one edit.
        if self.namespace_bindings.contains_key(&ident.name) {
            self.error_with_help(
                span,
                format!("namespace `{}` cannot be used as a value", ident.name,),
                vec![
                    "access a member via `<name>.<export>(…)`, or use a \
                     named import: `import { <export> } from \"<pkg>\";`"
                        .to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        // Enum types used as a bare value (without `.Variant`) get
        // a tailored diagnostic: the name resolves in type-space
        // but is not a first-class value. The common LLM misuse is
        // forgetting to qualify; point at the right syntax.
        if let Some(sym) = self.lookup_named_type(&ident.name) {
            let shown = display_type_name(&ident.name);
            let variant_names: Option<Vec<String>> = match &sym.kind {
                crate::TypeKind::NumberEnum { variants, .. } => Some(
                    variants
                        .iter()
                        .map(|(v, _)| format!("`{shown}.{v}`"))
                        .collect(),
                ),
                crate::TypeKind::StringEnum { variants, .. } => Some(
                    variants
                        .iter()
                        .map(|(v, _)| format!("`{shown}.{v}`"))
                        .collect(),
                ),
                _ => None,
            };
            if let Some(variant_list) = variant_names {
                let help = if variant_list.is_empty() {
                    Vec::new()
                } else {
                    vec![format!("variants: {}", variant_list.join(", "))]
                };
                self.error_with_help(
                    span,
                    format!("`{shown}` is an enum type, not a value; use `{shown}.<variant>`"),
                    help,
                );
                return Ok(unresolved_ref(ident));
            }
            // Class names are not first-class values either — only `new C(…)`
            // and static member access give them expression meaning.
            if matches!(sym.kind, crate::TypeKind::Class { .. }) {
                let mangled = sym.mangled_name.clone();
                let statics = self.class_static_names(&mangled);
                let mut help = vec![format!(
                    "construct an instance with `new {}(…)`",
                    ident.name,
                )];
                if !statics.is_empty() {
                    help.push(format!(
                        "or access a static member: {}",
                        statics
                            .iter()
                            .map(|s| format!("`{}.{s}`", ident.name))
                            .collect::<Vec<_>>()
                            .join(", "),
                    ));
                }
                self.error_with_help(
                    span,
                    format!("`{}` is a class, not a value", ident.name),
                    help,
                );
                return Ok(unresolved_ref(ident));
            }
        }
        // `WeakMap` / `WeakSet` are intentionally out of scope.
        // Point at `Map` / `Set` — these are the constructor names a
        // user would reach for when calling `new WeakMap()`.
        if ident.name == "WeakMap" {
            self.error_with_help(
                span,
                ts::cannot_find_name("WeakMap"),
                vec![
                    "`WeakMap` is not supported".to_string(),
                    "use `Map<K, V>` instead — Submilli has no weak references, so `WeakMap` \
                     would behave identically to `Map`"
                        .to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        if ident.name == "WeakSet" {
            self.error_with_help(
                span,
                ts::cannot_find_name("WeakSet"),
                vec![
                    "`WeakSet` is not supported".to_string(),
                    "use `Set<T>` instead — Submilli has no weak references, so `WeakSet` \
                     would behave identically to `Set`"
                        .to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        // legacy `Date` is intentionally out of scope. One branch
        // covers `new Date(...)`, `Date.now()`, `Date.parse(...)`,
        // `Date.UTC(...)` — they all hit identifier resolution on `Date`
        // first, before any constructor / member-access dispatch.
        if ident.name == "Date" {
            self.error_with_help(
                span,
                "`Date` is not supported".to_string(),
                vec![
                    "use `Temporal.Now.instant()` for wall-clock time, or `Temporal.ZonedDateTime` / `Temporal.Instant` for time values. `Date` is intentionally out of scope — see Temporal for a correct, immutable, timezone-aware time API.".to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        // `new Promise(…)`, `Promise.all(…)`, `Promise.resolve(…)`: calls are
        // synchronous, so there is nothing to wait for.
        if ident.name == "Promise" {
            self.error_with_help(
                span,
                ts::cannot_find_name("Promise"),
                vec![
                    "`Promise` is not supported".to_string(),
                    "calls return their value directly: call them one after another and use \
                     the results"
                        .to_string(),
                ],
            );
            return Ok(unresolved_ref(ident));
        }
        self.report_unresolved_identifier(&ident.name, span);
        Ok(unresolved_ref(ident))
    }

    fn infer_binary(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // One method per operator family: a nested `&&` or `+` chain then
        // recurses through that family's frame alone. Debug builds give every
        // local its own stack slot, so one large match would carry all arms'
        // locals into each level.
        match op {
            // `??` is lifted out of the generic Binary arm into
            // its own typed-AST node so codegen and the type-result rule
            // (`union(strip_nullish(lhs), rhs)`) can be specialised cleanly.
            BinOp::NullishCoalesce => self.infer_nullish_coalesce(lhs, rhs, expected, span),
            BinOp::Add => self.infer_addition(lhs, rhs, span),
            BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::Pow
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::Shl
            | BinOp::Shr
            | BinOp::UnsignedShr => self.infer_arithmetic(op, lhs, rhs, span),
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                self.infer_ordering(op, lhs, rhs, span)
            }
            BinOp::Eq | BinOp::NotEq => self.infer_equality(op, lhs, rhs, span),
            BinOp::And | BinOp::Or => self.infer_logical(op, lhs, rhs, expected),
            BinOp::In => self.infer_in_operator(lhs, rhs, span),
        }
    }

    /// `+`: numeric addition or string concatenation.
    fn infer_addition(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // No hint propagation: `+` is overloaded on `number`/`string`,
        // and either operand alone determines the result. Pushing the
        // outer hint into operands would let the boundary check fire
        // on a mistyped operand and then the operator-level rule would
        // fire again — duplicate diagnostic.
        let (typed_lhs, lt) = self.infer_expr(lhs, None)?;
        let (typed_rhs, rt) = self.infer_expr(rhs, None)?;
        // arithmetic/concat is structural — peel
        // aliases so `type ID = number; let x: ID = 1; x + x`
        // typechecks against the (Number, Number) arm.
        let result_ty = match (lt.peel(), rt.peel()) {
            (Type::Error, _) | (_, Type::Error) => Type::Error,
            // `+` on un-narrowed `unknown` is rejected.
            (Type::Unknown, _) | (_, Type::Unknown) => {
                self.error_with_help(
                    span,
                    self.unknown_operand_message((lhs, &lt), rhs)?,
                    vec![
                        "cannot apply `+` to `unknown`".to_string(),
                        "narrow first with `typeof x === \"number\"` \
                         or `typeof x === \"string\"` before adding"
                            .to_string(),
                    ],
                );
                Type::Error
            }
            _ => {
                if let Some(ty) = self.plus_accepts(&lt, &rt) {
                    ty
                } else {
                    let lhs_span = self.ast.try_expr(lhs).map_err(super::arena_failure)?.span;
                    let rhs_span = self.ast.try_expr(rhs).map_err(super::arena_failure)?.span;
                    let (error_span, help) =
                        match self.string_concat_fix(lhs_span, &lt, rhs_span, &rt) {
                            Some((operand, help)) => (operand, vec![help]),
                            None => (span, Vec::new()),
                        };
                    let culprit =
                        self.nullable_binary_culprit((typed_lhs, &lt), (typed_rhs, &rt), |l, r| {
                            self.plus_accepts(l, r).is_some()
                        });
                    let (message, help) = self.operator_error(
                        BinOp::Add,
                        "+",
                        (self.source_span(lhs)?, &lt),
                        (self.source_span(rhs)?, &rt),
                        help,
                    );
                    self.error_with_narrowing_hint(error_span, message, help, culprit)?;
                    Type::Error
                }
            }
        };
        let kind = self.addition_with_conversions((typed_lhs, &lt), (typed_rhs, &rt), span)?;
        Ok((kind, result_ty))
    }

    /// `+`'s result for an operand pair, including supported conversions beside a string.
    pub(super) fn plus_accepts(&self, lt: &Type, rt: &Type) -> Option<Type> {
        plus_result(lt, rt).or_else(|| self.concatenation_converts(lt, rt).map(|_| Type::String))
    }

    /// Convert supported primitive, nullish and `Error` members beside a string.
    /// Every union member must qualify; plain objects remain unsupported.
    fn concatenation_converts(&self, lt: &Type, rt: &Type) -> Option<ConcatOperand> {
        let is_error = |ty: &Type| match ty.peel() {
            Type::ClassRef { mangled, .. } => self
                .resolver()
                .is_subclass(mangled, &crate::mangle::prelude("Error")),
            _ => false,
        };
        let converts = |ty: &Type| {
            ty.all_members(&|member| match member.primitive_behavior() {
                Type::String
                | Type::StringLiteral(_)
                | Type::Number
                | Type::NumberLiteral(_)
                | Type::BigInt
                | Type::Boolean
                | Type::BooleanLiteral(_)
                | Type::Null
                | Type::Undefined => true,
                other => is_error(other),
            })
        };
        if lt.is_string_shaped() && converts(rt) {
            Some(ConcatOperand::Rhs)
        } else if converts(lt) && rt.is_string_shaped() {
            Some(ConcatOperand::Lhs)
        } else {
            None
        }
    }

    /// Evaluate both operands before converting either: an Error's `toString`
    /// can observe effects from the right operand, or throw after those effects.
    pub(super) fn addition_with_conversions(
        &mut self,
        lhs: (ExprId, &Type),
        rhs: (ExprId, &Type),
        span: Span,
    ) -> Result<TypedExprKind, CompilerFailure> {
        let mut stmts = Vec::new();
        let (mut left, mut right) = (lhs.0, rhs.0);
        if plus_result(lhs.1, rhs.1).is_none() {
            match self.concatenation_converts(lhs.1, rhs.1) {
                Some(ConcatOperand::Lhs) => {
                    left = self.hold_in_temp(left, "concat_left", &mut stmts)?;
                    right = self.hold_in_temp(right, "concat_right", &mut stmts)?;
                    left = self.wrap_interpolation_in_to_string(left, lhs.1, span, span)?;
                }
                Some(ConcatOperand::Rhs) => {
                    right = self.wrap_interpolation_in_to_string(right, rhs.1, span, span)?;
                }
                None => {}
            }
        }
        let binary = TypedExprKind::Binary {
            op: BinOp::Add,
            lhs: left,
            rhs: right,
        };
        if stmts.is_empty() {
            return Ok(binary);
        }
        let result = self.push_synthetic_expr(binary, Type::String, span)?;
        Ok(TypedExprKind::Sequence { stmts, result })
    }

    /// `value as T` written against the expression's source. An operand other
    /// than a name, call, member access, index or parenthesized expression is
    /// parenthesized, so the cast covers all of it (a ternary would otherwise
    /// cast its last branch only).
    fn checked_cast_help(
        &self,
        expr_id: ExprId,
        span: Span,
        want: &Type,
    ) -> Result<String, CompilerFailure> {
        let binds_tighter = matches!(
            self.ast
                .try_expr(expr_id)
                .map_err(super::arena_failure)?
                .kind,
            ExprKind::Identifier(_)
                | ExprKind::Call { .. }
                | ExprKind::FieldAccess { .. }
                | ExprKind::IndexAccess { .. }
                | ExprKind::Paren(_)
        );
        let value = match self.short_source(span) {
            Some(value) if binds_tighter => value.to_string(),
            Some(value) => format!("({value})"),
            None => "value".to_string(),
        };
        Ok(format!(
            "cast it, checked at run time: `{value} as {want}`, or narrow it first with `typeof` or `Array.isArray`"
        ))
    }

    /// [`Self::checked_cast_help`] for `JSON.parse(…)` itself,
    /// which says why the value is `unknown` and what the cast does. `None` when
    /// a parsed value could never pass the cast, or would pass it only to fail
    /// on the first read.
    fn parsed_json_cast_help(
        &self,
        span: Span,
        want: &Type,
    ) -> Result<Option<String>, CompilerFailure> {
        let shape = self.reduce_interfaces_to_shapes(want);
        if !json_can_fill(&shape, 0) || self.holds_host_type(want, &mut Vec::new()) {
            return Ok(None);
        }
        Ok(Some(self.parsed_json_cast_advice(span, &want.to_string())))
    }

    /// The help for reading `member` on `receiver` when `receiver` is a
    /// `JSON.parse(…)` result, directly or through the unannotated `const` it
    /// initialized: cast the parse to an array for `length`, otherwise to an
    /// object that declares `member`. `None` for any other `unknown`, and for a
    /// built-in method's name: a field read can't tell `body.map(…)` on an
    /// array from a `"map"` key, so the narrowing help, which covers both,
    /// stays.
    fn parsed_json_read_help(
        &self,
        receiver: ExprId,
        member: &str,
    ) -> Result<Option<String>, CompilerFailure> {
        let source = self.alias_initializer(receiver)?.unwrap_or(receiver);
        let source_expr = self
            .typed_ast
            .try_expr(source)
            .map_err(crate::typechecker::arena_failure)?;
        if !parses_json(&source_expr.kind) || self.is_builtin_method_name(member) {
            return Ok(None);
        }
        // `length` is a property, not a method, so the guard above lets it by.
        let target = if member == "length" {
            "{ … }[]".to_string()
        } else {
            format!(
                "{{ {}: … }}",
                crate::type_rendering::render_field_name(member)?
            )
        };
        Ok(Some(
            self.parsed_json_cast_advice(source_expr.span, &target),
        ))
    }

    /// Whether `name` is a method of an array, a string or a number.
    fn is_builtin_method_name(&self, name: &str) -> bool {
        [
            Type::Array(Box::new(Type::Unknown)),
            Type::String,
            Type::Number,
        ]
        .iter()
        .any(|ty| self.find_method(ty, name).is_some())
    }

    /// Why a `JSON.parse(…)` call at `call_span` is `unknown`, and the checked
    /// cast to `target` that types it.
    fn parsed_json_cast_advice(&self, call_span: Span, target: &str) -> String {
        // A call binds tighter than `as`, so it needs no parentheses.
        let call = self.short_source(call_span).unwrap_or("JSON.parse(…)");
        format!(
            "`{call}` returns `unknown`. Cast it to the type you expect, which checks the value at \
             run time and throws a `TypeError` if it doesn't match: `{call} as {target}`"
        )
    }

    /// Whether `ty` holds a host type anywhere, interface properties and index
    /// signatures included: a `submilli:` or prelude class, or an interface
    /// whose values the host builds and reads through host getters. A parsed
    /// object can't serve those getters, so `as` to such a type passes a value
    /// of the right shape that the first read then fails on. `seen` stops the
    /// walk through recursive interfaces; written types are finite otherwise.
    fn holds_host_type(&self, ty: &Type, seen: &mut Vec<MangledName>) -> bool {
        match ty.peel() {
            Type::InterfaceRef {
                mangled,
                name,
                args,
                ..
            }
            | Type::ClassRef {
                mangled,
                name,
                args,
                ..
            } => {
                // Arguments first: `seen` keys on the interface alone, and
                // `Box<number>` met earlier must not hide `Box<fs.Stat>`.
                if args.iter().any(|arg| self.holds_host_type(arg, seen)) {
                    return true;
                }
                if seen.contains(mangled) {
                    return false;
                }
                seen.push(mangled.clone());
                match self
                    .resolver()
                    .lookup(mangled, name)
                    .map(|symbol| &symbol.kind)
                {
                    Some(crate::TypeKind::Interface {
                        properties,
                        index,
                        more_indexes,
                        dispatch,
                        ..
                    }) => {
                        matches!(dispatch, crate::Dispatch::Direct)
                            || properties
                                .values()
                                .any(|property| self.holds_host_type(&property.ty, seen))
                            || crate::stored_index_signatures(index, more_indexes)
                                .any(|index| self.holds_host_type(&index.value, seen))
                    }
                    _ => crate::mangle::is_builtin(mangled),
                }
            }
            Type::Union(members) => members
                .iter()
                .any(|member| self.holds_host_type(member, seen)),
            Type::Array(element) => self.holds_host_type(element, seen),
            Type::Tuple(tuple) => tuple
                .all_types()
                .any(|element| self.holds_host_type(element, seen)),
            Type::Object {
                fields,
                index,
                more_indexes,
            } => {
                fields
                    .values()
                    .any(|field| self.holds_host_type(&field.ty, seen))
                    || crate::stored_index_signatures(index, more_indexes)
                        .any(|index| self.holds_host_type(&index.value, seen))
            }
            _ => false,
        }
    }

    /// A string beside an operand `+` doesn't convert: that operand, where the
    /// fix goes, and the rewrite to apply there. In a long `"a" + x + " " + flag`
    /// chain the whole left side is the string built so far, so underlining the
    /// operator's span would hide which operand to wrap.
    pub(super) fn string_concat_fix(
        &self,
        lhs_span: Span,
        lt: &Type,
        rhs_span: Span,
        rt: &Type,
    ) -> Option<(Span, String)> {
        let (span, ty) = if lt.is_string_shaped() && !rt.is_string_shaped() {
            (rhs_span, rt)
        } else if rt.is_string_shaped() && !lt.is_string_shaped() {
            (lhs_span, lt)
        } else {
            return None;
        };
        // `String(null)` is no fix, and a nullable operand wants a guard; the
        // narrowing hint names one when a guard was lost.
        let is_nullish = |ty: &Type| matches!(ty.peel(), Type::Null | Type::Undefined | Type::Void);
        let behavior = ty.primitive_behavior();
        let nullable = match behavior {
            Type::Union(members) => members.iter().any(is_nullish),
            other => is_nullish(other),
        };
        if nullable || !has_to_string(behavior) {
            return None;
        }
        let rewrite = match self.short_source(span) {
            Some(source) => format!("write `String({source})`"),
            None => "wrap it with `String(...)`".to_string(),
        };
        Some((
            span,
            format!(
                "`+` converts a number, boolean or an `Error` onto a string; {rewrite} to concatenate"
            ),
        ))
    }

    /// Arithmetic and bitwise operators other than `+`.
    fn infer_arithmetic(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // arithmetic accepts `number × number`
        // or `bigint × bigint`. Mixed `number ↔ bigint` falls
        // through to the catch-all "not defined for" error.
        // `**` uses the same type rules; the bigint-pow host
        // function additionally traps at runtime if the
        // exponent is negative or doesn't fit in u32 (a
        // semantic constraint, not a static one).
        // Inferred without a forced hint so a literal lhs
        // picks its own widened type and the rhs gets the
        // lhs type as a hint.
        let (typed_lhs, lt) = self.infer_expr(lhs, None)?;
        let rhs_hint = match lt.peel() {
            Type::Number | Type::NumberLiteral(_) => Some(Type::Number),
            Type::BigInt | Type::BigIntLiteral(_) => Some(Type::BigInt),
            _ => None,
        };
        let (typed_rhs, rt) = self.infer_expr(rhs, rhs_hint.as_ref())?;
        let result_ty = match (lt.peel(), rt.peel()) {
            (Type::Error, _) | (_, Type::Error) => Type::Error,
            (Type::Unknown, _) | (_, Type::Unknown) => {
                self.error_with_help(
                    span,
                    self.unknown_operand_message((lhs, &lt), rhs)?,
                    vec![
                        format!("cannot apply `{}` to `unknown`", op_symbol(op)),
                        "narrow first with `typeof x === \"number\"` \
                         before doing arithmetic"
                            .to_string(),
                    ],
                );
                Type::Error
            }
            _ => {
                if let Some(ty) = super::stmt::binary_arith_result(op, &lt, &rt) {
                    ty
                } else {
                    let culprit =
                        self.nullable_binary_culprit((typed_lhs, &lt), (typed_rhs, &rt), |l, r| {
                            super::stmt::binary_arith_result(op, l, r).is_some()
                        });
                    let (message, help) = self.operator_error(
                        op,
                        op_symbol(op),
                        (self.source_span(lhs)?, &lt),
                        (self.source_span(rhs)?, &rt),
                        Vec::new(),
                    );
                    self.error_with_narrowing_hint(span, message, help, culprit)?;
                    Type::Error
                }
            }
        };
        Ok((
            TypedExprKind::Binary {
                op,
                lhs: typed_lhs,
                rhs: typed_rhs,
            },
            result_ty,
        ))
    }

    /// `<`, `>`, `<=` and `>=`.
    fn infer_ordering(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // ordering accepts `number × number`, `bigint × bigint`, or
        // `string × string` (lexicographic). Inferred without a forced
        // hint so the rhs takes the lhs type as a hint (mirroring
        // `===` / `!==`). Strings keep `None` as the rhs hint so a
        // mixed `string < number` doesn't also emit "expected string".
        let (typed_lhs, lt) = self.infer_expr(lhs, None)?;
        let rhs_hint = match lt.peel() {
            Type::Number | Type::NumberLiteral(_) => Some(Type::Number),
            Type::BigInt | Type::BigIntLiteral(_) => Some(Type::BigInt),
            _ => None,
        };
        let (typed_rhs, rt) = self.infer_expr(rhs, rhs_hint.as_ref())?;
        if matches!(lt.peel(), Type::Unknown) || matches!(rt.peel(), Type::Unknown) {
            // ordering comparisons on un-narrowed
            // `unknown` are rejected. Same rationale as
            // `infer_arithmetic`.
            self.error_with_help(
                span,
                self.unknown_operand_message((lhs, &lt), rhs)?,
                vec![
                    format!("cannot apply `{}` to `unknown`", op_symbol(op)),
                    "narrow first with `typeof x === \"number\"` \
                     before comparing"
                        .to_string(),
                ],
            );
        } else if !matches!((lt.peel(), rt.peel()), (Type::Error, _) | (_, Type::Error))
            && !ordering_accepts(&lt, &rt)
        {
            let culprit =
                self.nullable_binary_culprit((typed_lhs, &lt), (typed_rhs, &rt), ordering_accepts);
            let (message, help) = self.operator_error(
                op,
                op_symbol(op),
                (self.source_span(lhs)?, &lt),
                (self.source_span(rhs)?, &rt),
                Vec::new(),
            );
            self.error_with_narrowing_hint(span, message, help, culprit)?;
        }
        Ok((
            TypedExprKind::Binary {
                op,
                lhs: typed_lhs,
                rhs: typed_rhs,
            },
            Type::Boolean,
        ))
    }

    fn source_span(&self, expr: ExprId) -> Result<Span, CompilerFailure> {
        Ok(self.ast.try_expr(expr).map_err(super::arena_failure)?.span)
    }

    /// TypeScript's sentence for an operator with an `unknown` operand.
    fn unknown_operand_message(
        &self,
        (lhs, lt): (ExprId, &Type),
        rhs: ExprId,
    ) -> Result<String, CompilerFailure> {
        let operand = if matches!(lt.peel(), Type::Unknown) {
            lhs
        } else {
            rhs
        };
        Ok(self.unknown_value_message(self.source_span(operand)?))
    }

    /// The message and help for operands that `op` isn't defined for, `fixes`
    /// last in the help.
    pub(super) fn operator_error(
        &self,
        op: BinOp,
        symbol: &str,
        lhs: (Span, &Type),
        rhs: (Span, &Type),
        fixes: Vec<String>,
    ) -> (String, Vec<String>) {
        let (lt, rt) = (lhs.1, rhs.1);
        let fact = format!("`{symbol}` not defined for `{lt}` and `{rt}`");
        let sentence =
            (!self.tsc_accepts(op, lt, rt)).then(|| self.operator_sentence(op, symbol, lhs, rhs));
        super::diagnostics::message_and_help(sentence, fact, fixes)
    }

    /// Whether TypeScript has the operator on two types Submilli refuses: it
    /// adds any value to a string, and orders any two related types.
    fn tsc_accepts(&self, op: BinOp, lt: &Type, rt: &Type) -> bool {
        match op {
            BinOp::Add => lt.is_string_shaped() || rt.is_string_shaped(),
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                let numeric = Type::union(vec![Type::Number, Type::BigInt]);
                let is = |ty: &Type, of: &Type| assignable(ty, of, self.resolver());
                let (left, right) = (lt.widen_literal(), rt.widen_literal());
                let related = is(&left, &right)
                    || is(&right, &left)
                    || (self.is_unconstrained(lt) && !rt.has_type_parameter_member())
                    || (self.is_unconstrained(rt) && !lt.has_type_parameter_member());
                ![lt, rt]
                    .into_iter()
                    .any(|ty| super::diagnostics::spells_nullish(ty) || is(ty, &numeric))
                    && related
            }
            _ => false,
        }
    }

    /// Whether `ty` is a type parameter with no constraint, which TypeScript
    /// relates to any type that isn't another parameter.
    fn is_unconstrained(&self, ty: &Type) -> bool {
        matches!(ty.peel(), Type::GenericParam { id, .. }
            if !self.resolver().generic_constraints.contains_key(id))
    }

    /// TypeScript's sentence for operands that `op` isn't defined for. It names
    /// the first operand that may be absent, then the first one that isn't a
    /// number, and both types only when neither is to blame alone.
    fn operator_sentence(
        &self,
        op: BinOp,
        symbol: &str,
        (lhs, lt): (Span, &Type),
        (rhs, rt): (Span, &Type),
    ) -> String {
        for (span, ty) in [(lhs, lt), (rhs, rt)] {
            if super::diagnostics::spells_nullish(ty) {
                return self.possibly_absent_message(span, ty);
            }
        }
        let is_boolean = |ty: &Type| matches!(ty.peel(), Type::Boolean | Type::BooleanLiteral(_));
        let logical = match op {
            BinOp::BitAnd => Some("&&"),
            BinOp::BitOr => Some("||"),
            BinOp::BitXor => Some("!=="),
            _ => None,
        };
        if let Some(logical) = logical
            && is_boolean(lt)
            && is_boolean(rt)
        {
            return ts::operator_not_allowed_for_boolean(symbol, logical);
        }
        let takes_any_types = matches!(
            op,
            BinOp::Add | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
        );
        // A mix of number and bigint fits each side; only the pair is wrong.
        let numeric = Type::union(vec![Type::Number, Type::BigInt]);
        let is_numeric = |ty: &Type| assignable(ty, &numeric, self.resolver());
        if !takes_any_types && !is_numeric(lt) {
            ts::arithmetic_left_type()
        } else if !takes_any_types && !is_numeric(rt) {
            ts::arithmetic_right_type()
        } else {
            ts::operator_not_applicable(symbol, lt.widen_literal(), rt.widen_literal())
        }
    }

    /// `===` and `!==`.
    fn infer_equality(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // forgiveness: rewrite `typeof x === "T"` and
        // `typeof x !== "T"` (plus the swapped sides) to
        // `Is` / `!Is`. Falls through if no `typeof` operand.
        if let Some(folded) = self.try_typeof_fold(op, lhs, rhs, span)? {
            return Ok(folded);
        }
        let (typed_lhs, lt) = self.infer_expr(lhs, None)?;
        let fresh_reference = match fresh_reference_operand(self.ast, lhs)? {
            Some(what) => Some(what),
            None => fresh_reference_operand(self.ast, rhs)?,
        };
        // Contextual types help literals and callbacks, but an equality
        // operand is not an assignment into the other operand's type: an
        // arrow takes only a function type as its context.
        let contextual_rhs = is_context_typed_literal(self.ast, rhs)?
            && (!is_arrow(self.ast, rhs)? || has_function_member(&lt));
        let rhs_hint = contextual_rhs.then_some(&lt);
        let (typed_rhs, _) = self.infer_expr(rhs, rhs_hint)?;
        let lhs_operand = self.comparison_operand(lhs, typed_lhs)?;
        let rhs_operand = self.comparison_operand(rhs, typed_rhs)?;
        if let Some(what) = fresh_reference {
            self.error_fresh_reference_comparison(op, what, span);
        } else if !super::comparison_operand::operands_comparable(
            &lhs_operand,
            &rhs_operand,
            self.resolver(),
        ) {
            self.error(
                self.ast.try_expr(rhs).map_err(super::arena_failure)?.span,
                ts::comparison_has_no_overlap(&lhs_operand.label, &rhs_operand.label),
            );
        }
        if self.is_global_nan(typed_lhs)? || self.is_global_nan(typed_rhs)? {
            self.error_nan_comparison(op, span);
        }
        // `===` and `!==` check both sides: a missing value is `undefined`,
        // which strict equality compares like any other value. The operands
        // were related at their written types above.
        self.absorb_missing(typed_lhs)?;
        self.absorb_missing(typed_rhs)?;
        Ok((
            TypedExprKind::Binary {
                op,
                lhs: typed_lhs,
                rhs: typed_rhs,
            },
            Type::Boolean,
        ))
    }

    /// `&&` and `||`.
    fn infer_logical(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        expected: Option<&Type>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // JS value-returning logicals. The RHS is inferred
        // under the LHS predicate's narrowing — true-env
        // for `&&`, false-env for `||` — and wrapped in
        // `TypedExprKind::Narrowed` so codegen materializes
        // the shadow local for in-region references. Result
        // type is TS-style: the branch that keeps the LHS
        // contributes only the values that can short-circuit
        // there (`falsy_part` for `&&`, `truthy_part` for `||`).
        let lhs_context = if op == BinOp::Or {
            self.left_operand_context(
                lhs,
                expected,
                &[Type::Null, Type::Undefined, Type::BooleanLiteral(false)],
            )?
        } else {
            None
        };
        let (typed_lhs, lhs_ty) = self.infer_with_soft_context(lhs, lhs_context)?;
        // `x || d` tests `x`: a missing left side is falsy and takes `d`,
        // including through a `&&` there. `x && …` checks `x` only where its
        // result is itself tested, which `absorb_missing_in_test` handles.
        let lhs_ty = if op == BinOp::Or && self.absorb_missing_in_test(typed_lhs)? {
            Type::union(vec![lhs_ty, Type::Undefined])
        } else {
            lhs_ty
        };
        self.check_constant_truthiness(lhs)?;
        let mut condition_error = false;
        if matches!(lhs_ty.peel(), Type::Unknown) {
            // `&&`/`||` on un-narrowed `unknown`
            // rejected with a "narrow first" hint instead of
            // the generic "expected boolean" mismatch.
            condition_error = true;
            let lhs_span = self.ast.try_expr(lhs).map_err(super::arena_failure)?.span;
            self.error_with_help(
                lhs_span,
                "cannot use `unknown` in a boolean context".to_string(),
                vec![
                    "narrow first with `typeof x === \"…\"`, \
                     `x === null`, or `Array.isArray(x)` before \
                     using as a condition"
                        .to_string(),
                ],
            );
        } else if !super::narrowing::condition_compatible(&lhs_ty) {
            condition_error = true;
            let lhs_span = self.ast.try_expr(lhs).map_err(super::arena_failure)?.span;
            self.error_non_condition_type(lhs_span, &lhs_ty);
        }
        let (true_env, false_env) = self.predicate_envs(typed_lhs)?;
        let rhs_env = match op {
            BinOp::And => true_env,
            BinOp::Or => false_env,
            _ => {
                return Err(super::inference_failure(
                    "`infer_logical` takes `&&` or `||`",
                ));
            }
        };
        // `a || b` is `a` when `a` is never falsy, so only `a` meets what
        // is expected of it. `b` still takes it as context unless it is a
        // read, which the context can't change: `[]`, a tuple, a callback
        // or an object literal for an interface all type by it.
        let lhs_decides = op == BinOp::Or && super::narrowing::is_never_falsy(&lhs_ty);
        let rhs_expected = if lhs_decides && self.is_read(rhs)? {
            None
        } else {
            expected
        };
        let (typed_rhs, rhs_ty, assigned) =
            self.infer_conditional_operand(rhs, &rhs_env, rhs_expected)?;
        let rhs_span = self.ast.try_expr(rhs).map_err(super::arena_failure)?.span;
        let wrapped_rhs = self.wrap_narrow_exprs(typed_rhs, &rhs_env, rhs_span)?;
        let lhs_kept = match op {
            BinOp::And => super::narrowing::falsy_part(&lhs_ty),
            BinOp::Or => super::narrowing::truthy_part(&lhs_ty),
            _ => {
                return Err(super::inference_failure(
                    "`infer_logical` takes `&&` or `||`",
                ));
            }
        };
        let result_ty = if condition_error {
            Type::Error
        } else if let Some(decided) = lhs_decides
            .then(|| self.deciding_left_type(&lhs_kept, &rhs_ty))
            .flatten()
        {
            decided
        } else if let Some(joined) = empty_literal_join(self.ast, (lhs, &lhs_kept), (rhs, &rhs_ty))?
        {
            joined
        } else {
            conditional_result_type(
                lhs_kept,
                rhs_ty,
                has_object_literal(self.ast, [lhs, rhs])?,
                self.resolver(),
            )
        };
        let always_runs = match op {
            BinOp::And => narrowing::is_never_falsy(&lhs_ty),
            BinOp::Or => matches!(narrowing::truthy_part(&lhs_ty), Type::Never),
            _ => false,
        };
        if always_runs && let Some(env) = self.narrow_scopes.last_mut() {
            env.definitely_assigned.extend(assigned);
        }
        Ok((
            TypedExprKind::Binary {
                op,
                lhs: typed_lhs,
                rhs: wrapped_rhs,
            },
            result_ty,
        ))
    }

    /// `key in obj` accepts string or number keys and converts numbers to strings.
    /// Result is `boolean`. Known literal keys drive field-presence narrowing
    /// through `predicate_envs_in_operator`.
    fn infer_in_operator(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let lhs_span = self.ast.try_expr(lhs).map_err(super::arena_failure)?.span;
        let (typed_lhs, lhs_ty) = self.infer_object_key(lhs)?;
        if !assignable(
            &lhs_ty,
            &Type::union(vec![Type::String, Type::Number]),
            self.resolver(),
        ) {
            self.error_with_help(
                lhs_span,
                ts::type_not_assignable(&lhs_ty, "string | number | symbol"),
                vec!["the `in` operator takes a string or a number on the left".to_string()],
            );
        } else if let Some(keys) = super::records::finite_string_keys(&lhs_ty, self.resolver())
            && let [key] = keys.as_slice()
        {
            // Conversion of a single known key preserves its literal identity
            // for field-presence narrowing, without replacing its evaluation.
            self.typed_ast
                .try_expr_mut(typed_lhs)
                .map_err(super::arena_failure)?
                .ty = Type::StringLiteral(key.clone());
        }
        let (typed_rhs, rhs_ty) = self.infer_expr(rhs, None)?;
        let is_receiver = |ty: &Type| {
            Self::is_field_bearing(ty) || matches!(ty.peel(), Type::Array(_) | Type::Tuple(_))
        };
        let receiver_ok = match rhs_ty.peel() {
            Type::Unknown | Type::NonPrimitive | Type::Error => true,
            ty if is_receiver(ty) => true,
            // A union discriminated by field presence is the reason `in` exists;
            // its members are as often named (interfaces, classes) as inline.
            Type::Union(members) => members.iter().all(is_receiver),
            _ => false,
        };
        if !receiver_ok {
            let help = vec![self.format_definition(&rhs_ty)];
            self.error_with_help(
                span,
                ts::type_not_assignable(&rhs_ty, "object"),
                with_fact(
                    format!(
                        "`in` operator receiver must be an object (or `unknown`), got `{rhs_ty}`",
                    ),
                    help,
                ),
            );
        }
        Ok((
            TypedExprKind::Binary {
                op: BinOp::In,
                lhs: typed_lhs,
                rhs: typed_rhs,
            },
            Type::Boolean,
        ))
    }

    /// [`infer_unary`](Self::infer_unary), giving a negated literal its literal
    /// type where the literal itself would keep one: `const n = -1` is `-1`, as
    /// TypeScript has it. Only a literal written right after the `-` counts.
    fn infer_unary_keeping_literals(
        &mut self,
        op: UnOp,
        operand: ExprId,
        expected: Option<&Type>,
        keeps_literal: bool,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (kind, ty) = self.infer_unary(op, operand)?;
        if !matches!(op, UnOp::Neg) {
            return Ok((kind, ty));
        }
        let ty = match &self
            .ast
            .try_expr(operand)
            .map_err(super::arena_failure)?
            .kind
        {
            ExprKind::BigInt(digits) => {
                let literal = Type::BigIntLiteral(crate::types::negate_bigint_digits(digits));
                self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(t, Type::BigIntLiteral(_))
                })
            }
            ExprKind::Number(value) => {
                let literal = number_literal_type(-value);
                self.literal_or_base(span, keeps_literal, expected, literal, |t| {
                    matches!(t, Type::NumberLiteral(_))
                })
            }
            _ => ty,
        };
        Ok((kind, ty))
    }

    fn infer_unary(
        &mut self,
        op: UnOp,
        operand: ExprId,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (operand_id, result_ty) = match op {
            UnOp::Not => {
                // The operand keeps a literal type, which can decide the result:
                // `!true` is `false`.
                let (id, operand_ty) = self.infer_expr_keeping_literals(operand, None, true)?;
                // `!x` tests `x`: a missing operand is falsy.
                let operand_ty = if self.absorb_missing_in_test(id)? {
                    Type::union(vec![operand_ty, Type::Undefined])
                } else {
                    operand_ty
                };
                self.check_constant_truthiness(operand)?;
                if matches!(operand_ty.peel(), Type::Unknown) {
                    // `!x` on un-narrowed `unknown` rejected
                    // with a "narrow first" hint.
                    let operand_span = self
                        .ast
                        .try_expr(operand)
                        .map_err(super::arena_failure)?
                        .span;
                    self.error_with_help(
                        operand_span,
                        "cannot use `unknown` in a boolean context".to_string(),
                        vec![
                            "narrow first with `typeof x === \"…\"`, \
                             `x === null`, or `Array.isArray(x)` before \
                             using as a condition"
                                .to_string(),
                        ],
                    );
                } else if !super::narrowing::condition_compatible(&operand_ty) {
                    let operand_span = self
                        .ast
                        .try_expr(operand)
                        .map_err(super::arena_failure)?
                        .span;
                    self.error_non_condition_type(operand_span, &operand_ty);
                    return Ok((TypedExprKind::Unary { op, operand: id }, Type::Boolean));
                }
                (id, narrowing::negation_type(&operand_ty))
            }
            UnOp::Neg | UnOp::Pos | UnOp::BitNot => {
                // No forced hint — the operand picks its own widened type and
                // the result mirrors it.
                let (id, operand_ty) = self.infer_expr(operand, None)?;
                let operand_span = self
                    .ast
                    .try_expr(operand)
                    .map_err(super::arena_failure)?
                    .span;
                let peeled = operand_ty.peel();
                if matches!(peeled, Type::Unknown) {
                    self.error_with_help(
                        operand_span,
                        self.unknown_value_message(operand_span),
                        vec![
                            "cannot apply unary arithmetic to `unknown`".to_string(),
                            "narrow first with `typeof x === \"number\"` \
                             before doing arithmetic"
                                .to_string(),
                        ],
                    );
                    (id, Type::Number)
                } else if let Some(ty) = unary_arith_result(op, peeled) {
                    (id, ty)
                } else {
                    let symbol = match op {
                        UnOp::Neg => "-",
                        UnOp::BitNot => "~",
                        _ => "+",
                    };
                    let mut help = Vec::new();
                    if matches!(op, UnOp::Pos) && peeled.is_bigint() {
                        help.push(
                            "unary `+` throws on a bigint; `Number(b)` converts it".to_string(),
                        );
                    } else if peeled.contains_string() {
                        help.push(
                            "convert first: `Number(s)` parses the text (`NaN` if it \
                             isn't a number), and `-Number(s)` negates the result"
                                .to_string(),
                        );
                    }
                    let culprit = self.nullish_culprit(&[(id, &operand_ty)], |t| {
                        unary_arith_result(op, t).is_some()
                    });
                    let fact = format!("unary `{symbol}` not defined for `{operand_ty}`");
                    let sentence = if super::diagnostics::spells_nullish(&operand_ty) {
                        Some(self.possibly_absent_message(operand_span, &operand_ty))
                    } else if matches!(op, UnOp::Pos) && may_be_bigint(peeled) {
                        Some(ts::unary_operator_not_applicable(symbol, &operand_ty))
                    } else {
                        // tsc converts any other operand to a number.
                        None
                    };
                    let (message, help) =
                        super::diagnostics::message_and_help(sentence, fact, help);
                    self.error_with_narrowing_hint(operand_span, message, help, culprit)?;
                    (id, Type::Error)
                }
            }
        };
        Ok((
            TypedExprKind::Unary {
                op,
                operand: operand_id,
            },
            result_ty,
        ))
    }

    /// `void operand`: the operand runs for its effects, and the result is
    /// `undefined`. Kept out of `infer_expr`, whose frame every nested
    /// expression pays for.
    #[inline(never)]
    fn infer_void(
        &mut self,
        operand: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (effect, _) = self.infer_expr(operand, None)?;
        let result = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Undefined,
                span,
                ty: Type::Undefined,
            })
            .map_err(super::arena_failure)?;
        Ok((
            TypedExprKind::EffectThen { effect, result },
            Type::Undefined,
        ))
    }

    /// A read of a name. A local whose storage type differs from its read type
    /// (a parameter whose default was applied) is cast to the read type. Kept
    /// out of `infer_expr`, whose frame every nested expression pays for.
    #[inline(never)]
    fn infer_identifier(
        &mut self,
        ident: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if let Some(index) = self
            .scopes
            .get(&ident.name)
            .and_then(|entry| entry.nested_function)
        {
            self.check_nested_function_use(index, span)?;
        }
        let evolving = self.evolving_binding_path(&ident);
        if let Some(path) = &evolving {
            for reads in &mut self.loop_direct_evolving_reads {
                reads.insert(path.clone());
            }
        }
        if evolving.as_ref().is_some_and(|path| {
            !self.reads_ruled_out_as_never(path)
                && self.lookup_narrowed_view(path).is_none_or(|view| {
                    view.evolving == Some(narrowing::EvolvingType::UnresolvedArray)
                        || (view.evolving == Some(narrowing::EvolvingType::Array)
                            && super::evolving::array_element(&view.narrowed_ty)
                                == Some(Type::Never))
                })
        }) {
            self.report_evolving_read(&ident, span);
        }
        let (kind, ty) = self.resolve_ident(ident, span)?;
        // A local holding a maybe-missing read is read, checked and cast to
        // `ty` by codegen itself (see `missing_reads`).
        let storage = if let TypedExprKind::LocalRef { ident, .. } = &kind {
            self.scopes
                .get(&ident.name)
                .filter(|entry| entry.missing_read.is_none())
                .map(|entry| entry.storage_type().clone())
        } else {
            None
        };
        if let Some(storage) = storage.filter(|storage| *storage != ty) {
            let value = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind,
                    span,
                    ty: storage,
                })
                .map_err(super::arena_failure)?;
            Ok((
                TypedExprKind::Cast {
                    value,
                    target_ty: ty.clone(),
                    check: None,
                },
                ty,
            ))
        } else {
            Ok((kind, ty))
        }
    }

    /// `delete` is rejected: an object can't record one of its fields as
    /// absent unless it was built with that field optional, since other
    /// objects share one immutable names array per shape (SUB-971). The
    /// operand is still inferred, so its own errors surface.
    fn reject_delete(
        &mut self,
        operand: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        self.infer_expr(operand, None)?;
        // A runtime key can't be made optional in a declaration, so a
        // keyed collection is the fix there.
        let deletes_a_key = matches!(
            self.ast
                .try_expr(operand)
                .map_err(super::arena_failure)?
                .kind,
            ExprKind::IndexAccess { .. }
        );
        let help = if deletes_a_key {
            "keep runtime keys in a `Map` and remove one with `map.delete(key)`"
        } else {
            "declare the field optional (`x?: T`) and assign `undefined` to clear it"
        };
        self.error_with_help(
            span,
            "the `delete` operator is not supported".into(),
            vec![help.into()],
        );
        Ok((TypedExprKind::Null, Type::Error))
    }

    /// Store the operand once so a dynamic typeof decision never repeats effects.
    fn infer_typeof_value(
        &mut self,
        operand: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (value, value_ty) = self.infer_expr(operand, None)?;
        // `typeof x` checks `x`: a missing value is `"undefined"`.
        let value_ty = if self.absorb_missing(value)? {
            Type::union(vec![value_ty, Type::Undefined])
        } else {
            value_ty
        };
        let name = Ident {
            name: format!("#typeof_{}", self.typed_ast.exprs_len()),
            span,
        };
        let binding = self
            .typed_ast
            .try_push_stmt(crate::TypedStmt {
                kind: crate::TypedStmtKind::Const {
                    name: name.clone(),
                    ty: value_ty.clone(),
                    value,
                    doc: None,
                },
                span,
            })
            .map_err(super::arena_failure)?;
        let mut result =
            self.push_synthetic_expr(TypedExprKind::String("object".into()), Type::String, span)?;
        for (tag, label) in [
            (crate::TypeofTagKind::Function, "function"),
            (crate::TypeofTagKind::Boolean, "boolean"),
            (crate::TypeofTagKind::String, "string"),
            (crate::TypeofTagKind::Number, "number"),
            (crate::TypeofTagKind::BigInt, "bigint"),
            (crate::TypeofTagKind::Undefined, "undefined"),
        ] {
            let reference = self.push_synthetic_expr(
                TypedExprKind::LocalRef {
                    ident: name.clone(),
                    boxed: false,
                },
                value_ty.clone(),
                span,
            )?;
            let condition = self.push_synthetic_expr(
                TypedExprKind::TypeofTag {
                    value: reference,
                    tag,
                },
                Type::Boolean,
                span,
            )?;
            let matched =
                self.push_synthetic_expr(TypedExprKind::String(label.into()), Type::String, span)?;
            result = self.push_synthetic_expr(
                TypedExprKind::Ternary {
                    cond: condition,
                    then_: matched,
                    else_: result,
                },
                Type::String,
                span,
            )?;
        }
        // The tag is one of the eight `typeof` returns in TypeScript, `symbol`
        // included. Typing it as their union by a cast makes the union
        // declared, not fresh, so `let t = typeof x` keeps it, as in
        // TypeScript. The sequence shares the expression's span, so it carries
        // the union too.
        let tag_ty = typeof_result_type();
        let tag = self.push_synthetic_expr(
            TypedExprKind::Sequence {
                stmts: vec![binding],
                result,
            },
            tag_ty.clone(),
            span,
        )?;
        Ok((
            TypedExprKind::Cast {
                value: tag,
                target_ty: tag_ty.clone(),
                check: None,
            },
            tag_ty,
        ))
    }

    /// Detect `typeof X === "T"` / `typeof X !== "T"` (and the
    /// swapped-sides form) and rewrite to `Is` / `!Is`. Returns
    /// `None` if neither operand is a `typeof` expression, in which
    /// case the caller falls through to the normal equality path.
    fn try_typeof_fold(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Result<Option<(TypedExprKind, Type)>, CompilerFailure> {
        // Peek the *surface* AST — we want to detect `Typeof` before
        // it's inferred (inferring it would emit the "not a value"
        // error from the bare-typeof arm).
        let (operand_id, tag, tag_span) = if let ExprKind::Typeof { operand } =
            &self.ast.try_expr(lhs).map_err(super::arena_failure)?.kind
            && let ExprKind::String(s) = &self.ast.try_expr(rhs).map_err(super::arena_failure)?.kind
        {
            (
                *operand,
                s.clone(),
                self.ast.try_expr(rhs).map_err(super::arena_failure)?.span,
            )
        } else if let ExprKind::Typeof { operand } =
            &self.ast.try_expr(rhs).map_err(super::arena_failure)?.kind
            && let ExprKind::String(s) = &self.ast.try_expr(lhs).map_err(super::arena_failure)?.kind
        {
            (
                *operand,
                s.clone(),
                self.ast.try_expr(lhs).map_err(super::arena_failure)?.span,
            )
        } else {
            return Ok(None);
        };
        let (typed_operand, _) = self.infer_expr(operand_id, None)?;
        // `typeof x` checks `x`: a missing value is `"undefined"`.
        self.absorb_missing(typed_operand)?;
        // Retained refinements cannot prove the kind of a later live read.
        let tag = if let Some(kind) = typeof_tag_kind(&tag) {
            kind
        } else {
            // `"symbol"` is a result of `typeof`, but no value here has it.
            let sentence = (tag != "symbol")
                .then(|| ts::comparison_has_no_overlap(TYPEOF_RESULTS, format!("\"{tag}\"")));
            self.error_with_fact(
                tag_span,
                sentence,
                format!("`typeof x === \"{tag}\"` is not a valid narrowing guard"),
                vec![
                    "supported tags are \"number\", \"string\", \
                     \"boolean\", \"object\", \"function\""
                        .into(),
                ],
            );
            crate::TypeofTagKind::Object
        };
        let inner_kind = TypedExprKind::TypeofTag {
            value: typed_operand,
            tag,
        };
        Ok(match op {
            BinOp::Eq => Some((inner_kind, Type::Boolean)),
            BinOp::NotEq => {
                // Wrap in `Unary { Not, … }` — push the inner first
                // so the Unary can reference its ExprId.
                let inner_id = self
                    .typed_ast
                    .try_push_expr(TypedExpr {
                        kind: inner_kind,
                        span,
                        ty: Type::Boolean,
                    })
                    .map_err(crate::typechecker::arena_failure)?;
                Some((
                    TypedExprKind::Unary {
                        op: UnOp::Not,
                        operand: inner_id,
                    },
                    Type::Boolean,
                ))
            }
            _ => {
                return Err(super::inference_failure(
                    "try_typeof_fold called with non-eq op",
                ));
            }
        })
    }

    /// Type the arguments of a call that has already been rejected, discarding
    /// the results.
    ///
    /// The call itself produces no node, but an argument is an expression in its
    /// own right: an unresolved name or a bad nested call in one is a second
    /// real problem, and skipping the walk would hide it until the first is
    /// fixed.
    pub(super) fn walk_rejected_call_args(
        &mut self,
        args: &[ExprId],
    ) -> Result<(), CompilerFailure> {
        for arg in args {
            let _ = self.infer_expr(*arg, None)?;
        }

        Ok(())
    }

    /// Reports a call of a mutating array method (`push`, `sort`, …) on a receiver
    /// that must not change: a `readonly` array or tuple, any tuple, or a union of
    /// arrays and tuples. A union also refuses methods taking an element. Returns
    /// whether it reported, in which case the caller poisons the call.
    fn reject_unsupported_array_call(&mut self, recv_ty: &Type, name: &crate::Ident) -> bool {
        if self.reject_array_like_union_call(recv_ty, name) {
            return true;
        }
        if let Some(collection) = readonly_collection(recv_ty)
            && matches!(name.name.as_str(), "set" | "add" | "delete" | "clear")
        {
            self.error_with_help(
                name.span,
                ts::property_does_not_exist(&name.name, recv_ty),
                vec![
                    format!("cannot call `{}` on `{}`", name.name, recv_ty),
                    format!(
                        "`{}` mutates the {collection}, and a `Readonly{collection}` only \
                         permits reading",
                        name.name
                    ),
                ],
            );
            return true;
        }
        if !is_mutating_array_method(&name.name) {
            return false;
        }
        if recv_ty.is_readonly_array() {
            let mut help = vec![format!(
                "`{}` mutates the array, and a `readonly` array or tuple only permits reading",
                name.name
            )];
            if let Some(alternative) = non_mutating_alternative(&name.name) {
                help.push(format!(
                    "`{alternative}` returns a new array instead of modifying this one"
                ));
            }
            help.push(
                "or copy it first (`[...xs]` or `xs.slice()`) and modify the copy".to_string(),
            );
            self.error_with_help(
                name.span,
                ts::property_does_not_exist(&name.name, recv_ty),
                with_fact(
                    format!("cannot call `{}` on `{}`", name.name, recv_ty),
                    help,
                ),
            );
            return true;
        }
        if matches!(recv_ty.peel(), Type::Tuple(_)) {
            self.error_with_help(
                name.span,
                format!("cannot call `{}` on tuple `{}`", name.name, recv_ty),
                vec![
                    "tuples are fixed-length and read-only; assign to an array-typed binding first to mutate"
                        .to_string(),
                ],
            );
            return true;
        }
        false
    }

    /// Reports a method a union of arrays and tuples can't offer through its
    /// joined element type: one that mutates the array, or one taking an element,
    /// which would have to suit every member at once.
    fn reject_array_like_union_call(&mut self, recv_ty: &Type, name: &crate::Ident) -> bool {
        let Some(view) = recv_ty.array_like_union_view() else {
            return false;
        };
        let reason = if is_mutating_array_method(&name.name) {
            "a union of arrays or tuples only permits reading, since a write could store \
             one member's element in another"
        } else if self.find_method(recv_ty, &name.name).is_none()
            && self.find_method(&view, &name.name).is_some()
        {
            "its argument would have to suit the element type of every member of the union"
        } else {
            return false;
        };
        self.error_with_help(
            name.span,
            format!("cannot call `{}` on `{}`", name.name, recv_ty),
            vec![
                format!("`{}`: {reason}", name.name),
                format!(
                    "copy it first with `slice()`, which gives a `{view}` that can be changed \
                     and searched"
                ),
            ],
        );
        true
    }

    /// The first name the pattern of the parameter at `param` declares.
    fn first_pattern_name(&self, param: Span) -> Result<Option<&str>, CompilerFailure> {
        let Some(first) = self
            .ast
            .parameter_bindings
            .get(&param)
            .and_then(|statements| statements.first())
        else {
            return Ok(None);
        };
        Ok(
            match &self
                .ast
                .try_stmt(*first)
                .map_err(super::arena_failure)?
                .kind
            {
                crate::StmtKind::Let { name, .. }
                | crate::StmtKind::Const { name, .. }
                | crate::StmtKind::ObjectRest { name, .. }
                    if !name.name.starts_with('#') =>
                {
                    Some(name.name.as_str())
                }
                _ => None,
            },
        )
    }

    /// Report `C(…)` on a class, which only `new C(…)` constructs.
    fn report_class_called_without_new(&mut self, ident: &Ident) -> bool {
        let names_class = self.scopes.get(&ident.name).is_none()
            && !self.top_symbols.contains_key(&ident.name)
            && self.lookup_named_type(&ident.name).is_some_and(|sym| {
                matches!(sym.kind, crate::TypeKind::Class { .. })
                    && !crate::mangle::is_prelude_symbol(&sym.mangled_name)
            });
        if names_class {
            let shown = crate::lower_local_types::display_type_name(&ident.name);
            self.error_with_help(
                ident.span,
                ts::class_not_callable(format!("typeof {shown}")),
                vec![format!("construct an instance with `new {shown}(…)`")],
            );
        }
        names_class
    }

    pub(super) fn infer_call(
        &mut self,
        callee: ExprId,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let callee_kind = string_key_callee_as_field(self.ast, callee)?;

        // Intrinsic dispatch — when the callee is a bare identifier
        // matching a reserved intrinsic name, we skip the normal
        // callee-as-expression path and produce a dedicated
        // `IntrinsicCall` node. Reserved names are rejected during
        // signature binding; local bindings still take precedence.
        if let ExprKind::Identifier(ident) = &callee_kind
            && self.scopes.get(&ident.name).is_none()
            && let Some(intrinsic) = Intrinsic::from_name(&ident.name)
        {
            return self.infer_intrinsic_call(intrinsic, args, span);
        }

        // `super(...)` delegates to the parent constructor.
        if matches!(callee_kind, ExprKind::Super { .. }) {
            return self.infer_super_call(args, span);
        }

        // `super.method(...)` — direct call of the parent's method body.
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && matches!(
                self.ast
                    .try_expr(*receiver)
                    .map_err(super::arena_failure)?
                    .kind,
                ExprKind::Super { .. }
            )
        {
            return self.infer_super_method_call(name.clone(), args, span);
        }

        // `JSON.stringify(...)` intrinsic dispatch. `JSON`
        // is recognised only at the head of a member call — bare
        // references and partial `JSON.stringify` references take
        // the `resolve_ident` path and error there. Must run before
        // the namespace dispatch so the `JSON` identifier
        // never resolves as a user-imported namespace.
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && let ExprKind::Identifier(recv_ident) = &self
                .ast
                .try_expr(*receiver)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && !self.shadows_namespace(&recv_ident.name)
            && recv_ident.name == "JSON"
        {
            return self.infer_json_namespace_call(name, args, type_args, expected, span);
        }

        // `BigInt.fromString(s)` — namespace-headed intrinsic
        // (same recognition pattern as `JSON.stringify`). Bare
        // `BigInt` is reserved by `is_reserved_call_name`, so the
        // resolve_ident path produces a focused diagnostic.
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && let ExprKind::Identifier(recv_ident) = &self
                .ast
                .try_expr(*receiver)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && self.scopes.get(&recv_ident.name).is_none()
            && recv_ident.name == "BigInt"
        {
            return self.infer_bigint_namespace_call(name, args, span);
        }

        // namespace-symbol dispatch — `Math.floor(x)`,
        // `Temporal.Now.instant()`, `Temporal.Instant.from(iso)`,
        // and any future dotted access through a `PackageDeclaration`-
        // declared namespace. Must run before the user-
        // import-namespace path so a user can't shadow these names
        // with an `import`. The chain extractor walks the
        // FieldAccess chain rooted at the callee; the
        // `namespace_symbols` map gates the dispatch.
        if let ExprKind::FieldAccess { .. } = &callee_kind
            && let Some((root, segments)) = namespace_symbol::extract_chain(self.ast, callee)?
            && !segments.is_empty()
            && !self.shadows_namespace(&root.name)
            && self.namespace_symbols.contains_key(&root.name)
        {
            return self
                .infer_namespace_symbol_call(root, segments, type_args, args, expected, span);
        }

        // namespace member dispatch — `<ns>.<member>(args)`
        // where `<ns>` was bound by `import <ns> from "<pkg>";`.
        // Resolves against the bound package's value table; emits
        // a static `Call { mangled }` matching what a named import
        // would produce. Must run *before* the
        // type-the-receiver-as-expression path so the namespace
        // identifier never reaches `resolve_ident` (which would
        // reject it as "namespace cannot be used as a value").
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && let ExprKind::Identifier(recv_ident) = &self
                .ast
                .try_expr(*receiver)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && self.scopes.get(&recv_ident.name).is_none()
            && let Some(ns) = self.namespace_bindings.get(&recv_ident.name)
        {
            let package_name = ns.members.package_name().to_string();
            let namespace_value = ns.members.value(&name.name).cloned();
            if let Some(sym) = namespace_value {
                return self.infer_namespace_call(
                    package_name,
                    sym,
                    recv_ident,
                    name,
                    type_args,
                    args,
                    expected,
                    span,
                );
            }
            let help = Self::missing_export_help(
                &package_name,
                &name.name,
                ns.members.missing_value_help(&name.name),
            );
            self.error_with_help(
                name.span,
                ts::property_does_not_exist(
                    &name.name,
                    format!("typeof import(\"{package_name}\")"),
                ),
                with_fact(
                    format!("package `{package_name}` does not export `{}`", name.name),
                    help,
                ),
            );
            return Ok((
                TypedExprKind::Call {
                    mangled: crate::mangle::host(&package_name, &name.name),
                    args: Vec::new(),
                    type_predicate: None,
                },
                Type::Error,
            ));
        }

        // static member dispatch — `ClassName.member(args)`. The receiver is
        // peeked before being typed (a bare class name is not a value); a value
        // binding of the same name shadows the class, TS-style.
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && let ExprKind::Identifier(recv_ident) = &self
                .ast
                .try_expr(*receiver)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && self.scopes.get(&recv_ident.name).is_none()
            && !self.top_symbols.contains_key(&recv_ident.name)
        {
            let class_target = self.lookup_named_type(&recv_ident.name).and_then(|sym| {
                matches!(sym.kind, crate::TypeKind::Class { .. }).then(|| sym.mangled_name.clone())
            });
            if let Some(class_mangled) = class_target {
                let call = self.infer_class_static_call(
                    recv_ident.name.clone(),
                    class_mangled.clone(),
                    name.clone(),
                    type_args,
                    args,
                    expected,
                    span,
                );
                self.note_inherited_static_receiver(&class_mangled, &name.name);
                return call;
            }
        }

        // `ns.Class.member(args)` — statics are not reachable through a
        // namespace import (symmetric with `new ns.Class(...)`); name the
        // direct-import fix.
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind
            && let ExprKind::FieldAccess {
                receiver: inner_recv,
                name: type_name,
            } = &self
                .ast
                .try_expr(*receiver)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && let ExprKind::Identifier(ns_ident) = &self
                .ast
                .try_expr(*inner_recv)
                .map_err(super::arena_failure)?
                .kind
                .clone()
            && self.scopes.get(&ns_ident.name).is_none()
            && let Some(ns) = self.namespace_bindings.get(&ns_ident.name)
            && matches!(
                ns.members.type_symbol(&type_name.name).map(|s| &s.kind),
                Some(crate::TypeKind::Class { .. }),
            )
        {
            let package_name = ns.members.package_name().to_string();
            self.error_with_help(
                name.span,
                "static members are not accessible through a namespace import".to_string(),
                vec![format!(
                    "import the class directly: `import {{ {} }} from \"{package_name}\"; \
                     {}.{}(…)`",
                    type_name.name, type_name.name, name.name,
                )],
            );
            self.walk_rejected_call_args(&args)?;
            return Ok((TypedExprKind::Null, Type::Error));
        }

        // method dispatch — `recv.method(args)` resolves
        // through `find_method` against the prelude's interface
        // declarations (and user-declared interfaces, when any
        // value of an InterfaceRef type ends up as a receiver).
        // Replaces the per-method special-case dispatch arms
        // (infer_to_string_call, infer_array_join_call,
        // console.log special case).
        if let ExprKind::FieldAccess { receiver, name } = &callee_kind {
            if super::evolving::is_growth_method(name)
                && let Some(binding) = self.evolving_array_receiver(*receiver)?
            {
                return self.infer_evolving_array_call(
                    *receiver,
                    binding,
                    MethodCallSite {
                        member: crate::Member::Named(name.clone()),
                        type_args,
                        args,
                        expected,
                        span,
                    },
                );
            }
            let diags_before = self.diagnostics.len();
            let (typed_receiver, recv_ty) = self.infer_expr(*receiver, None)?;
            let (mut typed_receiver, mut recv_ty) =
                self.constraint_receiver(typed_receiver, recv_ty, span)?;
            // A generic receiver inferred in isolation can't resolve its own type
            // parameters and reports a premature "cannot infer" error — e.g.
            // `new Map()` in `new Map().set(k, v)`. The enclosing call resolves
            // those parameters: from the call arguments (`set(k, v)` binds K, V)
            // and/or, for builder methods that return the receiver's own type,
            // from the call's expected type. Drop the premature diagnostic; genuine
            // ambiguity resurfaces where the value is used. Only the "cannot infer"
            // entries are removed, so any real error in the receiver survives.
            if type_contains_type_var(&recv_ty)
                && let Some((sig, interface_bindings, _, _)) =
                    self.find_method(&recv_ty, &name.name)
            {
                use crate::typechecker::type_param_substitution::TypeParamSubstitution;
                let deferred: Vec<_> = self
                    .diagnostics
                    .split_off(diags_before)
                    .into_iter()
                    .filter(|d| !d.message.starts_with("cannot infer type parameter"))
                    .collect();
                self.diagnostics.extend(deferred);
                // When the expected type pins the receiver's parameters through the
                // method's return type, re-infer with the implied type so the
                // receiver node carries fully resolved generics.
                if let Some(want) = expected {
                    let mut probe = TypeParamSubstitution::new();
                    for (k, v) in &interface_bindings {
                        probe.insert(k.clone(), v.clone());
                    }
                    let _ = probe.unify(&sig.ret, want, self.resolver());
                    let desired = probe
                        .apply(&recv_ty, &self.type_limits)
                        .map_err(super::type_limit_at(span))?;
                    if desired != recv_ty && !type_contains_type_var(&desired) {
                        let reinferred = self.infer_expr(*receiver, Some(&desired))?;
                        typed_receiver = reinferred.0;
                        recv_ty = reinferred.1;
                    }
                }
            }
            if self.reject_unsupported_array_call(&recv_ty, name) {
                return Ok((TypedExprKind::Null, Type::Error));
            }
            if let Some(methods) = self.string_or_array_methods(&recv_ty, &name.name) {
                let call = MethodCallSite {
                    member: crate::Member::Named(name.clone()),
                    type_args,
                    args,
                    expected,
                    span,
                };
                return self.string_or_array_method_call(typed_receiver, methods, call);
            }
            if let Some(method) = self.find_method(&recv_ty, &name.name) {
                let call = MethodCallSite {
                    member: crate::Member::Named(name.clone()),
                    type_args,
                    args,
                    expected,
                    span,
                };
                return self.infer_found_method_call(typed_receiver, &recv_ty, method, call);
            }
            if matches!(recv_ty.peel(), Type::InterfaceRef { .. })
                && self
                    .lookup_interface_property(&recv_ty, &name.name)
                    .is_none()
            {
                let mut help = self.interface_member_miss_help(&recv_ty, &name.name);
                // A construct signature is no member: `Map.new()` is not
                // `new Map()`, as in TypeScript.
                if name.name == "new" && self.find_construct_signature(&recv_ty).is_some() {
                    let callee_span = self
                        .typed_ast
                        .try_expr(typed_receiver)
                        .map_err(crate::typechecker::arena_failure)?
                        .span;
                    let callee = self.rewritable_snippet(callee_span);
                    help.insert(
                        0,
                        format!("`{callee}.new` is not a member; construct with `new {callee}(…)`"),
                    );
                }
                self.error_with_help(
                    name.span,
                    self.property_does_not_exist(&recv_ty, &name.name),
                    with_fact(format!("no method `{}` on `{}`", name.name, recv_ty), help),
                );
                return Ok((TypedExprKind::Null, Type::Error));
            }
            // Special-case: `null.toString()` (or `(maybeNullable)
            // .toString()`) gets the narrow-first diagnostic
            // instead of the generic "no method" message — null is
            // a real type in the language and the right fix is
            // narrowing, not pretending toString doesn't exist.
            // Mirrors the old `to_string_intrinsic_for` behavior.
            if matches!(recv_ty, Type::Null) && name.name == "toString" {
                let recv_span = self
                    .typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?
                    .span;
                let help = self.nullish_string_fix_help(recv_span, &recv_ty);
                self.error_with_help(
                    name.span,
                    self.possibly_absent_message(recv_span, &recv_ty),
                    with_fact(
                        "cannot call `.toString()` on a `null` value; \
                     narrow to a non-null type first"
                            .to_string(),
                        help,
                    ),
                );
                // Diagnostic placeholder — the iface isn't real here
                // (Null has no interface). Codegen never sees this
                // node because the diagnostic blocks compilation.
                return Ok((
                    TypedExprKind::MethodCall {
                        receiver: typed_receiver,
                        iface: crate::mangle::prelude("Null"),
                        member: crate::Member::Named(name.clone()),
                        args: Vec::new(),
                        type_predicate: None,
                        private_name: None,
                    },
                    Type::String,
                ));
            }
            // A receiver that already reported has nothing left to dispatch on,
            // and the fall-through below re-infers the whole callee — which
            // re-infers this receiver and reports the identical diagnostic a
            // second time.
            if matches!(recv_ty, Type::Error) {
                self.walk_rejected_call_args(&args)?;
                return Ok((TypedExprKind::Null, Type::Error));
            }
            // Fall through: receiver type may carry a method-typed
            // field one day (function-typed object fields when those
            // land), or this is a real "no method" diagnostic. The
            // legacy field-access-then-call path below handles it.
        }

        if let ExprKind::Identifier(ident) = &callee_kind
            && let Some(entry) = self.lookup_top_function(&ident.name)
            && let ValueKind::Function { overloads, .. } = &entry.kind
            && !overloads.is_empty()
            && let Some(candidates) = entry.kind.function_signatures()
        {
            let target = StaticCallTarget {
                package: &entry.package_name.clone(),
                symbol: &entry.symbol_name.clone(),
                mangled: entry.mangled_name.clone(),
            };
            return self.infer_overloaded_function_call(
                &ident.name,
                ident.span,
                target,
                candidates,
                type_args,
                args,
                expected,
                span,
            );
        }

        // Generic dispatch — when the callee is a bare identifier
        // resolving to a generic top-level function, route to the
        // explicit-args + bidirectional + arg-walk pipeline.
        // Non-generic functions and explicit-type-arg-on-non-generic
        // calls fall through to the regular path below; the latter
        // produces a "type arguments not allowed on a non-generic
        // function" diagnostic so the user gets a clear error.
        if let ExprKind::Identifier(ident) = &callee_kind
            && let Some(entry) = self.lookup_top_function(&ident.name)
            && let ValueKind::Function {
                generics,
                params,
                ret,
                type_predicate,
                ..
            } = &entry.kind
            && !generics.is_empty()
        {
            return self.infer_generic_call(
                ident.clone(),
                generics.clone(),
                params.clone(),
                ret.clone(),
                entry.mangled_name.clone(),
                type_predicate.clone(),
                type_args,
                args,
                expected,
                span,
                super::generic::GenericCallee::Function,
            );
        }

        if let ExprKind::Identifier(ident) = &callee_kind
            && self.report_class_called_without_new(ident)
        {
            self.walk_rejected_call_args(&args)?;
            return Ok((TypedExprKind::Null, Type::Error));
        }

        let (typed_callee, callee_ty) = self.infer_expr(callee, None)?;
        let (typed_callee, callee_ty) = self.constraint_receiver(typed_callee, callee_ty, span)?;
        if super::union_call::union_has_interface_member(&callee_ty)
            && let Some(signature) = self.union_signature_of(&callee_ty, Some(args.len()))
            && let Type::Function {
                params,
                ret,
                has_rest,
                ..
            } = signature.peel()
        {
            let (param_tys, ret_ty, has_rest) = (params.clone(), (**ret).clone(), *has_rest);
            let typed_args = self.bind_fn_type_call_args(
                &param_tys,
                &ret_ty,
                has_rest,
                CallLift::Anon { ty: &signature },
                &args,
                span,
            )?;
            return Ok((
                TypedExprKind::MethodCall {
                    receiver: typed_callee,
                    iface: crate::mangle::prelude("Object"),
                    member: crate::Member::CallSignature(span),
                    args: typed_args,
                    type_predicate: None,
                    private_name: None,
                },
                ret_ty,
            ));
        }
        // An overload set, or a hybrid (`F & { label: string }`): its function
        // members give the signatures.
        if matches!(callee_ty.peel(), Type::Intersection(_))
            && let Some(signature) = self.resolver().callable_method_signature(&callee_ty)
        {
            return self.infer_overloaded_method_call(
                typed_callee,
                crate::mangle::prelude("Object"),
                crate::Member::CallSignature(span),
                signature,
                BTreeMap::new(),
                type_args,
                args,
                expected,
                span,
            );
        }
        let (typed_callee, callee_ty) =
            self.cast_up_to_union_signature(typed_callee, callee_ty, args.len())?;
        // A callee typed by an interface with a call signature goes through
        // the method-call pipeline, as `new` does through the construct
        // signature; the receiver is the evaluated callee. Without one, the
        // "cannot call value of type X" diagnostic below reports it.
        if matches!(callee_ty.peel(), Type::InterfaceRef { .. })
            && let Some((sig, interface_bindings, iface_mangled, _dispatch)) =
                self.find_call_signature(&callee_ty)
        {
            return self.infer_found_method_call(
                typed_callee,
                &callee_ty,
                (sig, interface_bindings, iface_mangled, _dispatch),
                MethodCallSite {
                    member: crate::Member::CallSignature(span),
                    type_args,
                    args,
                    expected,
                    span,
                },
            );
        }
        // A value of a generic function type: infer its type arguments as a
        // generic function's, then bind them for the call.
        if let Some(signature) = generic_value_signature(&callee_ty) {
            let callee_span = self
                .typed_ast
                .try_expr(typed_callee)
                .map_err(super::arena_failure)?
                .span;
            let name = Ident {
                name: self.rewritable_snippet(callee_span),
                span: callee_span,
            };
            return self.infer_generic_value_call(
                name,
                typed_callee,
                signature,
                CallSiteArgs {
                    type_args,
                    args,
                    expected,
                    span,
                },
            );
        }
        if let Some(targs) = &type_args {
            self.error(span, ts::type_argument_count(0, targs.len()));
        }
        // also lift `has_rest` from the function type so a
        // call through a function-typed value (arrow stored in a
        // `const`, callback param) honors the variadic signature
        // shape. Top-level named functions go through `named_params`
        // below; this path covers everything else.
        let callee_has_rest = matches!(callee_ty.peel(), Type::Function { has_rest: true, .. },);
        let callee_optional = match callee_ty.peel() {
            Type::Function { optional, .. } => *optional,
            _ => 0,
        };
        let (param_types, ret_ty) = match callee_ty.peel() {
            Type::Function { params, ret, .. } => (Some(params.clone()), (**ret).clone()),
            Type::Error => (None, Type::Error),
            // calling an un-narrowed `unknown` value is
            // rejected — the user must narrow via `typeof x ===
            // "function"` (or any of the other predicates) first.
            // The "narrow first" wording mirrors the field/index
            // rejection diagnostics introduced for `Type::Unknown`.
            Type::Unknown => {
                self.error_with_help(
                    span,
                    self.unknown_value_message(
                        self.ast
                            .try_expr(callee)
                            .map_err(super::arena_failure)?
                            .span,
                    ),
                    vec![
                        "cannot call value of type `unknown`".to_string(),
                        "narrow first with `typeof x === \"function\"` or a \
                         user-defined type guard before calling"
                            .to_string(),
                    ],
                );
                (None, Type::Error)
            }
            _ => {
                let culprit = self.nullish_culprit(&[(typed_callee, &callee_ty)], |t| {
                    matches!(t.peel(), Type::Function { .. })
                        || self.find_call_signature(t).is_some()
                });
                let help = if culprit.is_some() {
                    let callee_span = self
                        .typed_ast
                        .try_expr(typed_callee)
                        .map_err(super::arena_failure)?
                        .span;
                    let callee = self.rewritable_snippet(callee_span);
                    vec![format!(
                        "call it only when present with `{callee}?.(…)`, or assert it with `{callee}!(…)`"
                    )]
                } else if matches!(callee_ty.peel(), Type::Union(members)
                    if members.iter().any(Type::is_generic_function))
                {
                    vec![
                        "a union with a generic function member has no signature to call: its \
                         type arguments would go unbound; annotate the value with one function \
                         type, or narrow it first"
                            .into(),
                    ]
                } else {
                    self.definition_help(&callee_ty)
                };
                let (message, help) = if super::diagnostics::spells_nullish(&callee_ty) {
                    let fact = format!("the called value has type `{callee_ty}`");
                    (
                        Self::possibly_absent_call_message(&callee_ty),
                        with_fact(fact, help),
                    )
                } else if has_one_generic_function(&callee_ty) {
                    // tsc calls it through the generic member's signature.
                    (format!("cannot call value of type `{callee_ty}`"), help)
                } else {
                    (
                        ts::not_callable(),
                        with_fact(not_callable_reason(&callee_ty), help),
                    )
                };
                self.error_with_narrowing_hint(span, message, help, culprit)?;
                (None, Type::Error)
            }
        };

        // if the callee is a top-level non-generic
        // identifier, fetch the full `Vec<Param>` so we can see
        // per-parameter defaults. Structural function types retain optional
        // arity; omitted arguments use undefined and the callee runs defaults.
        let named_params: Option<Vec<crate::Param>> =
            if let ExprKind::Identifier(ident) = &callee_kind {
                self.lookup_top_function(&ident.name)
                    .and_then(|entry| match &entry.kind {
                        ValueKind::Function {
                            params, generics, ..
                        } if generics.is_empty() => Some(params.clone()),
                        _ => None,
                    })
            } else {
                None
            };
        // variadic shape — `has_rest` lifts the max-args cap
        // and `fixed_count` is the number of leading non-rest params.
        // For named top-level callees we use the resolved `Param`
        // list (which carries defaults too); for any other
        // function-typed callable (arrow stored in a `const`, etc.)
        // we read the rest flag off the lifted `Type::Function`.
        let has_rest = named_params
            .as_ref()
            .is_some_and(|ps| ps.last().is_some_and(|p| p.rest))
            || (named_params.is_none() && callee_has_rest);
        let fixed_count = if let Some(ps) = &named_params {
            ps.iter().take_while(|p| !p.rest).count()
        } else if callee_has_rest {
            param_types
                .as_ref()
                .map_or(0, |t| t.len().saturating_sub(1))
        } else {
            param_types.as_ref().map_or(0, std::vec::Vec::len)
        };
        let (min_args, max_args) = match (&named_params, &param_types) {
            (Some(ps), _) => {
                let max = if has_rest { usize::MAX } else { ps.len() };
                let min = required_parameter_count(ps);
                (min, max)
            }
            (None, Some(ts)) => {
                let min = required_count_of_function_type(ts, callee_optional, callee_has_rest);
                let max = if callee_has_rest {
                    usize::MAX
                } else {
                    ts.len()
                };
                (min, max)
            }
            (None, None) => (0, 0),
        };

        let arity_ok = param_types.is_some() && args.len() >= min_args && args.len() <= max_args;

        if let Some(ref params) = param_types
            && !arity_ok
            && !args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            // When the callee is a bare identifier resolving to a
            // top-level non-generic function, lift the `Function` form
            // (with names from `ValueKind::Function`) instead of the
            // anonymous form. Anything else — closures, function-typed
            // values, fields — falls back to `Anon` since no names
            // exist at that callable.
            let lift_function: Option<(String, Vec<crate::Param>)> =
                if let ExprKind::Identifier(ident) = &callee_kind {
                    named_params
                        .as_ref()
                        .map(|ps| (ident.name.clone(), ps.clone()))
                } else {
                    None
                };
            let lift_doc = lift_function
                .as_ref()
                .and_then(|(n, _)| self.lookup_function_doc(n));
            let help = match &lift_function {
                Some((name, sig_params)) => self.format_signature(SignatureKind::Function {
                    name,
                    predicate: None,
                    generics: &Default::default(),
                    params: sig_params,
                    ret: &ret_ty,
                    doc: lift_doc.as_ref(),
                }),
                None => self.format_signature(SignatureKind::Anon {
                    params,
                    ret: &ret_ty,
                    has_rest,
                    optional: callee_optional,
                }),
            };
            let msg = if has_rest {
                super::diagnostics::argument_count_message(min_args, None, args.len())
            } else {
                super::diagnostics::argument_count_message(min_args, Some(max_args), args.len())
            };
            let mut hints = vec![help];
            if lift_function.is_none() {
                hints.extend(
                    self.render_optional_help(super::type_diff::guard_loss_note(&callee_ty)),
                );
            }
            self.error_with_help(span, msg, hints);
        }

        // trailing args after `fixed_count` are bound to the
        // rest element type. Use it as the per-arg hint so e.g.
        // `sum(1, 2)` against `(...n: number[])` hints each arg as
        // `number`.
        let rest_elem_ty: Option<Type> = if has_rest {
            param_types
                .as_ref()
                .and_then(|tys| tys.get(fixed_count))
                .and_then(Type::rest_element)
                .cloned()
        } else {
            None
        };
        let extra = named_params
            .as_ref()
            .map_or(0, |ps| ps.len().saturating_sub(args.len()));
        let mut typed_args = Vec::with_capacity(args.len() + extra);
        let mut spread_sources = Vec::with_capacity(args.len());
        let mut dynamic_tuple = false;
        let mut invalid_spread = false;
        for &arg_id in &args {
            let i = typed_args.len();
            if (i < fixed_count || !has_rest) && self.ast.call_spread_args.contains(&arg_id) {
                let (source, source_ty) = self.infer_expr(arg_id, None)?;
                if let Type::Tuple(tuple) = source_ty.peel()
                    && !tuple.is_variadic()
                {
                    spread_sources.push(crate::TypedArrayElement::Spread(source));
                    dynamic_tuple = true;
                    typed_args.extend(
                        self.project_checked_tuple_call_spread(
                            source,
                            tuple,
                            param_types
                                .as_deref()
                                .unwrap_or(&[])
                                .get(..fixed_count)
                                .unwrap_or(&[]),
                            rest_elem_ty.as_ref(),
                            i,
                            span,
                        )?,
                    );
                    continue;
                }
                self.error(span, ts::spread_argument_needs_tuple_or_rest());
                invalid_spread = true;
                spread_sources.push(crate::TypedArrayElement::Spread(source));
                typed_args.push(source);
                continue;
            }
            let hint = if i < fixed_count {
                param_types
                    .as_ref()
                    .and_then(|p| p.get(i))
                    .cloned()
                    .map(|ty| {
                        let optional = named_params
                            .as_ref()
                            .and_then(|ps| ps.get(i))
                            .is_some_and(crate::Param::is_omittable);
                        crate::ObjectField::widen_optional(optional, ty)
                    })
            } else {
                rest_elem_ty.clone()
            };
            let typed_id = self.infer_call_argument(
                arg_id,
                hint.as_ref(),
                i >= fixed_count && rest_elem_ty.is_some(),
            )?;
            spread_sources.push(if self.ast.call_spread_args.contains(&arg_id) {
                crate::TypedArrayElement::Spread(typed_id)
            } else {
                crate::TypedArrayElement::Value(typed_id)
            });
            typed_args.push(typed_id);
        }
        let expanded_arity_ok =
            param_types.is_some() && typed_args.len() >= min_args && typed_args.len() <= max_args;
        if !expanded_arity_ok
            && !invalid_spread
            && args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            self.error(
                span,
                super::diagnostics::argument_count_message(
                    min_args,
                    (max_args != usize::MAX).then_some(max_args),
                    typed_args.len(),
                ),
            );
        }
        if expanded_arity_ok && !dynamic_tuple {
            if let Some(ps) = &named_params {
                self.fill_omitted_defaults(ps, typed_args.len(), span, &mut typed_args)?;
            } else {
                for _ in typed_args.len()..fixed_count {
                    typed_args.push(self.synthesize_default_arg(
                        &crate::DefaultValue::Undefined,
                        &Type::Undefined,
                        span,
                    )?);
                }
            }
        }
        if expanded_arity_ok
            && !dynamic_tuple
            && let Some(elem_ty) = rest_elem_ty
        {
            self.pack_rest_tail(fixed_count, elem_ty, span, &mut typed_args)?;
        }
        if expanded_arity_ok && dynamic_tuple {
            let fixed = param_types.as_deref().unwrap_or(&[]);
            let rest = fixed.get(fixed_count).and_then(Type::rest_element);
            if fixed_count == 0 && rest.is_none() {
                let elements = self.materialize_call_elements(&spread_sources)?;
                self.typed_ast.record_authored_arguments(span, elements);
                typed_args.clear();
            } else {
                typed_args = self.collect_call_arguments(
                    &spread_sources,
                    &fixed[..fixed_count],
                    rest,
                    span,
                )?;
            }
        }

        // Static dispatch when the callee is a bare top-level
        // identifier — emit a `Call` with the resolved mangled name
        // so codegen can lower to a direct `call $idx`. Anything else
        // (closure value, field access, etc.) goes through
        // `CallClosure`, which dispatches via `call_ref`.
        let kind = if let ExprKind::Identifier(ident) = &callee_kind
            && let Some(entry) = self.lookup_top_function(&ident.name)
        {
            let mangled = entry.mangled_name.clone();
            let package = entry.package_name.clone();
            let symbol = entry.symbol_name.clone();
            // a direct call to a guard function carries the
            // resolved predicate to its `TypedExprKind::Call` so
            // `predicate_envs` can narrow without re-looking-up the
            // symbol.
            let type_predicate = match &entry.kind {
                ValueKind::Function { type_predicate, .. } => type_predicate.clone().map(Box::new),
                _ => None,
            };
            let target = StaticCallTarget {
                package: &package,
                symbol: &symbol,
                mangled,
            };
            return self.static_call_expr(target, typed_args, type_predicate, &ret_ty, span);
        } else {
            TypedExprKind::CallClosure {
                receiver: None,
                type_args: Vec::new(),
                callee: typed_callee,
                args: typed_args,
            }
        };
        Ok((kind, ret_ty))
    }

    /// `filter`, `find` and `findLast` on an array, given a type guard
    /// `(x) => x is S`, return `S[]` or `S | undefined`, as tsc's overloads do. The
    /// call keeps its declared result type and is wrapped in the cast `as`
    /// would build, so a guard that lies traps instead of reading a wrong type.
    fn narrow_by_callback_predicate(
        &mut self,
        method: &str,
        (kind, ty): (TypedExprKind, Type),
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let callback = match &kind {
            TypedExprKind::MethodCall { args, .. } => args.first().copied(),
            TypedExprKind::GenericMethodCall { args, .. } => args.first().map(|arg| arg.expr),
            _ => None,
        };
        let Some(callback) = callback else {
            return Ok((kind, ty));
        };
        let callback_ty = self
            .typed_ast
            .try_expr(callback)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let Type::Function {
            predicate: Some(predicate),
            ..
        } = callback_ty.peel()
        else {
            return Ok((kind, ty));
        };
        // An assertion or `this` predicate is not a parameter guard: tsc picks
        // the plain overload for it.
        if !predicate.kind.is_guard()
            || !predicate.subject.is_parameter()
            || predicate.parameter_index != 0
        {
            return Ok((kind, ty));
        }
        let guarded = predicate.asserted_type.clone();
        let target_ty = match method {
            "filter" => Type::Array(Box::new(guarded)),
            "find" | "findLast" => Type::union(vec![guarded, Type::Undefined]),
            _ => return Ok((kind, ty)),
        };
        let shape = self.reduce_interfaces_to_shapes(&target_ty);
        let fits = assignable(&ty, &shape, self.resolver());
        let check = (!fits).then(|| Box::new(shape));
        let value = self
            .typed_ast
            .try_push_expr(TypedExpr { kind, span, ty })
            .map_err(crate::typechecker::arena_failure)?;
        Ok((
            TypedExprKind::Cast {
                value,
                target_ty: target_ty.clone(),
                check,
            },
            target_ty,
        ))
    }

    /// Typecheck a method call where neither the interface nor the
    /// method declares any generic parameters. No substitution work
    /// is needed — the sig's params + return type are already
    /// concrete. Just an arity check and a per-arg infer with the
    /// declared param types as hints.
    ///
    /// Anything with substitution work (interface generics like
    /// `Array<T>`, method generics like `map<U>`, or both) routes
    /// to [`infer_generic_method_call`](super::generic) instead.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_method_call(
        &mut self,
        typed_receiver: ExprId,
        iface_mangled: crate::MangledName,
        member: crate::Member,
        sig: MethodSig,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if !sig.overloads.is_empty() {
            return self.infer_overloaded_method_call(
                typed_receiver,
                iface_mangled,
                member,
                sig,
                BTreeMap::new(),
                type_args,
                args,
                None,
                span,
            );
        }
        if !sig.generics.is_empty() {
            return Err(
                super::inference_failure("generic method reached non-generic dispatch")
                    .with_span(span),
            );
        }
        let receiver_ty = self
            .typed_ast
            .try_expr(typed_receiver)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let key = member.key();
        if let Some(targs) = &type_args {
            let help = self.format_signature(SignatureKind::Method {
                receiver_ty: &receiver_ty,
                member: key,
                sig: &sig,
            });
            self.error_with_help(
                span,
                ts::type_argument_count(0, targs.len()),
                vec![
                    format!(
                        "{} is not generic; got {} type argument(s)",
                        key.describe(),
                        targs.len(),
                    ),
                    help,
                ],
            );
        }
        // `typed_args` comes back 1:1 with `sig.params` — omitted
        // defaulted slots synthesized, a variadic tail packed into one
        // array — which is what codegen's fixed-arity wrapper call needs.
        let typed_args = self.bind_param_call_args(
            &sig.params,
            &sig.ret,
            CallLift::Method {
                receiver_ty: &receiver_ty,
                member: key,
                sig: &sig,
            },
            &args,
            span,
        )?;
        // non-generic guard methods (e.g.
        // `Array.isArray(value: unknown): value is unknown[]`)
        // land here. The sig is already concrete — no substitution
        // needed — so the declared predicate carries directly onto
        // the typed node.
        let type_predicate = sig.predicate.map(Box::new);
        // a non-generic sig with an `(ref null $Object)`-
        // shaped param (`TypeVar` / `Unknown` / a `Union(...)` whose
        // members don't share one value-type) needs the same boxing
        // that the `Type::TypeVar` path gets — primitives must be
        // boxed into `$BoxedNumber` / `$BoxedBoolean` before they
        // enter the wrapper. Detect the shape here and emit
        // `GenericMethodCall` with `is_generic: true` for those slots
        // so the codegen at
        // `function_emitter::expr::emit_method_call_with_receiver_on_stack`
        // boxes them. `Union` is conservative — even when every
        // member is already an `$Object` subtype, `emit_box` is a
        // no-op so the extra flag is harmless.
        let needs_box = |t: &Type| -> bool {
            matches!(t.peel(), Type::TypeVar(_) | Type::Unknown) || t.is_boxed_union()
        };
        let any_object_shaped = sig.params.iter().any(|p| needs_box(&p.ty));
        let return_is_object_shaped = needs_box(&sig.ret);
        if any_object_shaped || return_is_object_shaped {
            let generic_args: Vec<crate::GenericArgument> = typed_args
                .iter()
                .zip(sig.params.iter())
                .map(|(&expr, p)| crate::GenericArgument {
                    expr,
                    is_generic: needs_box(&p.ty),
                })
                .collect();
            let return_cast = if return_is_object_shaped {
                Some(sig.ret.clone())
            } else {
                None
            };
            let object_enumeration = iface_mangled == crate::mangle::prelude("ObjectConstructor")
                && (key.is_named("values") || key.is_named("entries"));
            let lists_entries = key.is_named("entries");
            let call = TypedExprKind::GenericMethodCall {
                receiver: typed_receiver,
                iface: iface_mangled,
                member,
                type_args: Vec::new(),
                args: generic_args,
                return_cast,
                type_predicate,
                private_name: None,
            };
            // `Object.values` and `Object.entries` take `obj: unknown`, so
            // they always take this branch.
            if object_enumeration && let Some(&arg) = typed_args.first() {
                return self.type_object_enumeration(call, sig.ret, lists_entries, arg, span);
            }
            return Ok((call, sig.ret));
        }
        Ok((
            TypedExprKind::MethodCall {
                receiver: typed_receiver,
                iface: iface_mangled,
                member,
                args: typed_args,
                type_predicate,
                private_name: None,
            },
            sig.ret,
        ))
    }

    /// build a synthesized typed expression for an omitted
    /// argument from its parameter's resolved [`crate::DefaultValue`].
    /// Used at every call site that takes advantage of a defaulted
    /// parameter — defaults are re-emitted per call (matching JS / TS
    /// semantics, and so a `GlobalConst` default re-reads the const
    /// on every call rather than caching the value).
    ///
    /// `span` is the surrounding call's span — the same anchor the
    /// surrounding `Call`/`MethodCall` carries — so DWARF + diagnostic
    /// mapping point at the call site, not at the original parameter
    /// declaration.
    pub(super) fn synthesize_default_arg(
        &mut self,
        default: &crate::DefaultValue,
        param_ty: &Type,
        span: Span,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        // The primitive arms (`Number`/`String`/`Boolean`) carry the literal's
        // own type, not the parameter's. The call-boundary coercion boxes an
        // argument by comparing its typed-AST type against the parameter slot;
        // typing a bare `f64`/`i32` literal as the wider slot (`unknown`, a
        // union, `T | null`) reads as "already a ref" and skips the box, so the
        // callee sees a primitive in a ref slot. The remaining arms already
        // synthesize a reference value, so they keep the parameter's type.
        let (kind, ty) = match default {
            crate::DefaultValue::Number(n)
            | crate::DefaultValue::OmittedNumber { omitted: n, .. } => {
                (TypedExprKind::Number(*n), Type::Number)
            }
            crate::DefaultValue::String(s) | crate::DefaultValue::OmittedString(s) => {
                (TypedExprKind::String(s.clone()), Type::String)
            }
            crate::DefaultValue::Boolean(b) => (TypedExprKind::Boolean(*b), Type::Boolean),
            crate::DefaultValue::Null => (TypedExprKind::Null, Type::Null),
            crate::DefaultValue::Undefined => (TypedExprKind::Undefined, Type::Undefined),
            crate::DefaultValue::EmptyArray => {
                let element_ty = match param_ty.peel() {
                    Type::Array(t) => (**t).clone(),
                    _ => Type::Error,
                };
                (
                    TypedExprKind::ArrayLiteral {
                        elements: Vec::<crate::TypedArrayElement>::new(),
                        element_ty,
                    },
                    param_ty.clone(),
                )
            }
            crate::DefaultValue::EmptyObject => (
                TypedExprKind::ObjectLiteral {
                    members: Vec::new(),
                    fields: Vec::new(),
                },
                param_ty.clone(),
            ),
            crate::DefaultValue::GlobalConst(_) => {
                // Rejected at signature time — should be unreachable.
                // Mint a `Null` placeholder so downstream emission
                // stays well-formed even if signature validation is
                // ever bypassed.
                (TypedExprKind::Null, Type::Error)
            }
            crate::DefaultValue::EnumVariant {
                enum_mangled,
                variant,
                value,
            } => {
                let variant_ident = Ident {
                    name: variant.clone(),
                    span,
                };
                match value {
                    crate::EnumVariantValue::Number(n) => (
                        TypedExprKind::NumberEnumMember {
                            enum_mangled: enum_mangled.clone(),
                            variant: variant_ident,
                            value: *n,
                        },
                        param_ty.clone(),
                    ),
                    crate::EnumVariantValue::String(s) => (
                        TypedExprKind::StringEnumMember {
                            enum_mangled: enum_mangled.clone(),
                            variant: variant_ident,
                            value: s.clone(),
                        },
                        param_ty.clone(),
                    ),
                }
            }
        };
        self.typed_ast
            .try_push_expr(TypedExpr { kind, span, ty })
            .map_err(crate::typechecker::arena_failure)
    }

    /// Append an argument for each fixed slot past `supplied` that the call
    /// left out. Must run before [`Self::pack_rest_tail`], so
    /// `typed_args[..fixed_count]` is a clean fixed partition and
    /// `[fixed_count..]` is the tail.
    ///
    /// A slot whose default is `None` had its declared default rejected at
    /// signature time — already reported — and still gets a placeholder, so
    /// the surviving defaults keep their own slots instead of sliding left.
    pub(super) fn fill_omitted_defaults(
        &mut self,
        params: &[crate::Param],
        supplied: usize,
        span: Span,
        typed_args: &mut Vec<ExprId>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        let fixed_count = params.iter().take_while(|p| !p.rest).count();
        if supplied >= fixed_count {
            return Ok(());
        }
        for p in &params[supplied..fixed_count] {
            let id = match &p.default {
                Some(default) => self.synthesize_default_arg(default, &p.ty, span)?,
                None if p.optional || p.ty.carries_void() => {
                    self.synthesize_default_arg(&crate::DefaultValue::Undefined, &p.ty, span)?
                }
                None => {
                    return Err(super::inference_failure(
                        "required argument omitted after arity validation",
                    )
                    .with_span(span));
                }
            };
            typed_args.push(id);
        }
        Ok(())
    }

    /// Collapse the trailing arguments past `fixed_count` into the single
    /// array that fills a variadic signature's rest slot, so `typed_args`
    /// lines up 1:1 with the parameter list and codegen emits variadic and
    /// fixed-arity calls identically. An empty tail packs an empty array.
    pub(super) fn pack_rest_tail(
        &mut self,
        fixed_count: usize,
        element_ty: Type,
        span: Span,
        typed_args: &mut Vec<ExprId>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        self.typed_ast.record_rest_packed_call(span);
        // The actual per-arg types ride through as elements; `element_ty`
        // carries the rest's declared element type for downstream consumers
        // (e.g. `PackageDeclaration::from_typed_ast`).
        let mut elements = Vec::new();
        for typed_arg in typed_args.drain(fixed_count..) {
            if self.typed_ast.call_spread_values.contains(&typed_arg) {
                let source_ty = self
                    .typed_ast
                    .try_expr(typed_arg)
                    .map_err(super::arena_failure)?
                    .ty
                    .clone();
                let source = self.materialize_spread_source(typed_arg, &source_ty, span)?;
                elements.push(crate::TypedArrayElement::Spread(source));
            } else {
                elements.push(crate::TypedArrayElement::Value(typed_arg));
            }
        }
        let array_id = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::ArrayLiteral {
                    elements,
                    element_ty: element_ty.clone(),
                },
                span,
                ty: Type::Array(Box::new(element_ty)),
            })
            .map_err(crate::typechecker::arena_failure)?;
        typed_args.push(array_id);
        Ok(())
    }

    /// `new Foo(args)` on a class constructs an instance. On any other value
    /// the callee's type must declare a construct signature `new (…)`, such as
    /// the prelude's `MapConstructor`; the call goes through the method-call
    /// pipeline and lowers to a `TypedExprKind::MethodCall` on
    /// `Member::ConstructSignature`, so codegen sees no separate `New` node.
    fn infer_new(
        &mut self,
        callee: ExprId,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // `new ClassName(args)` — the callee names a class type. Construct an
        // instance: check the constructor args, result is the class instance
        // type. (Codegen of `new` is SUB-483; this is typecheck-only.)
        if let ExprKind::Identifier(ident) = &self
            .ast
            .try_expr(callee)
            .map_err(super::arena_failure)?
            .kind
            .clone()
            && let Some((class_mangled, ctor_params, class_generics)) = self
                .lookup_named_type(&ident.name)
                .and_then(|s| match &s.kind {
                    crate::TypeKind::Class {
                        constructor,
                        generics,
                        ..
                    } => Some((
                        s.mangled_name.clone(),
                        constructor.clone(),
                        generics.clone(),
                    )),
                    _ => None,
                })
        {
            if self.reject_private_constructor(&class_mangled, ConstructorUse::New, span) {
                // The parameters are private too: type the arguments on their
                // own rather than report how they miss a hidden signature.
                for annotation in type_args.iter().flatten() {
                    self.resolve_type(annotation)?;
                }
                for arg in args {
                    self.infer_expr(arg, None)?;
                }
                return Ok((TypedExprKind::Null, Type::Error));
            }
            let package = self.type_package(&ident.name);
            let ctor_mangled = crate::mangle::extend(&class_mangled, "constructor");
            // Generic class: the constructor is a receiver-less generic call —
            // explicit type args, expected-type seeding, and inference from the
            // ctor arguments all ride the shared generic-call core, lowering to
            // `GenericCall` on `<Class>#constructor`.
            if !class_generics.is_empty() {
                let ret = Type::class_ref(
                    package,
                    ident.name.clone(),
                    class_mangled,
                    class_generics
                        .iter()
                        .map(|g| Type::TypeVar(g.clone()))
                        .collect(),
                );
                let (kind, ty) = self.infer_generic_call(
                    ident.clone(),
                    class_generics,
                    ctor_params,
                    ret,
                    ctor_mangled,
                    None,
                    type_args,
                    args,
                    expected,
                    span,
                    super::generic::GenericCallee::Constructor,
                )?;
                // Written type arguments are screened in `resolve_type`;
                // inferred ones arrive here, and a `never` argument has no value
                // representation to erase into.
                if let Type::ClassRef { args: solved, .. } = ty.peel()
                    && let Some(offender) = solved
                        .iter()
                        .find_map(super::value_operand::valueless_within_type_argument)
                {
                    let offender = offender.clone();
                    self.error_with_help(
                        span,
                        format!(
                            "cannot infer a type argument of `{offender}` for class `{}`",
                            ident.name
                        ),
                        vec![format!(
                            "`{offender}` carries no value — pass an argument with a value \
                             type, or give an explicit type argument: `new {}<…>(…)`",
                            ident.name
                        )],
                    );
                    return Ok((kind, Type::Error));
                }
                return Ok((kind, ty));
            }
            let class_ty = Type::class_ref(package, ident.name.clone(), class_mangled, Vec::new());
            if type_args.is_some() {
                self.error_with_help(
                    span,
                    ts::type_argument_count(0, type_args.as_ref().map_or(0, Vec::len)),
                    vec![format!(
                        "class `{}` is not generic; remove the type arguments",
                        ident.name
                    )],
                );
            }
            let typed_args = self.bind_param_call_args(
                &ctor_params,
                &class_ty,
                CallLift::Constructor {
                    class_ty: &class_ty,
                },
                &args,
                span,
            )?;
            // `new Foo(args)` lowers to a call of the synthesized constructor
            // function (codegen emits it; same-package only in SUB-483).
            return Ok((
                TypedExprKind::Call {
                    mangled: ctor_mangled,
                    args: typed_args,
                    type_predicate: None,
                },
                class_ty,
            ));
        }
        let (typed_callee, callee_ty) = self.infer_expr(callee, None)?;
        if matches!(callee_ty, Type::Error) {
            return Ok((TypedExprKind::Null, Type::Error));
        }
        let Some((sig, interface_bindings, iface_mangled, _dispatch)) =
            self.find_construct_signature(&callee_ty)
        else {
            // Probe for a constructor by convention: if `<Type>` is
            // also bound as a top-level value (the prelude registers
            // `Uint8Array` / `TextEncoder` / etc. this way), point at
            // it — the LLM probably wanted `new <Type>(...)` rather
            // than `new <instance>(...)`.
            let mut help: Vec<String> = Vec::new();
            if let Some((_, _, iface_name, _)) = callee_ty.interface_routing()
                && let Some(entry) = self.top_symbols.get(iface_name)
                && let crate::ValueKind::Const {
                    ty:
                        Type::InterfaceRef {
                            name: ctor_iface, ..
                        },
                    ..
                } = &entry.kind
                && self.lookup_named_type(ctor_iface).is_some_and(|s| {
                    matches!(
                        &s.kind,
                        crate::TypeKind::Interface {
                            construct: Some(_),
                            ..
                        }
                    )
                })
            {
                help.push(format!(
                    "did you mean `new {iface_name}(...)`? `{iface_name}` (the constructor) declares a construct signature, but `{iface_name}` instances don't.",
                ));
            }
            help.push(self.format_definition(&callee_ty));
            self.error_with_help(
                span,
                ts::not_constructable(),
                with_fact(ts::no_construct_signatures(&callee_ty), help),
            );
            return Ok((TypedExprKind::Null, Type::Error));
        };
        // The dispatch mode (Static vs Direct) only changes whether the
        // receiver is pushed or dropped at the call site, a decision that
        // lives in `emit_method_call`.
        self.infer_found_method_call(
            typed_callee,
            &callee_ty,
            (sig, interface_bindings, iface_mangled, _dispatch),
            MethodCallSite {
                member: crate::Member::ConstructSignature(span),
                type_args,
                args,
                expected,
                span,
            },
        )
    }

    /// Build a statically-dispatched call node. A function from a virtual package
    /// (`@mcp/<server>` or `@tools`, recognized by the package's `virtual_dispatch`)
    /// becomes a [`TypedExprKind::VirtualCall`]; everything else
    /// is a plain [`TypedExprKind::Call`]. Routing every call/import form
    /// (`ns.tool()`, named-import `tool()`, namespace-symbol calls) through here is
    /// what keeps MCP recognition syntax-independent — and out of codegen.
    pub(super) fn static_call_expr(
        &mut self,
        target: StaticCallTarget<'_>,
        args: Vec<ExprId>,
        type_predicate: Option<Box<crate::TypePredicate>>,
        ret: &Type,
        span: Span,
    ) -> Result<(TypedExprKind, Type), crate::compiler_error::CompilerFailure> {
        Ok({
            if let Some(dispatch) = self
                .packages_by_name
                .get(target.package)
                .and_then(|defs| defs.virtual_dispatch.clone())
            {
                let package = dispatch.package_name();
                let virtual_call = TypedExprKind::VirtualCall {
                    target: dispatch,
                    tool: target.symbol.to_string(),
                    args: args.clone(),
                };
                if matches!(ret.peel(), Type::Unknown) {
                    return Ok((virtual_call, Type::Unknown));
                }

                return Ok(match self.checked_cast_around(virtual_call, ret, span)? {
                    Ok(checked) => checked,
                    Err(reason) => {
                        self.error_with_help(
                            span,
                            format!(
                                "{package}.{} return type `{ret}` is not runtime-verifiable: {reason}",
                                target.symbol
                            ),
                            vec![
                            "declare the tool return as `unknown`, or use a return schema whose \
                             generated type is supported by `as` validation"
                                .to_string(),
                        ],
                        );
                        (TypedExprKind::Null, Type::Error)
                    }
                });
            }
            (
                TypedExprKind::Call {
                    mangled: target.mangled,
                    args,
                    type_predicate,
                },
                ret.clone(),
            )
        })
    }

    /// The gate of a checked host call (`session.get<T>`, `llm.call<T>`,
    /// …; [`crate::stdlib::checked_call::checked_call`]):
    /// whether `T` is a type the host's descriptor check can verify and, for
    /// a call that sends a JSON Schema, one a request can carry. The host
    /// tests what it hands back against the descriptor's predicate — the same
    /// structural test `x as T` gets — and throws a catchable `TypeError` on a
    /// mismatch; codegen emits the schema. What neither can do is rejected
    /// here.
    ///
    /// `target_ty` is the instantiated `T`. `type_args_written` separates an
    /// explicit `<unknown>` from a call whose `T` defaulted to `unknown`,
    /// which is an unchecked read where the call allows one. `Err(())` means
    /// a diagnostic was reported (or deliberately suppressed) and the call is
    /// an error.
    pub(super) fn checked_call_gate(
        &mut self,
        checked: &crate::stdlib::checked_call::CheckedCall,
        target_ty: &Type,
        type_args_written: bool,
        span: Span,
    ) -> Result<(), ()> {
        let crate::stdlib::checked_call::CheckedCall {
            callee,
            example,
            alternative,
            answerer,
            ..
        } = checked;
        // An `unknown` target admits every value, so its descriptor accepts
        // everything. As a predicate call's *default* that is the honest
        // reading — an unchecked read. Written out, or for a schema call,
        // whose text form is the unchecked reading, it asks for a check that
        // cannot exist.
        if matches!(target_ty.peel(), Type::Unknown) {
            if !type_args_written && !checked.sends_schema() {
                return Ok(());
            }
            let schema = match answerer {
                Some(answerer) => format!(
                    " and its JSON Schema could only be `{{}}`, which constrains {answerer} to \
                     nothing"
                ),
                None => String::new(),
            };
            self.checked_call_error(
                type_args_written,
                target_ty,
                span,
                format!(
                    "`{callee}<unknown>` would not verify anything: `unknown` admits every \
                     value, so no runtime check is possible{schema}"
                ),
                vec![format!(
                    "name the shape you expect — `{example}` — or {alternative}."
                )],
            );
            return Err(());
        }

        // A bare type parameter of the calling generic forwards the caller's
        // descriptor: the caller named the type, and its descriptor carries
        // the predicate and, when the type has one, the schema. Whether it
        // has one is known only there, so a forwarded type without one is
        // the host's catchable `TypeError`, not a diagnostic here.
        if is_type_parameter_position(target_ty) {
            return Ok(());
        }
        // `keyof T`, `T[K]` and a utility over `T` need `T`'s structure, which
        // its descriptor's predicate does not carry (SUB-2152).
        if contains_type_operator(target_ty) {
            self.checked_call_error(
                type_args_written,
                target_ty,
                span,
                format!(
                    "`{callee}<{target_ty}>` cannot be checked at run time: `{target_ty}` \
                     computes a type from a type parameter, whose descriptor carries only a \
                     predicate"
                ),
                vec![format!(
                    "pass the type parameter itself (`{callee}<T>`), call it at a concrete \
                     type — `{example}` — or {alternative}."
                )],
            );
            return Err(());
        }
        // A type built from a type parameter (`T[]`, `{ item: T }`) gets a
        // descriptor assembled here, whose predicate tests through the
        // caller's. That is enough for a call that only checks; a schema
        // cannot be described where `T` is unknown.
        if super::utility_types::holds_type_parameter(target_ty) {
            if !checked.sends_schema() {
                return Ok(());
            }
            self.checked_call_error(
                type_args_written,
                target_ty,
                span,
                format!(
                    "`{callee}<{target_ty}>` cannot send a JSON Schema: `{target_ty}` is \
                     built from a type parameter, and its schema would only be known where \
                     the parameter is"
                ),
                vec![format!(
                    "pass the type parameter itself (`{callee}<T>`) and let the caller \
                     name the whole type, call it at a concrete type — `{example}` — or \
                     {alternative}."
                )],
            );
            return Err(());
        }

        // The schema gate runs before the cast gate, because it is strictly
        // narrower (KTD5) *and* its rejections name the offending field. A
        // recursive type fails both; the schema reason points at the field
        // that closes the cycle, which is the one the author has to change.
        // `Function`, `bigint`, `Uint8Array` and `unknown` are castable and
        // have no schema, so a type that cleared only the cast gate would
        // reach the answerer as a schema that constrained nothing.
        if let Some(answerer) = answerer {
            match self.json_schema_for(target_ty) {
                Ok(schema) if schema.len() > crate::stdlib::json_schema::MAX_SCHEMA_BYTES => {
                    self.checked_call_error(
                        type_args_written,
                        target_ty,
                        span,
                        format!(
                            "`{callee}<{target_ty}>` has a JSON Schema of {} bytes, more than \
                             the {} a request may carry",
                            schema.len(),
                            crate::stdlib::json_schema::MAX_SCHEMA_BYTES
                        ),
                        vec![format!(
                            "name a smaller shape — `{example}` — or {alternative}."
                        )],
                    );
                    return Err(());
                }
                Ok(_) => {}
                Err(reject) => {
                    // A `Type::Error` already reported its own diagnostic; a
                    // second one here would blame the same mistake twice.
                    if !reject.cascading {
                        self.checked_call_error(
                            type_args_written,
                            target_ty,
                            span,
                            format!(
                                "`{callee}<{target_ty}>` has no JSON Schema: {}",
                                reject.describe()
                            ),
                            vec![format!(
                                "the schema sent to {answerer} is fully inlined and carries \
                                 no `$ref`, so every field must be an object, array, tuple, \
                                 union, enum, or primitive shape. Replace that field with one \
                                 — a `string` for bytes or a big number, a named shape in \
                                 place of `unknown` — or {alternative}."
                            )],
                        );
                    }
                    return Err(());
                }
            }
        }

        // The cast gate: the descriptor's predicate, which the host runs, is
        // the structural test the cast gate admits.
        let shape = self.reduce_cast_target(target_ty);
        let Some(reason) = unsupported_cast_target_reason(&shape, self.resolver(), &mut Vec::new())
        else {
            return Ok(());
        };
        self.cast_gate_rejection(checked, target_ty, type_args_written, reason, span);
        Err(())
    }

    /// The diagnostic for a checked call whose `T` the runtime cannot test,
    /// worded as the cast gate words it.
    fn cast_gate_rejection(
        &mut self,
        checked: &crate::stdlib::checked_call::CheckedCall,
        target_ty: &Type,
        type_args_written: bool,
        reason: &'static str,
        span: Span,
    ) {
        let crate::stdlib::checked_call::CheckedCall {
            callee,
            example,
            checks,
            alternative,
            ..
        } = checked;
        let help = cast_gate_help(
            reason,
            format!(
                "`{callee}` checks {checks} against its type argument, so that argument \
                 must be one the runtime can test: an object, array, tuple, union, or \
                 primitive shape. Call it at a concrete type instead of `{target_ty}` — \
                 `{example}` — or {alternative}."
            ),
        );
        self.checked_call_error(
            type_args_written,
            target_ty,
            span,
            format!("`{callee}<{target_ty}>` cannot be verified at runtime: {reason}"),
            help,
        );
    }

    /// Report a checked call's gate rejection. When no type argument is
    /// written, the expected type supplied `T`, so the diagnostic names a
    /// type the program never wrote as one: say where it came from.
    fn checked_call_error(
        &mut self,
        type_args_written: bool,
        target_ty: &Type,
        span: Span,
        message: String,
        mut help: Vec<String>,
    ) {
        if !type_args_written {
            help.push(format!(
                "no type argument is written, so the expected type supplies \
                 `{target_ty}`: change the type the result is assigned, returned or \
                 passed to, or write the type argument."
            ));
        }
        self.error_with_help(span, message, help);
    }

    /// The inlined JSON Schema for `target_ty`, for the gate to judge: whether
    /// it exists (a rejection names the field that has none) and how large it
    /// is. Codegen emits the schema a descriptor carries
    /// (`codegen::descriptor_schema`).
    ///
    /// Reduces interfaces to their structural shapes first, since a schema
    /// describes fields, not names; the cast gate that also runs rejects what
    /// a check can't verify, such as a host-backed interface. It resolves
    /// alias back-edges through the type namespace — without that expander
    /// every `AliasRef` survives the walk and is rejected as unresolvable.
    fn json_schema_for(
        &mut self,
        target_ty: &Type,
    ) -> Result<String, crate::typechecker::json_schema::SchemaReject> {
        let shape = self.reduce_interfaces_to_shapes(target_ty);
        let types = self.resolver();
        let expand = |ty: &Type| assignable::expand_alias_ref(ty, types);
        let value = crate::typechecker::json_schema::json_schema_with(&shape, &expand)?;
        Ok(value.to_string())
    }

    /// Wrap the call of an MCP tool with a declared return type in the
    /// runtime-checked cast that verifies its result is really a `target_ty`
    /// (see [`Self::checked_call`]). `Err` carries the reason `target_ty`
    /// cannot be verified; the caller words its own diagnostic around it.
    fn checked_cast_around(
        &mut self,
        call: TypedExprKind,
        target_ty: &Type,
        span: Span,
    ) -> Result<Result<(TypedExprKind, Type), &'static str>, CompilerFailure> {
        let shape = self.reduce_cast_target(target_ty);
        if let Some(reason) =
            unsupported_cast_target_reason(&shape, self.resolver(), &mut Vec::new())
        {
            return Ok(Err(reason));
        }
        Ok(Ok(self.checked_call(
            call,
            Type::Unknown,
            target_ty,
            shape,
            span,
        )?))
    }

    /// Push `call`, typed `call_ty`, and wrap it in the `Cast` that checks at
    /// run time that its result matches `check`, a reduced shape of
    /// `target_ty` that `unsupported_cast_target_reason` accepts. `call_ty` is
    /// the type the host promises, such as `unknown`, so nothing downstream
    /// believes `target_ty` before the check runs.
    ///
    /// This is the soundness-critical construction behind every "the host
    /// handed us data, prove it matches" call the guest verifies, such as an
    /// MCP tool's result or `Object.values`, so each goes through here rather
    /// than building the `Cast` itself.
    pub(super) fn checked_call(
        &mut self,
        call: TypedExprKind,
        call_ty: Type,
        target_ty: &Type,
        check: Type,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        self.record_runtime_type_test(&check)?;
        let value = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: call,
                span,
                ty: call_ty,
            })
            .map_err(crate::typechecker::arena_failure)?;
        Ok((
            TypedExprKind::Cast {
                value,
                target_ty: target_ty.clone(),
                check: Some(Box::new(check)),
            },
            target_ty.clone(),
        ))
    }

    /// The shape `value as target_ty` checks at run time: interfaces reduced
    /// to their object shapes and enums to their members. `Err` carries the
    /// reason the runtime can't check a `target_ty`.
    pub(super) fn as_check_shape(&self, target_ty: &Type) -> Result<Type, &'static str> {
        let shape = self.reduce_enums_to_members(&self.reduce_cast_target(target_ty));
        match unsupported_cast_target_reason(&shape, self.resolver(), &mut Vec::new()) {
            Some(reason) => Err(reason),
            None => Ok(shape),
        }
    }

    /// Records how the argument of `declaration`'s valid `finalizer` is
    /// checked at runtime: as `value as T` checks it. A `T` the runtime cannot
    /// check is an error at the finalizer.
    pub(super) fn record_finalizer_argument(
        &mut self,
        declaration: &crate::PackageDeclaration,
    ) -> Result<(), CompilerFailure> {
        let Some(symbol) = declaration.values.get("finalizer") else {
            return Ok(());
        };
        let Some(ty) = crate::typechecker::rules::finalizers::value_type(&symbol.kind) else {
            return Ok(());
        };
        let check = match self.as_check_shape(ty) {
            Ok(check) => check,
            Err(reason) => {
                self.error_with_help(
                    symbol.declaration_span,
                    format!("finalizer value type `{ty}` cannot be verified at runtime: {reason}"),
                    cast_gate_help(
                        reason,
                        "cleanup checks the stored value against this type as `value as T` \
                     checks it, so `T` must be a type `as` accepts"
                            .into(),
                    ),
                );
                return Ok(());
            }
        };
        // Every expression records a runtime test for its type when it is
        // pushed; this argument has no expression, so record both the declared
        // type and its reduced cast-check shape here.
        self.record_runtime_type_test(ty)?;
        self.record_runtime_type_test(&check)?;
        self.typed_ast.finalizer_argument = Some(crate::FinalizerArgumentCheck {
            target: ty.clone(),
            check,
        });
        Ok(())
    }

    /// Records how a `@functions/<name>` module's exported `run` function
    /// validates incoming JSON arguments and encodes its return value for host
    /// `invoke`. Non-castable parameter types are recorded rather than rejected
    /// so guest `@functions` callers can still pass non-JSON values directly.
    pub(super) fn record_function_invoke(
        &mut self,
        declaration: &crate::PackageDeclaration,
    ) -> Result<(), CompilerFailure> {
        if !declaration
            .package_name
            .starts_with(crate::functions::FUNCTIONS_MODULE_PREFIX)
        {
            return Ok(());
        }
        let Some(symbol) = declaration.values.get("run") else {
            return Ok(());
        };
        let ValueKind::Function {
            generics,
            params,
            ret,
            ..
        } = &symbol.kind
        else {
            return Ok(());
        };
        if !generics.is_empty() {
            return Ok(());
        }
        let mut arguments = Vec::with_capacity(params.len());
        for param in params {
            let check = if crate::runtime::json::from_json_function(&param.ty).is_some() {
                Ok(param.ty.clone())
            } else {
                self.as_check_shape(&param.ty)
            };
            match check {
                Ok(check) => {
                    self.record_runtime_type_test(&param.ty)?;
                    self.record_runtime_type_test(&check)?;
                    arguments.push(crate::FunctionArgumentCheck::Checked(Box::new(
                        crate::FinalizerArgumentCheck {
                            target: param.ty.clone(),
                            check,
                        },
                    )));
                }
                Err(reason) => {
                    arguments.push(crate::FunctionArgumentCheck::Uncastable {
                        reason: reason.to_string(),
                    });
                }
            }
        }
        self.typed_ast.function_invoke = Some(crate::FunctionInvokePlan {
            arguments,
            return_type: ret.clone(),
        });
        Ok(())
    }

    /// dispatch a `<ns>.<member>(args)` call where `<ns>` is
    /// a namespace-imported package. Lifts the member's
    /// package-export mangled name into a static call (or `VirtualCall` for
    /// `@mcp/<server>` packages). Argument binding — arity, optional/
    /// default fill-in, rest packing, and generic inference — mirrors the
    /// bare-identifier static-call path (generic calls literally route
    /// through `infer_generic_call`) so `ns.fn(...)` and the named-import
    /// `fn(...)` form bind identically (spec §2.4).
    #[allow(clippy::too_many_arguments)]
    fn infer_namespace_call(
        &mut self,
        package_name: String,
        sym: ValueSymbol,
        recv_ident: &Ident,
        member: &Ident,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let ValueKind::Function {
            overloads,
            generics,
            params,
            ret,
            type_predicate,
            ..
        } = &sym.kind
        else {
            self.error_with_help(
                span,
                ts::not_callable(),
                vec![format!(
                    "`{}.{}` is not callable",
                    recv_ident.name, member.name,
                )],
            );
            return Ok((
                TypedExprKind::Call {
                    mangled: sym.mangled_name.clone(),
                    args: Vec::new(),
                    type_predicate: None,
                },
                Type::Error,
            ));
        };
        let display = format!("{}.{}", recv_ident.name, member.name);
        if !overloads.is_empty()
            && let Some(candidates) = sym.kind.function_signatures()
        {
            let target = StaticCallTarget {
                package: &package_name,
                symbol: &member.name,
                mangled: sym.mangled_name.clone(),
            };
            return self.infer_overloaded_function_call(
                &display,
                member.span,
                target,
                candidates,
                type_args,
                args,
                expected,
                span,
            );
        }
        // Generic functions take the same explicit-args + bidirectional +
        // arg-walk pipeline as bare-identifier generic calls, threaded with
        // the package-export mangled name.
        if !generics.is_empty() {
            let callee_ident = Ident {
                name: display,
                span: member.span,
            };
            return self.infer_generic_call(
                callee_ident,
                generics.clone(),
                params.clone(),
                ret.clone(),
                sym.mangled_name.clone(),
                type_predicate.clone(),
                type_args,
                args,
                expected,
                span,
                super::generic::GenericCallee::Function,
            );
        }
        if let Some(targs) = &type_args {
            self.error(span, ts::type_argument_count(0, targs.len()));
        }
        let typed_args = self.bind_param_call_args(
            params,
            ret,
            CallLift::Function { name: &display },
            &args,
            span,
        )?;
        let type_predicate = type_predicate.clone().map(Box::new);
        let target = StaticCallTarget {
            package: &package_name,
            symbol: &member.name,
            mangled: sym.mangled_name.clone(),
        };
        self.static_call_expr(target, typed_args, type_predicate, ret, span)
    }

    /// `ClassName.member(args)` — dispatch a static method as a direct `Call`
    /// on the defining class's `Class#static#name` key (inheritance is resolved
    /// here, so `B.f()` calls `A#static#f`), call a function-typed static field
    /// through `CallClosure`, or diagnose the miss.
    #[allow(clippy::too_many_arguments)]
    fn infer_class_static_call(
        &mut self,
        class_name: String,
        class_mangled: crate::MangledName,
        member: Ident,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        args: Vec<ExprId>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        use super::classes::StaticResolution;
        let display = format!("{class_name}.{}", member.name);
        Ok(
            match self.class_static_in_chain(&class_mangled, &member.name) {
                Some((StaticResolution::Method(sig, vis), owner)) => {
                    self.check_static_privacy(vis, &owner, &class_name, &member);
                    let mangled = crate::mangle::static_member(&owner, &member.name);
                    if !sig.generics.is_empty() {
                        let callee_ident = Ident {
                            name: display,
                            span: member.span,
                        };
                        return self.infer_generic_call(
                            callee_ident,
                            sig.generics.clone(),
                            sig.params.clone(),
                            sig.ret.clone(),
                            mangled,
                            sig.predicate.clone(),
                            type_args,
                            args,
                            expected,
                            span,
                            super::generic::GenericCallee::Function,
                        );
                    }
                    if let Some(targs) = &type_args {
                        self.error(span, ts::type_argument_count(0, targs.len()));
                    }
                    let typed_args = self.bind_param_call_args(
                        &sig.params,
                        &sig.ret,
                        CallLift::Function { name: &display },
                        &args,
                        span,
                    )?;
                    (
                        TypedExprKind::Call {
                            mangled,
                            args: typed_args,
                            type_predicate: sig.predicate.clone().map(Box::new),
                        },
                        sig.ret.clone(),
                    )
                }
                Some((StaticResolution::Field(field), owner)) => {
                    self.check_static_privacy(field.visibility, &owner, &class_name, &member);
                    let target_class = self.inherited_static_field_target_class(
                        &class_mangled,
                        &owner,
                        &member.name,
                        &field.ty,
                        field.readonly,
                    );
                    let mangled = crate::mangle::static_member(&target_class, &member.name);
                    self.note_rebindable_static(&field, &target_class, &member.name);
                    let Type::Function {
                        params,
                        ret,
                        has_rest,
                        ..
                    } = field.ty.peel().clone()
                    else {
                        self.error_with_help(
                            span,
                            ts::not_callable(),
                            vec![format!("`{display}` is not callable")],
                        );
                        self.walk_rejected_call_args(&args)?;
                        return Ok((TypedExprKind::Null, Type::Error));
                    };
                    let callee = self
                        .typed_ast
                        .try_push_expr(TypedExpr {
                            kind: TypedExprKind::GlobalRef {
                                mangled,
                                name: member.clone(),
                            },
                            span: member.span,
                            ty: field.ty.clone(),
                        })
                        .map_err(crate::typechecker::arena_failure)?;
                    // A static field of a generic function type: its type
                    // arguments are inferred and passed as for any generic
                    // function value.
                    if let Some(signature) = generic_value_signature(&field.ty) {
                        return self.infer_generic_value_call(
                            member.clone(),
                            callee,
                            signature,
                            CallSiteArgs {
                                type_args,
                                args,
                                expected,
                                span,
                            },
                        );
                    }
                    let typed_args = self.bind_fn_type_call_args(
                        &params,
                        &ret,
                        has_rest,
                        CallLift::Anon { ty: &field.ty },
                        &args,
                        span,
                    )?;
                    (
                        TypedExprKind::CallClosure {
                            receiver: None,
                            type_args: Vec::new(),
                            callee,
                            args: typed_args,
                        },
                        (*ret).clone(),
                    )
                }
                None => {
                    self.report_missing_static(&class_name, &class_mangled, &member);
                    self.walk_rejected_call_args(&args)?;
                    (TypedExprKind::Null, Type::Error)
                }
            },
        )
    }

    /// Has the expression being inferred record `class` as the class it names
    /// when `class` inherits its static `member` rather than declaring it.
    fn note_inherited_static_receiver(&mut self, class: &crate::MangledName, member: &str) {
        let inherits = self
            .class_static_in_chain(class, member)
            .is_some_and(|(_, owner)| owner != *class);
        if inherits {
            self.pending_static_receiver = Some(class.clone());
        }
    }

    /// `ClassName.member` in non-call position: a static field reads the backing
    /// module global; a static method becomes a `FunctionRef` value, of a
    /// generic function type when the method is generic.
    fn infer_class_static_access(
        &mut self,
        class_name: String,
        class_mangled: crate::MangledName,
        member: Ident,
    ) -> (TypedExprKind, Type) {
        use super::classes::StaticResolution;
        match self.class_static_in_chain(&class_mangled, &member.name) {
            Some((StaticResolution::Method(sig, vis), owner)) => {
                self.check_static_privacy(vis, &owner, &class_name, &member);
                let mangled = crate::mangle::static_member(&owner, &member.name);
                let ty = Type::Function {
                    generics: Default::default(),
                    params: sig.params.iter().map(callable_parameter_type).collect(),
                    ret: Box::new(sig.ret.clone()),
                    predicate: None,
                    has_rest: sig.params.last().is_some_and(|p| p.rest),
                    optional: crate::package_declaration::optional_parameter_count(&sig.params),
                };
                let ty = self.with_function_generics(ty, &sig.generics);
                (
                    TypedExprKind::FunctionRef {
                        mangled,
                        name: member,
                    },
                    ty,
                )
            }
            Some((StaticResolution::Field(field), owner)) => {
                self.check_static_privacy(field.visibility, &owner, &class_name, &member);
                let target_class = self.inherited_static_field_target_class(
                    &class_mangled,
                    &owner,
                    &member.name,
                    &field.ty,
                    field.readonly,
                );
                let mangled = crate::mangle::static_member(&target_class, &member.name);
                self.note_rebindable_static(&field, &target_class, &member.name);
                (
                    TypedExprKind::GlobalRef {
                        mangled,
                        name: member,
                    },
                    field.ty,
                )
            }
            None => {
                self.report_missing_static(&class_name, &class_mangled, &member);
                (TypedExprKind::Null, Type::Error)
            }
        }
    }

    /// A `private` constructor is callable, and its class extendable, only in the
    /// module that declares the class (spec §2.2's module-scoped privacy). Reports
    /// a use from another module, and says whether it did.
    pub(super) fn reject_private_constructor(
        &mut self,
        class: &crate::MangledName,
        usage: ConstructorUse,
        span: Span,
    ) -> bool {
        let Some(sym) = self.types.lookup_by_mangled(class) else {
            return false;
        };
        let crate::TypeKind::Class {
            constructor_visibility: crate::Visibility::Private,
            ..
        } = sym.kind
        else {
            return false;
        };
        if self.local_class_mangles.contains(class) {
            return false;
        }
        // The declared name: the symbol table keys a class by its local names,
        // import aliases included.
        let name = class
            .as_str()
            .rsplit_once(crate::mangle::SEP)
            .map_or(class.as_str(), |(_, name)| name)
            .to_string();
        let help = match usage {
            ConstructorUse::New => format!(
                "only `{name}`'s own module can call it; use what that module exports to \
                 create one, such as a static method"
            ),
            ConstructorUse::Extend => {
                format!("only a class in `{name}`'s own module can extend it")
            }
        };
        self.error_with_help(
            span,
            match usage {
                ConstructorUse::New => ts::constructor_is_private(&name),
                ConstructorUse::Extend => ts::cannot_extend_private_constructor(&name),
            },
            vec![help],
        );
        true
    }

    pub(super) fn check_static_privacy(
        &mut self,
        vis: crate::Visibility,
        owner: &crate::MangledName,
        class_name: &str,
        member: &Ident,
    ) {
        if vis == crate::Visibility::Private && !self.local_class_mangles.contains(owner) {
            self.error_with_help(
                member.span,
                ts::property_is_private(&member.name, class_name),
                vec![
                    "private statics are visible only in the module that declares the class"
                        .to_string(),
                ],
            );
        }
    }

    /// Chooses which class's static global slot backs a static field read, call,
    /// or write: `readonly` fields share `owner`'s global; mutable fields use
    /// `class_mangled`'s own slot so subclass writes don't mutate the base.
    /// If `class_mangled` (or its first imported ancestor along the local
    /// `extends` chain) is an imported subclass whose owning package was
    /// compiled without an exported, type-compatible `<imported>#static#<member>`
    /// slot, fall back to `owner` so inference never targets or links a missing
    /// or mismatched foreign global.
    pub(super) fn inherited_static_field_target_class(
        &self,
        class_mangled: &crate::MangledName,
        owner: &crate::MangledName,
        member: &str,
        field_ty: &Type,
        readonly: bool,
    ) -> crate::MangledName {
        if readonly || class_mangled == owner {
            return owner.clone();
        }
        let mut cursor = class_mangled.clone();
        let mut visited = std::collections::BTreeSet::new();
        while visited.insert(cursor.clone()) {
            if cursor == *owner {
                return class_mangled.clone();
            }
            if !self.local_class_mangles.contains(&cursor)
                && crate::mangle::package_of(&cursor).as_deref().unwrap_or("") != self.package_name
            {
                return if self.imported_static_global_missing(&cursor, member, field_ty) {
                    owner.clone()
                } else {
                    class_mangled.clone()
                };
            }
            let Some(sym) = self.class_by_mangled(&cursor) else {
                break;
            };
            let crate::TypeKind::Class {
                extends: Some(extends),
                ..
            } = &sym.kind
            else {
                break;
            };
            cursor = extends.parent.clone();
        }
        class_mangled.clone()
    }

    /// Whether an imported subclass's owning package was compiled without an
    /// exported, type-compatible `imported_class#static#member` + `#own` slot
    /// (for example, because an unexported intermediate ancestor shadowed the
    /// member with a `readonly`, `private`, method, or differently-typed
    /// declaration).
    fn imported_static_global_missing(
        &self,
        imported_class: &crate::MangledName,
        member: &str,
        field_ty: &Type,
    ) -> bool {
        let sub_mangled = crate::mangle::static_member(imported_class, member);
        let own_flag = crate::codegen::inherited_static_own_flag(&sub_mangled);
        self.packages_by_name
            .values()
            .chain(self.type_only_packages.values())
            .find(|pkg| crate::codegen::is_owning_declaration(pkg, imported_class))
            .is_some_and(|pkg| {
                let compiled = !pkg.runtime_globals.is_empty() || !pkg.runtime_functions.is_empty();
                if !compiled {
                    return false;
                }
                let Some(runtime_ty) = pkg.runtime_globals.get(&sub_mangled) else {
                    return true;
                };
                if !pkg.runtime_globals.contains_key(&own_flag) {
                    return true;
                }
                !matches!(runtime_ty, Type::Unknown) && runtime_ty.lowered() != field_ty.lowered()
            })
    }

    /// Records a mutable static field as rebindable on `class` (which may be a
    /// subclass inheriting the field from an ancestor or an imported class).
    pub(super) fn note_rebindable_static(
        &mut self,
        field: &crate::FieldSig,
        class: &crate::MangledName,
        member: &str,
    ) {
        if field.readonly {
            return;
        }
        let shown = self.class_by_mangled(class).map_or_else(
            || member.to_string(),
            |sym| format!("{}.{member}", sym.name),
        );
        self.typed_ast
            .rebindable_globals
            .entry(crate::mangle::static_member(class, member))
            .or_insert(shown);
    }

    pub(super) fn report_missing_static(
        &mut self,
        class_name: &str,
        class_mangled: &crate::MangledName,
        member: &Ident,
    ) {
        // An unresolvable parent could have declared this static.
        if self.inherits_unresolved_parent(class_mangled) {
            return;
        }
        if self.class_instance_member_in_chain(class_mangled, &member.name) {
            self.error_with_help(
                member.span,
                ts::property_does_not_exist(&member.name, format!("typeof {class_name}")),
                vec![
                    format!(
                        "`{}` is an instance member of `{class_name}`, not a static",
                        member.name,
                    ),
                    format!(
                        "access it through an instance: `new {class_name}(…).{}` — or declare \
                     it `static`",
                        member.name,
                    ),
                ],
            );
            return;
        }
        let statics = self.class_static_names(class_mangled);
        let suggestion =
            did_you_mean::closest_match(&member.name, statics.iter().map(String::as_str));
        let mut help: Vec<String> = suggestion
            .map(|s| vec![format!("did you mean `{class_name}.{s}`?")])
            .unwrap_or_default();
        if member.name == "new" {
            help.insert(0, format!("construct with `new {class_name}(…)`"));
        }
        let package = self.type_package(class_name);
        help.push(self.format_definition(&Type::class_ref(
            package,
            class_name.to_string(),
            class_mangled.clone(),
            Vec::new(),
        )));
        self.error_with_help(
            member.span,
            static_miss_message(&member.name, class_name, suggestion),
            with_fact(
                format!(
                    "class `{class_name}` has no static member `{}`",
                    member.name
                ),
                help,
            ),
        );
    }

    /// Bind call arguments to a resolved (non-generic) parameter list —
    /// the one place argument binding happens for every non-generic
    /// callee shape. Emits an arity diagnostic with a signature lift on
    /// mismatch, infers each arg against its parameter type (which is
    /// what type-checks it; the rest tail is hinted by the element
    /// type), synthesizes defaults for omitted optional/defaulted
    /// trailing params, and packs the rest tail into a single array so
    /// the returned `Vec<ExprId>` lines up 1:1 with the resolved
    /// signature.
    pub(super) fn bind_param_call_args(
        &mut self,
        params: &[crate::Param],
        ret: &Type,
        lift: CallLift<'_>,
        args: &[ExprId],
        span: Span,
    ) -> Result<Vec<ExprId>, CompilerFailure> {
        let has_rest = params.last().is_some_and(|p| p.rest);
        let fixed_count = params.iter().take_while(|p| !p.rest).count();
        let max_args = if has_rest { usize::MAX } else { params.len() };
        let min_args = required_parameter_count(params);
        let arity_ok = args.len() >= min_args && args.len() <= max_args;
        if !arity_ok
            && !args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            let help = match lift {
                CallLift::Constructor { class_ty } => {
                    self.format_signature(SignatureKind::Constructor {
                        name: &class_ty.to_string(),
                        params,
                    })
                }
                CallLift::Function { name } => self.format_signature(SignatureKind::Function {
                    name,
                    predicate: None,
                    generics: &Default::default(),
                    params,
                    ret,
                    doc: None,
                }),
                CallLift::Anon { .. } => {
                    let tys: Vec<Type> = params.iter().map(|p| p.ty.clone()).collect();
                    self.format_signature(SignatureKind::Anon {
                        params: &tys,
                        ret,
                        has_rest: params.last().is_some_and(|p| p.rest),
                        optional: crate::package_declaration::optional_parameter_count(params),
                    })
                }
                CallLift::Method {
                    receiver_ty,
                    member,
                    sig,
                } => self.format_signature(SignatureKind::Method {
                    receiver_ty,
                    member,
                    sig,
                }),
            };
            let msg = super::diagnostics::argument_count_message(
                min_args,
                (!has_rest).then_some(max_args),
                args.len(),
            );
            let mut hints = vec![help];
            if let CallLift::Anon { ty } = lift {
                hints.extend(self.render_optional_help(super::type_diff::guard_loss_note(ty)));
            }
            self.error_with_help(span, msg, hints);
        }

        let rest_elem_ty: Option<Type> = if has_rest {
            params
                .get(fixed_count)
                .and_then(|p| p.ty.rest_element())
                .cloned()
        } else {
            None
        };

        let mut typed_args: Vec<ExprId> = Vec::with_capacity(args.len().max(params.len()));
        let mut spread_sources = Vec::with_capacity(args.len());
        let mut dynamic_tuple = false;
        let mut invalid_spread = false;
        for &arg_id in args {
            let i = typed_args.len();
            if (i < fixed_count || !has_rest) && self.ast.call_spread_args.contains(&arg_id) {
                let (source, source_ty) = self.infer_expr(arg_id, None)?;
                if let Type::Tuple(tuple) = source_ty.peel()
                    && !tuple.is_variadic()
                {
                    spread_sources.push(crate::TypedArrayElement::Spread(source));
                    dynamic_tuple = true;
                    let fixed = params
                        .iter()
                        .take(fixed_count)
                        .map(callable_parameter_type)
                        .collect::<Vec<_>>();
                    typed_args.extend(self.project_checked_tuple_call_spread(
                        source,
                        tuple,
                        &fixed,
                        rest_elem_ty.as_ref(),
                        i,
                        span,
                    )?);
                    continue;
                }
                self.error(span, ts::spread_argument_needs_tuple_or_rest());
                invalid_spread = true;
                spread_sources.push(crate::TypedArrayElement::Spread(source));
                typed_args.push(source);
                continue;
            }
            let hint = if i < fixed_count {
                params.get(i).map(callable_parameter_type)
            } else {
                rest_elem_ty.clone()
            };
            let typed_id =
                self.infer_call_argument(arg_id, hint.as_ref(), i >= fixed_count && has_rest)?;
            spread_sources.push(if self.ast.call_spread_args.contains(&arg_id) {
                crate::TypedArrayElement::Spread(typed_id)
            } else {
                crate::TypedArrayElement::Value(typed_id)
            });
            typed_args.push(typed_id);
        }

        let expanded_arity_ok = typed_args.len() >= min_args && typed_args.len() <= max_args;
        if !expanded_arity_ok
            && !invalid_spread
            && args
                .iter()
                .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            self.error(
                span,
                super::diagnostics::argument_count_message(
                    min_args,
                    (max_args != usize::MAX).then_some(max_args),
                    typed_args.len(),
                ),
            );
        }

        let has_spread = spread_sources
            .iter()
            .any(|element| matches!(element, crate::TypedArrayElement::Spread(_)));
        if has_rest || dynamic_tuple || has_spread || typed_args.len() < params.len() {
            let elements = self.materialize_call_elements(&spread_sources)?;
            self.typed_ast.record_authored_arguments(span, elements);
        }
        if expanded_arity_ok && !dynamic_tuple {
            self.fill_omitted_defaults(params, typed_args.len(), span, &mut typed_args)?;
        }
        if expanded_arity_ok
            && !dynamic_tuple
            && let Some(elem_ty) = rest_elem_ty
        {
            self.pack_rest_tail(fixed_count, elem_ty, span, &mut typed_args)?;
        }
        if expanded_arity_ok && dynamic_tuple {
            let fixed = params
                .iter()
                .take(fixed_count)
                .map(callable_parameter_type)
                .collect::<Vec<_>>();
            let rest = params.get(fixed_count).and_then(|p| p.ty.rest_element());
            typed_args = self.collect_call_arguments(&spread_sources, &fixed, rest, span)?;
        }
        Ok(typed_args)
    }

    pub(super) fn infer_call_argument(
        &mut self,
        arg: ExprId,
        expected: Option<&Type>,
        rest: bool,
    ) -> Result<ExprId, CompilerFailure> {
        if !self.ast.call_spread_args.contains(&arg) {
            let typed = self.infer_expr(arg, expected)?.0;
            // A parameter whose type names `undefined` takes a missing value.
            if let Some(param) = expected {
                self.absorb_missing_into(typed, param)?;
            }
            return Ok(typed);
        }
        let span = self.ast.try_expr(arg).map_err(super::arena_failure)?.span;
        let (typed, source_ty) = self.infer_expr(arg, None)?;
        if !rest {
            self.error(span, ts::spread_argument_needs_tuple_or_rest());
            return Ok(typed);
        }
        let element = spread_element_type(source_ty.peel())
            .or_else(|| self.spread_iterable_element(&source_ty));
        match element {
            Some(element) => {
                if let Some(want) = expected
                    && !super::assignable(&element, want, self.resolver())
                {
                    self.error_argument_mismatch(span, want, &element, vec![]);
                }
            }
            None if !matches!(source_ty, Type::Error) => {
                self.error_with_help(
                    span,
                    ts::not_iterable(&source_ty),
                    vec!["a spread argument takes an array or another iterable".to_string()],
                );
            }
            _ => {}
        }
        if rest {
            self.typed_ast.call_spread_values.insert(typed);
        }
        Ok(typed)
    }

    pub(super) fn project_tuple_call_spread(
        &mut self,
        source: ExprId,
        tuple: &crate::TupleType,
        span: Span,
    ) -> Result<Vec<ExprId>, CompilerFailure> {
        let mut projected = Vec::with_capacity(tuple.elements.len());
        for (offset, element_ty) in tuple.elements.iter().enumerate() {
            let index =
                self.push_synthetic_expr(TypedExprKind::Number(offset as f64), Type::Number, span)?;
            let read = self.push_synthetic_expr(
                TypedExprKind::IndexAccess {
                    receiver: source,
                    index,
                },
                element_ty.clone(),
                span,
            )?;
            projected.push(read);
        }
        self.typed_ast.tuple_call_spread_sources.insert(source);
        Ok(projected)
    }

    pub(super) fn project_checked_tuple_call_spread(
        &mut self,
        source: ExprId,
        tuple: &crate::TupleType,
        fixed: &[Type],
        rest: Option<&Type>,
        start: usize,
        span: Span,
    ) -> Result<Vec<ExprId>, CompilerFailure> {
        let projected = self.project_tuple_call_spread(source, tuple, span)?;
        for (offset, element_ty) in tuple.elements.iter().enumerate() {
            if let Some(want) = fixed.get(start + offset).or(rest)
                && !super::assignable(element_ty, want, self.resolver())
            {
                self.error_argument_mismatch(span, want, element_ty, vec![]);
            }
        }
        Ok(projected)
    }

    pub(super) fn materialize_call_elements(
        &mut self,
        sources: &[crate::TypedArrayElement],
    ) -> Result<Vec<crate::TypedArrayElement>, CompilerFailure> {
        let mut elements = Vec::with_capacity(sources.len());
        for source in sources {
            if let crate::TypedArrayElement::Spread(source) = source {
                let source = *source;
                let source_expr = self
                    .typed_ast
                    .try_expr(source)
                    .map_err(super::arena_failure)?;
                let ty = source_expr.ty.clone();
                // Zero-width point span at the spread operand's start so a
                // synthesized `Array.from` call never shares the `Span` key of
                // the enclosing or inner authored call in `authored_arguments`.
                let synthetic_span = Span {
                    file: source_expr.span.file,
                    start: source_expr.span.start,
                    end: source_expr.span.start,
                };
                let source = self.materialize_spread_source(source, &ty, synthetic_span)?;
                elements.push(crate::TypedArrayElement::Spread(source));
            } else {
                elements.push(source.clone());
            }
        }
        Ok(elements)
    }

    pub(super) fn collect_call_arguments(
        &mut self,
        sources: &[crate::TypedArrayElement],
        fixed: &[Type],
        rest: Option<&Type>,
        span: Span,
    ) -> Result<Vec<ExprId>, CompilerFailure> {
        let elements = self.materialize_call_elements(sources)?;
        let collected = self.push_synthetic_expr(
            TypedExprKind::ArrayLiteral {
                elements,
                element_ty: Type::Unknown,
            },
            Type::Array(Box::new(Type::Unknown)),
            span,
        )?;
        self.typed_ast.tuple_call_spread_sources.insert(collected);
        let mut arguments = Vec::with_capacity(fixed.len() + usize::from(rest.is_some()));
        for (position, ty) in fixed.iter().enumerate() {
            let index = self.push_synthetic_expr(
                TypedExprKind::Number(position as f64),
                Type::Number,
                span,
            )?;
            let read = self.push_synthetic_expr(
                TypedExprKind::IndexAccess {
                    receiver: collected,
                    index,
                },
                ty.clone(),
                span,
            )?;
            self.typed_ast.call_spread_index_reads.insert(read);
            arguments.push(read);
        }
        if let Some(rest_ty) = rest {
            self.typed_ast.record_rest_packed_call(span);
            let start = self.push_synthetic_expr(
                TypedExprKind::Number(fixed.len() as f64),
                Type::Number,
                span,
            )?;
            let end =
                self.push_synthetic_expr(TypedExprKind::Number(f64::INFINITY), Type::Number, span)?;
            let tail = self.push_synthetic_expr(
                TypedExprKind::MethodCall {
                    receiver: collected,
                    iface: crate::mangle::prelude("Array"),
                    member: crate::Member::Named(Ident {
                        name: "slice".into(),
                        span,
                    }),
                    args: vec![start, end],
                    type_predicate: None,
                    private_name: None,
                },
                Type::Array(Box::new(rest_ty.clone())),
                span,
            )?;
            arguments.push(tail);
        }
        Ok(arguments)
    }

    fn infer_fixed_spread_args(
        &mut self,
        args: &[ExprId],
        hints: &[Type],
        span: Span,
    ) -> Result<(Vec<ExprId>, Option<Vec<crate::TypedArrayElement>>), CompilerFailure> {
        let mut typed = Vec::new();
        let mut sources = Vec::with_capacity(args.len());
        let mut dynamic_tuple = false;
        for &arg in args {
            let position = typed.len();
            if self.ast.call_spread_args.contains(&arg) {
                let (source, source_ty) = self.infer_expr(arg, None)?;
                sources.push(crate::TypedArrayElement::Spread(source));
                if let Type::Tuple(tuple) = source_ty.peel()
                    && !tuple.is_variadic()
                {
                    dynamic_tuple = true;
                    typed.extend(self.project_checked_tuple_call_spread(
                        source, tuple, hints, None, position, span,
                    )?);
                } else {
                    self.error(span, ts::spread_argument_needs_tuple_or_rest());
                    typed.push(source);
                }
            } else {
                let value = self.infer_expr(arg, hints.get(position))?.0;
                sources.push(crate::TypedArrayElement::Value(value));
                typed.push(value);
            }
        }
        Ok((typed, dynamic_tuple.then_some(sources)))
    }

    fn infer_call_arg_at(
        &mut self,
        args: &[ExprId],
        spread_args: Option<&[ExprId]>,
        position: usize,
        hint: Option<&Type>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        if let Some(ids) = spread_args {
            let id = *ids
                .get(position)
                .ok_or_else(|| super::inference_failure("missing expanded call argument"))?;
            let ty = self
                .typed_ast
                .try_expr(id)
                .map_err(super::arena_failure)?
                .ty
                .clone();
            return Ok((id, ty));
        }
        let arg = *args
            .get(position)
            .ok_or_else(|| super::inference_failure("missing call argument"))?;
        let (typed, ty) = self.infer_expr(arg, hint)?;
        // A parameter whose type names `undefined` takes a missing value.
        if let Some(param) = hint {
            self.absorb_missing_into(typed, param)?;
        }
        Ok((typed, ty))
    }

    /// [`Self::bind_param_call_args`] for a callee known only by its
    /// structural [`Type::Function`]. That form carries no parameter names
    /// and no default expressions. Its optional count and rest flag determine
    /// which positional arguments may be omitted.
    fn bind_fn_type_call_args(
        &mut self,
        param_types: &[Type],
        ret: &Type,
        has_rest: bool,
        lift: CallLift<'_>,
        args: &[ExprId],
        span: Span,
    ) -> Result<Vec<ExprId>, CompilerFailure> {
        let mut params: Vec<crate::Param> = param_types
            .iter()
            .enumerate()
            .map(|(i, ty)| crate::Param::new(format!("arg{i}"), ty.clone()))
            .collect();
        let optional = match lift {
            CallLift::Anon { ty } => match ty.peel() {
                Type::Function { optional, .. } => *optional,
                _ => 0,
            },
            _ => 0,
        };
        let fixed = params.len().saturating_sub(usize::from(has_rest));
        for param in params
            .iter_mut()
            .take(fixed)
            .skip(fixed.saturating_sub(optional))
        {
            param.optional = true;
        }
        if has_rest && let Some(last) = params.last_mut() {
            last.rest = true;
        }
        self.bind_param_call_args(&params, ret, lift, args, span)
    }

    /// `BigInt.<member>(args)` resolution. Today only
    /// `fromString` is supported; everything else surfaces a focused
    /// "supported forms" help block.
    fn infer_bigint_namespace_call(
        &mut self,
        name: &crate::Ident,
        args: Vec<ExprId>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        Ok(match name.name.as_str() {
            "fromString" => {
                let (mut typed_args, spread_sources) =
                    self.infer_fixed_spread_args(&args, &[Type::String], span)?;
                if typed_args.len() != 1 {
                    self.error_with_help(
                        span,
                        super::diagnostics::argument_count_message(1, Some(1), typed_args.len()),
                        vec!["`BigInt.fromString(s)` takes the string to read".to_string()],
                    );
                }
                let arg_ty = typed_args
                    .first()
                    .map(|&id| {
                        Ok::<_, crate::compiler_error::CompilerFailure>(
                            self.typed_ast
                                .try_expr(id)
                                .map_err(crate::typechecker::arena_failure)?
                                .ty
                                .clone(),
                        )
                    })
                    .transpose()?
                    .unwrap_or(Type::Error);
                if !matches!(
                    arg_ty.peel(),
                    Type::String | Type::StringLiteral(_) | Type::Error
                ) {
                    self.error(span, ts::argument_not_assignable(&arg_ty, "string"));
                }
                if typed_args.len() == 1
                    && let Some(sources) = &spread_sources
                {
                    typed_args = self.collect_call_arguments(
                        sources,
                        std::slice::from_ref(&arg_ty),
                        None,
                        span,
                    )?;
                }
                (
                    TypedExprKind::IntrinsicCall {
                        kind: Intrinsic::BigIntFromString,
                        args: typed_args,
                    },
                    Type::BigInt,
                )
            }
            other => {
                self.error_with_help(
                    name.span,
                    ts::property_does_not_exist(other, "BigIntConstructor"),
                    vec![
                        "the supported forms are `BigInt(n)` (number → bigint) \
                         and `BigInt.fromString(s)` (decimal string → bigint)"
                            .to_string(),
                    ],
                );
                for &arg in &args {
                    let _ = self.infer_expr(arg, None)?;
                }
                (
                    TypedExprKind::IntrinsicCall {
                        kind: Intrinsic::BigIntFromString,
                        args: Vec::new(),
                    },
                    Type::Error,
                )
            }
        })
    }

    /// `JSON.<member>(args)` resolution. Today: `stringify`
    /// and `parse` Any other member errors out. Receives
    /// both the call's `type_args` (used only by `parse` — Form 3 /
    /// the Form-2 `as T` shortcut both surface as a
    /// single-element type argument list) and the `expected` hint
    /// (Form 1 / annotation-driven).
    fn infer_json_namespace_call(
        &mut self,
        name: &crate::Ident,
        args: Vec<ExprId>,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        Ok(match name.name.as_str() {
            "stringify" => self.infer_json_stringify_call(args, type_args, span)?,
            "parse" => self.infer_json_parse_call(args, type_args, expected, span)?,
            _ => {
                self.error_with_help(
                    name.span,
                    ts::property_does_not_exist(&name.name, "JSON"),
                    vec![
                        "the supported forms are `JSON.stringify(x)` and \
                         `JSON.parse(s)`"
                            .to_string(),
                    ],
                );
                // Best-effort recovery: still typecheck args so
                // unrelated errors in them surface.
                for &arg in &args {
                    let _ = self.infer_expr(arg, None)?;
                }
                (
                    TypedExprKind::IntrinsicCall {
                        kind: Intrinsic::JsonStringify,
                        args: Vec::new(),
                    },
                    Type::Error,
                )
            }
        })
    }

    /// `JSON.stringify(x, null?, space?)`. Arguments may have any value type;
    /// type arguments are rejected (stringify is non-generic at the
    /// source level — the value's static type already drives codegen
    /// dispatch).
    fn infer_json_stringify_call(
        &mut self,
        args: Vec<ExprId>,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let spread_args = if args
            .iter()
            .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            let hints = vec![
                Type::Unknown,
                Type::union(vec![Type::Null, Type::Undefined]),
                Type::union(vec![
                    Type::Number,
                    Type::String,
                    Type::Null,
                    Type::Undefined,
                ]),
            ];
            Some(self.infer_fixed_spread_args(&args, &hints, span)?)
        } else {
            None
        };
        let arg_count = spread_args
            .as_ref()
            .map_or(args.len(), |(typed, _)| typed.len());
        let expanded_args = spread_args.as_ref().map(|(typed, _)| typed.as_slice());
        if let Some(targs) = &type_args {
            // Span over the whole call — we don't keep the `<...>`
            // span separately on `Call`, but anchoring on the call
            // span surfaces the diagnostic at the right line.
            self.error_with_help(
                span,
                ts::type_argument_count(0, targs.len()),
                vec![
                    "`JSON.stringify` does not take type arguments".to_string(),
                    "remove the `<...>` — the value's static type \
                     already drives dispatch"
                        .to_string(),
                ],
            );
            // Continue typechecking as if the type args weren't
            // there so unrelated errors still surface.
        }
        if arg_count == 0 || arg_count > 3 {
            let help = self.format_signature(SignatureKind::Intrinsic {
                kind: Intrinsic::JsonStringify,
            });
            self.error_with_help(
                span,
                super::diagnostics::argument_count_message(1, Some(3), arg_count),
                vec![help],
            );
            if spread_args.is_none() {
                for &arg in &args {
                    let _ = self.infer_expr(arg, None)?;
                }
            }
            return Ok((
                TypedExprKind::IntrinsicCall {
                    kind: Intrinsic::JsonStringify,
                    args: Vec::new(),
                },
                Type::String,
            ));
        }
        let (typed_arg, arg_ty) = self.infer_call_arg_at(&args, expanded_args, 0, None)?;
        let mut typed_args = vec![typed_arg];

        if arg_count > 1 {
            let (typed_replacer, replacer_ty) = self.infer_call_arg_at(
                &args,
                expanded_args,
                1,
                Some(&Type::union(vec![Type::Null, Type::Undefined])),
            )?;
            if !matches!(
                replacer_ty.peel(),
                Type::Null | Type::Undefined | Type::Error
            ) {
                self.error_with_help(
                    self.typed_ast
                        .try_expr(typed_replacer)
                        .map_err(super::arena_failure)?
                        .span,
                    ts::argument_not_assignable(&replacer_ty, "null | undefined"),
                    vec![
                        "`JSON.stringify` only accepts `null` or `undefined` as its replacer \
                         argument"
                            .to_string(),
                        "use `JSON.stringify(value, null, space)`; replacer functions are not \
                         supported"
                            .to_string(),
                    ],
                );
            }
            typed_args.push(typed_replacer);
        }

        if arg_count > 2 {
            let (typed_space, space_ty) = self.infer_call_arg_at(&args, expanded_args, 2, None)?;
            // Unions of number literals (`2 | 4`) lower to `f64`, and string-shaped
            // types (`"  " | "\t"`, template literals) to `$string`, like the bases.
            let space_accepted = matches!(
                space_ty.peel(),
                Type::Number | Type::NumberLiteral(_) | Type::Null | Type::Undefined | Type::Error
            ) || space_ty.unboxed_union_primitive() == Some(&Type::Number)
                || space_ty.is_string_shaped();
            if !space_accepted {
                self.error_with_help(
                    self.typed_ast
                        .try_expr(typed_space)
                        .map_err(super::arena_failure)?
                        .span,
                    ts::argument_not_assignable(&space_ty, "number | string | null | undefined"),
                    vec![
                        "use a number of spaces or an indent string, for example \
                         `JSON.stringify(value, null, 2)`"
                            .to_string(),
                    ],
                );
            }
            typed_args.push(typed_space);
        }

        // tsc types every `JSON.stringify` call as `string`. A result with no
        // JSON text is a missing read: a check or a `| undefined` place takes
        // `undefined`, and any other use throws.
        if let Some((_, Some(sources))) = &spread_args {
            let mut slots = vec![Type::Unknown; typed_args.len()];
            slots[0] = arg_ty.clone();
            typed_args = self.collect_call_arguments(sources, &slots, None, span)?;
        }
        if stringify_arg_may_omit_json_text(&arg_ty, self.resolver()) {
            self.note_missable_read();
        }
        Ok((
            TypedExprKind::IntrinsicCall {
                kind: Intrinsic::JsonStringify,
                args: typed_args,
            },
            Type::String,
        ))
    }

    /// `JSON.parse(s)` parses JSON into `unknown`. Use `JSON.parse(s) as T`
    /// for runtime validation against a concrete target type.
    fn infer_json_parse_call(
        &mut self,
        args: Vec<ExprId>,
        type_args: Option<Vec<crate::TypeAnnotation>>,
        _expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let spread_args = if args
            .iter()
            .any(|arg| self.ast.call_spread_args.contains(arg))
        {
            Some(self.infer_fixed_spread_args(&args, &[Type::String], span)?)
        } else {
            None
        };
        let arg_count = spread_args
            .as_ref()
            .map_or(args.len(), |(typed, _)| typed.len());
        // Arity first — we want the same arity diagnostic regardless of
        // whether the target resolves.
        if arg_count != 1 {
            let help = self.format_signature(SignatureKind::Intrinsic {
                kind: Intrinsic::JsonParse,
            });
            self.error_with_help(
                span,
                super::diagnostics::argument_count_message(1, Some(1), arg_count),
                vec![help],
            );
            if spread_args.is_none() {
                for &arg in &args {
                    let _ = self.infer_expr(arg, None)?;
                }
            }
            return Ok((
                TypedExprKind::IntrinsicCall {
                    kind: Intrinsic::JsonParse,
                    args: Vec::new(),
                },
                Type::Error,
            ));
        }

        // Arg must be a `string`. Pass `Some(&Type::String)` as the
        // hint so string-literal arguments widen correctly, then
        // verify the resolved type is assignable to `string`, as a call's
        // argument is: `string | (T & string)` narrowed from `string | T`
        // passes. Codegen coerces it to the string slot.
        let (mut typed_arg, arg_ty) = if let Some((typed, _)) = &spread_args {
            let id = typed[0];
            let ty = self
                .typed_ast
                .try_expr(id)
                .map_err(super::arena_failure)?
                .ty
                .clone();
            (id, ty)
        } else {
            self.infer_expr(args[0], Some(&Type::String))?
        };
        if let Some((_, Some(sources))) = &spread_args {
            let collected =
                self.collect_call_arguments(sources, std::slice::from_ref(&arg_ty), None, span)?;
            if let Some(&first) = collected.first() {
                typed_arg = first;
            }
        }
        if !matches!(arg_ty.peel(), Type::Error)
            && !super::assignable::assignable(&arg_ty, &Type::String, self.resolver())
        {
            self.error_with_help(
                self.ast
                    .try_expr(args[0])
                    .map_err(super::arena_failure)?
                    .span,
                ts::argument_not_assignable(&arg_ty, "string"),
                vec![
                    "wrap the value with `String(x)` if you have a non-\
                     string source"
                        .to_string(),
                ],
            );
        }

        if let Some(targs) = &type_args {
            self.error_with_help(
                span,
                ts::type_argument_count(0, targs.len()),
                vec![
                    "`JSON.parse` does not take type arguments".to_string(),
                    "parse first, then validate with `as`: `JSON.parse(s) as User`".to_string(),
                ],
            );
        }

        Ok((
            TypedExprKind::IntrinsicCall {
                kind: Intrinsic::JsonParse,
                args: vec![typed_arg],
            },
            Type::Unknown,
        ))
    }

    /// Walk a `JSON.parse` target type and reject forbidden shapes.
    /// Infer an intrinsic call. The intrinsic's signature is fixed
    /// (see [`Intrinsic::params`] / [`Intrinsic::ret`]); we typecheck
    /// args against that signature with the same hint plumbing as a
    /// regular call.
    fn infer_intrinsic_call(
        &mut self,
        intrinsic: Intrinsic,
        args: Vec<ExprId>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let params = intrinsic.params();
        let spread = args
            .iter()
            .any(|arg| self.ast.call_spread_args.contains(arg));
        let hints = params.iter().map(|p| p.ty.clone()).collect::<Vec<_>>();
        let (mut typed_args, spread_sources) = if spread {
            self.infer_fixed_spread_args(&args, &hints, span)?
        } else {
            let mut typed = Vec::with_capacity(params.len());
            for (i, &arg_id) in args.iter().enumerate() {
                typed.push(self.infer_expr(arg_id, params.get(i).map(|p| &p.ty))?.0);
            }
            (typed, None)
        };
        let count = typed_args.len();
        let omitted_have_defaults =
            count < params.len() && params[count..].iter().all(|p| p.default.is_some());
        if count != params.len() && !omitted_have_defaults {
            let help = self.format_signature(SignatureKind::Intrinsic { kind: intrinsic });
            self.error_with_help(
                span,
                super::diagnostics::argument_count_message(params.len(), Some(params.len()), count),
                vec![help],
            );
        } else if let Some(sources) = &spread_sources {
            if count > 0 {
                typed_args = self.collect_call_arguments(sources, &hints[..count], None, span)?;
            } else {
                let elements = self.materialize_call_elements(sources)?;
                if omitted_have_defaults {
                    self.fill_omitted_defaults(&params, count, span, &mut typed_args)?;
                    if let Some(first) = typed_args.first_mut() {
                        let effect = self.push_synthetic_expr(
                            TypedExprKind::ArrayLiteral {
                                elements,
                                element_ty: Type::Unknown,
                            },
                            Type::Array(Box::new(Type::Unknown)),
                            span,
                        )?;
                        let first_ty = self
                            .typed_ast
                            .try_expr(*first)
                            .map_err(super::arena_failure)?
                            .ty
                            .clone();
                        *first = self.push_synthetic_expr(
                            TypedExprKind::EffectThen {
                                effect,
                                result: *first,
                            },
                            first_ty,
                            span,
                        )?;
                    }
                    return Ok((
                        TypedExprKind::IntrinsicCall {
                            kind: intrinsic,
                            args: typed_args,
                        },
                        intrinsic.ret(),
                    ));
                }
                self.typed_ast.record_authored_arguments(span, elements);
            }
        }
        if omitted_have_defaults {
            self.fill_omitted_defaults(&params, count, span, &mut typed_args)?;
        }
        Ok((
            TypedExprKind::IntrinsicCall {
                kind: intrinsic,
                args: typed_args,
            },
            intrinsic.ret(),
        ))
    }

    /// lower a `` `parts[0]${exprs[0]}parts[1]${exprs[1]}…parts[N]` ``
    /// template literal to a `+`-concatenated chain of string literals
    /// and `<expr>.toString()` method calls. Mirrors the precedent set
    /// by the `String(x)` coercion call — interpolation
    /// slots already typed `string` pass through unchanged, others are
    /// wrapped in a synthesised `MethodCall { name: "toString" }` whose
    /// `iface` is resolved via [`Self::find_method`].
    ///
    /// Empty string parts are elided so `` `${x}` `` lowers to plain
    /// `x.toString()` rather than `"" + x.toString() + ""`. The result
    /// always has type `string` (or `Type::Error` if any interpolation
    /// failed to lower).
    fn lower_template_literal(
        &mut self,
        parts: Vec<String>,
        exprs: Vec<ExprId>,
        substitution_spans: Vec<Span>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if parts.len().checked_sub(1) != Some(exprs.len())
            || substitution_spans.len() != exprs.len()
        {
            return Err(
                super::inference_failure("template part/interpolation count mismatch")
                    .with_span(span),
            );
        }

        // Type each interpolation and (when needed) wrap in toString.
        // We track any propagated `Type::Error` separately so the
        // whole template's type degrades cleanly without poisoning the
        // surrounding inference.
        let mut had_error = false;
        // The text of each substitution TypeScript can evaluate, in order. The
        // template is the string literal they spell when every one has one.
        let mut constant_texts: Vec<Option<String>> = Vec::with_capacity(exprs.len());
        let typed_interps: Vec<ExprId> = exprs
            .into_iter()
            .zip(substitution_spans)
            .map(|(expr_id, substitution_span)| {
                let (typed_id, ty) = self.infer_expr_keeping_literals(expr_id, None, true)?;
                if matches!(ty, Type::Error) {
                    had_error = true;
                }
                constant_texts.push(self.substitution_constant_text(expr_id, typed_id, &ty)?);
                let interp_span = self
                    .typed_ast
                    .try_expr(typed_id)
                    .map_err(crate::typechecker::arena_failure)?
                    .span;
                self.wrap_interpolation_in_to_string(typed_id, &ty, interp_span, substitution_span)
            })
            .collect::<Result<_, _>>()?;

        // Assemble the operand list: alternating non-empty string
        // parts and the typed interpolations. Empty parts are elided.
        let mut operands: Vec<ExprId> = Vec::with_capacity(parts.len() + typed_interps.len());
        for (i, part) in parts.iter().enumerate() {
            if !part.is_empty() {
                let lit_id = self
                    .typed_ast
                    .try_push_expr(TypedExpr {
                        kind: TypedExprKind::String(part.clone()),
                        span,
                        ty: Type::String,
                    })
                    .map_err(crate::typechecker::arena_failure)?;
                operands.push(lit_id);
            }
            if i < typed_interps.len() {
                operands.push(typed_interps[i]);
            }
        }

        let result_ty = if had_error {
            Type::Error
        } else {
            spelled_template(&parts, constant_texts).map_or(Type::String, Type::StringLiteral)
        };

        // A constant template stays a concatenation even of one operand, so its
        // literal type reads as fresh, as a written literal's does.
        if operands.len() == 1 && matches!(result_ty, Type::StringLiteral(_)) {
            let empty = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::String(String::new()),
                    span,
                    ty: Type::String,
                })
                .map_err(crate::typechecker::arena_failure)?;
            operands.insert(0, empty);
        }

        // Single-operand case (e.g. `` `${x}` ``): the lone
        // interpolation *is* the result. Return its kind so the outer
        // `infer_expr` push re-uses the existing node rather than
        // synthesising an extra wrapper.
        if operands.len() == 1 {
            let single = self
                .typed_ast
                .try_expr(operands[0])
                .map_err(crate::typechecker::arena_failure)?
                .clone();
            // The outer node replaces this one, so it takes over its guard.
            if let Some(receiver) = self
                .typed_ast
                .inherited_static_receivers
                .get(&operands[0])
                .cloned()
            {
                self.pending_static_receiver = Some(receiver);
            }
            // A template is a `string` whatever it interpolates, as in
            // TypeScript: `` `${h}` `` with `h: "hello"` is not `"hello"`,
            // unless a string literal type is expected of it.
            let keeps_literal = matches!(single.ty, Type::StringLiteral(_))
                && expects_literal(expected, |ty| matches!(ty, Type::StringLiteral(_)));
            let ty = if keeps_literal && !matches!(result_ty, Type::StringLiteral(_)) {
                single.ty
            } else {
                result_ty
            };
            return Ok((single.kind, ty));
        }

        // Defensive: the parser guarantees `exprs.len() >= 1` (the
        // no-substitution case lowers to a plain string in the
        // parser), so the only path here with `operands.is_empty()`
        // is `` `${x}` `` with `x: Error` and head/tail both empty —
        // even then the toString wrap pushes a placeholder. Treat as
        // an empty string just in case.
        if operands.is_empty() {
            return Ok((TypedExprKind::String(String::new()), Type::String));
        }

        // Left-fold the operands into a Binary(Add) chain. Push every
        // intermediate node into the typed arena except the final
        // outermost Binary — return its kind so the caller's push
        // wraps it once at the top.
        let mut acc = operands[0];
        let last_idx = operands.len() - 1;
        for &next in &operands[1..last_idx] {
            acc = self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinOp::Add,
                        lhs: acc,
                        rhs: next,
                    },
                    span,
                    ty: result_ty.clone(),
                })
                .map_err(crate::typechecker::arena_failure)?;
        }
        Ok((
            TypedExprKind::Binary {
                op: BinOp::Add,
                lhs: acc,
                rhs: operands[last_idx],
            },
            result_ty,
        ))
    }

    /// The text TypeScript evaluates a template substitution to, when it does:
    /// a string or number literal, an arithmetic of them, an enum member, or a
    /// `const` bound to a literal. `None` for anything else, a boolean included.
    fn substitution_constant_text(
        &self,
        source: ExprId,
        typed: ExprId,
        ty: &Type,
    ) -> Result<Option<String>, CompilerFailure> {
        if let Some(text) = super::comparison_operand::constant_substitution(
            self.ast,
            source,
            self.global_numbers(),
        )? {
            return Ok(Some(text));
        }
        let kind = &self
            .typed_ast
            .try_expr(typed)
            .map_err(crate::typechecker::arena_failure)?
            .kind;
        match kind {
            TypedExprKind::NumberEnumMember { value, .. } => {
                return Ok(Some(crate::runtime::number::format_number_js(*value)));
            }
            TypedExprKind::StringEnumMember { value, .. } => return Ok(Some(value.clone())),
            _ => {}
        }
        let text = match ty {
            Type::StringLiteral(text) => text.clone(),
            Type::NumberLiteral(value) => crate::runtime::number::format_number_js(value.0),
            _ => return Ok(None),
        };
        Ok(self.is_known_fresh_literal(typed, ty)?.then_some(text))
    }

    /// Wrap an already-typed interpolation expression in a
    /// `MethodCall { name: "toString" }` unless its type is already
    /// `Type::String`; a `never` value converts as `"" + value`, `undefined` as
    /// the text `"undefined"`, and a value that may be nullish or whose type is
    /// known only at run time through [`Intrinsic::ToString`], as `String(x)`
    /// converts it. Uses the exact valid-types allowlist / diagnostic shape as
    /// the `String(x)` coercion call, so `String(x)` and `${x}` route through
    /// the same dispatch path at codegen time.
    ///
    /// Diagnostics point at the interpolated expression. The conversion node
    /// spans the whole `${…}`: it is not the source expression, and sharing that
    /// expression's span would make the conversion's `string` read as its type.
    pub(super) fn wrap_interpolation_in_to_string(
        &mut self,
        expr_id: ExprId,
        ty: &Type,
        expr_span: Span,
        substitution_span: Span,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let peeled = ty.primitive_behavior();
        if matches!(peeled, Type::String | Type::StringLiteral(_)) {
            return Ok(expr_id);
        }
        // Objects and collection elements may provide user-defined conversion hooks.
        if !is_primitive(peeled) {
            self.invalidate_globals_after_call(substitution_span);
        }
        // A `never` value has no `toString` to call, yet a read of a `never[]`
        // an alias filled holds a value.
        if matches!(peeled, Type::Never) {
            return self.concatenated_onto_empty_string(expr_id, substitution_span);
        }
        if matches!(peeled, Type::Undefined) {
            let result = self.push_synthetic_expr(
                TypedExprKind::String("undefined".into()),
                Type::String,
                substitution_span,
            )?;
            return self.push_synthetic_expr(
                TypedExprKind::EffectThen {
                    effect: expr_id,
                    result,
                },
                Type::String,
                substitution_span,
            );
        }
        if interpolates_at_run_time(peeled) {
            return self.push_synthetic_expr(
                TypedExprKind::IntrinsicCall {
                    kind: Intrinsic::ToString,
                    args: vec![expr_id],
                },
                Type::String,
                substitution_span,
            );
        }
        let method_name = crate::Ident {
            name: "toString".to_string(),
            span: expr_span,
        };
        if !has_to_string(peeled) {
            self.error(
                expr_span,
                format!(
                    "template-literal interpolation: `.toString()` \
                     not supported on `{ty}`"
                ),
            );
            return self
                .typed_ast
                .try_push_expr(TypedExpr {
                    kind: TypedExprKind::MethodCall {
                        receiver: expr_id,
                        iface: crate::mangle::prelude("Null"),
                        member: crate::Member::Named(method_name),
                        args: Vec::new(),
                        type_predicate: None,
                        private_name: None,
                    },
                    span: substitution_span,
                    ty: Type::Error,
                })
                .map_err(crate::typechecker::arena_failure);
        }
        let resolved = self.find_method(ty, "toString");
        let iface_mangled = resolved.as_ref().map_or_else(
            || crate::mangle::prelude("Object"),
            |(_, _, iface, _)| iface.clone(),
        );
        // Fill omittable params (Number/BigInt `toString(radix = 10)` or a user
        // `toString` with optional, defaulted, or rest parameters) the same way
        // a 0-argument call site would.
        if let Some((ref sig, _, _, _)) = resolved
            && !sig.params.is_empty()
            && !crate::codegen::is_host_package(iface_mangled.as_str())
        {
            self.typed_ast
                .record_authored_arguments(substitution_span, Vec::new());
        }
        let args = resolved
            .map(|(sig, _, _, _)| {
                sig.params
                    .iter()
                    .filter_map(|p| {
                        let default = if p.rest {
                            Some(crate::DefaultValue::EmptyArray)
                        } else {
                            p.default
                                .clone()
                                .or_else(|| p.optional.then_some(crate::DefaultValue::Undefined))
                        };
                        default.map(|d| (d, p.ty.clone()))
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|(default, param_ty)| {
                        self.synthesize_default_arg(&default, &param_ty, expr_span)
                    })
                    .collect::<Result<Vec<_>, CompilerFailure>>()
            })
            .transpose()?
            .unwrap_or_default();
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver: expr_id,
                    iface: iface_mangled,
                    member: crate::Member::Named(method_name),
                    args,
                    type_predicate: None,
                    private_name: None,
                },
                span: substitution_span,
                ty: if matches!(ty, Type::Error) {
                    Type::Error
                } else {
                    Type::String
                },
            })
            .map_err(crate::typechecker::arena_failure)
    }

    /// `"" + value`, the string `value` converts to.
    fn concatenated_onto_empty_string(
        &mut self,
        value: ExprId,
        span: Span,
    ) -> Result<ExprId, crate::compiler_error::CompilerFailure> {
        let empty =
            self.push_synthetic_expr(TypedExprKind::String(String::new()), Type::String, span)?;
        let kind = TypedExprKind::Binary {
            op: BinOp::Add,
            lhs: empty,
            rhs: value,
        };
        self.push_synthetic_expr(kind, Type::String, span)
    }

    /// A literal or a binding whose declared type has one value. Reading this
    /// information does not infer or evaluate an expression ahead of its turn.
    pub(super) fn literal_tag_value(
        &self,
        value: crate::ExprId,
    ) -> Result<Option<narrowing::LiteralValue>, CompilerFailure> {
        let value = peel_parens(self.ast, value)?;
        let expr = self.ast.try_expr(value).map_err(super::arena_failure)?;
        Ok(match &expr.kind {
            crate::ExprKind::Null => Some(narrowing::LiteralValue::Null),
            crate::ExprKind::Identifier(ident) if self.names_global_undefined(&ident.name) => {
                Some(narrowing::LiteralValue::Undefined)
            }
            crate::ExprKind::Identifier(ident) => {
                let ty = match self.scopes.get(&ident.name) {
                    Some(entry) => Some(if entry.is_const {
                        entry.read_type()
                    } else {
                        entry.write_type()
                    }),
                    None => self
                        .top_symbols
                        .get(&ident.name)
                        .and_then(|entry| match &entry.kind {
                            ValueKind::Const { ty, .. } => Some(ty),
                            _ => None,
                        }),
                };
                ty.and_then(|ty| {
                    let ty = self.apparent_type(ty);
                    match ty.peel() {
                        Type::Null => Some(narrowing::LiteralValue::Null),
                        Type::Undefined => Some(narrowing::LiteralValue::Undefined),
                        other => narrowing::unit_literal_value(other),
                    }
                })
            }
            crate::ExprKind::String(s) => Some(narrowing::LiteralValue::String(s.clone())),
            crate::ExprKind::Boolean(b) => Some(narrowing::LiteralValue::Boolean(*b)),
            crate::ExprKind::Number(n) => {
                // Mirror the number-literal inference's -0.0 → 0.0.
                let canonical = if *n == 0.0 { 0.0 } else { *n };
                Some(narrowing::LiteralValue::Number(crate::types::LiteralF64(
                    canonical,
                )))
            }
            _ => None,
        })
    }

    /// Report an object literal's fields that no member of its target union
    /// declares, when no single member was picked as the literal's hint (see
    /// [`Self::select_union_variant`]).
    ///
    /// As in tsc, fields spelled as literals first narrow the union to the
    /// members they fit (see [`Self::rule_out_by_tags`]): `{ a: null, b: "f",
    /// c: 4 }` against `{ a: null; b: string } | { a: string; c: number }`
    /// keeps only the first member, so `c` is unknown. With a spread nothing is
    /// ruled out, since the spread may overwrite a tag.
    ///
    /// Returns the unknown fields the literal's type leaves out: those of a
    /// target with a member whose fields are all optional, which would
    /// otherwise fail its weak-type check too and report twice.
    fn report_unknown_union_fields(
        &mut self,
        union_members: &[Type],
        literal: &[crate::ObjectLiteralMember],
    ) -> Result<BTreeSet<String>, CompilerFailure> {
        let mut unknown = BTreeSet::new();
        let target = Type::Union(union_members.to_vec());
        let Some(shapes) = self.union_object_shapes(union_members) else {
            return Ok(unknown);
        };
        let has_spread = literal
            .iter()
            .any(|m| matches!(m, crate::ObjectLiteralMember::Spread { .. }));
        let literal_fields: Vec<&crate::ObjectLiteralField> = literal
            .iter()
            .filter_map(|m| match m {
                crate::ObjectLiteralMember::Field(f) => Some(f),
                crate::ObjectLiteralMember::Spread { .. }
                | crate::ObjectLiteralMember::Computed { .. } => None,
            })
            .collect();
        let candidates = if has_spread {
            shapes.iter().collect()
        } else {
            let Some(candidates) = self.rule_out_by_tags(&shapes, &literal_fields)? else {
                return Ok(unknown);
            };
            candidates
        };

        // As for a single target, a field is left out of the literal's type
        // only when a member it may be has only optional fields, whose
        // weak-type check would report it again.
        let has_weak_candidate = candidates
            .iter()
            .any(|shape| shape.values().all(|field| field.optional));
        let mut known = std::collections::BTreeMap::new();
        for shape in candidates {
            for (name, field) in shape {
                known.entry(name.clone()).or_insert_with(|| field.clone());
            }
        }
        for field in literal_fields {
            if !known.contains_key(&field.name.name) {
                self.report_unknown_field(field, &known, &target);
                if has_weak_candidate {
                    unknown.insert(field.name.name.clone());
                }
            }
        }
        Ok(unknown)
    }

    /// Rejects a literal that tsc's unknown-field check skips but its weak-type
    /// check doesn't (TS2559): one whose fields, spreads included, are all
    /// absent from a target member whose fields are all optional, when no other
    /// member of the target accepts it. Returns whether it reported one. The
    /// literal may take the target's type as a hint, which `assignable`'s own
    /// weak-type rule would then never see.
    fn report_no_field_in_common(
        &mut self,
        expected: Option<&Type>,
        literal_fields: &std::collections::BTreeMap<
            String,
            (crate::ObjectField, crate::TypedObjectFieldSource),
        >,
        span: Span,
    ) -> bool {
        let Some(expected) = expected else {
            return false;
        };
        if literal_fields.is_empty() {
            return false;
        }
        let literal_ty = Type::Object {
            index: None,
            more_indexes: Vec::new(),
            fields: literal_fields
                .iter()
                .map(|(name, (field, _))| (name.clone(), field.clone()))
                .collect(),
        };
        let targets = match expected.peel() {
            Type::Union(members) => members.as_slice(),
            _ => std::slice::from_ref(expected),
        };
        let mut disjoint_weak = None;
        for target in targets {
            let is_disjoint_weak = self
                .weak_type_fields(target)
                .is_some_and(|weak| literal_fields.keys().all(|name| !weak.contains_key(name)));
            if is_disjoint_weak {
                disjoint_weak.get_or_insert(target);
            } else if assignable(&literal_ty, target, self.resolver()) {
                return false;
            }
        }
        let Some(weak) = disjoint_weak else {
            return false;
        };
        self.error_with_help(
            span,
            ts::no_properties_in_common(&literal_ty, weak),
            vec![format!(
                "every field of `{weak}` is optional, and the literal has none of them"
            )],
        );
        true
    }

    /// The type of an object literal's own fields, as an error names it.
    fn literal_source_type(
        &self,
        fields: &BTreeMap<String, (crate::ObjectField, crate::TypedObjectFieldSource)>,
    ) -> Type {
        plain_object_type(
            fields
                .iter()
                .map(|(name, (field, _))| {
                    let mut field = field.clone();
                    field.ty = field.ty.widen_literal();
                    (name.clone(), field)
                })
                .collect(),
        )
    }

    /// Reports the required fields an object literal misses. TypeScript opens
    /// with the argument's type when the literal is an argument, and gives the
    /// missing fields as the reason.
    fn report_missing_fields(
        &mut self,
        literal: ExprId,
        span: Span,
        missing: &[String],
        source: &Type,
        target: &impl std::fmt::Display,
        mut help: Vec<String>,
    ) {
        let Some(reason) = properties_missing_message(missing, source, target) else {
            return;
        };
        let message = match self.mismatch_site(literal) {
            MismatchSite::Assignment => reason,
            MismatchSite::Argument => {
                help.insert(0, reason);
                ts::argument_not_assignable(source, target)
            }
        };
        self.error_with_help(span, message, help);
    }

    /// Reports a tuple literal of the wrong length.
    fn report_tuple_length(
        &mut self,
        literal: ExprId,
        span: Span,
        source: &crate::types::TupleType,
        target: &crate::types::TupleType,
    ) {
        let reason = if source.required_len() < target.required_len() {
            ts::source_has_too_few_elements(source.required_len(), target.required_len())
        } else {
            ts::source_has_too_many_elements(source.len(), target.len())
        };
        let message = self.mismatch_message(
            self.mismatch_site(literal),
            &Type::Tuple(target.clone()),
            &Type::Tuple(source.clone()),
        );
        self.error_with_help(span, message, vec![reason]);
    }

    /// The fields of an object type whose fields are all optional, if `ty` is one.
    fn weak_type_fields(&self, ty: &Type) -> Option<ObjectFields> {
        let fields = match ty.peel() {
            Type::Object {
                fields,
                index: None,
                ..
            } => fields.clone(),
            Type::InterfaceRef {
                mangled,
                name,
                args,
                ..
            } if !self.resolver().has_index_signature(ty) => {
                self.structural_form(mangled, name, args)?
            }
            _ => return None,
        };
        (!fields.is_empty() && fields.values().all(|field| field.optional)).then_some(fields)
    }

    /// The field maps of a union's object members, skipping its primitives.
    /// `None`, so nothing is checked, when there are none or a member could
    /// take any field: one with an index signature, an empty shape, or a type
    /// whose fields aren't known here (a class, an array, a type parameter).
    fn union_object_shapes(&self, union_members: &[Type]) -> Option<Vec<ObjectFields>> {
        let mut shapes = Vec::new();
        for member in union_members {
            if matches!(member.peel(), Type::InterfaceRef { mangled, .. }
                if mangled == &crate::mangle::prelude("Object"))
            {
                return None;
            }
            if is_primitive(member) {
                continue;
            }
            let fields = match member.peel() {
                Type::Object {
                    fields,
                    index: None,
                    ..
                } => fields.clone(),
                Type::InterfaceRef {
                    mangled,
                    name,
                    args,
                    ..
                } if !self.resolver().has_index_signature(member) => {
                    self.structural_form(mangled, name, args)?
                }
                // An index signature, or a type whose fields aren't known here.
                _ => return None,
            };
            if fields.is_empty() {
                return None;
            }
            shapes.push(fields);
        }
        (!shapes.is_empty()).then_some(shapes)
    }

    /// The union members an object literal could be constructing, judged by
    /// its fields spelled as literals, following tsc. A field narrows when a
    /// member declaring it types it as a tag ([`is_tag_type`]): the members
    /// left are those whose field can hold the value, and those without the
    /// field, which would accept the literal structurally. `None` when no
    /// member is left: the literal can't be any member, which assignability
    /// reports, and tsc reports no unknown field.
    fn rule_out_by_tags<'s>(
        &self,
        shapes: &'s [ObjectFields],
        literal_fields: &[&crate::ObjectLiteralField],
    ) -> Result<Option<Vec<&'s ObjectFields>>, CompilerFailure> {
        let mut candidates: Vec<_> = shapes.iter().collect();
        for field in literal_fields {
            let name = &field.name.name;
            let is_tag = shapes
                .iter()
                .any(|shape| shape.get(name).is_some_and(|f| is_tag_type(&f.ty)));
            if !is_tag {
                continue;
            }
            let Some(value) = self.literal_tag_value(field.value)? else {
                continue;
            };
            candidates.retain(|shape| {
                shape
                    .get(name)
                    .is_none_or(|f| tag_fits(&f.read_ty(), &value))
            });
            if candidates.is_empty() {
                return Ok(None);
            }
        }
        Ok(Some(candidates))
    }

    fn report_unknown_field(
        &mut self,
        field: &crate::ObjectLiteralField,
        known: &ObjectFields,
        target: &Type,
    ) {
        let name = &field.name.name;
        let suggestion = did_you_mean::closest_match(name, known.keys().map(String::as_str));
        self.error_with_help(
            field.name.span,
            match did_you_mean::typescript_suggestion(name, suggestion) {
                Some(suggestion) => {
                    ts::unknown_property_in_literal_did_you_mean(name, target, suggestion)
                }
                None => ts::unknown_property_in_literal(name, target),
            },
            vec![
                valid_fields_help(known),
                excess_field_fix_help(&field.name.name, known),
            ],
        );
    }

    /// Pick the union variant an object literal is constructing, so its
    /// fields get per-variant hints instead of being inferred hint-free —
    /// which widens literal-typed fields (`kind: "circle"` → `string`) so the
    /// literal matches no variant.
    ///
    /// Field values aren't inferred yet, so the discriminant tag is read
    /// straight from the AST and matched against the union's discriminant
    /// table; failing that, the unique variant whose fields the literal
    /// exactly satisfies wins. A spread's fields aren't known here, so with a
    /// spread only the tag selects. A later spread that overwrites the tag is
    /// still checked against the selected variant's field, so it is rejected
    /// rather than mistyped. `None` (defer to the caller's single-shape scan)
    /// for ambiguity or no match.
    pub(super) fn select_union_variant<'a>(
        &self,
        members: &'a [Type],
        literal: &[crate::ObjectLiteralMember],
    ) -> Result<Option<&'a Type>, CompilerFailure> {
        let has_spread = literal
            .iter()
            .any(|m| matches!(m, crate::ObjectLiteralMember::Spread { .. }));

        // A `null` or `undefined` member has no tag, so the tag is looked for
        // among the others: `{ k: "a", … }` picks `A` from `A | B | null`.
        let tagged: Vec<&Type> = members
            .iter()
            .filter(|member| !matches!(member.peel(), Type::Null | Type::Undefined))
            .collect();
        let tagged_types: Vec<Type> = tagged.iter().map(|member| (*member).clone()).collect();
        if let Some((key, table)) = self.union_discriminant_with_nominals(&tagged_types) {
            let tag_value = literal
                .iter()
                .rev()
                .map(|m| {
                    Ok::<_, CompilerFailure>(match m {
                        crate::ObjectLiteralMember::Field(f) if f.name.name == key => {
                            self.literal_tag_value(f.value)?
                        }
                        crate::ObjectLiteralMember::Computed {
                            key: property,
                            value,
                        } if self.literal_property_name(*property)?.as_deref()
                            == Some(key.as_str()) =>
                        {
                            self.literal_tag_value(*value)?
                        }
                        _ => None,
                    })
                })
                .find_map(Result::transpose)
                .transpose()?;
            if let Some(value) = tag_value
                && let Some(idx) = table.get(&value)
            {
                return Ok(tagged.get(idx.0 as usize).copied());
            }
        }
        // A member with an index signature takes any names, so the names alone
        // can't choose between it and another member: `{ a: "on" }` may suit
        // `{ [k: string]: string }` though `{ a: number }` names `a`.
        if has_spread || self.has_index_signature_member(members) {
            return Ok(None);
        }

        let mut names = BTreeSet::new();
        for member in literal {
            match member {
                crate::ObjectLiteralMember::Field(field) => {
                    names.insert(field.name.name.clone());
                }
                crate::ObjectLiteralMember::Computed { key, .. } => {
                    let Some(name) = self.literal_property_name(*key)? else {
                        return Ok(None);
                    };
                    names.insert(name);
                }
                crate::ObjectLiteralMember::Spread { .. } => {}
            }
        }
        let lit_names = names.iter().map(String::as_str).collect();

        let mut selected: Option<&Type> = None;
        for member in members {
            let matched = match member.peel() {
                Type::Object { fields, .. } => variant_matches(fields, &lit_names),
                Type::InterfaceRef {
                    mangled,
                    name,
                    args,
                    ..
                } => self
                    .structural_form(mangled, name, args)
                    .is_some_and(|fields| variant_matches(&fields, &lit_names)),
                _ => false,
            };
            if matched {
                if selected.is_some() {
                    return Ok(None);
                }
                selected = Some(member);
            }
        }
        Ok(selected)
    }

    /// An object literal, with a lone spread of a union retyped to `expected`
    /// when each of its alternatives fits (see `spread_as_its_alternatives`).
    fn infer_object_literal_expr(
        &mut self,
        literal: ExprId,
        members: Vec<crate::ObjectLiteralMember>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let lone_spread = matches!(
            members.as_slice(),
            [crate::ObjectLiteralMember::Spread { .. }]
        );
        let errors_before = self.error_count();
        let spread_context = self.spread_context_for_next_literal.take();
        let (kind, ty) =
            self.infer_object_literal(literal, members, expected, spread_context, span)?;
        match expected {
            Some(expected) if lone_spread && self.error_count() == errors_before => {
                self.spread_as_its_alternatives(kind, ty, expected, span)
            }
            _ => Ok((kind, ty)),
        }
    }

    fn infer_object_literal(
        &mut self,
        literal: ExprId,
        members: Vec<crate::ObjectLiteralMember>,
        expected: Option<&Type>,
        spread_context: Option<Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if members
            .iter()
            .any(|member| matches!(member, crate::ObjectLiteralMember::Computed { .. }))
        {
            return self.infer_computed_object(members, expected, span);
        }
        let errors_before = self.error_count();
        // Pull `expected` apart at the *Object* shape if it has one,
        // so each field gets a hint matching its declared type.
        // peel the hint so a `type Point = { x: number }`
        // expected propagates field hints just like the inline form.
        //
        // when `expected` peels to an `InterfaceRef`, lower
        // the interface declaration into a structural Object shape
        // (methods as function-typed fields + properties as their
        // declared type, with interface-level generics substituted
        // from the receiver args) and use that as the hint source.
        // The literal then returns the `InterfaceRef` type, so the
        // outer assignability check passes trivially. The per-field
        // type check we'd lose by skipping the outer Object→Object
        // arm is re-emitted explicitly here.
        let peeled = expected.map(crate::types::Type::peel);
        // when the expected type is `T | null` (or some
        // wider union with exactly one non-null variant that's an
        // Object or InterfaceRef), peel the union too. This lets an
        // object literal flow into a nullable-options-bag param
        // (`http.download(url, path, { overwrite: true })` against
        // `options: DownloadOptions | null`) the same way it flows
        // into a non-nullable interface param.
        let dictionary_hint = match peeled {
            Some(Type::Union(union_members)) => self.dictionary_union_hint(union_members, &members),
            _ => None,
        };
        let peeled = match peeled {
            Some(Type::Union(union_members)) => {
                if let Some(variant) = self.select_union_variant(union_members, &members)? {
                    Some(variant.peel())
                } else if let Some(hint) = &dictionary_hint {
                    Some(hint)
                } else {
                    let mut shape_match: Option<&Type> = None;
                    for m in union_members {
                        let mp = m.peel();
                        if matches!(mp, Type::Null) {
                            continue;
                        }
                        if matches!(mp, Type::InterfaceRef { .. } | Type::Object { .. }) {
                            if shape_match.is_some() {
                                // More than one shape-bearing variant —
                                // ambiguous, fall back to the no-hint path.
                                shape_match = None;
                                break;
                            }
                            shape_match = Some(mp);
                        }
                    }
                    shape_match.or(peeled)
                }
            }
            other => other,
        };
        let checks_unknown_fields = !self.is_inference_source(literal);
        // Fields reported as unknown that the literal's type leaves out, so
        // the slot it fills doesn't report them again.
        let mut unknown_fields = BTreeSet::new();
        // Still the union only when no member was picked above, so this check
        // and the single-shape one below never both run.
        if checks_unknown_fields && let Some(Type::Union(union_members)) = peeled {
            unknown_fields = self.report_unknown_union_fields(union_members, &members)?;
        }
        // A literal can't become a host-backed interface, whose reads need the
        // host's backing struct, nor one with a call or construct signature,
        // which an object has none of, so it keeps its own type and the
        // assignment fails.
        let interface_target: Option<(crate::Package, String, crate::MangledName, Vec<Type>)> =
            match peeled {
                Some(
                    interface @ Type::InterfaceRef {
                        mangled,
                        package,
                        name,
                        args,
                    },
                ) if mangled != &crate::mangle::prelude("Object")
                    && !assignable::is_host_backed_interface(interface)
                    && !assignable::interface_has_signature(interface, self.resolver()) =>
                {
                    Some((package.clone(), name.clone(), mangled.clone(), args.clone()))
                }
                _ => None,
            };
        let expected_fields: Option<std::collections::BTreeMap<String, crate::ObjectField>> =
            match (peeled, &interface_target) {
                (Some(Type::Object { fields, .. }), _) => Some(fields.clone()),
                (_, Some((_iface_package, iface_name, iface_mangled, iface_args))) => {
                    self.structural_form(iface_mangled, iface_name, iface_args)
                }
                _ => None,
            };
        let union_shapes = match (peeled, &expected_fields) {
            (Some(Type::Union(union_members)), None) => self.union_shape_fields(union_members),
            _ => Vec::new(),
        };
        let expected_indexes = expected
            .map(|ty| self.resolver().index_signatures(ty))
            .unwrap_or_default();
        if let Some(want) = expected_fields.as_ref()
            && (!want.is_empty() || !expected_indexes.is_empty())
            && checks_unknown_fields
        {
            // Against a type whose fields are all optional, an unknown field
            // would also fail the weak-type check; elsewhere the mismatch
            // names it as an extra field.
            let is_weak_target = want.values().all(|field| field.optional);
            for member in &members {
                if let crate::ObjectLiteralMember::Field(field) = member
                    && !want.contains_key(&field.name.name)
                    && !expected_indexes.iter().any(|index| {
                        crate::property_keys::matches_name(
                            &index.key,
                            &field.name.name,
                            &self.type_limits,
                        )
                    })
                {
                    let target = expected
                        .cloned()
                        .unwrap_or_else(|| plain_object_type(want.clone()));
                    self.report_unknown_field(field, want, &target);
                    if is_weak_target {
                        unknown_fields.insert(field.name.name.clone());
                    }
                }
            }
        }

        let (receiver_hint, mut inferred_fields) =
            self.infer_object_receiver(&members, expected_fields.as_ref())?;
        let inferred_ahead = self.infer_fields_ahead_of_callbacks(
            literal,
            &members,
            expected_fields.as_ref(),
            &expected_indexes,
            &mut inferred_fields,
        )?;

        // walk members in source order, applying last-writer-wins
        // for both literal-position fields and spread sources. `merged`
        // tracks the resolved field shape + origin per output field.
        // `object_members` records every member's expression in that same order,
        // including values a later member overwrites, which still run.
        let has_spread = members
            .iter()
            .any(|member| matches!(member, crate::ObjectLiteralMember::Spread { .. }));
        let mut object_members: Vec<crate::TypedObjectMember> = Vec::new();
        let mut spread_count = 0;
        let mut spread_indexes = super::records::SpreadIndexes::default();
        // Whether any spread source has a signature, which turns off the
        // no-field-in-common check.
        let mut spread_has_index = false;
        let mut merged: std::collections::BTreeMap<
            String,
            (crate::ObjectField, crate::TypedObjectFieldSource),
        > = std::collections::BTreeMap::new();

        let overwritten_after = fields_written_after(&members);
        // Fields written out so far, by name, for the check that a later spread
        // doesn't always overwrite one of them.
        let mut written_fields: BTreeMap<String, Span> = BTreeMap::new();
        for (member, overwritten) in members.into_iter().zip(overwritten_after) {
            match member {
                crate::ObjectLiteralMember::Computed { .. } => {
                    self.error(
                        span,
                        "internal compiler error: computed literal was not lowered".into(),
                    );
                }
                crate::ObjectLiteralMember::Field(field) => {
                    // A written-out property has no signatures, so no earlier
                    // one survives it.
                    spread_indexes.join(Vec::new());
                    written_fields.insert(field.name.name.clone(), field.name.span);
                    if is_reserved_object_field(&field.name.name) {
                        self.error(field.name.span, reserved_field_message(&field.name.name));
                        // Continue inferring the value so cascading
                        // errors surface; drop the field from `merged`
                        // below to keep the typed shape consistent.
                    }
                    // a field whose name matches an
                    // override slot (`toString`) prefers its own
                    // required signature as the inference hint — so
                    // an arrow-literal value infers against
                    // `() => string`. If the surrounding hint also
                    // names the field, the override signature still
                    // wins (the override is invariant, the surrounding
                    // hint can only restate it).
                    let override_sig = override_field_signature(&field.name.name);
                    let hint = self
                        .object_field_hint(
                            literal,
                            &field.name.name,
                            expected_fields.as_ref(),
                            &expected_indexes,
                        )
                        .or_else(|| {
                            self.function_literal_union_hint(
                                field.value,
                                &field.name.name,
                                &union_shapes,
                            )
                        });
                    let expected_field_ty = expected_fields
                        .as_ref()
                        .and_then(|m| m.get(&field.name.name))
                        .map(|f| f.ty.clone());
                    self.next_function_keeps_returned_literals = !inferred_ahead
                        .contains(&field.value)
                        && self.field_keeps_returned_literals(literal, expected_field_ty.as_ref());
                    let previous_hint = self.object_this_hint.take();
                    if matches!(
                        self.ast
                            .try_expr(field.value)
                            .map_err(super::arena_failure)?
                            .kind,
                        ExprKind::FunctionExpression { .. }
                    ) {
                        self.object_this_hint = Some(receiver_hint.clone());
                    }
                    let ValueOperand {
                        typed_expr: typed_value,
                        ty: value_ty,
                        already_errored,
                    } = self.infer_argument_slot_value(
                        literal,
                        &field.name.name,
                        field.value,
                        |this| {
                            this.infer_value_operand(
                                field.value,
                                hint.as_ref(),
                                inferred_fields.remove(&field.value),
                            )
                        },
                    )?;
                    self.object_this_hint = previous_hint;
                    // An optional field takes a missing value as `undefined`.
                    let value_ty = match &hint {
                        Some(hint) if self.absorb_missing_into(typed_value, hint)? => {
                            Type::union(vec![value_ty, Type::Undefined])
                        }
                        _ => value_ty,
                    };
                    let in_type_parameter_position = expected_field_ty
                        .as_ref()
                        .is_some_and(is_type_parameter_position);
                    let value_ty = if in_type_parameter_position {
                        self.widen_fresh_literals(typed_value, &value_ty)?
                    } else {
                        value_ty
                    };
                    if !inferred_ahead.contains(&field.value) {
                        self.infer_from_argument_slot(literal, &field.name.name, &value_ty);
                    }
                    if !has_spread {
                        object_members.push(crate::TypedObjectMember::Value(typed_value));
                    }
                    let value_span = self
                        .ast
                        .try_expr(field.value)
                        .map_err(super::arena_failure)?
                        .span;
                    // when the surrounding hint is an
                    // InterfaceRef, the outer assignability check
                    // returns the interface trivially below — do
                    // the per-field check inline.
                    if interface_target.is_some()
                        && let Some(expected_field) = expected_fields
                            .as_ref()
                            .and_then(|m| m.get(&field.name.name))
                        && !assignable(&value_ty, &expected_field.read_ty(), self.resolver())
                    {
                        self.report_contextual_mismatch(
                            value_span,
                            &expected_field.ty,
                            &value_ty,
                            format!("this is field `{}`", field.name.name),
                            already_errored,
                        );
                    }
                    // validate override-field signature.
                    // `toString` must be `() => string`; anything else
                    // is rejected with a clear "must have type" error.
                    let override_ok = if let Some(expected) = &override_sig {
                        if assignable(&value_ty, expected, self.resolver()) {
                            true
                        } else {
                            self.error(
                                field.name.span,
                                format!(
                                    "field `{}` must have type `{}` (got `{}`)",
                                    field.name.name, expected, value_ty,
                                ),
                            );
                            false
                        }
                    } else {
                        true
                    };
                    if !is_reserved_object_field(&field.name.name) && override_ok {
                        // when the value is a function /
                        // closure literal, the field's *static* type
                        // is the override signature — not whatever
                        // narrower literal-return shape the inferer
                        // produced. Keeping the override shape makes
                        // the codegen field-slot lookup deterministic.
                        // An object-literal property is mutable, so a fresh literal
                        // widens: `const a = 1; const o = { k: a };` gives `{ k: number }`
                        // and `o.k = 5` stays legal, as in TypeScript. A literal type
                        // from a declaration stays (`{ k: "x" as "x" }`), and a field
                        // the surrounding annotation pins keeps that annotation's type.
                        let pinned = expected_fields
                            .as_ref()
                            .is_some_and(|m| m.contains_key(&field.name.name));
                        let field_ty = match override_sig {
                            Some(signature) => signature,
                            None if pinned => value_ty,
                            None => self.widen_fresh_literals(typed_value, &value_ty)?,
                        };
                        if has_spread {
                            let source_ty = Type::Object {
                                index: None,
                                more_indexes: Vec::new(),
                                fields: std::collections::BTreeMap::from([(
                                    field.name.name.clone(),
                                    crate::ObjectField::required(field_ty.clone()),
                                )]),
                            };
                            let source = self
                                .typed_ast
                                .try_push_expr(TypedExpr {
                                    kind: TypedExprKind::ObjectLiteral {
                                        members: vec![crate::TypedObjectMember::Value(typed_value)],
                                        fields: vec![crate::TypedObjectFieldOrigin {
                                            name: field.name.clone(),
                                            source: crate::TypedObjectFieldSource::Literal(
                                                typed_value,
                                            ),
                                            optional: false,
                                            ty: field_ty.clone(),
                                        }],
                                    },
                                    span: value_span,
                                    ty: source_ty,
                                })
                                .map_err(crate::typechecker::arena_failure)?;
                            object_members.push(crate::TypedObjectMember::Spread {
                                source,
                                by_name: false,
                            });
                        }
                        let source = crate::TypedObjectFieldSource::Literal(typed_value);
                        merged.insert(
                            field.name.name.clone(),
                            (crate::ObjectField::required(field_ty), source),
                        );
                    }
                }
                crate::ObjectLiteralMember::Spread {
                    value,
                    span: spread_span,
                } => {
                    let (typed_source, source_ty) =
                        if let Some((id, ty, _)) = inferred_fields.remove(&value) {
                            (id, ty)
                        } else {
                            self.infer_spread_source(
                                value,
                                expected.or(spread_context.as_ref()),
                                &overwritten,
                            )?
                        };
                    let signatures = self.spread_source_signatures(typed_source, &source_ty)?;
                    super::records::widen_overwritable_fields(
                        merged
                            .iter_mut()
                            .map(|(name, (field, _))| (name, &mut field.ty)),
                        &signatures.all,
                        &self.type_limits,
                    );
                    spread_has_index |= !signatures.all.is_empty();
                    spread_indexes.join(signatures.kept);
                    let Some(SpreadFields { fields, by_name }) =
                        self.spread_source_fields(typed_source, &source_ty, spread_span)?
                    else {
                        continue;
                    };
                    self.report_fields_the_spread_overwrites(&mut written_fields, &fields);
                    let source_index = spread_count;
                    spread_count += 1;
                    object_members.push(crate::TypedObjectMember::Spread {
                        source: typed_source,
                        by_name,
                    });
                    let source_ty_for_origin = Type::Object {
                        index: None,
                        more_indexes: Vec::new(),
                        fields: fields.clone(),
                    };
                    for (name, field) in fields {
                        // A spread field binds type parameters for the fields
                        // after it, as one written out does.
                        self.infer_from_argument_slot(literal, &name, &field.ty);
                        let origin = crate::TypedObjectFieldSource::Spread {
                            source_index,
                            field_name: name.clone(),
                            source_ty: source_ty_for_origin.clone(),
                            fallback: None,
                        };
                        let earlier = merged.remove(&name);
                        let merged_field = merge_spread_field(earlier, field, origin)
                            .map_err(|failure| failure.with_span(spread_span))?;
                        merged.insert(name, merged_field);
                    }
                }
            }
        }

        // A literal rejected here reads as an error, so the slot it fills
        // doesn't report it again.
        let kept_indexes = spread_indexes.finish();
        let shares_no_field = if !checks_unknown_fields && !spread_has_index {
            self.report_no_field_in_common(expected, &merged, span)
        } else {
            false
        };

        // If we had an expected shape, surface missing required fields.
        // Fresh object literal excess fields were reported above; values that
        // flow through a binding still use ordinary structural width subtyping.
        //
        // missing optional fields are accepted; codegen fills
        // the slot with `ref.null` at construction.
        if let Some(want) = expected_fields.as_ref() {
            let missing: Vec<&String> = want
                .iter()
                .filter(|(name, field)| !field.optional && !merged.contains_key(*name))
                .map(|(name, _)| name)
                .collect();
            if !missing.is_empty() {
                let missing: Vec<String> = missing.into_iter().cloned().collect();
                let source = self.literal_source_type(&merged);
                if let Some((package, name, mangled, args)) = &interface_target {
                    let ty = Type::interface_ref(
                        package.clone(),
                        name.clone(),
                        mangled.clone(),
                        args.clone(),
                    );
                    let help = vec![self.format_definition(&ty)];
                    self.report_missing_fields(literal, span, &missing, &source, &ty, help);
                } else {
                    let name = self
                        .literal_hint_interfaces
                        .get(&literal)
                        .map(|name| display_type_name(name).to_string());
                    let target = match (name, expected) {
                        (Some(name), _) => name,
                        (None, Some(target)) => target.to_string(),
                        (None, None) => plain_object_type(want.clone()).to_string(),
                    };
                    self.report_missing_fields(literal, span, &missing, &source, &target, vec![]);
                }
            }
        }

        // Taken before the expected shape's optional fields and an interface's
        // field types are spliced into the literal's layout below.
        let own_ty = (self.error_count() == errors_before)
            .then(|| {
                self.own_object_literal_type(
                    &merged,
                    &kept_indexes,
                    expected,
                    expected_fields.as_ref(),
                    interface_target.is_some(),
                )
            })
            .flatten();

        // when an expected shape declares optional fields,
        // splice them into the literal's resulting type. The runtime
        // arity and payload slot indices follow
        // `expr.ty`, so the type must include every declared optional
        // field that codegen will null-fill into the constructed struct.
        if let Some(want) = expected_fields.as_ref() {
            for (name, want_field) in want {
                if let Some((existing_field, existing_origin)) = merged.get_mut(name) {
                    // A literal field was checked against the target where it was
                    // written; a spread's field is checked here, before the target's
                    // optionality (and an interface's type) replaces its own.
                    let from_spread = matches!(
                        existing_origin,
                        crate::TypedObjectFieldSource::Spread { .. }
                    );
                    if from_spread && existing_field.optional && !want_field.optional {
                        let spread_ty =
                            crate::ObjectField::widen_optional(true, existing_field.ty.clone());
                        self.error_with_help(
                            span,
                            ts::type_not_assignable(spread_ty, &want_field.ty),
                            vec![
                                format!(
                                    "spread field `{name}` may be absent, but the target \
                                     requires it"
                                ),
                                format!("give `{name}` a value after the spread"),
                            ],
                        );
                    } else if from_spread
                        && interface_target.is_some()
                        && !assignable(&existing_field.ty, &want_field.read_ty(), self.resolver())
                    {
                        self.error_type_mismatch(
                            span,
                            &want_field.ty,
                            &existing_field.ty,
                            vec![format!("the spread gives field `{name}`")],
                        );
                    }
                    existing_field.optional = want_field.optional;
                    if interface_target.is_some() {
                        // Interface writes can replace the initializer with any declared
                        // value. Vtable serialization/equality must use that same type.
                        existing_field.ty = want_field.ty.clone();
                    }
                } else if want_field.optional {
                    // An optional field the literal doesn't provide reads
                    // back as absent: its origin is a synthesized `undefined`.
                    let absent_id = self
                        .typed_ast
                        .try_push_expr(TypedExpr {
                            kind: TypedExprKind::Undefined,
                            span,
                            ty: Type::Undefined,
                        })
                        .map_err(crate::typechecker::arena_failure)?;
                    if !has_spread {
                        object_members.push(crate::TypedObjectMember::Value(absent_id));
                    }
                    merged.insert(
                        name.clone(),
                        (
                            want_field.clone(),
                            crate::TypedObjectFieldSource::Absent(absent_id),
                        ),
                    );
                }
            }
        }

        // Build the output: BTreeMap iteration order is canonical, so
        // both the result `Type::Object` and the parallel
        // `TypedObjectFieldOrigin` list end up in the same order.
        let mut field_origins: Vec<crate::TypedObjectFieldOrigin> =
            Vec::with_capacity(merged.len());
        let mut resolved: std::collections::BTreeMap<String, crate::ObjectField> =
            std::collections::BTreeMap::new();
        for (name, (mut field, source)) in merged {
            // A generic interface's member at its arguments (`Readonly<T>` at
            // `I<{ a: number }>`) is laid out as the type it stands for. A
            // recursive alias's back-edge (`meta?: T` in `T`) is rehydrated:
            // codegen keys the literal's vtable on this layout, and the shape
            // collector records it rehydrated.
            field.ty = self
                .rehydrate_and_evaluate(&field.ty)
                .map_err(super::type_limit_at(span))?;
            field_origins.push(crate::TypedObjectFieldOrigin {
                name: Ident {
                    name: name.clone(),
                    span,
                },
                source,
                optional: field.optional,
                ty: field.ty.clone(),
            });
            if !unknown_fields.contains(&name) {
                resolved.insert(name, field);
            }
        }

        if let Some(own) = own_ty {
            return Ok((
                TypedExprKind::ObjectLiteral {
                    members: object_members,
                    fields: field_origins,
                },
                own,
            ));
        }

        // when the expected type was an `InterfaceRef`, the
        // literal's inferred type is the interface — assignability at
        // the surrounding slot is trivial, and the per-field checks
        // already fired above. Codegen and the shape collector derive
        // the structural Object shape from the typed origin list.
        let kind = TypedExprKind::ObjectLiteral {
            members: object_members,
            fields: field_origins,
        };
        if shares_no_field {
            return Ok((kind, Type::Error));
        }
        if let Some((iface_package, iface_name, iface_mangled, iface_args)) = interface_target {
            return Ok((
                kind,
                Type::interface_ref(iface_package, iface_name, iface_mangled, iface_args),
            ));
        }
        Ok((kind, {
            let (index, more_indexes) = super::records::literal_signatures(
                kept_indexes,
                resolved.iter().map(|(name, field)| (name, &field.ty)),
                &self.type_limits,
            );
            Type::Object {
                index,
                more_indexes,
                fields: resolved,
            }
        }))
    }

    /// The fields of each member of a union an object literal is checked
    /// against, when no single member was chosen for it; empty unless every
    /// member other than `null` and `undefined` is an object shape.
    fn union_shape_fields(
        &self,
        union_members: &[Type],
    ) -> Vec<BTreeMap<String, crate::ObjectField>> {
        let mut shapes = Vec::new();
        for member in union_members {
            match member.peel() {
                Type::Null | Type::Undefined => {}
                Type::Object { fields, .. } => shapes.push(fields.clone()),
                Type::InterfaceRef {
                    mangled,
                    name,
                    args,
                    ..
                } => match self.structural_form(mangled, name, args) {
                    Some(fields) => shapes.push(fields),
                    None => return Vec::new(),
                },
                _ => return Vec::new(),
            }
        }
        shapes
    }

    /// The contextual type of a function literal in field `name` of an object
    /// literal checked against a union of object shapes: as in tsc, the union
    /// of the field's types in the members that declare it, from which the
    /// function's parameters take their types.
    fn function_literal_union_hint(
        &self,
        value: ExprId,
        name: &str,
        shapes: &[BTreeMap<String, crate::ObjectField>],
    ) -> Option<Type> {
        let is_function_literal = self.ast.try_expr(value).is_ok_and(|expr| {
            matches!(
                expr.kind,
                ExprKind::Arrow { .. } | ExprKind::FunctionExpression { .. }
            )
        });
        if !is_function_literal {
            return None;
        }
        let types: Vec<Type> = shapes
            .iter()
            .filter_map(|fields| fields.get(name).map(|field| field.ty.clone()))
            .collect();
        (!types.is_empty()).then(|| Type::union(types))
    }

    /// The type an object literal checked against `expected` keeps as its own,
    /// as in tsc: `{ value: 10 }` against `{ value: number; error?: string }` is
    /// `{ value: number }`. Codegen builds it from its field origins instead.
    /// `None` keeps the expected type: against an interface with methods, whose
    /// methods a value reaches through the interface's own dispatch; and against
    /// an unbound type parameter, which a call site infers from the expected
    /// shape. A spread's fields keep their own optionality: `{ ...c && { a } }`
    /// is `{ a?: string }` whatever the expected type requires.
    fn own_object_literal_type(
        &self,
        merged: &std::collections::BTreeMap<
            String,
            (crate::ObjectField, crate::TypedObjectFieldSource),
        >,
        spread_indexes: &[crate::IndexSignature],
        expected: Option<&Type>,
        expected_fields: Option<&std::collections::BTreeMap<String, crate::ObjectField>>,
        against_interface: bool,
    ) -> Option<Type> {
        let expected = expected?;
        let expected_fields = expected_fields?;
        let dispatches_methods = against_interface
            && expected_fields
                .values()
                .any(|field| field.method || matches!(field.ty.peel(), Type::Function { .. }));
        if dispatches_methods || type_contains_type_var(expected) {
            return None;
        }
        // A spread record's index signature holds the named fields too, as the
        // literal's type below has it.
        let (index, more_indexes) = super::records::literal_signatures(
            spread_indexes.to_vec(),
            merged.iter().map(|(name, (field, _))| (name, &field.ty)),
            &self.type_limits,
        );
        let own = Type::Object {
            more_indexes,
            index,
            fields: merged
                .iter()
                .map(|(name, (field, _))| (name.clone(), field.clone()))
                .collect(),
        };
        assignable(&own, expected, self.resolver()).then_some(own)
    }

    /// The hint an object literal takes against a union with a member that has
    /// an index signature, which no field name can rule out: each field the
    /// literal writes is hinted with every type a member gives that name. The
    /// literal is then checked against the union itself. `None` when no member
    /// has an index signature.
    fn dictionary_union_hint(
        &self,
        members: &[Type],
        literal: &[crate::ObjectLiteralMember],
    ) -> Option<Type> {
        if !self.has_index_signature_member(members) {
            return None;
        }
        let shapes: Vec<(ObjectFields, &Type)> = members
            .iter()
            .filter(|member| !matches!(member.peel(), Type::Null | Type::Undefined))
            .map(|member| (self.member_shape(member).unwrap_or_default(), member))
            .collect();
        let fields = literal
            .iter()
            .filter_map(|member| match member {
                crate::ObjectLiteralMember::Field(field) => Some(field.name.name.as_str()),
                _ => None,
            })
            .filter_map(|name| {
                let types: Vec<Type> = shapes
                    .iter()
                    .filter_map(|(fields, member)| {
                        fields
                            .get(name)
                            .map(crate::ObjectField::read_ty)
                            .or_else(|| {
                                self.resolver()
                                    .index_for_name(member, name)
                                    .map(|index| *index.value)
                            })
                    })
                    .collect();
                (!types.is_empty()).then(|| {
                    (
                        name.to_string(),
                        crate::ObjectField::required(Type::union(types)),
                    )
                })
            })
            .collect();
        Some(Type::Object {
            index: None,
            more_indexes: Vec::new(),
            fields,
        })
    }

    /// `{ ...x }` checked against `expected`, where `x` is a union or a
    /// conditional. Its alternatives merge into one object type, which may not
    /// fit `expected` though each alternative does: `{ ...x }` with
    /// `x: Dict | { a: string }` is a copy of whichever `x` holds. tsc types the
    /// copy as the union of its alternatives; here the merged object is cast to
    /// `expected` when every alternative fits it.
    fn spread_as_its_alternatives(
        &mut self,
        kind: TypedExprKind,
        ty: Type,
        expected: &Type,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let TypedExprKind::ObjectLiteral { members, .. } = &kind else {
            return Ok((kind, ty));
        };
        let [crate::TypedObjectMember::Spread { source, .. }] = members.as_slice() else {
            return Ok((kind, ty));
        };
        if assignable(&ty, expected, self.resolver()) {
            return Ok((kind, ty));
        }
        let source_ty = self
            .typed_ast
            .try_expr(*source)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let mut alternatives = Vec::new();
        self.collect_spread_alternatives(*source, &source_ty, &mut alternatives)?;
        // A falsy alternative copies nothing, so it stands for `{}`.
        let (falsy, copying): (Vec<&Type>, Vec<&Type>) = alternatives
            .iter()
            .partition(|alternative| is_definitely_falsy(alternative));
        let empty = Type::Object {
            index: None,
            more_indexes: Vec::new(),
            fields: ObjectFields::new(),
        };
        let every_alternative_fits = copying.len() > 1
            && copying
                .iter()
                .all(|alternative| assignable(alternative, expected, self.resolver()))
            && (falsy.is_empty() || assignable(&empty, expected, self.resolver()));
        if !every_alternative_fits {
            return Ok((kind, ty));
        }
        let copy = self.push_synthetic_expr(kind, ty, span)?;
        Ok((
            TypedExprKind::Cast {
                value: copy,
                target_ty: expected.clone(),
                check: None,
            },
            expected.clone(),
        ))
    }

    /// Whether a member of a union has an index signature, which backs any
    /// field name.
    fn has_index_signature_member(&self, members: &[Type]) -> bool {
        members
            .iter()
            .any(|member| self.resolver().has_index_signature(member))
    }

    /// A field written before a spread that always sets it is dead: the spread
    /// overwrites it whatever the value. tsc reports it (TS2783); a spread field
    /// that may be absent, because it is optional or missing from one of the
    /// spread's alternatives, leaves the earlier value in place and is fine.
    fn report_fields_the_spread_overwrites(
        &mut self,
        written_fields: &mut BTreeMap<String, Span>,
        spread_fields: &ObjectFields,
    ) {
        for (name, field) in spread_fields {
            if field.optional {
                continue;
            }
            // Reported once, however many spreads after it set the field.
            if let Some(span) = written_fields.remove(name) {
                self.error_with_help(span, ts::property_overwritten_by_spread(name), vec![format!(
                        "the spread after it always sets `{name}`; remove this field, or move it after the spread"
                    )]);
            }
        }
    }

    /// The fields a spread copies, and whether they must be found by name at
    /// run time (`by_name`). A conditional contributes each branch rather than
    /// their join — `c ? a : {}` joins to `{}`, which would copy nothing when `a`
    /// is chosen — and a union contributes each member. Over more than one alternative, a
    /// field some lack is optional and its type is the union of theirs, as in
    /// TypeScript. Structural objects, shape-backed interfaces, and regex match
    /// arrays spread; anything else is reported.
    pub(super) fn spread_source_fields(
        &mut self,
        typed_source: ExprId,
        source_ty: &Type,
        span: Span,
    ) -> Result<Option<SpreadFields>, crate::compiler_error::CompilerFailure> {
        let mut alternatives = Vec::new();
        self.collect_spread_alternatives(typed_source, source_ty, &mut alternatives)?;
        if alternatives.iter().all(is_definitely_falsy)
            && let Some(first) = alternatives.first()
        {
            self.error_with_help(
                span,
                ts::spread_of_non_object(),
                vec![format!("cannot spread `{first}` into an object literal")],
            );
            return Ok(None);
        }
        let mut objects: Vec<SpreadAlternative> = Vec::new();
        for alternative in alternatives {
            let indexes = self.resolver().index_signatures(&alternative);
            let fields = match alternative {
                Type::Object { fields, .. } => fields,
                // A hybrid copies its properties; its function has none.
                ref hybrid @ Type::Intersection(_) if assignable::is_hybrid(hybrid) => {
                    assignable::hybrid_parts(hybrid)
                        .map(|(_, fields)| fields)
                        .unwrap_or_default()
                }
                // Like `{}`, `object` names no field to copy.
                Type::NonPrimitive => ObjectFields::new(),
                // A spread copies nothing from a value that is always falsy, as
                // `c && { a: 1 }` is when `c` is false, or from `null` or
                // `undefined`, when
                // another alternative is an object (as in tsc).
                ref falsy if is_definitely_falsy(falsy) => ObjectFields::new(),
                ref interface @ Type::InterfaceRef { ref name, .. }
                    if assignable::is_host_backed_interface(interface) =>
                {
                    self.error_with_help(
                        span,
                        format!(
                            "cannot spread host-backed interface `{}` into an object literal",
                            display_type_name(name)
                        ),
                        vec![
                            "its properties require host getters; copy the needed properties explicitly"
                                .into(),
                        ],
                    );
                    return Ok(None);
                }
                ref interface @ Type::InterfaceRef { ref name, .. }
                    if !interface.is_regexp_match_array()
                        && (assignable::is_wrapper_interface(interface)
                            || self
                                .interface_narrowing_test(interface)
                                .is_some_and(|test| !test.shape_allowed)) =>
                {
                    self.error_with_help(
                        span,
                        format!(
                            "cannot spread interface `{}` whose runtime backing is not a structural object",
                            display_type_name(name)
                        ),
                        vec!["copy the needed properties explicitly".into()],
                    );
                    return Ok(None);
                }
                Type::InterfaceRef {
                    ref mangled,
                    ref name,
                    ref args,
                    ..
                } => {
                    let Some(fields) = self.resolver().interface_full_form(mangled, name, args)
                    else {
                        return Ok(None);
                    };
                    fields
                }
                // Inner inference already reported it.
                Type::Error => return Ok(None),
                other => {
                    let fact = format!("cannot spread `{other}` into an object literal");
                    // tsc copies the properties of any object, such as an array's.
                    let refused_by_tsc =
                        matches!(other, Type::Unknown) || is_primitive(other.primitive_behavior());
                    let sentence = refused_by_tsc.then(ts::spread_of_non_object);
                    self.error_with_fact(span, sentence, fact, vec![]);
                    return Ok(None);
                }
            };
            let object = SpreadAlternative { fields, indexes };
            if !objects.contains(&object) {
                objects.push(object);
            }
        }
        if let [only] = objects.as_slice() {
            return Ok(Some(SpreadFields {
                fields: only.fields.clone(),
                by_name: false,
            }));
        }
        let fields = merge_spread_alternatives(&objects, &self.type_limits);
        Ok(Some(SpreadFields {
            fields,
            by_name: true,
        }))
    }

    /// The object `const { a, ...rest } = source` binds to `rest`: a copy of
    /// `source` without the names `exclude` lists, built as the spread
    /// `{ ...source }` that leaves them out. `None` when `source` can't be
    /// spread: a source that isn't an object, a union of objects, or a
    /// dictionary.
    pub(super) fn object_rest(
        &mut self,
        typed_source: ExprId,
        source_ty: &Type,
        exclude: &[Ident],
        span: Span,
    ) -> Result<Option<(ExprId, Type)>, CompilerFailure> {
        if !self.spreads_as_rest_source(typed_source, source_ty)? {
            return Ok(None);
        }
        let signatures = self.spread_source_signatures(typed_source, source_ty)?;
        let Some(SpreadFields { mut fields, .. }) =
            self.spread_source_fields(typed_source, source_ty, span)?
        else {
            return Ok(None);
        };
        let omitted: std::collections::BTreeSet<String> =
            exclude.iter().map(|name| name.name.clone()).collect();
        fields.retain(|name, _| !omitted.contains(name));
        // A recursive alias's back-edge is rehydrated, as an object literal's
        // field is: codegen keys the rest's vtable on its fields and index
        // signatures, and the shape collector records them rehydrated.
        for field in fields.values_mut() {
            field.ty = self
                .rehydrate_and_evaluate(&field.ty)
                .map_err(super::type_limit_at(span))?;
        }
        let mut kept_signatures = signatures.kept;
        for signature in &mut kept_signatures {
            *signature.value = self
                .rehydrate_and_evaluate(&signature.value)
                .map_err(super::type_limit_at(span))?;
        }
        self.typed_ast
            .spread_omitted_fields
            .insert(typed_source, omitted);
        let origin_ty = Type::Object {
            index: None,
            more_indexes: Vec::new(),
            fields: fields.clone(),
        };
        let origins = fields
            .iter()
            .map(|(name, field)| crate::TypedObjectFieldOrigin {
                name: Ident {
                    name: name.clone(),
                    span,
                },
                source: crate::TypedObjectFieldSource::Spread {
                    source_index: 0,
                    field_name: name.clone(),
                    source_ty: origin_ty.clone(),
                    fallback: None,
                },
                optional: field.optional,
                ty: field.ty.clone(),
            })
            .collect();
        let (index, more_indexes) = crate::split_index_signatures(kept_signatures);
        let ty = Type::Object {
            index,
            fields,
            more_indexes,
        };
        let rest = self.push_synthetic_expr(
            TypedExprKind::ObjectLiteral {
                members: vec![crate::TypedObjectMember::Spread {
                    source: typed_source,
                    by_name: true,
                }],
                fields: origins,
            },
            ty.clone(),
            span,
        )?;
        Ok(Some((rest, ty)))
    }

    /// Whether every alternative of a rest source is an object type or a
    /// dictionary, which a spread copies; other sources keep the rest's own
    /// diagnostic rather than a spread's.
    fn spreads_as_rest_source(
        &self,
        typed_source: ExprId,
        source_ty: &Type,
    ) -> Result<bool, CompilerFailure> {
        let mut alternatives = Vec::new();
        self.collect_spread_alternatives(typed_source, source_ty, &mut alternatives)?;
        Ok(!alternatives.is_empty()
            && alternatives.iter().all(|alternative| {
                matches!(alternative.peel(), Type::Object { .. } | Type::NonPrimitive)
                    || self.resolver().has_index_signature(alternative)
            }))
    }

    /// The index signatures a spread of `ty` keeps, and every signature its
    /// alternatives have. As in tsc, a spread of a union keeps a signature
    /// only where every alternative that copies something has it; an
    /// alternative that is always falsy copies nothing.
    pub(super) fn spread_source_signatures(
        &mut self,
        source: ExprId,
        ty: &Type,
    ) -> Result<SpreadSignatures, crate::compiler_error::CompilerFailure> {
        let mut alternatives = Vec::new();
        self.collect_spread_alternatives(source, ty, &mut alternatives)?;
        // Alternatives combine as successive spread sources do: a signature
        // stays only where every one has it.
        let mut kept = super::records::SpreadIndexes::default();
        let mut all = Vec::new();
        for alternative in &alternatives {
            if is_definitely_falsy(alternative) {
                continue;
            }
            // A spread's copy is writable, whatever its source's signatures.
            let signatures: Vec<_> = self
                .resolver()
                .index_signatures(alternative)
                .into_iter()
                .map(|index| crate::IndexSignature {
                    readonly: false,
                    ..index
                })
                .collect();
            all.extend(signatures.iter().cloned());
            kept.join(signatures);
        }
        Ok(SpreadSignatures {
            kept: kept.finish(),
            all,
        })
    }

    fn collect_spread_alternatives(
        &self,
        id: ExprId,
        ty: &Type,
        out: &mut Vec<Type>,
    ) -> Result<(), crate::compiler_error::CompilerFailure> {
        if let TypedExprKind::Ternary { then_, else_, .. } = self
            .typed_ast
            .try_expr(id)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        {
            for branch in [then_, else_] {
                let branch_ty = self
                    .typed_ast
                    .try_expr(branch)
                    .map_err(crate::typechecker::arena_failure)?
                    .ty
                    .clone();
                self.collect_spread_alternatives(branch, &branch_ty, out)?;
            }
            return Ok(());
        }
        collect_union_members(ty, out);
        Ok(())
    }

    fn infer_array_literal(
        &mut self,
        literal: ExprId,
        elements: Vec<crate::ArrayLiteralElement>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // a tuple-typed hint forks the literal into tuple-literal
        // inference. Tuple-ness is hint-driven — without an annotation the
        // literal still infers as `Type::Array`, matching pre-tuple behavior.
        //
        let has_spread = elements
            .iter()
            .any(|e| matches!(e, crate::ArrayLiteralElement::Spread { .. }));
        // Peel first: a tuple reached through an alias (`type Pair = [A, B]`,
        // including a generic one) is still a tuple hint, and dropping to the
        // array path below would infer `A[]` and fail the assignability check.
        let expected = expected.map(array_literal_hint_shape);
        if let Some(Type::Tuple(expected_elems)) = expected {
            if has_spread {
                return self.infer_spread_tuple_literal(literal, elements, expected_elems, span);
            }
            let plain: Vec<ExprId> = elements
                .into_iter()
                .map(|e| match e {
                    crate::ArrayLiteralElement::Value(id) => Ok(id),
                    crate::ArrayLiteralElement::Spread { .. } => Err(super::inference_failure(
                        "spread reached plain tuple inference",
                    )),
                })
                .collect::<Result<_, _>>()?;
            return self.infer_tuple_literal(literal, plain, expected_elems.clone(), span);
        }

        if let Some(Type::Union(members)) = expected {
            let candidates: Vec<_> = members
                .iter()
                .map(Type::peel)
                .filter(|member| matches!(member, Type::Tuple(_) | Type::Array(_)))
                .cloned()
                .collect();
            if candidates.len() > 1 && candidates.iter().any(|ty| matches!(ty, Type::Tuple(_))) {
                return self.infer_tuple_union_literal(elements, candidates);
            }
            if candidates.len() > 1 {
                let element_types = candidates
                    .iter()
                    .filter_map(|member| match member {
                        Type::Array(element) => Some((**element).clone()),
                        _ => None,
                    })
                    .collect();
                return self.infer_array_union_literal(literal, elements, element_types, span);
            }
        }

        let expected_elem: Option<&Type> = match expected {
            Some(Type::Array(elem)) => Some(elem.as_ref()),
            _ => None,
        };

        if elements.is_empty() {
            // `[]` holds no element, so it is `never[]`, as in tsc, and fits
            // any array type it is used as. The typed node keeps the element
            // type of the slot it lands in, which the array is built with. A
            // slot element type still holding a type parameter stays the
            // expression's own too: generic inference reads it back.
            let slot_elem_ty = expected_elem.cloned().unwrap_or(Type::Never);
            let literal_elem_ty = if type_contains_type_var(&slot_elem_ty) {
                slot_elem_ty.clone()
            } else {
                Type::Never
            };
            return Ok((
                TypedExprKind::ArrayLiteral {
                    elements: Vec::new(),
                    element_ty: slot_elem_ty,
                },
                Type::Array(Box::new(literal_elem_ty)),
            ));
        }

        // Walk elements in source order. The first resolved element
        // (Value or Spread source) seeds the running element type unless
        // an expected concrete hint pins it. A spread's iterable element type
        // participates in unification.
        //
        // The hint informs assignability, but a concrete inferred
        // type takes precedence over an unbound generic-param hint
        // (`TypeVar` / `GenericParam`) — otherwise the array would
        // report its type as `T[]` and lose the concrete-element
        // information a generic call site needs to bind `T`.
        let hint_pins_element_ty = matches!(
            expected_elem,
            Some(t) if !type_contains_type_var(t)
        );
        let errors_before = self.error_count();
        let object_literals = elements
            .iter()
            .map(|element| match element {
                crate::ArrayLiteralElement::Value(id) => {
                    object_normalization::literal_element(self.ast, *id)
                }
                crate::ArrayLiteralElement::Spread { .. } => {
                    Ok(object_normalization::LiteralElement::NONE)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut typed_elements: Vec<crate::TypedArrayElement> = Vec::with_capacity(elements.len());
        let mut element_ty: Option<Type> = if hint_pins_element_ty {
            expected_elem.cloned()
        } else {
            None
        };
        let mut saw_never = false;
        // Unless a hint pins it, the element type stays open, and the elements join
        // by type, as their union where no one type fits them all. An element that
        // can be typed alone takes no hint from the elements before it, as in tsc,
        // and one that can't takes their type only as a guide.
        let open_element_type = !hint_pins_element_ty;
        let normalization = if open_element_type {
            object_normalization::array_normalization(self.ast, &elements)?
        } else {
            None
        };
        // Arrays of object literals type themselves, as their literals would:
        // `[[{ a: 1 }], [{ a: 2, b: 3 }]]` checks no literal against another's
        // fields, and the arrays then join by type.
        let arrays_of_object_literals = open_element_type
            && normalization.is_none()
            && object_normalization::every_array_of_object_literals(self.ast, &elements)?;
        // Under a pinning hint the literal still has a type of its own, as in tsc:
        // `["a"]` checked against `(string | number)[]` is `string[]`.
        let mut own_element_types = Vec::new();
        for el in elements {
            match el {
                crate::ArrayLiteralElement::Value(elem_id) => {
                    let elem_span = self
                        .ast
                        .try_expr(elem_id)
                        .map_err(super::arena_failure)?
                        .span;
                    // An empty array's `never[]` says nothing of what later elements
                    // hold, so it hints none: `[[], [1]]` holds `number[]`. Nor does
                    // a running type of only `null`/`undefined`: the element widens
                    // the type instead (`[undefined, { a: 1 }]`).
                    let sibling_hint = element_ty
                        .as_ref()
                        .filter(|t| !t.holds_no_element() && !is_nullish_only(t));
                    // A literal that will normalize takes a hint only from a running
                    // type of its own shape, which one with other fields can't match.
                    let lacks_running_shape = normalization.is_some()
                        && !object_normalization::has_running_shape(
                            self.ast,
                            elem_id,
                            element_ty.as_ref(),
                        )?;
                    let ValueOperand {
                        typed_expr: typed_id,
                        ty: elem_ty,
                        already_errored,
                    } = if hint_pins_element_ty {
                        self.infer_value_operand(elem_id, expected_elem, None)?
                    } else if self.types_itself(elem_id)? || arrays_of_object_literals {
                        self.infer_value_operand(elem_id, None, None)?
                    } else if let Some(sibling) = sibling_hint
                        && !lacks_running_shape
                        && self.tries_sibling_hint(elem_id)?
                    {
                        self.infer_with_sibling_hint(
                            elem_id,
                            sibling,
                            expected_elem,
                            |this, hint| this.infer_value_operand(elem_id, hint, None),
                        )?
                    } else {
                        // The expected element type reaches here only when it holds
                        // an unbound type parameter: empty arrays and callbacks need
                        // that context, as in tsc.
                        self.infer_value_operand(elem_id, expected_elem, None)?
                    };
                    // A `never` element holds no value (it is read in code no value
                    // reaches), so it neither seeds nor narrows the element type.
                    if matches!(elem_ty.peel(), Type::Never) {
                        saw_never = true;
                        typed_elements.push(crate::TypedArrayElement::Value(typed_id));
                        continue;
                    }
                    if hint_pins_element_ty {
                        own_element_types.push(elem_ty.clone());
                    }
                    let Some(running) = &element_ty else {
                        // First resolved value seeds the running
                        // element type. Hint did not pin it (None
                        // or unbound generic param).
                        //
                        // The seed widens: array elements are mutable, so
                        // `const a = 1; const xs = [a, 2];` is `number[]`, not
                        // `1[]`. An annotation that pins the element type takes
                        // the `hint_pins_element_ty` path above instead.
                        element_ty = Some(elem_ty.widen_literal());
                        typed_elements.push(crate::TypedArrayElement::Value(typed_id));
                        continue;
                    };
                    let join = ElementJoin {
                        widens: open_element_type && !already_errored,
                        joins_errored_element: normalization.is_some() || arrays_of_object_literals,
                    };
                    match self.joined_element_type(running, &elem_ty, join) {
                        Some(joined) => element_ty = Some(joined),
                        // An element that reported an error isn't reported again.
                        None if already_errored => {}
                        // Only a pinned element type is left here, for an element
                        // its own check didn't report.
                        None => self.error_type_mismatch(elem_span, running, &elem_ty, vec![]),
                    }
                    typed_elements.push(crate::TypedArrayElement::Value(typed_id));
                }
                crate::ArrayLiteralElement::Spread {
                    value,
                    span: spread_span,
                } => {
                    // A spread only reads its source, so a readonly one qualifies.
                    // An annotation's element type is the context of an array
                    // literal source, or of a source like `[]` that needs one.
                    let source_needs_context = cannot_be_typed_alone(self.ast, value)?;
                    let source = peel_parens(self.ast, value)?;
                    let takes_array_context = source_needs_context
                        || matches!(
                            self.ast
                                .try_expr(source)
                                .map_err(super::arena_failure)?
                                .kind,
                            ExprKind::ArrayLiteral { .. }
                        );
                    let readonly_array =
                        |t: &Type| Type::Readonly(Box::new(Type::Array(Box::new(t.clone()))));
                    let pinned_hint = element_ty
                        .as_ref()
                        .filter(|_| hint_pins_element_ty && takes_array_context)
                        .map(readonly_array);
                    // Without an annotation, the elements' type is a hint as it is
                    // for a value element. Only `null`/`undefined` so far is no
                    // context for a source that types itself: the spread widens
                    // the element type instead (`[undefined, ...xs]`).
                    let sibling_hint = element_ty
                        .as_ref()
                        .filter(|running| {
                            !hint_pins_element_ty
                                && takes_array_context
                                && (source_needs_context || !is_nullish_only(running))
                        })
                        .map(readonly_array);
                    let errors_before = self.error_count();
                    let (typed_source, source_ty) = match &sibling_hint {
                        Some(sibling) if self.tries_sibling_hint(source)? => self
                            .infer_with_sibling_hint(source, sibling, None, |this, hint| {
                                this.infer_expr(value, hint)
                            })?,
                        _ => self.infer_expr(value, pinned_hint.as_ref())?,
                    };
                    let typed_source =
                        self.materialize_spread_source(typed_source, &source_ty, spread_span)?;
                    let already_errored = self.error_count() > errors_before;
                    if let Some(hint) = &pinned_hint {
                        self.drop_readonly_from_hint_mismatch(value, hint, &source_ty)?;
                    }
                    // Non-array iterables are collected before codegen copies the
                    // chunk. Every downstream literal-type pass sees an array.
                    let peeled_source = self
                        .typed_ast
                        .try_expr(typed_source)
                        .map_err(super::arena_failure)?
                        .ty
                        .peel()
                        .clone();
                    if hint_pins_element_ty {
                        own_element_types.extend(spread_element_type(&peeled_source));
                    }
                    match spread_element_type(&peeled_source) {
                        // A `Type::Error` source was already reported by inner inference.
                        None if matches!(peeled_source, Type::Error) => {}
                        // An empty source adds no element, as a `never` value doesn't.
                        Some(Type::Never) => saw_never = true,
                        None => self.error_with_help(
                            spread_span,
                            ts::not_iterable(&peeled_source),
                            vec!["a spread element takes an array or another iterable".to_string()],
                        ),
                        Some(elem_t) => match &element_ty {
                            // Widens for the same reason as the value seed above.
                            None => element_ty = Some(elem_t.widen_literal()),
                            // Joins as a value element would. A source that reported
                            // an error and fits no common type isn't reported again.
                            Some(running) if open_element_type => {
                                let join = ElementJoin {
                                    widens: !already_errored,
                                    joins_errored_element: false,
                                };
                                if let Some(joined) =
                                    self.joined_element_type(running, &elem_t, join)
                                {
                                    element_ty = Some(joined);
                                }
                            }
                            Some(running)
                                if !already_errored
                                    && !assignable(&elem_t, running, self.resolver()) =>
                            {
                                if spread_element_type(source_ty.peel()).is_some() {
                                    let expected_source = Type::Readonly(Box::new(Type::Array(
                                        Box::new(running.clone()),
                                    )));
                                    let help = self.render_help_list(
                                        self.type_mismatch_help(&expected_source, &source_ty),
                                    );
                                    self.error_type_mismatch(
                                        self.ast
                                            .try_expr(value)
                                            .map_err(super::arena_failure)?
                                            .span,
                                        expected_source.peel(),
                                        &source_ty,
                                        help,
                                    );
                                } else {
                                    self.error_type_mismatch(spread_span, running, &elem_t, vec![]);
                                }
                            }
                            Some(_) => {}
                        },
                    }
                    // Push the source even when it was rejected, so the typed AST stays
                    // well-formed for downstream passes.
                    typed_elements.push(crate::TypedArrayElement::Spread(typed_source));
                }
            }
        }

        // Reached only without a pinning hint, which seeds `element_ty`
        // above. When no element fixed an element type, take `never` if the
        // elements were all `never` (`[x]` is `never[]`, as in TypeScript, and
        // a generic hint then infers from it); else the hint, or `Type::Error`
        // (every spread had an invalid source) rather than panicking.
        let element_ty = element_ty.unwrap_or_else(|| {
            if saw_never {
                Type::Never
            } else {
                expected_elem.cloned().unwrap_or(Type::Error)
            }
        });
        // The seed widened every literal type to check the elements against;
        // the regular ones stay, as in TypeScript: `[h]` with `h: "hello"` is
        // `"hello"[]`.
        let element_ty = if let Some(normalizing) = &normalization {
            // tsc reduces the literals' types to those no other is a subtype
            // of before normalizing them against one another. An element that
            // reported an error still normalizes, so reads of its siblings'
            // fields don't report again.
            let element_types = self.array_literal_element_types(&typed_elements)?;
            let reduced = self.without_fresh_subtypes(element_types);
            object_normalization::normalized(&reduced, normalizing)
        } else if hint_pins_element_ty {
            if self.error_count() == errors_before && !own_element_types.is_empty() {
                Type::union(own_element_types)
            } else {
                element_ty
            }
        } else if self.error_count() > errors_before {
            self.kept_element_type(element_ty, &typed_elements)?
        } else {
            let element_ty =
                self.best_common_element_type(element_ty, &typed_elements, &object_literals)?;
            self.kept_element_type(element_ty, &typed_elements)?
        };

        Ok((
            TypedExprKind::ArrayLiteral {
                elements: typed_elements,
                element_ty: element_ty.clone(),
            },
            Type::Array(Box::new(element_ty)),
        ))
    }

    /// Keep arrays on their direct-copy path; collect other iterables through
    /// the same bounded, fuel-charged host operation as `Array.from`. The fixed
    /// prelude reference cannot be redirected by a local binding named `Array`.
    fn materialize_spread_source(
        &mut self,
        source: ExprId,
        ty: &Type,
        span: Span,
    ) -> Result<ExprId, CompilerFailure> {
        if spread_element_type(ty.peel()).is_some() {
            return Ok(source);
        }
        let Some(element) = self.spread_iterable_element(ty) else {
            return Ok(source);
        };
        let receiver = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::GlobalRef {
                    mangled: crate::mangle::prelude("Array"),
                    name: Ident {
                        name: "Array".into(),
                        span,
                    },
                },
                ty: Type::prelude_interface("ArrayConstructor", Vec::new()),
                span,
            })
            .map_err(super::arena_failure)?;
        let mapper = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Undefined,
                ty: Type::Undefined,
                span,
            })
            .map_err(super::arena_failure)?;
        self.typed_ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::MethodCall {
                    receiver,
                    iface: crate::mangle::prelude("ArrayConstructor"),
                    member: crate::Member::Named(Ident {
                        name: "from".into(),
                        span,
                    }),
                    args: vec![source, mapper],
                    type_predicate: None,
                    private_name: None,
                },
                ty: Type::Array(Box::new(element)),
                span,
            })
            .map_err(super::arena_failure)
    }

    pub(super) fn spread_iterable_element(&mut self, ty: &Type) -> Option<Type> {
        if let Type::Union(members) = ty.peel() {
            let elements = members
                .iter()
                .map(|member| self.spread_iterable_element(member))
                .collect::<Option<Vec<_>>>()?;
            return Some(Type::union(elements));
        }
        self.classify_for_of_source(ty).map(|(element, _)| element)
    }

    /// An array literal expected as a union of array types, as tsc types it: each
    /// element takes any member's element type as its context, and the literal
    /// is the first member whose element type every element fits. `[]` is the
    /// first member, as its `never[]` in tsc fits them all. When no member fits
    /// every element, the literal keeps the union of the elements' context, which
    /// the caller then reports against the union.
    fn infer_array_union_literal(
        &mut self,
        literal: ExprId,
        elements: Vec<crate::ArrayLiteralElement>,
        member_elements: Vec<Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let context = if elements.is_empty() {
            member_elements.first().cloned().unwrap_or(Type::Error)
        } else {
            Type::union(member_elements.clone())
        };
        let errors_before = self.error_count();
        let (kind, ty) = self.infer_array_literal(
            literal,
            elements,
            Some(&Type::Array(Box::new(context))),
            span,
        )?;
        let TypedExprKind::ArrayLiteral { elements, .. } = kind else {
            return Ok((kind, ty));
        };
        let element_types = self.array_literal_element_types(&elements)?;
        let fitting = member_elements.into_iter().find(|member| {
            element_types
                .iter()
                .all(|element| assignable(element, member, self.resolver()))
        });
        // An element that failed its context was reported already, and the
        // literal as a whole needn't be again.
        let element_ty = match (fitting, ty) {
            (Some(member), _) => member,
            _ if self.error_count() > errors_before => Type::Error,
            (None, Type::Array(element)) => *element,
            (None, _) => Type::Error,
        };
        Ok((
            TypedExprKind::ArrayLiteral {
                elements,
                element_ty: element_ty.clone(),
            },
            Type::Array(Box::new(element_ty)),
        ))
    }

    /// The type each element of a typed array literal holds: a value's own type,
    /// and the element type of a spread's source.
    fn array_literal_element_types(
        &self,
        elements: &[crate::TypedArrayElement],
    ) -> Result<Vec<Type>, CompilerFailure> {
        let mut types = Vec::with_capacity(elements.len());
        for element in elements {
            let ty = &self
                .typed_ast
                .try_expr(element.expr_id())
                .map_err(crate::typechecker::arena_failure)?
                .ty;
            match element {
                crate::TypedArrayElement::Value(_) => types.push(ty.clone()),
                // A spread literal took the union's context too, so its own
                // elements say what it holds: `[...[1, 2], 3]` holds numbers.
                crate::TypedArrayElement::Spread(source) => {
                    match &self
                        .typed_ast
                        .try_expr(*source)
                        .map_err(crate::typechecker::arena_failure)?
                        .kind
                    {
                        TypedExprKind::ArrayLiteral { elements, .. } => {
                            types.extend(self.array_literal_element_types(elements)?);
                        }
                        _ => types.extend(spread_element_type(ty.peel())),
                    }
                }
            }
        }
        Ok(types)
    }

    /// The element type of an array literal that so far held only `null` or
    /// `undefined`, once a value with a type of its own arrives.
    fn widen_nullish_seed(running: &Type, elem: &Type) -> Option<Type> {
        if is_nullish_only(running) && !is_nullish_only(elem) {
            let undefined_as_value = |ty: &Type| match ty.peel() {
                Type::Void => Type::Undefined,
                Type::Union(members) => Type::union(
                    members
                        .iter()
                        .map(|m| match m.peel() {
                            Type::Void => Type::Undefined,
                            _ => m.clone(),
                        })
                        .collect(),
                ),
                _ => ty.clone(),
            };
            Some(Type::union(vec![
                undefined_as_value(running),
                elem.widen_literal(),
            ]))
        } else {
            None
        }
    }

    /// The running element type widened by `null`/`undefined`: an element that
    /// is the running type plus a nullish member, or a nullish seed followed by
    /// a value.
    fn widen_by_nullish(&self, running: &Type, elem: &Type) -> Option<Type> {
        if let Some(widened) = Self::widen_nullish_seed(running, elem) {
            return Some(widened);
        }
        if assignable(elem, running, self.resolver()) {
            return None;
        }
        let present = super::narrowing::strip_nullish(elem);
        if present == *elem || !assignable(&present, running, self.resolver()) {
            return None;
        }
        let mut members = vec![running.clone()];
        if elem.spells_null() {
            members.push(Type::Null);
        }
        if elem.spells_undefined() {
            members.push(Type::Undefined);
        }
        Some(Type::union(members))
    }

    /// The element type once `elem_ty` joins the `running` one, or `None` when
    /// they don't join.
    fn joined_element_type(
        &self,
        running: &Type,
        elem_ty: &Type,
        join: ElementJoin,
    ) -> Option<Type> {
        // `[o.x, o.y]` with an optional `y` is `(number | undefined)[]`, as in
        // TypeScript.
        if join.widens
            && let Some(widened) = self.widen_by_nullish(running, elem_ty)
        {
            return Some(widened);
        }
        if assignable(elem_ty, running, self.resolver()) {
            return Some(running.clone());
        }
        // A later element every earlier one fits becomes the element type, as
        // tsc's best common type: `[(x) => x, (x, y) => x * y]` holds
        // two-parameter functions.
        if join.widens && assignable(running, elem_ty, self.resolver()) {
            return Some(elem_ty.widen_literal());
        }
        if !join.widens && !join.joins_errored_element {
            return None;
        }
        // Elements no one type fits hold their union, as in tsc: `[1, "x"]` is
        // `(number | string)[]`. Each join copies the union so far, so it draws
        // on the type work allowance; past it the element type is an error and
        // the literal is reported as too large. The union takes `running`'s
        // place, its members flattening in, and `elem_ty` joins as a member.
        let mut budget = self.type_limits.budget();
        let joined = budget
            .charge_copy(running, 1)
            .and_then(|()| budget.charge_copy(elem_ty, 2))
            .map(|()| Type::union(vec![running.clone(), elem_ty.widen_literal()]));
        Some(self.type_limits.type_or_error(joined))
    }

    /// Whether an array element, or a spread source, that no annotation pins
    /// is inferred first with the type of the elements before it as its hint
    /// (see [`Self::infer_with_sibling_hint`]): one that needs a hint, unless
    /// it is inside an element inferred again alone.
    fn tries_sibling_hint(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        Ok(!self.array_elements_typed_alone && self.needs_hint(expr)?)
    }

    /// Infers an array element, or a spread source, with `sibling`, the type
    /// of the elements before it, as its hint, and keeps that result when it
    /// reports no error. Otherwise the element is inferred again with only
    /// `alone` as its hint, as tsc infers every element, and that result
    /// stands, errors included, so the elements' type never adds an error.
    fn infer_with_sibling_hint<R>(
        &mut self,
        element: ExprId,
        sibling: &Type,
        alone: Option<&Type>,
        mut infer: impl FnMut(&mut Self, Option<&Type>) -> Result<R, CompilerFailure>,
    ) -> Result<R, CompilerFailure> {
        let diagnostics_before = self.diagnostics.len();
        let errors_before = self.error_count();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        // A discarded attempt must not leave the element's writes behind: a
        // read before a write would see the write's narrowing, and a read
        // before a `push` the array's wider type. An element that changes no
        // flow needs no snapshot: a call drops narrowings only by running a
        // function literal on the spot, which is a write.
        let flow = if self.changes_no_flow(element)? {
            None
        } else {
            Some(self.copy_flow())
        };
        let hinted = infer(self, Some(sibling))?;
        if self.error_count() == errors_before {
            return Ok(hinted);
        }
        self.diagnostics.truncate(diagnostics_before);
        self.typed_ast.rest_packed_calls = rest_packed_before;
        if let Some(flow) = flow {
            self.restore_flow(flow);
        }
        // The array literals inside an element inferred alone are inferred alone
        // too, so the work grows with their nesting depth rather than doubling
        // at each level.
        let enclosing = std::mem::replace(&mut self.array_elements_typed_alone, true);
        let inferred = infer(self, alone);
        self.array_elements_typed_alone = enclosing;
        inferred
    }

    /// Whether an expression reads a variable, a field or `this`.
    fn is_read(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let id = peel_parens(self.ast, expr)?;
        Ok(matches!(
            self.ast.try_expr(id).map_err(super::arena_failure)?.kind,
            ExprKind::Identifier(_) | ExprKind::FieldAccess { .. } | ExprKind::This
        ))
    }

    /// Whether an array element is typed on its own rather than with the type
    /// of the elements before it as its hint: an identifier or field read,
    /// `null`, a fully annotated function, or an object literal none of whose
    /// fields needs a hint.
    fn types_itself(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let id = peel_parens(self.ast, expr)?;
        Ok(
            match &self.ast.try_expr(id).map_err(super::arena_failure)?.kind {
                ExprKind::Identifier(_)
                | ExprKind::FieldAccess { .. }
                | ExprKind::This
                | ExprKind::Null => true,
                ExprKind::Arrow { .. } | ExprKind::FunctionExpression { .. } => {
                    self.is_fully_annotated_function(id)?
                }
                ExprKind::ObjectLiteral { .. } => !self.needs_hint(id)?,
                ExprKind::New {
                    callee, type_args, ..
                } => type_args.is_some() || self.names_non_generic_class(*callee)?,
                _ => false,
            },
        )
    }

    /// Whether `callee` names a class without type parameters, whose `new`
    /// takes nothing from a hint.
    fn names_non_generic_class(&self, callee: ExprId) -> Result<bool, CompilerFailure> {
        let ExprKind::Identifier(ident) = &self
            .ast
            .try_expr(callee)
            .map_err(super::arena_failure)?
            .kind
        else {
            return Ok(false);
        };
        Ok(self.lookup_named_type(&ident.name).is_some_and(|symbol| {
            matches!(&symbol.kind, crate::TypeKind::Class { generics, .. } if generics.is_empty())
        }))
    }

    /// Whether an expression needs a hint to be typed. Leaves that type themselves
    /// need none, an expression built from others needs one when a part does, and
    /// any other kind, such as a call that may infer from its return type, is
    /// assumed to.
    fn needs_hint(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let id = peel_parens(self.ast, expr)?;
        Ok(
            match &self.ast.try_expr(id).map_err(super::arena_failure)?.kind {
                ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::Identifier(_)
                | ExprKind::FieldAccess { .. }
                | ExprKind::This
                | ExprKind::TemplateLiteral { .. }
                | ExprKind::Unary { .. }
                | ExprKind::Typeof { .. }
                | ExprKind::Void { .. }
                | ExprKind::IndexAccess { .. }
                | ExprKind::As { .. }
                | ExprKind::InstanceOf { .. } => false,
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.any_needs_hint([*lhs, *rhs].into_iter())?
                }
                ExprKind::Arrow { .. } | ExprKind::FunctionExpression { .. } => {
                    !self.is_fully_annotated_function(id)?
                }
                ExprKind::ObjectLiteral { members } => {
                    self.any_needs_hint(members.iter().map(crate::ObjectLiteralMember::value))?
                }
                ExprKind::ArrayLiteral { elements } => {
                    elements.is_empty()
                        || self.any_needs_hint(
                            elements.iter().map(crate::ArrayLiteralElement::value),
                        )?
                }
                ExprKind::Ternary { then_, else_, .. } => {
                    self.needs_hint(*then_)? || self.needs_hint(*else_)?
                }
                _ => true,
            },
        )
    }

    fn any_needs_hint(
        &self,
        mut exprs: impl Iterator<Item = ExprId>,
    ) -> Result<bool, CompilerFailure> {
        exprs.try_fold(false, |found, expr| Ok(found || self.needs_hint(expr)?))
    }

    /// A spread source is hinted `readonly T[]` only so a readonly source is
    /// accepted; any mismatch left is in the elements, so the diagnostic names the
    /// `T[]` the writer thinks in rather than a `readonly` they never wrote.
    fn drop_readonly_from_hint_mismatch(
        &mut self,
        source: ExprId,
        hint: &Type,
        actual: &Type,
    ) -> Result<(), CompilerFailure> {
        let span = self
            .ast
            .try_expr(source)
            .map_err(super::arena_failure)?
            .span;
        let reports_hint = self.diagnostics.last().is_some_and(|diagnostic| {
            diagnostic.span == span && self.reports_mismatch(diagnostic, hint, actual)
        });
        if reports_hint {
            let message = self.mismatch_message(MismatchSite::Assignment, hint.peel(), actual);
            if let Some(diagnostic) = self.diagnostics.last_mut() {
                diagnostic.message = message;
            }
        }
        Ok(())
    }

    fn report_contextual_mismatch(
        &mut self,
        span: Span,
        expected: &Type,
        actual: &Type,
        context: String,
        already_errored: bool,
    ) {
        if !already_errored {
            self.error_type_mismatch(span, expected, actual, vec![context]);
            return;
        }
        // Keep the inner diagnostic's help and location while adding slot context.
        let reports_mismatch = self.diagnostics.last().is_some_and(|diagnostic| {
            diagnostic.span == span && self.reports_mismatch(diagnostic, expected, actual)
        });
        if reports_mismatch && let Some(diagnostic) = self.diagnostics.last_mut() {
            diagnostic.help.insert(0, context);
        }
    }

    fn infer_spread_tuple_literal(
        &mut self,
        literal: ExprId,
        elements: Vec<crate::ArrayLiteralElement>,
        expected: &crate::types::TupleType,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut typed = Vec::with_capacity(elements.len());
        let mut slots = crate::types::TupleType::from(Vec::new());
        let mut diagnosed = Vec::new();
        for element in &elements {
            match element {
                crate::ArrayLiteralElement::Value(value) => {
                    let errors_before = self.error_count();
                    let first_position = slots.required_len();
                    let last_position = slots.len();
                    let hint = tuple_position_hint(expected, first_position, last_position);
                    let (id, ty) = self.infer_expr(*value, hint.as_ref())?;
                    slots = append_tuple_literal_types(slots, &vec![ty].into(), &self.type_limits)
                        .map_err(super::type_limit_at(span))?;
                    diagnosed.resize(slots.len(), false);
                    if self.error_count() > errors_before {
                        for diagnosed in diagnosed
                            .iter_mut()
                            .take(last_position.saturating_add(1))
                            .skip(first_position)
                        {
                            *diagnosed = true;
                        }
                    }
                    typed.push(crate::TypedArrayElement::Value(id));
                }
                crate::ArrayLiteralElement::Spread { value, span } => {
                    let (id, ty) = self.infer_expr(*value, None)?;
                    match ty.peel() {
                        Type::Tuple(types) if !types.is_variadic() => {
                            slots = append_tuple_literal_types(slots, types, &self.type_limits)
                                .map_err(super::type_limit_at(*span))?;
                            diagnosed.resize(slots.len(), false);
                        }
                        Type::Error => {},
                        _ => self.error_with_help(*span,
                            format!("tuple literal spread requires a fixed-length tuple, got `{ty}`"),
                            vec!["annotate the spread source as a tuple, or use an array result type".into()]),
                    }
                    typed.push(crate::TypedArrayElement::Spread(id));
                }
            }
        }
        if slots.required_len() < expected.required_len() || slots.len() > expected.len() {
            self.report_tuple_length(literal, span, &slots, expected);
        }
        for ((actual, want), already_errored) in
            slots.elements.iter_mut().zip(expected).zip(diagnosed)
        {
            if matches!(want, Type::TypeVar(_) | Type::GenericParam { .. }) {
                continue;
            }
            if !already_errored && !assignable(actual, want, self.resolver()) {
                self.error_type_mismatch(span, want, actual, vec![]);
            }
            *actual = want.clone();
        }
        // Both literals use erased $Array storage. Preserve the positional type
        // on the expression while reusing spread evaluation and copying.
        Ok((
            TypedExprKind::ArrayLiteral {
                elements: typed,
                element_ty: Type::Unknown,
            },
            Type::Tuple(slots),
        ))
    }

    /// Keep the inferred slots rather than the union of contextual slots: the
    /// enclosing assignment must still validate one complete tuple variant.
    fn infer_tuple_union_literal(
        &mut self,
        elements: Vec<crate::ArrayLiteralElement>,
        mut candidates: Vec<Type>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if !elements
            .iter()
            .any(|element| matches!(element, crate::ArrayLiteralElement::Spread { .. }))
        {
            let matching: Vec<_> = candidates
                .iter()
                .filter(|candidate| match candidate {
                    Type::Tuple(slots) => {
                        elements.len() >= slots.required_len() && elements.len() <= slots.len()
                    }
                    _ => true,
                })
                .cloned()
                .collect();
            if !matching.is_empty() {
                candidates = matching;
            }
        }
        let mut typed = Vec::with_capacity(elements.len());
        let mut slots = crate::types::TupleType::from(Vec::new());
        let allows_array = candidates.iter().any(|ty| matches!(ty, Type::Array(_)));
        let mut has_array_spread = false;
        for element in elements {
            match element {
                crate::ArrayLiteralElement::Value(value) => {
                    let hints: Vec<_> = candidates
                        .iter()
                        .filter_map(|candidate| match candidate {
                            Type::Tuple(tuple) if !has_array_spread => {
                                tuple_position_hint(tuple, slots.required_len(), slots.len())
                            }
                            Type::Array(element) => Some((**element).clone()),
                            _ => None,
                        })
                        .collect();
                    let hint = (!hints.is_empty()).then(|| Type::union(hints));
                    let (id, ty) = self.infer_expr(value, hint.as_ref())?;
                    let span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
                    slots = append_tuple_literal_types(slots, &vec![ty].into(), &self.type_limits)
                        .map_err(super::type_limit_at(span))?;
                    typed.push(crate::TypedArrayElement::Value(id));
                }
                crate::ArrayLiteralElement::Spread { value, span } => {
                    let (id, ty) = self.infer_expr(value, None)?;
                    let id = if allows_array {
                        self.materialize_spread_source(id, &ty, span)?
                    } else {
                        id
                    };
                    let ty = self
                        .typed_ast
                        .try_expr(id)
                        .map_err(super::arena_failure)?
                        .ty
                        .clone();
                    match ty.peel() {
                        Type::Tuple(types) if !types.is_variadic() => {
                            slots = append_tuple_literal_types(slots, types, &self.type_limits)
                                .map_err(super::type_limit_at(span))?;
                        }
                        Type::Array(element) if allows_array => {
                            has_array_spread = true;
                            slots = append_tuple_literal_types(slots, &vec![(**element).clone()].into(), &self.type_limits)
                                .map_err(super::type_limit_at(span))?;
                        }
                        Type::Error => {},
                        _ => self.error_with_help(span,
                            format!("tuple literal spread requires a fixed-length tuple, got `{ty}`"),
                            vec!["annotate the spread source as a tuple, or use an array result type".into()]),
                    }
                    typed.push(crate::TypedArrayElement::Spread(id));
                }
            }
            let matching: Vec<_> = candidates
                .iter()
                .filter(|candidate| match candidate {
                    Type::Tuple(tuple) => {
                        !has_array_spread
                            && slots.len() <= tuple.len()
                            && slots.iter().zip(tuple).all(|(actual, expected)| {
                                assignable(actual, expected, self.resolver())
                            })
                    }
                    Type::Array(element) => slots
                        .iter()
                        .all(|actual| assignable(actual, element, self.resolver())),
                    _ => false,
                })
                .cloned()
                .collect();
            if !matching.is_empty() {
                candidates = matching;
            }
        }
        Ok((
            TypedExprKind::ArrayLiteral {
                elements: typed,
                element_ty: Type::Unknown,
            },
            if has_array_spread {
                Type::Array(Box::new(Type::union(slots.elements)))
            } else {
                Type::Tuple(slots)
            },
        ))
    }

    /// An unannotated array literal that an array pattern destructures: a tuple
    /// of its elements' widened types, as TypeScript infers from the pattern.
    fn infer_pattern_tuple_literal(
        &mut self,
        literal: ExprId,
        elements: Vec<crate::ArrayLiteralElement>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut typed_elements = Vec::with_capacity(elements.len());
        let mut element_types = Vec::with_capacity(elements.len());
        let defaults = self
            .ast
            .tuple_pattern_defaults
            .get(&literal)
            .cloned()
            .unwrap_or_default();
        for (index, element) in elements.iter().enumerate() {
            let crate::ArrayLiteralElement::Value(id) = element else {
                return self.infer_array_literal(literal, elements, None, span);
            };
            let (typed_id, ty) = self.infer_expr(*id, None)?;
            let widened = self.widen_fresh_literals(typed_id, &ty)?;
            let element_ty = match defaults.get(&index) {
                Some(&default) => {
                    self.keep_default_context_literals(literal, default, *id, widened)?
                }
                None => widened,
            };
            element_types.push(element_ty);
            typed_elements.push(typed_id);
        }
        let tuple = crate::types::TupleType::from(element_types.clone());
        Ok((
            TypedExprKind::TupleLiteral {
                elements: typed_elements,
                element_types,
            },
            Type::Tuple(tuple),
        ))
    }

    /// The type an unannotated parameter takes from its `default`: the
    /// default's type widened, padded as TypeScript pads it from the
    /// parameter's pattern, so a caller may pass the slots and properties the
    /// pattern gives defaults that the default lacks. The default's own type
    /// stays unpadded.
    pub(super) fn parameter_default_type(
        &mut self,
        default: ExprId,
    ) -> Result<Type, CompilerFailure> {
        let ty = self.infer_expr(default, None)?.1.widen_literal();
        let literal = peel_parens(self.ast, default)?;
        Ok(match ty {
            Type::Tuple(mut tuple) => {
                let padding = self.tuple_pattern_padding(literal)?;
                tuple.optional += padding.len();
                tuple.elements.extend(padding);
                Type::Tuple(tuple)
            }
            Type::Object {
                index,
                more_indexes,
                mut fields,
            } => {
                for (name, ty) in self.object_pattern_padding(literal)? {
                    fields
                        .entry(name)
                        .or_insert_with(|| crate::ObjectField::optional(ty));
                }
                Type::Object {
                    index,
                    more_indexes,
                    fields,
                }
            }
            ty => ty,
        })
    }

    /// The optional elements a parameter's tuple default gains for the
    /// pattern's slots past its end: each defaulted slot typed as its default
    /// widened, or `undefined`, and a hole `unknown`, since it reads nothing.
    /// A default that can't be typed before the pattern binds ends the
    /// padding there.
    fn tuple_pattern_padding(&mut self, literal: ExprId) -> Result<Vec<Type>, CompilerFailure> {
        let Some(defaults) = self.ast.tuple_pattern_pad_defaults.get(&literal).cloned() else {
            return Ok(Vec::new());
        };
        let mut padding = Vec::with_capacity(defaults.len());
        for default in defaults {
            let Some(default) = default else {
                padding.push(Type::Unknown);
                continue;
            };
            let Some(ty) = self.speculative_expr_type(default, false, false)? else {
                break;
            };
            padding.push(Type::union(vec![ty, Type::Undefined]));
        }
        Ok(padding)
    }

    /// The type of `default`, inferred ahead of where it is inferred for real,
    /// as a pattern default before the pattern binds its names or a call's
    /// argument before its callee, with its fresh literals widened unless
    /// `keep_literals` (a `const` declaration's). It sees the narrowing in
    /// effect where it stands when `sees_narrowing`, and none as a parameter's
    /// default. An expression in error there has none; it reports its errors
    /// when it is inferred for real.
    pub(super) fn speculative_expr_type(
        &mut self,
        default: ExprId,
        keep_literals: bool,
        sees_narrowing: bool,
    ) -> Result<Option<Type>, CompilerFailure> {
        if let Some(ty) = super::forward_globals::stated_literal_type(self.ast, default)? {
            return Ok(Some(if keep_literals {
                ty
            } else {
                ty.widen_literal()
            }));
        }
        let infer = |this: &mut Self| {
            let errors_before = this.error_count();
            let (typed, ty) = this.infer_expr(default, None)?;
            if this.error_count() != errors_before {
                return Ok(None);
            }
            if keep_literals {
                return Ok(Some(ty));
            }
            this.widen_fresh_literals(typed, &ty).map(Some)
        };
        if sees_narrowing {
            self.with_expression_trial(infer)
        } else {
            self.with_parameter_type_trial(infer)
        }
    }

    /// The type a pattern source's element `value`, widened to `widened`, takes
    /// with its slot's `default` as context, as TypeScript types the literal
    /// with the pattern as its contextual type: a literal keeps its type where
    /// the default's type has literals of its kind (`false` against `true`,
    /// whose type is `boolean`, under `let`), through nested object literals.
    fn keep_default_context_literals(
        &mut self,
        literal: ExprId,
        default: ExprId,
        value: ExprId,
        widened: Type,
    ) -> Result<Type, CompilerFailure> {
        if !may_keep_literal(self.ast, value)? {
            return Ok(widened);
        }
        let keep_literals = self.ast.const_pattern_sources.contains(&literal);
        let Some(context) = self.speculative_expr_type(default, keep_literals, true)? else {
            return Ok(widened);
        };
        contextual_literal_type(self.ast, value, widened, &context)
    }

    /// An object literal an object pattern takes apart, typed as TypeScript
    /// types it from the pattern: each property the pattern gives a default
    /// is optional, since the default stands in for it.
    fn infer_pattern_object_literal(
        &mut self,
        literal: ExprId,
        members: Vec<crate::ObjectLiteralMember>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let values: BTreeMap<String, ExprId> = members
            .iter()
            .filter_map(|member| match member {
                crate::ObjectLiteralMember::Field(field) => {
                    Some((field.name.name.clone(), field.value))
                }
                _ => None,
            })
            .collect();
        let (kind, ty) = self.infer_object_literal_expr(literal, members, None, span)?;
        let Type::Object {
            index,
            more_indexes,
            mut fields,
        } = ty.clone()
        else {
            return Ok((kind, ty));
        };
        let defaulted = self
            .ast
            .object_pattern_sources
            .get(&literal)
            .cloned()
            .unwrap_or_default();
        for (name, default) in defaulted {
            let Some(field) = fields.get_mut(&name) else {
                continue;
            };
            field.optional = true;
            if let (Some(default), Some(&value)) = (default, values.get(&name)) {
                let widened = field.ty.clone();
                field.ty = self.keep_default_context_literals(literal, default, value, widened)?;
            }
        }
        let target = Type::Object {
            index,
            more_indexes,
            fields,
        };
        let value = self.push_synthetic_expr(kind, ty, span)?;
        Ok((
            TypedExprKind::Cast {
                value,
                target_ty: target.clone(),
                check: None,
            },
            target,
        ))
    }

    /// The optional properties a parameter's object default gains for the
    /// pattern's defaulted properties it lacks, each typed as its default
    /// widened. A default that can't be typed before the pattern binds adds
    /// no property.
    fn object_pattern_padding(
        &mut self,
        literal: ExprId,
    ) -> Result<Vec<(String, Type)>, CompilerFailure> {
        let Some(defaults) = self.ast.object_pattern_pad_defaults.get(&literal).cloned() else {
            return Ok(Vec::new());
        };
        let mut padding = Vec::with_capacity(defaults.len());
        for (name, default) in defaults {
            let Some(ty) = self.speculative_expr_type(default, false, false)? else {
                continue;
            };
            padding.push((name, ty));
        }
        Ok(padding)
    }

    /// array-literal expression interpreted as a tuple. Caller
    /// has already established that `expected` is `Type::Tuple`. Each
    /// source element is inferred against its position's expected type;
    /// arity mismatch and element-type mismatches produce diagnostics
    /// but the returned `Type::Tuple(...)` still reflects the
    /// annotation so downstream type-checking doesn't cascade.
    fn infer_tuple_literal(
        &mut self,
        literal: ExprId,
        elements: Vec<ExprId>,
        expected_elems: crate::types::TupleType,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if elements.len() < expected_elems.required_len() || elements.len() > expected_elems.len() {
            // Still infer each element so any nested errors get
            // reported. Pair against the available expected slots;
            // extra source elements get no hint, extra expected slots
            // are silently unfilled in the typed AST.
            let mut typed_elements: Vec<ExprId> = Vec::with_capacity(elements.len());
            let mut element_types = Vec::with_capacity(elements.len());
            for (i, elem_id) in elements.iter().enumerate() {
                let hint = expected_elems.get(i);
                let (typed_id, ty) = self.infer_expr(*elem_id, hint)?;
                typed_elements.push(typed_id);
                element_types.push(ty.widen_literal());
            }
            self.report_tuple_length(literal, span, &element_types.into(), &expected_elems);
            return Ok((
                TypedExprKind::TupleLiteral {
                    elements: typed_elements,
                    element_types: expected_elems.to_vec(),
                },
                Type::Tuple(expected_elems),
            ));
        }

        // A generic call's argument types its function literal elements with
        // an unannotated parameter last, each with what the other elements
        // bound, as tsc's intra-expression inference does. The elements still
        // run in source order.
        let mut order: Vec<usize> = (0..elements.len()).collect();
        if self.infers_one_at_a_time(literal) {
            let mut context_sensitive = Vec::new();
            for (index, elem_id) in elements.iter().enumerate() {
                if self.is_context_sensitive_function(*elem_id)? {
                    context_sensitive.push(index);
                }
            }
            order.retain(|index| !context_sensitive.contains(index));
            order.extend(context_sensitive);
        }
        let mut inferred: Vec<Option<(ExprId, Type)>> = vec![None; elements.len()];
        for index in order {
            let (Some(elem_id), Some(expected_ty)) =
                (elements.get(index), expected_elems.get(index))
            else {
                continue;
            };
            let element = self.infer_tuple_element(literal, index, *elem_id, expected_ty)?;
            if let Some(slot) = inferred.get_mut(index) {
                *slot = Some(element);
            }
        }
        let (typed_elements, slot_types): (Vec<ExprId>, Vec<Type>) =
            inferred.into_iter().flatten().unzip();

        Ok((
            TypedExprKind::TupleLiteral {
                elements: typed_elements,
                element_types: slot_types.clone(),
            },
            Type::Tuple(slot_types.into()),
        ))
    }

    /// Infer element `index` of the tuple literal `literal` against its slot
    /// `expected_ty`, returning the typed element and the slot's type.
    fn infer_tuple_element(
        &mut self,
        literal: ExprId,
        index: usize,
        elem_id: ExprId,
        expected_ty: &Type,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let elem_span = self
            .ast
            .try_expr(elem_id)
            .map_err(super::arena_failure)?
            .span;
        let errors_before = self.error_count();
        let index = index.to_string();
        let hint = self.argument_slot_hint(literal, &index);
        let (typed_id, elem_ty) =
            self.infer_argument_slot_value(literal, &index, elem_id, |this| {
                this.infer_expr(elem_id, Some(hint.as_ref().unwrap_or(expected_ty)))
            })?;
        // Unbound generic-param slots take the inferred element type —
        // `new Map([["a", 1]])` must report `[string, number]`, not
        // `[K, V]`, so the call site can bind K and V.
        let slot = if is_type_parameter_position(expected_ty) {
            self.widen_fresh_literals(typed_id, &elem_ty)?
        } else if type_contains_type_var(expected_ty) {
            // A slot naming a type parameter still being inferred takes
            // the element's own type too: `{ v: "x" }` for `{ v: T }`
            // must reach the call as `{ v: string }` to bind `T`.
            elem_ty
        } else if assignable(&elem_ty, expected_ty, self.resolver()) {
            // The literal keeps its own element type, as in tsc; the slot it
            // lands in has already accepted it.
            elem_ty
        } else {
            if self.error_count() == errors_before {
                self.error_type_mismatch(elem_span, expected_ty, &elem_ty, vec![]);
            }
            expected_ty.clone()
        };
        self.infer_from_argument_slot(literal, &index, &slot);
        Ok((typed_id, slot))
    }

    /// Whether a user binding named `name` — local, top-level, or another `case`
    /// clause's — hides the prelude namespace of that name (`const Math = { … }`
    /// makes `Math.floor` the user's).
    /// Only for namespaces the prelude does not itself bind at top level: `BigInt` is a
    /// top-level constructor binding, so it would always read as shadowed.
    fn shadows_namespace(&self, name: &str) -> bool {
        self.scopes.get(name).is_some()
            || self.top_symbols.contains_key(name)
            || self.is_later_global(name)
            || self.declaration_in_another_case_clause(name).is_some()
    }

    fn infer_field_access(
        &mut self,
        receiver: ExprId,
        name: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // namespace-symbol member read in non-call
        // position. `Math.PI` returns a const; `Temporal.Now` (no
        // following member) errors as a namespace-not-a-value. Must
        // run before the import-namespace check; locals still take precedence.
        // The chain extractor
        // reconstructs the dotted path from `receiver` + `name`;
        // the chain root must be in `namespace_symbols` for the
        // dispatch to engage.
        if let Some((root, mut segments)) = namespace_symbol::extract_chain(self.ast, receiver)?
            && !self.shadows_namespace(&root.name)
            && self.namespace_symbols.contains_key(&root.name)
        {
            segments.push(name.clone());
            return Ok(self.infer_namespace_symbol_field_access(root, segments, span));
        }

        // namespace member in non-call position
        // (`uuid.v4` without `(…)`). Reaching here means the call
        // intercept in `infer_call` didn't fire — i.e., the
        // namespace member is being read as a value. Reject with a
        // tailored fix.
        if let ExprKind::Identifier(ref recv_ident) = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .kind
            && self.scopes.get(&recv_ident.name).is_none()
            && self.namespace_bindings.contains_key(&recv_ident.name)
        {
            let recv_name = recv_ident.name.clone();
            self.error_with_help(
                span,
                format!(
                    "namespace member `{}.{}` is only valid in call position",
                    recv_name, name.name,
                ),
                vec![format!(
                    "to bind it as a value, use `import {{ {} }} from \"<pkg>\";`",
                    name.name,
                )],
            );
            return Ok((
                TypedExprKind::LocalRef {
                    ident: name,
                    boxed: false,
                },
                Type::Error,
            ));
        }

        // Syntactic enum-namespace form: `EnumName.Variant`. We
        // peek at the receiver AST *before* typing it — bare
        // enum-name identifiers are not first-class values and
        // would error in `resolve_ident`. Doing the check here
        // means `EnumName.Variant` typechecks cleanly without that
        // diagnostic firing first.
        if let ExprKind::Identifier(ref recv_ident) = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .kind
        {
            let recv_name = recv_ident.name.clone();
            if self.scopes.get(&recv_name).is_none()
                && !self.top_symbols.contains_key(&recv_name)
                && let Some(sym) = self.lookup_named_type(&recv_name)
            {
                let enum_mangled = sym.mangled_name.clone();
                let enum_package = self.type_package(&recv_name);
                match &sym.kind {
                    crate::TypeKind::NumberEnum { variants, .. } => {
                        let variants = variants.clone();
                        if let Some((_, value)) = variants.iter().find(|(v, _)| v == &name.name) {
                            return Ok((
                                TypedExprKind::NumberEnumMember {
                                    enum_mangled: enum_mangled.clone(),
                                    variant: name.clone(),
                                    value: *value,
                                },
                                Type::number_enum(enum_package, recv_name, enum_mangled)
                                    .with_enum_member(
                                        &name.name,
                                        EnumValue::Number(LiteralF64(*value)),
                                        variants.len(),
                                    ),
                            ));
                        }
                        let help = enum_variant_help(&recv_name, variants.iter().map(|(v, _)| v));
                        self.error_with_help(
                            name.span,
                            enum_member_miss_message(
                                &name.name,
                                &recv_name,
                                variants.iter().map(|(v, _)| v),
                            ),
                            help,
                        );
                        return Ok((
                            TypedExprKind::NumberEnumMember {
                                enum_mangled,
                                variant: name,
                                // Placeholder: codegen never reaches
                                // this path; the diagnostic blocked
                                // compilation. 0.0 keeps the variant
                                // well-formed.
                                value: 0.0,
                            },
                            Type::Error,
                        ));
                    }
                    crate::TypeKind::StringEnum { variants, .. } => {
                        let variants = variants.clone();
                        if let Some((_, value)) = variants.iter().find(|(v, _)| v == &name.name) {
                            return Ok((
                                TypedExprKind::StringEnumMember {
                                    enum_mangled: enum_mangled.clone(),
                                    variant: name.clone(),
                                    value: value.clone(),
                                },
                                Type::string_enum(enum_package, recv_name, enum_mangled)
                                    .with_enum_member(
                                        &name.name,
                                        EnumValue::String(value.clone()),
                                        variants.len(),
                                    ),
                            ));
                        }
                        let help = enum_variant_help(&recv_name, variants.iter().map(|(v, _)| v));
                        self.error_with_help(
                            name.span,
                            enum_member_miss_message(
                                &name.name,
                                &recv_name,
                                variants.iter().map(|(v, _)| v),
                            ),
                            help,
                        );
                        return Ok((
                            TypedExprKind::StringEnumMember {
                                enum_mangled,
                                variant: name,
                                value: String::new(),
                            },
                            Type::Error,
                        ));
                    }
                    crate::TypeKind::Class { .. }
                        if self.scopes.get(&recv_name).is_none()
                            && !self.top_symbols.contains_key(&recv_name) =>
                    {
                        // `ClassName.member` read: static field → backing global,
                        // static method → function value. A value binding of the
                        // same name shadows the class (checked above).
                        let member = name.name.clone();
                        let access =
                            self.infer_class_static_access(recv_name, enum_mangled.clone(), name);
                        self.note_inherited_static_receiver(&enum_mangled, &member);
                        return Ok(access);
                    }
                    _ => {
                        // Identifier resolves to a non-enum type —
                        // fall through to the normal field-access
                        // path below.
                    }
                }
            }
        }
        self.infer_property_access(receiver, name, span)
    }

    fn infer_property_access(
        &mut self,
        receiver: ExprId,
        name: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (typed_receiver, receiver_ty) = if name.name == "length" {
            self.infer_array_operation_receiver(receiver)?
        } else {
            self.infer_expr(receiver, None)?
        };
        if self.property_access_may_run_code(&receiver_ty, &name.name) {
            self.invalidate_globals_after_call(span);
        }
        // Plan 75.17: in-region rewrite for field-path
        // narrowings. If the candidate path `<receiver>.<name>` has an
        // active `NarrowedView`, return a `LocalNarrowRef` to the
        // shadow instead of building a fresh `FieldAccess` — codegen
        // then reads the narrowed shadow slot once, not the field
        // every time. Mirrors the identifier-path rewrite in
        // `resolve_ident`. `expr_to_reference_path` returns `None` for
        // non-path receivers (calls, binops, …) — the rewrite then
        // skips and we fall through to the normal field-access path.
        if let Some(path) = self
            .expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?
            .map(|mut p| {
                p.chain
                    .push(super::narrowing::PathElem::Field(name.name.clone()));
                p
            })
            && let Some(read) = self.narrowed_read(path)
        {
            return Ok(read);
        }
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, span)?;
        if let Some(read) = self.numeric_key_read(typed_receiver, &receiver_ty, &name)? {
            return Ok(read);
        }
        if name.name == "length"
            && let Some(arrays) = receiver_ty.string_or_array_union_arrays()
        {
            return self.string_or_array_length(typed_receiver, arrays, name, span);
        }
        if name.name == "length"
            && let Some(length_ty) = tuple_receiver_length_type(&receiver_ty)
        {
            return Ok((
                TypedExprKind::InterfacePropertyAccess {
                    receiver: typed_receiver,
                    iface: crate::mangle::prelude("Array"),
                    name,
                },
                length_ty,
            ));
        }
        // A function's `length`. The prelude declares it on `Function` for
        // front ends; this checker still types the read itself and does not
        // bind that name.
        if name.name == "length"
            && (matches!(receiver_ty.peel(), Type::Function { .. })
                || assignable::hybrid_parts(&receiver_ty)
                    .is_some_and(|(_, fields)| !fields.contains_key("length")))
        {
            return Ok((
                TypedExprKind::InterfacePropertyAccess {
                    receiver: typed_receiver,
                    iface: crate::mangle::prelude("Function"),
                    name,
                },
                Type::Number,
            ));
        }
        // interface-property dispatch lands here BEFORE the
        // user-object field path. `lookup_interface_property` returns `None`
        // for `Object` so user-object reads aren't shadowed by a hypothetical
        // `Object.foo`.
        if self.is_composite_callable_member(&receiver_ty, &name.name) {
            self.try_report_method_reference(name.span, &receiver_ty, &name.name);
            return Ok((
                TypedExprKind::FieldAccess {
                    receiver: typed_receiver,
                    name,
                    private_name: None,
                },
                Type::Error,
            ));
        }
        if let Some((prop_sig, bindings, iface_mangled, dispatch)) =
            self.lookup_interface_property(&receiver_ty, &name.name)
        {
            let resolved_ty = if bindings.is_empty() {
                prop_sig.ty.clone()
            } else {
                super::generic::substitute_typevars(&prop_sig.ty, &bindings, &self.type_limits)
                    .map_err(super::type_limit_at(span))?
            };
            // VTable interfaces (every user-declared interface) have no
            // getter import — read through shape-based field dispatch, the
            // same path object fields and the for-of desugar use. The getter
            // funcref returns undefined for an absent optional field, so an
            // optional read widens to `T | undefined` like the Object arm below.
            if dispatch == crate::Dispatch::VTable {
                let read_ty = if prop_sig.optional {
                    Type::union(vec![resolved_ty, Type::Undefined])
                } else {
                    resolved_ty
                };
                return Ok((
                    TypedExprKind::FieldAccess {
                        receiver: typed_receiver,
                        name,
                        private_name: None,
                    },
                    read_ty,
                ));
            }
            return Ok((
                TypedExprKind::InterfacePropertyAccess {
                    receiver: typed_receiver,
                    iface: iface_mangled,
                    name,
                },
                resolved_ty,
            ));
        }
        if let Type::ClassRef { mangled, args, .. } = receiver_ty.peel() {
            let mangled = mangled.clone();
            let class_args = args.clone();
            if let Some(read_ty) = self.class_field_read_ty(&mangled, &class_args, &name) {
                return Ok((
                    TypedExprKind::FieldAccess {
                        receiver: typed_receiver,
                        name,
                        private_name: None,
                    },
                    read_ty,
                ));
            }
            // Statics are checked only after instance members, matching
            // `lookup_chain_field` and what dispatch actually does: a class may
            // declare a static and an instance method of the same name, and an
            // instance receiver resolves to the instance one. Reporting the
            // static first would point `c.m` at a different member than `c.m()`
            // just called.
            //
            // A miss on an instance field is phrased the same whether the field
            // is absent or private to another module (docs/classes.md §2-3).
            if !self.try_report_method_reference(name.span, &receiver_ty, &name.name)
                && !self.report_static_on_instance(&receiver_ty, &mangled, &name)
            {
                self.report_missing_field(name.span, &receiver_ty, &name.name);
            }
            return Ok((
                TypedExprKind::FieldAccess {
                    receiver: typed_receiver,
                    name,
                    private_name: None,
                },
                Type::Error,
            ));
        }
        if matches!(receiver_ty.peel(), Type::InterfaceRef { .. })
            && let Some(index) = self.resolver().index_for_name(&receiver_ty, &name.name)
        {
            self.note_missable_read();
            return Ok((
                TypedExprKind::FieldAccess {
                    receiver: typed_receiver,
                    name,
                    private_name: None,
                },
                index.read_ty(),
            ));
        }
        if matches!(receiver_ty.peel(), Type::InterfaceRef { .. }) {
            if !self.try_report_method_reference(name.span, &receiver_ty, &name.name) {
                self.report_missing_field(name.span, &receiver_ty, &name.name);
            }
            return Ok((
                TypedExprKind::FieldAccess {
                    receiver: typed_receiver,
                    name,
                    private_name: None,
                },
                Type::Error,
            ));
        }
        // field-access dispatch is structural — peel
        // through alias wrappers to find the underlying Object /
        // Union form. Error messages still use the un-peeled
        // `receiver_ty` so the alias name surfaces in diagnostics.
        let field_ty = match receiver_ty.peel() {
            // A hybrid (`F & { label: string }`) reads its properties from its
            // object members.
            Type::Intersection(_) if assignable::is_hybrid(&receiver_ty) => {
                if let Some(field) = assignable::hybrid_parts(&receiver_ty)
                    .and_then(|(_, mut fields)| fields.remove(&name.name))
                {
                    field.read_ty()
                } else {
                    self.report_missing_object_field(name.span, &receiver_ty, &name.name);
                    Type::Error
                }
            }
            Type::Object { fields, .. } => {
                if let Some(field) = fields.get(&name.name) {
                    field.read_ty()
                } else if let Some(index) = self.resolver().index_for_name(&receiver_ty, &name.name)
                {
                    self.note_missable_read();
                    index.read_ty()
                } else {
                    // An object literal still resolves the prelude `Object`
                    // members, so the name can be a real method here too.
                    if !self.try_report_method_reference(name.span, &receiver_ty, &name.name) {
                        self.report_missing_object_field(name.span, &receiver_ty, &name.name);
                    }
                    Type::Error
                }
            }
            Type::Union(members)
                if members
                    .iter()
                    .all(|member| self.can_read_union_field(member, &name.name)) =>
            {
                let path = self.expr_to_reference_path(
                    self.typed_ast
                        .try_expr(typed_receiver)
                        .map_err(crate::typechecker::arena_failure)?,
                )?;
                let fresh_shapes = self.fresh_literal_shapes(typed_receiver, members)?;
                self.union_field_read_ty(
                    name.span,
                    path.as_ref(),
                    &receiver_ty,
                    members,
                    &name.name,
                    &fresh_shapes,
                )
            }
            Type::Error => Type::Error,
            // Field access on un-narrowed `unknown` is rejected, with help
            // tailored here rather than the catch-all's `format_definition`
            // (just `"unknown"`): a `JSON.parse` result, directly or through
            // its `const`, is usually typed by a checked cast; any other
            // `unknown` is narrowed first.
            Type::Unknown => {
                let help = match self.parsed_json_read_help(typed_receiver, &name.name)? {
                    Some(help) => help,
                    None => "narrow first with `typeof x === \"…\"`, \
                             `Array.isArray(x)`, `x === null`, or a \
                             user-defined type guard before reading fields"
                        .to_string(),
                };
                let receiver_span = self
                    .typed_ast
                    .try_expr(typed_receiver)
                    .map_err(super::arena_failure)?
                    .span;
                // A destructured name is read at the name, not after a receiver.
                let message = if receiver_span.end == span.end {
                    ts::property_does_not_exist(&name.name, &receiver_ty)
                } else {
                    self.unknown_value_message(receiver_span)
                };
                self.error_with_help(
                    span,
                    message,
                    vec![
                        format!("cannot read field `{}` on `unknown`", name.name,),
                        help,
                    ],
                );
                Type::Error
            }
            _ => {
                // A primitive's members are all methods, so the name usually
                // does exist — "non-object type" would send the reader looking
                // for a missing field instead of a missing call. Anchored at the
                // member, like the other method-reference sites; the non-object
                // report keeps the whole-expression span it always had.
                if !self.try_report_method_reference(name.span, &receiver_ty, &name.name) {
                    self.report_non_object_field_read(
                        span,
                        typed_receiver,
                        &receiver_ty,
                        &name.name,
                    )?;
                }
                Type::Error
            }
        };
        Ok((
            TypedExprKind::FieldAccess {
                receiver: typed_receiver,
                name,
                private_name: None,
            },
            field_ty,
        ))
    }

    /// `u.length` where `u` is a union of strings with arrays or tuples, which
    /// have no shared representation: `typeof u === "string"` picks the
    /// string's length or the array's, with `u` evaluated once.
    fn string_or_array_length(
        &mut self,
        typed_receiver: ExprId,
        arrays: Type,
        name: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let mut stmts = Vec::new();
        let held = self.hold_in_temp(typed_receiver, "length_receiver", &mut stmts)?;
        let is_string = self.push_synthetic_expr(
            TypedExprKind::TypeofTag {
                value: held,
                tag: crate::TypeofTagKind::String,
            },
            Type::Boolean,
            span,
        )?;
        let string_length = self.narrowed_length(held, Type::String, &name, span)?;
        let array_length = self.narrowed_length(held, arrays, &name, span)?;
        let result = self.push_synthetic_expr(
            TypedExprKind::Ternary {
                cond: is_string,
                then_: string_length,
                else_: array_length,
            },
            Type::Number,
            span,
        )?;
        Ok((TypedExprKind::Sequence { stmts, result }, Type::Number))
    }

    /// `receiver.name(args)` for the `method` `find_method` found on `recv_ty`.
    pub(super) fn infer_found_method_call(
        &mut self,
        typed_receiver: ExprId,
        recv_ty: &Type,
        method: FoundMethod,
        call: MethodCallSite<'_>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let MethodCallSite {
            member,
            type_args,
            args,
            expected,
            span,
        } = call;
        let (sig, interface_bindings, iface_mangled, _dispatch) = method;
        if sig.optional {
            let name = member.as_named().map_or("", |name| name.name.as_str());
            self.error_with_help(
                member.span(),
                ts::invokes_possibly_undefined(),
                vec![
                    format!("method `{name}` may be undefined"),
                    format!("call it with `?.()`: `receiver.{name}?.(…)`"),
                ],
            );
            self.walk_rejected_call_args(&args)?;
            return Ok((TypedExprKind::Undefined, Type::Error));
        }
        if !sig.overloads.is_empty() {
            return self.infer_overloaded_method_call(
                typed_receiver,
                iface_mangled,
                member,
                sig,
                interface_bindings,
                type_args,
                args,
                expected,
                span,
            );
        }
        // Anything with substitution work — interface generics
        // (`Array<T>`), method generics (`map<U>`), or both —
        // goes through the unified pipeline. Only the no-
        // generics-anywhere case (e.g. `console.log`,
        // `(42).toString()`) takes the trivial path.
        if interface_bindings.is_empty() && sig.generics.is_empty() {
            return self.infer_method_call(
                typed_receiver,
                iface_mangled,
                member,
                sig,
                type_args,
                args,
                span,
            );
        }
        let is_array = matches!(recv_ty.peel(), Type::Array(_));
        let method = member
            .as_named()
            .map(|name| name.name.clone())
            .unwrap_or_default();
        let is_set = iface_mangled == crate::mangle::prelude("Set");
        let is_array_iface = iface_mangled == crate::mangle::prelude("Array");
        let call = self.infer_generic_method_call(
            typed_receiver,
            iface_mangled,
            member,
            sig,
            interface_bindings,
            type_args,
            args,
            expected,
            span,
        )?;
        if is_array_iface
            && method == "concat"
            && let Type::Array(element) = call.1.peel()
        {
            self.reject_concat_arrays_as_elements(&call.0, element)?;
        }
        if is_array {
            return self.narrow_by_callback_predicate(&method, call, span);
        }
        if is_set && method == "intersection" {
            return self.narrow_set_intersection(call);
        }
        Ok(call)
    }

    /// `concat` spreads every array argument, as JavaScript does, so an array
    /// may not stand for one element even where the element type is itself an
    /// array: `rows.concat([1, 2])` on `number[][]` appends `1` and `2`. tsc
    /// accepts that call through its `T` arm; Submilli reports it, since the
    /// result would hold numbers typed as arrays.
    fn reject_concat_arrays_as_elements(
        &mut self,
        call: &TypedExprKind,
        element: &Type,
    ) -> Result<(), CompilerFailure> {
        let TypedExprKind::MethodCall { args, .. } = call else {
            return Ok(());
        };
        let Some(&packed) = args.last() else {
            return Ok(());
        };
        let TypedExprKind::ArrayLiteral { elements, .. } = &self
            .typed_ast
            .try_expr(packed)
            .map_err(crate::typechecker::arena_failure)?
            .kind
        else {
            return Ok(());
        };
        let spread_target = Type::Readonly(Box::new(Type::Array(Box::new(element.clone()))));
        for item in elements.clone() {
            let (id, spread) = match item {
                crate::TypedArrayElement::Value(id) => (id, false),
                crate::TypedArrayElement::Spread(id) => (id, true),
            };
            let typed = self
                .typed_ast
                .try_expr(id)
                .map_err(crate::typechecker::arena_failure)?;
            let span = typed.span;
            let arg_ty = match (spread, typed.ty.peel()) {
                (false, _) => typed.ty.peel_preserving_readonly().clone(),
                (true, Type::Array(inner)) => inner.as_ref().clone(),
                (true, _) => continue,
            };
            let members = match arg_ty.peel() {
                Type::Union(members) => members.clone(),
                _ => vec![arg_ty.clone()],
            };
            let spreads_wrongly = members.iter().any(|member| {
                matches!(member.peel(), Type::Array(_) | Type::Tuple(_))
                    && !super::assignable::assignable(member, &spread_target, self.resolver())
            });
            if spreads_wrongly {
                self.error_with_help(
                    span,
                    format!("`concat` spreads `{arg_ty}` into elements of type `{element}`"),
                    vec![
                        "`concat` appends an array argument's elements, not the array; \
                         wrap it to append it as one element: `concat([value])`"
                            .to_string(),
                    ],
                );
            }
        }
        Ok(())
    }

    /// `a.intersection(b)` holds only elements of both sets, so where `b`'s
    /// element type is the narrower one the result has it. tsc types the result
    /// `Set<T & U>`; this matches it whenever one element type contains the
    /// other. Sets share one representation, so only the static type changes.
    fn narrow_set_intersection(
        &mut self,
        (kind, ty): (TypedExprKind, Type),
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let set_element = |ty: &Type| match ty.peel() {
            Type::ClassRef { mangled, args, .. }
                if *mangled == crate::mangle::prelude("Set") && args.len() == 1 =>
            {
                Some(args[0].clone())
            }
            _ => None,
        };
        let TypedExprKind::MethodCall { args, .. } = &kind else {
            return Ok((kind, ty));
        };
        let Some(&other) = args.first() else {
            return Ok((kind, ty));
        };
        let other_ty = self
            .typed_ast
            .try_expr(other)
            .map_err(crate::typechecker::arena_failure)?
            .ty
            .clone();
        let (Some(own), Some(theirs)) = (set_element(&ty), set_element(&other_ty)) else {
            return Ok((kind, ty));
        };
        if own == theirs || !assignable(&theirs, &own, self.resolver()) {
            return Ok((kind, ty));
        }
        Ok((kind, Type::prelude_class("Set", vec![theirs])))
    }

    /// `u.name(args)` where `u` is a union of strings with arrays or tuples,
    /// and both declare `name`: as tsc calls a union's method, each argument
    /// must fit both signatures. The two have no shared representation, so
    /// `typeof u === "string"` picks the string's call or the array's, with
    /// `u` and each argument evaluated once, before either.
    fn string_or_array_method_call(
        &mut self,
        typed_receiver: ExprId,
        methods: StringOrArrayMethods,
        call: MethodCallSite<'_>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let StringOrArrayMethods {
            string_method,
            arrays,
            array_method,
        } = methods;
        let span = call.span;
        let mut stmts = Vec::new();
        let held = self.hold_in_temp(typed_receiver, "method_receiver", &mut stmts)?;
        let mut held_arguments = BTreeMap::new();
        for &arg in &call.args {
            // A literal keeps its type, which either signature may need:
            // `"a"` fits an `"a" | "b"` element where `string` wouldn't.
            let (typed_arg, _) = self.infer_expr_keeping_literals(arg, None, true)?;
            let held_arg = self.hold_in_temp(typed_arg, "method_argument", &mut stmts)?;
            held_arguments.insert(arg, held_arg);
        }
        let (string_call, string_ret, array_call, array_ret) =
            self.with_held_arguments(held_arguments, |this| {
                let (string_call, string_ret) =
                    this.narrowed_method_call(held, Type::String, string_method, call.clone())?;
                // The array's call reports what the string's already did
                // only once: a wrong argument count, say.
                let reported = this.diagnostics.len();
                let (array_call, array_ret) =
                    this.narrowed_method_call(held, arrays, array_method, call)?;
                this.drop_repeated_diagnostics(reported);
                Ok((string_call, string_ret, array_call, array_ret))
            })?;
        let is_string = self.push_synthetic_expr(
            TypedExprKind::TypeofTag {
                value: held,
                tag: crate::TypeofTagKind::String,
            },
            Type::Boolean,
            span,
        )?;
        let result_ty = Type::union(vec![string_ret, array_ret]);
        let result = self.push_synthetic_expr(
            TypedExprKind::Ternary {
                cond: is_string,
                then_: string_call,
                else_: array_call,
            },
            result_ty.clone(),
            span,
        )?;
        Ok((TypedExprKind::Sequence { stmts, result }, result_ty))
    }

    /// When `recv_ty` is a union of strings with arrays or tuples that both
    /// declare `name`, each side's method.
    fn string_or_array_methods(&self, recv_ty: &Type, name: &str) -> Option<StringOrArrayMethods> {
        let arrays = recv_ty.string_or_array_union_arrays()?;
        Some(StringOrArrayMethods {
            string_method: self.find_method(&Type::String, name)?,
            array_method: self.find_method(&arrays, name)?,
            arrays,
        })
    }

    /// Runs `infer` with `held` (source argument to its temporary) in
    /// [`Self::held_arguments`], removing them again whether or not it fails.
    pub(super) fn with_held_arguments<T>(
        &mut self,
        held: BTreeMap<ExprId, ExprId>,
        infer: impl FnOnce(&mut Self) -> Result<T, CompilerFailure>,
    ) -> Result<T, CompilerFailure> {
        let sources = held.keys().copied().collect::<Vec<_>>();
        self.held_arguments.extend(held);
        let result = infer(self);
        for source in sources {
            self.held_arguments.remove(&source);
        }
        result
    }

    /// Drops each diagnostic from `since` on that repeats an earlier one.
    fn drop_repeated_diagnostics(&mut self, since: usize) {
        let later = self.diagnostics.split_off(since);
        for diagnostic in later {
            let repeats = self.diagnostics[..since]
                .iter()
                .any(|seen| seen.span == diagnostic.span && seen.message == diagnostic.message);
            if !repeats {
                self.diagnostics.push(diagnostic);
            }
        }
    }

    /// `(held as narrowed).name(args)`, for a `held` known to hold `narrowed`.
    fn narrowed_method_call(
        &mut self,
        held: ExprId,
        narrowed: Type,
        method: FoundMethod,
        call: MethodCallSite<'_>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let span = call.span;
        let value = self.reread_temp(held)?;
        let receiver = self.push_synthetic_expr(
            TypedExprKind::Cast {
                value,
                target_ty: narrowed.clone(),
                check: None,
            },
            narrowed.clone(),
            span,
        )?;
        let (kind, ty) = self.infer_found_method_call(receiver, &narrowed, method, call)?;
        Ok((self.push_synthetic_expr(kind, ty.clone(), span)?, ty))
    }

    /// `(held as narrowed).length`, for a `held` known to hold `narrowed`.
    fn narrowed_length(
        &mut self,
        held: ExprId,
        narrowed: Type,
        name: &Ident,
        span: Span,
    ) -> Result<ExprId, CompilerFailure> {
        let Some((_, _, iface, _)) = self.lookup_interface_property(&narrowed, &name.name) else {
            return Err(super::inference_failure(&format!(
                "`{narrowed}` has no `length` property"
            )));
        };
        let value = self.reread_temp(held)?;
        let receiver = self.push_synthetic_expr(
            TypedExprKind::Cast {
                value,
                target_ty: narrowed.clone(),
                check: None,
            },
            narrowed,
            span,
        )?;
        self.push_synthetic_expr(
            TypedExprKind::InterfacePropertyAccess {
                receiver,
                iface,
                name: name.clone(),
            },
            Type::Number,
            span,
        )
    }

    pub(super) fn push_synthetic_expr(
        &mut self,
        kind: TypedExprKind,
        ty: Type,
        span: Span,
    ) -> Result<ExprId, CompilerFailure> {
        self.typed_ast
            .try_push_expr(TypedExpr { kind, span, ty })
            .map_err(crate::typechecker::arena_failure)
    }

    /// `s["0"]` on a string, array or tuple reads index 0, as in TypeScript,
    /// where a numeric string key reads the number index signature.
    fn numeric_key_read(
        &mut self,
        typed_receiver: ExprId,
        receiver_ty: &Type,
        name: &Ident,
    ) -> Result<Option<(TypedExprKind, Type)>, CompilerFailure> {
        let Some(index) = array_index_key(&name.name) else {
            return Ok(None);
        };
        let Some(elem_ty) = numeric_key_element(receiver_ty, index) else {
            return Ok(None);
        };
        let typed_index =
            self.push_synthetic_expr(TypedExprKind::Number(index), Type::Number, name.span)?;
        if numeric_key_may_miss(receiver_ty, index) {
            self.note_missable_read();
        }
        let kind = TypedExprKind::IndexAccess {
            receiver: typed_receiver,
            index: typed_index,
        };
        self.narrowed_index_read(kind, elem_ty).map(Some)
    }

    pub(super) fn infer_numeric_index(
        &mut self,
        index: ExprId,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        if let Some(key) = string_key_name(self.ast, index)?
            && let Some(number) = array_index_key(&key.name)
        {
            let index =
                self.push_synthetic_expr(TypedExprKind::Number(number), Type::Number, key.span)?;
            return Ok((index, Type::Number));
        }
        self.infer_expr(index, Some(&Type::Number))
    }

    /// Whether `o[k]` on `receiver` is tsc's symbolic `T[K]`, read or written
    /// by name at run time: the receiver is a type parameter, a utility over
    /// one or an indexed access, or a narrowing of one (`T & {}`). A receiver
    /// bounded by an array, a tuple, a string or a primitive indexes as its
    /// bound does.
    pub(super) fn is_generic_index_receiver(&self, receiver: &Type) -> bool {
        // `Array.isArray(o)` narrows `T` to `T & unknown[]`, indexed as an
        // array.
        if let Type::Refined { ty: shape, .. } = receiver.without_aliases()
            && is_builtin_value(shape)
        {
            return false;
        }
        let erased = generic_receiver(receiver);
        erased.lowers_to_erased_slot()
            && !matches!(erased.peel(), Type::TypeVar(_) | Type::KeyOf(_))
            && !is_builtin_value(&self.apparent_type(erased))
    }

    /// The key a generic `o[k]` reads or writes, converted to the property
    /// name, and its type, which must fit `keyof T`.
    pub(super) fn generic_index_key(
        &mut self,
        receiver_ty: &Type,
        index: ExprId,
    ) -> Result<Option<(ExprId, Type)>, CompilerFailure> {
        let receiver_ty = generic_receiver(receiver_ty);
        let index_span = self.ast.try_expr(index).map_err(super::arena_failure)?.span;
        let (typed_index, key_ty) = self.infer_object_key(index)?;
        Ok(self
            .fits_generic_key(receiver_ty, &key_ty, index_span)
            .then_some((typed_index, key_ty)))
    }

    /// `u[k]` with `K extends keyof User` is tsc's `User[K]`: the type of a
    /// read through a generic key on an object without an index signature,
    /// whose key must fit `keyof User`. `None` for any other key, and for a
    /// record (`Record<string, V>`), whose element type the read keeps.
    pub(super) fn generic_key_read(
        &mut self,
        receiver_ty: &Type,
        key_ty: &Type,
        span: Span,
    ) -> Option<Type> {
        if !super::utility_types::holds_type_parameter(key_ty)
            || self.has_index_signature(receiver_ty)
        {
            return None;
        }
        if !self.fits_generic_key(receiver_ty, key_ty, span) {
            return Some(Type::Error);
        }
        Some(Type::indexed_access(receiver_ty.clone(), key_ty.clone()))
    }

    /// Whether `ty`, or a member of it, has an index signature.
    pub(super) fn has_index_signature(&self, ty: &Type) -> bool {
        match ty.peel() {
            Type::Union(members) => self.has_index_signature_member(members),
            _ => self.has_index_signature_member(std::slice::from_ref(ty)),
        }
    }

    /// Whether `key_ty` fits `keyof receiver_ty`, reporting tsc's TS2536 when
    /// it does not.
    pub(super) fn fits_generic_key(
        &mut self,
        receiver_ty: &Type,
        key_ty: &Type,
        span: Span,
    ) -> bool {
        let keys = Type::KeyOf(Box::new(receiver_ty.clone()));
        let fits = assignable(key_ty, &keys, self.resolver());
        if !fits {
            self.error(span, ts::cannot_index_type(key_ty, receiver_ty));
        }
        fits
    }

    /// `o[k]` on a type parameter `T`: tsc's `T[K]`, read by name at run
    /// time from the erased object. The key must fit `keyof T`.
    fn infer_generic_index_access(
        &mut self,
        typed_receiver: ExprId,
        receiver_ty: Type,
        index: ExprId,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let Some((typed_index, key_ty)) = self.generic_index_key(&receiver_ty, index)? else {
            return Ok((TypedExprKind::Null, Type::Error));
        };
        // A key that names no type parameter reads through the bound, as
        // tsc reads `r[k]` with `k: string` and `R extends Record<string,
        // number>`: as `number`.
        if !super::utility_types::holds_type_parameter(&key_ty) {
            let index_span = self.ast.try_expr(index).map_err(super::arena_failure)?.span;
            let (typed_receiver, bound) =
                self.constraint_receiver(typed_receiver, receiver_ty.clone(), index_span)?;
            if bound.is_structural_object() {
                let ty = self.object_index_read_type(&bound, &key_ty, index_span);
                let kind = TypedExprKind::IndexAccess {
                    receiver: typed_receiver,
                    index: typed_index,
                };
                return self.narrowed_index_read(kind, ty);
            }
        }
        let ty = Type::indexed_access(generic_receiver(&receiver_ty).clone(), key_ty);
        self.note_generic_read(&ty);
        Ok((
            TypedExprKind::IndexAccess {
                receiver: typed_receiver,
                index: typed_index,
            },
            ty,
        ))
    }

    /// A generic `o[k]` may find no value: an absent optional property or a
    /// key an index signature lacks. Where every instantiation's property
    /// holds `undefined` (`User[K]` with an optional field among `K`'s, or an
    /// unbounded `T[K]`) a missing key reads `undefined`, as in Node.
    /// Otherwise (`R[K]` with `R extends Record<string, number>`) it is a
    /// missing read, decided as one (`missing_reads`). A present `undefined`
    /// reads as itself either way.
    fn note_generic_read(&mut self, read_ty: &Type) {
        if self.generic_read_gives_undefined(read_ty) {
            self.pending_read = Some(PendingRead::GivesUndefined);
        } else {
            self.note_missable_read();
        }
    }

    /// Whether every instantiation's property holds `undefined`, so a
    /// missing key reads it.
    fn generic_read_gives_undefined(&self, read_ty: &Type) -> bool {
        super::assignable::base_constraint(read_ty, self.resolver()).holds_undefined()
    }

    /// The type a chain step's generic read leaves in the typed tree: with
    /// `undefined` where a missing key reads it, and otherwise a missing
    /// read for the chain to decide.
    fn chain_read_result_type(&mut self, ty: &Type) -> Type {
        if self.generic_read_gives_undefined(ty) {
            return Type::union(vec![ty.clone(), Type::Undefined]);
        }
        self.note_missable_read();
        ty.clone()
    }

    fn infer_index_access(
        &mut self,
        receiver: ExprId,
        index: ExprId,
        span: Span,
        expr_id: ExprId,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if let Some(field) = string_key_name(self.ast, index)? {
            return self.infer_field_access(receiver, field, span);
        }

        // detect when this IndexAccess was synthesised by the
        // destructuring lowering pass, so we can replace generic
        // tuple-index / non-indexable errors with destructure-specific
        // messages anchored on the user's pattern bracket.
        let pattern_origin = self.ast.pattern_origins.get(&expr_id).cloned();
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        if self.is_generic_index_receiver(&receiver_ty) {
            let inferred = self.infer_generic_index_access(typed_receiver, receiver_ty, index)?;
            self.invalidate_globals_after_call(span);
            return Ok(inferred);
        }
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, span)?;
        if receiver_ty.is_structural_object() || matches!(receiver_ty.peel(), Type::ClassRef { .. })
        {
            let (typed_index, key_ty) = self.infer_object_key(index)?;
            self.invalidate_globals_after_call(span);
            let index_span = self.ast.try_expr(index).map_err(super::arena_failure)?.span;
            let kind = TypedExprKind::IndexAccess {
                receiver: typed_receiver,
                index: typed_index,
            };
            if let Some(ty) = self.generic_key_read(&receiver_ty, &key_ty, index_span) {
                self.note_generic_read(&ty);
                return Ok((kind, ty));
            }
            let ty = self.object_index_read_type(&receiver_ty, &key_ty, index_span);
            return self.narrowed_index_read(kind, ty);
        }
        // Peel: an array or tuple reached through an alias (`type Pair = [A, B]`)
        // is indexable on the same terms as the type it names.
        let elem_ty = match receiver_ty.peel() {
            // A match group reads as `string`, as in tsc's `--strict`; a group
            // that did not take part is a missing value (see `missing_reads`).
            ty if ty.is_regexp_match_array() => Type::String,
            Type::Array(elem) => (**elem).clone(),
            // tuple indexing must be a non-negative integer
            // literal that's in range. Out-of-range or non-literal
            // indices are compile-time errors — there's no dynamic
            // index path because each tuple slot has a distinct static
            // type.
            Type::Tuple(elements) => {
                let index_expr = self.ast.try_expr(index).map_err(super::arena_failure)?;
                let literal_idx: Option<usize> = match &index_expr.kind {
                    ExprKind::Number(n) if n.is_finite() && n.fract() == 0.0 && *n >= 0.0 => {
                        Some(*n as usize)
                    }
                    _ => None,
                };
                if elements.is_variadic() {
                    match literal_idx {
                        Some(idx) => elements
                            .element_at(idx)
                            .unwrap_or_else(|| elements.element_union()),
                        None => elements.element_union(),
                    }
                } else {
                    match literal_idx {
                        Some(idx) if idx < elements.len() => elements[idx].clone(),
                        Some(_)
                            if pattern_origin
                                .as_ref()
                                .is_some_and(|origin| origin.defaulted) =>
                        {
                            Type::Undefined
                        }
                        Some(idx) => {
                            if let Some(origin) = &pattern_origin {
                                let message = ts::tuple_index_out_of_range(
                                    &receiver_ty,
                                    elements.len(),
                                    elements.len(),
                                );
                                let help = format!(
                                    "destructuring pattern has {} element{}, but right-hand side tuple has {} element{}",
                                    origin.slot_arity,
                                    if origin.slot_arity == 1 { "" } else { "s" },
                                    elements.len(),
                                    if elements.len() == 1 { "" } else { "s" },
                                );
                                // Every slot past the end reads out of range; the
                                // pattern is reported once.
                                let reported = self.diagnostics.iter().any(|diagnostic| {
                                    diagnostic.span == origin.pattern_span
                                        && diagnostic.message == message
                                });
                                if !reported {
                                    self.error_with_help(origin.pattern_span, message, vec![help]);
                                }
                            } else {
                                self.error(
                                    index_expr.span,
                                    ts::tuple_index_out_of_range(&receiver_ty, elements.len(), idx),
                                );
                            }
                            Type::Error
                        }
                        None => {
                            self.error(
                                index_expr.span,
                                format!(
                                    "tuple index must be a non-negative integer literal; tuple has {} element{}",
                                    elements.len(),
                                    if elements.len() == 1 { "" } else { "s" },
                                ),
                            );
                            Type::Error
                        }
                    }
                }
            }
            // A union of arrays and tuples is one `$Array` at runtime, so a read
            // takes each member's element at the index and joins them. A tuple
            // member needs a literal index in its range, as a lone tuple does.
            Type::Union(members) if receiver_ty.is_array_like_union() => {
                self.array_like_union_element(members, index, pattern_origin.as_ref())?
            }
            // indexed read on Uint8Array returns the byte as
            // an unsigned number 0..=255. Indexed write isn't a parse
            // form at all (`arr[i] = v` is rejected by the parser as
            // "invalid assignment target"), so no separate check
            // needed here.
            Type::Uint8Array => Type::Number,
            // A code unit, as in TypeScript; out of range throws as an array read does.
            _ if pattern_origin.is_none() && receiver_ty.is_string_shaped() => Type::String,
            Type::Error => Type::Error,
            // indexing into un-narrowed `unknown` is rejected.
            Type::Unknown => {
                if let Some(origin) = &pattern_origin {
                    self.error_with_help(
                        origin.pattern_span,
                        ts::not_iterable("unknown"),
                        vec![
                            "cannot destructure a value of type `unknown`".to_string(),
                            "narrow first with `Array.isArray(x)` (or another \
                             type guard) before destructuring"
                                .to_string(),
                        ],
                    );
                } else {
                    self.error_with_help(
                        span,
                        self.unknown_value_message(
                            self.typed_ast
                                .try_expr(typed_receiver)
                                .map_err(super::arena_failure)?
                                .span,
                        ),
                        vec![
                            "cannot index into `unknown`".to_string(),
                            "narrow first with `Array.isArray(x)` (or another \
                             type guard) before indexing"
                                .to_string(),
                        ],
                    );
                }
                Type::Error
            }
            // objects/interfaces *are* indexable, just by a string literal
            // (which routes to property access above) — a dynamic index here
            // is the real error. Distinguish it from genuinely non-indexable
            // receivers (`number`, etc.), which keep the message below.
            _ if pattern_origin.is_none() && receiver_ty.is_structural_object() => {
                let (typed_index, idx_ty) = self.infer_expr(index, None)?;
                self.error_with_help(
                    span,
                    ts::implicit_any_index(&idx_ty, &receiver_ty),
                    vec![
                        "objects can only be indexed by a string literal".to_string(),
                        "use `obj[\"fieldName\"]` for a known field, or \
                         `Map<string, V>` if you need dynamic string keys"
                            .to_string(),
                    ],
                );
                return Ok((
                    TypedExprKind::IndexAccess {
                        receiver: typed_receiver,
                        index: typed_index,
                    },
                    Type::Error,
                ));
            }
            _ => {
                if let Some(origin) = &pattern_origin {
                    self.error_with_help(
                        origin.pattern_span,
                        ts::not_iterable(&receiver_ty),
                        with_fact(
                            "an array pattern destructures a tuple or an array".to_string(),
                            self.definition_help(&receiver_ty),
                        ),
                    );
                } else {
                    // The report comes before the index is inferred when a guard
                    // may be at fault: a call in the index would drop narrowings
                    // of its own.
                    let nullish = super::diagnostics::spells_nullish(&receiver_ty);
                    let inferred_index = if nullish {
                        None
                    } else {
                        Some(self.infer_expr(index, None)?)
                    };
                    let help = self.definition_help(&receiver_ty);
                    // Only an indexable non-null form makes the narrowing the fix.
                    let culprit = self.nullish_culprit(&[(typed_receiver, &receiver_ty)], |t| {
                        matches!(
                            t.peel(),
                            Type::Array(_) | Type::Tuple(_) | Type::String | Type::Uint8Array
                        )
                    });
                    self.error_with_narrowing_hint(
                        span,
                        match &inferred_index {
                            Some((_, idx_ty)) => ts::implicit_any_index(idx_ty, &receiver_ty),
                            None => self.possibly_absent_message(
                                self.typed_ast
                                    .try_expr(typed_receiver)
                                    .map_err(super::arena_failure)?
                                    .span,
                                &receiver_ty,
                            ),
                        },
                        with_fact(
                            format!("cannot index into non-array type `{receiver_ty}`"),
                            help,
                        ),
                        culprit,
                    )?;
                    let (typed_index, _) = match inferred_index {
                        Some(inferred) => inferred,
                        None => self.infer_expr(index, None)?,
                    };
                    return Ok((
                        TypedExprKind::IndexAccess {
                            receiver: typed_receiver,
                            index: typed_index,
                        },
                        Type::Error,
                    ));
                }
                Type::Error
            }
        };
        let (typed_index, _) = self.infer_numeric_index(index)?;
        if index_read_may_miss(self.ast, &receiver_ty, index)? {
            self.note_missable_read();
        }
        let kind = TypedExprKind::IndexAccess {
            receiver: typed_receiver,
            index: typed_index,
        };
        self.narrowed_index_read(kind, elem_ty)
    }

    /// An index read, or the narrowed view of it when a guard narrowed it.
    fn narrowed_index_read(
        &self,
        kind: TypedExprKind,
        read_ty: Type,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if let Some(path) = self.kind_to_reference_path(&kind)?
            && let Some(read) = self.narrowed_read(path)
        {
            return Ok(read);
        }
        Ok((kind, read_ty))
    }

    /// The element a read at `index` gives from a union of arrays and tuples: the
    /// union of each member's element there. An array member gives its element at
    /// any index; a tuple member needs a non-negative integer literal, since its
    /// positions have distinct types, within its arity unless a destructuring
    /// pattern reads it.
    fn array_like_union_element(
        &mut self,
        members: &[Type],
        index: ExprId,
        pattern_origin: Option<&crate::PatternOrigin>,
    ) -> Result<Type, CompilerFailure> {
        let index_expr = self.ast.try_expr(index).map_err(super::arena_failure)?;
        let index_span = index_expr.span;
        let literal_idx: Option<usize> = match &index_expr.kind {
            ExprKind::Number(n) if n.is_finite() && n.fract() == 0.0 && *n >= 0.0 => {
                Some(*n as usize)
            }
            _ => None,
        };
        let mut elements: Vec<Type> = Vec::with_capacity(members.len());
        let mut min_tuple_arity: Option<usize> = None;
        let mut tuple_lacks_index = false;
        for member in members {
            match member.peel() {
                Type::Array(element) => elements.push((**element).clone()),
                Type::Tuple(positions) if positions.is_variadic() => {
                    let elem = match literal_idx {
                        Some(idx) => positions
                            .element_at(idx)
                            .unwrap_or_else(|| positions.element_union()),
                        None => positions.element_union(),
                    };
                    elements.push(elem);
                }
                Type::Tuple(positions) => {
                    min_tuple_arity =
                        Some(min_tuple_arity.map_or(positions.len(), |m| m.min(positions.len())));
                    match literal_idx.and_then(|idx| positions.get(idx)) {
                        Some(element) => elements.push(element.clone()),
                        // A pattern reads a slot a shorter tuple lacks as
                        // `undefined`, as tsc does; codegen checks the length.
                        None if literal_idx.is_some() && pattern_origin.is_some() => {
                            elements.push(Type::Undefined);
                        }
                        None => tuple_lacks_index = true,
                    }
                }
                _ => {
                    return Err(super::inference_failure(
                        "array-like union member is neither an array nor a tuple",
                    ));
                }
            }
        }
        let Some(min_arity) = min_tuple_arity else {
            return Ok(Type::union(elements));
        };
        let Some(idx) = literal_idx else {
            self.error(
                index_span,
                "tuple index must be a non-negative integer literal".to_string(),
            );
            return Ok(Type::Error);
        };
        if !tuple_lacks_index {
            return Ok(Type::union(elements));
        }
        self.report_union_tuple_index_out_of_bounds(
            idx,
            min_arity,
            &Type::Union(members.to_vec()),
            index_span,
            pattern_origin,
        );
        Ok(Type::Error)
    }

    fn report_union_tuple_index_out_of_bounds(
        &mut self,
        idx: usize,
        min_arity: usize,
        receiver_ty: &Type,
        index_span: Span,
        pattern_origin: Option<&crate::PatternOrigin>,
    ) {
        let plural = if min_arity == 1 { "" } else { "s" };
        if let Some(origin) = pattern_origin {
            let slot_plural = if origin.slot_arity == 1 { "" } else { "s" };
            self.error_with_help(
                origin.pattern_span,
                ts::property_does_not_exist(idx, receiver_ty),
                vec![format!(
                    "destructuring pattern has {} element{slot_plural}, but a tuple in the \
                     right-hand side union has only {min_arity} element{plural}",
                    origin.slot_arity,
                )],
            );
        } else {
            self.error_with_help(
                index_span,
                ts::property_does_not_exist(idx, receiver_ty),
                vec![format!(
                    "index {idx} is out of bounds for a tuple in the union (the shortest has \
                     {min_arity} element{plural})",
                )],
            );
        }
    }

    /// Infer data fields before method bodies so receiver types do not depend on
    /// member order. Cached expressions still execute in their original source order.
    pub(super) fn infer_object_receiver(
        &mut self,
        members: &[crate::ObjectLiteralMember],
        expected: Option<&std::collections::BTreeMap<String, crate::ObjectField>>,
    ) -> Result<(Type, InferredObjectFields), CompilerFailure> {
        let mut fields = expected.cloned().unwrap_or_default();
        let mut inferred = std::collections::BTreeMap::new();
        let mut method_sources = std::collections::BTreeMap::new();
        let mut has_method = false;
        if expected.is_none() {
            for member in members {
                if let crate::ObjectLiteralMember::Field(field) = member
                    && matches!(
                        self.ast
                            .try_expr(field.value)
                            .map_err(super::arena_failure)?
                            .kind,
                        ExprKind::FunctionExpression { .. }
                    )
                {
                    has_method = true;
                    break;
                }
            }
        }
        if expected.is_some() || !has_method {
            return Ok((
                Type::Object {
                    index: None,
                    more_indexes: Vec::new(),
                    fields,
                },
                inferred,
            ));
        }
        for member in members {
            let (value, name) = match member {
                crate::ObjectLiteralMember::Field(field) => (field.value, Some(&field.name.name)),
                crate::ObjectLiteralMember::Spread { value, .. }
                | crate::ObjectLiteralMember::Computed { value, .. } => (*value, None),
            };
            let signature = match &self.ast.try_expr(value).map_err(super::arena_failure)?.kind {
                ExprKind::FunctionExpression { name, function, .. } => {
                    let self_name = name.clone();
                    let function = *function;
                    Some(
                        self.function_expression_signature(function, self_name.as_ref(), None)?
                            .callable,
                    )
                }
                ExprKind::Arrow { .. } => Some(
                    self.function_expression_signature(value, None, None)?
                        .callable,
                ),
                _ => None,
            };
            if let Some(ty) = signature {
                if let Some(name) = name {
                    fields.insert(name.clone(), crate::ObjectField::required(ty));
                    method_sources.insert(name.clone(), value);
                }
                continue;
            }
            let errors_before = self.error_count();
            let hint = name.and_then(|name| override_field_signature(name));
            let (id, ty) = self.infer_expr(value, hint.as_ref())?;
            inferred.insert(value, (id, ty.clone(), self.error_count() > errors_before));
            if let Some(name) = name {
                method_sources.remove(name);
                fields.insert(name.clone(), crate::ObjectField::required(ty));
            } else if let Some(SpreadFields { fields: spread, .. }) = self.spread_source_fields(
                id,
                &ty,
                self.ast.try_expr(value).map_err(super::arena_failure)?.span,
            )? {
                for name in spread.keys() {
                    method_sources.remove(name);
                }
                for (name, field) in spread {
                    let merged = merge_spread_field_type(fields.remove(&name), field);
                    fields.insert(name, merged);
                }
            }
        }
        self.infer_receiver_methods(members, &method_sources, &mut fields, &mut inferred)?;
        Ok((
            Type::Object {
                index: None,
                more_indexes: Vec::new(),
                fields,
            },
            inferred,
        ))
    }

    fn infer_receiver_methods(
        &mut self,
        members: &[crate::ObjectLiteralMember],
        method_sources: &std::collections::BTreeMap<String, ExprId>,
        fields: &mut std::collections::BTreeMap<String, crate::ObjectField>,
        inferred: &mut InferredObjectFields,
    ) -> Result<(), CompilerFailure> {
        let mut pending: Vec<(String, ExprId)> = members
            .iter()
            .map(|member| {
                let crate::ObjectLiteralMember::Field(field) = member else {
                    return Ok::<_, CompilerFailure>(None);
                };
                Ok(matches!(
                    self.ast
                        .try_expr(field.value)
                        .map_err(super::arena_failure)?
                        .kind,
                    ExprKind::FunctionExpression { .. } | ExprKind::Arrow { .. }
                )
                .then(|| (field.name.name.clone(), field.value)))
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        while !pending.is_empty() {
            let unresolved = pending.iter().filter_map(|(name, value)| {
                if method_sources.get(name) != Some(value) { return None; }
                matches!(fields.get(name).map(|field| field.ty.peel()), Some(Type::Function { ret, .. }) if **ret == Type::Unknown)
                    .then_some(name.as_str())
            }).collect::<std::collections::HashSet<_>>();
            let mut index = 0;
            for (candidate, (_, value)) in pending.iter().enumerate() {
                if self
                    .receiver_dependencies(*value)?
                    .iter()
                    .all(|name| !unresolved.contains(name.as_str()))
                {
                    index = candidate;
                    break;
                }
            }
            let (name, value) = pending.remove(index);
            let previous_hint = self.object_this_hint.replace(Type::Object {
                index: None,
                more_indexes: Vec::new(),
                fields: fields.clone(),
            });
            let errors_before = self.error_count();
            let hint = override_field_signature(&name);
            let (id, ty) = self.infer_expr(value, hint.as_ref())?;
            self.object_this_hint = previous_hint;
            inferred.insert(value, (id, ty.clone(), self.error_count() > errors_before));
            if method_sources.get(&name) == Some(&value) {
                fields.insert(name, crate::ObjectField::required(ty));
            }
        }

        Ok(())
    }

    /// Only reads of this object's receiver constrain the order in which method
    /// returns are inferred. Nested ordinary functions establish another receiver.
    fn receiver_dependencies(&self, value: ExprId) -> Result<Vec<String>, CompilerFailure> {
        if !matches!(
            self.ast.try_expr(value).map_err(super::arena_failure)?.kind,
            ExprKind::FunctionExpression { .. }
        ) {
            return Ok(Vec::new());
        }
        let span = self.ast.try_expr(value).map_err(super::arena_failure)?.span;
        let nested = self
            .ast
            .source_expressions()
            .iter()
            .filter(|expr| {
                expr.span.start > span.start
                    && expr.span.end <= span.end
                    && matches!(expr.kind, ExprKind::FunctionExpression { .. })
            })
            .map(|expr| expr.span)
            .collect::<Vec<_>>();
        let aliases = self.receiver_aliases(span, &nested)?;
        self.ast
            .expr_ids()
            .map_err(super::arena_failure)?
            .map(|id| {
                let expr = self.ast.try_expr(id).map_err(super::arena_failure)?;
                if expr.span.start < span.start || expr.span.end > span.end {
                    return Ok::<_, CompilerFailure>(None);
                }
                let (receiver, name) = match &expr.kind {
                    ExprKind::FieldAccess { receiver, name } => (*receiver, name.name.clone()),
                    ExprKind::IndexAccess { receiver, index } => {
                        let ExprKind::String(name) = &self
                            .ast
                            .try_expr(*index)
                            .map_err(super::arena_failure)?
                            .kind
                        else {
                            return Ok(None);
                        };
                        (*receiver, name.clone())
                    }
                    ExprKind::OptionalChain { base, parts } => {
                        let name = match match parts.first() {
                            Some(part) => part,
                            None => return Ok(None),
                        } {
                            crate::ChainPart::Field { name, .. } => name.name.clone(),
                            crate::ChainPart::Index { idx, .. } => {
                                let ExprKind::String(name) =
                                    &self.ast.try_expr(*idx).map_err(super::arena_failure)?.kind
                                else {
                                    return Ok(None);
                                };
                                name.clone()
                            }
                            _ => return Ok(None),
                        };
                        (*base, name)
                    }
                    _ => return Ok(None),
                };
                let own_this = !nested
                    .iter()
                    .any(|nested| expr.span.start >= nested.start && expr.span.end <= nested.end);
                Ok(self
                    .is_receiver_reference(receiver, &aliases, own_this)?
                    .then_some(name))
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()
    }

    fn receiver_aliases(
        &self,
        span: Span,
        nested: &[Span],
    ) -> Result<std::collections::HashSet<String>, CompilerFailure> {
        let mut aliases = std::collections::HashSet::new();
        loop {
            let before = aliases.len();
            for statement in self.ast.source_statements() {
                if statement.span.start < span.start || statement.span.end > span.end {
                    continue;
                }
                let own_this = !nested.iter().any(|nested| {
                    statement.span.start >= nested.start && statement.span.end <= nested.end
                });
                if let crate::StmtKind::Let { name, value, .. }
                | crate::StmtKind::Const { name, value, .. } = &statement.kind
                    && self.is_receiver_reference(*value, &aliases, own_this)?
                {
                    aliases.insert(name.name.clone());
                }
            }
            if aliases.len() == before {
                break;
            }
        }
        Ok(aliases)
    }

    fn is_receiver_reference(
        &self,
        mut value: ExprId,
        aliases: &std::collections::HashSet<String>,
        own_this: bool,
    ) -> Result<bool, CompilerFailure> {
        loop {
            match &self.ast.try_expr(value).map_err(super::arena_failure)?.kind {
                ExprKind::This => return Ok(own_this),
                ExprKind::Identifier(name) => return Ok(aliases.contains(&name.name)),
                ExprKind::Paren(inner)
                | ExprKind::As { expr: inner, .. }
                | ExprKind::PostfixUnary {
                    op: crate::PostfixOp::NonNullAssert,
                    operand: inner,
                } => value = *inner,
                _ => return Ok(false),
            }
        }
    }

    fn infer_function_expression(
        &mut self,
        name: Option<Ident>,
        function: ExprId,
        this_type: Option<TypeAnnotation>,
        expected: Option<&Type>,
        keeps_returned_literals: bool,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        if !matches!(
            self.ast
                .try_expr(function)
                .map_err(super::arena_failure)?
                .kind,
            ExprKind::Arrow { .. }
        ) {
            return Err(super::inference_failure(
                "function expression wraps its function body",
            ));
        }
        let previous_hint = self.object_this_hint.take();
        // With neither a `this` annotation nor an object literal to bind it,
        // `this` has no receiver to name, so a use is rejected as it is
        // outside a class (tsc: implicitly `any`).
        let receiver = match this_type
            .as_ref()
            .map(|ty| self.resolve_type(ty))
            .transpose()
        {
            Ok(explicit) => explicit.or_else(|| previous_hint.clone()),
            Err(failure) => {
                self.object_this_hint = previous_hint;
                return Err(failure);
            }
        };
        let previous_this = std::mem::replace(&mut self.function_this, receiver.clone());
        let previous_class = self.current_class.take();
        let previous_static = self.current_static.take();
        self.scopes.push();
        let previous_pre_inferred = self.pre_inferred_default_params.take();
        let result = (|| -> Result<(ExprId, Type), CompilerFailure> {
            if let Some(name) = &name {
                let signature =
                    self.function_expression_signature(function, Some(name), expected)?;
                self.scopes
                    .insert(name.name.clone(), signature.callable, true, name.span);
                if let Some(defaults) = signature.body_param_defaults {
                    self.pre_inferred_default_params = Some(defaults);
                }
            }
            self.next_function_keeps_returned_literals = keeps_returned_literals;
            self.infer_expr(function, expected)
        })();
        self.pre_inferred_default_params = previous_pre_inferred;
        self.scopes.pop();
        self.function_this = previous_this;
        self.object_this_hint = previous_hint;
        self.current_class = previous_class;
        self.current_static = previous_static;
        let (id, ty) = result?;
        self.typed_ast
            .closure_this
            .insert(id, receiver.unwrap_or(Type::Unknown));
        if let Some(name) = name {
            self.typed_ast.closure_names.insert(id, name);
        }
        Ok((id, ty))
    }

    fn function_expression_signature(
        &mut self,
        function: ExprId,
        self_name: Option<&Ident>,
        expected: Option<&Type>,
    ) -> Result<FunctionExpressionSignature, CompilerFailure> {
        let arrow_node = self.ast.try_expr(function).map_err(super::arena_failure)?;
        let arrow_span = arrow_node.span;
        let ExprKind::Arrow {
            generics,
            params,
            return_type,
            type_predicate,
            ..
        } = arrow_node.kind.clone()
        else {
            return Err(super::inference_failure(
                "function expression wraps its function body",
            ));
        };
        let immediately_invoked = self.immediately_invoked == Some(arrow_span);
        let invoked_types: Vec<Option<Type>> = self
            .invoked_parameter_types
            .as_ref()
            .filter(|(span, _)| *span == arrow_span)
            .map_or_else(Vec::new, |(_, types)| types.clone());
        let cast_hint = expected.is_none().then(|| {
            self.cast_operand
                .as_ref()
                .filter(|(span, _)| *span == arrow_span)
                .map(|(_, ty)| ty.clone())
        });
        let cast_hint = cast_hint.flatten();
        let signature_expected = expected.or(cast_hint.as_ref());
        // A generic function expression's annotations name its own type
        // parameters. Bind them as rigid `GenericParam`s with their constraints
        // (mirroring `infer_generic_arrow`) so constrained defaults and
        // same-named generic helper calls probe identically to the body, then
        // erase those `GenericParam`s back to `TypeVar`s after popping.
        let own = self.push_rigid_function_generics(&generics)?;
        let effective_expected = if own.is_some() {
            None
        } else {
            signature_expected
        };
        let ran_outside_trial = !self.prebinding_parameter_types;
        let declared = self.declared_function_signature(
            &params,
            return_type.as_ref(),
            type_predicate.as_ref(),
            effective_expected,
            &invoked_types,
            super::param_defaults::TrialMode::ClosureDefault {
                span: arrow_span,
                immediately_invoked,
            },
            false,
            |this| {
                if let Some(self_name) = self_name {
                    let placeholder = this.function_expression_placeholder_type(
                        &params,
                        return_type.as_ref(),
                        type_predicate.as_ref(),
                        effective_expected,
                        &invoked_types,
                    )?;
                    let placeholder = match &own {
                        Some(own) => {
                            let erased = super::generic::erase_listed_generic_params(
                                &placeholder,
                                &own.own_ids,
                            );
                            this.with_function_generics(erased, &own.parameters)
                        }
                        None => placeholder,
                    };
                    this.scopes
                        .insert(self_name.name.clone(), placeholder, true, self_name.span);
                }
                Ok(())
            },
        );
        if own.is_some() {
            self.pop_body_generics();
        }
        let declared = declared?;
        let body_param_defaults = if self_name.is_some()
            && ran_outside_trial
            && params.iter().any(|p| p.ty.is_none() && p.default.is_some())
            && let Type::Function {
                params: body_params,
                ..
            } = &declared.body_expected
        {
            let entries = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    (p.ty.is_none() && p.default.is_some()).then(|| {
                        let raw = body_params.get(i).cloned().unwrap_or(Type::Error);
                        let ty = match &own {
                            Some(own) => {
                                super::generic::erase_listed_generic_params(&raw, &own.own_ids)
                            }
                            None => raw,
                        };
                        PreInferredDefaultParam {
                            ty,
                            skip_relower: declared
                                .inferred_from_default
                                .get(i)
                                .copied()
                                .unwrap_or(false),
                        }
                    })
                })
                .collect();
            Some(PreInferredDefaultParams {
                span: arrow_span,
                generic_names: own
                    .as_ref()
                    .map_or_else(Vec::new, |own| own.parameters.names.clone()),
                entries,
            })
        } else {
            None
        };
        let callable = match own {
            Some(own) => {
                let erased =
                    super::generic::erase_listed_generic_params(&declared.callable, &own.own_ids);
                self.with_function_generics(erased, &own.parameters)
            }
            None => declared.callable,
        };
        Ok(FunctionExpressionSignature {
            callable,
            body_param_defaults,
        })
    }

    /// Lightweight placeholder signature for a named function expression's own
    /// `self` binding inside its parameter-default trial (explicit annotations
    /// and contextual/invoked hints kept; unannotated parameters default to
    /// `unknown`).
    fn function_expression_placeholder_type(
        &mut self,
        params: &[ParamDecl],
        return_type: Option<&TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
        expected: Option<&Type>,
        invoked_types: &[Option<Type>],
    ) -> Result<Type, CompilerFailure> {
        let has_rest = params.last().is_some_and(|param| param.rest);
        let hint = self.contextual_function_hint(expected, params.len(), has_rest);
        let mut param_types = Vec::with_capacity(params.len());
        for (index, param) in params.iter().enumerate() {
            let base = if let Some(ty) = param.ty.as_ref() {
                self.resolve_type(ty)?
            } else if let Some(hint_ty) = hint.as_ref().and_then(|h| h.params.get(index)) {
                hint_ty.clone()
            } else if let Some(Some(invoked_ty)) = invoked_types.get(index) {
                invoked_ty.clone()
            } else {
                Type::Unknown
            };
            let is_optional = param.is_omittable()
                || (param.ty.is_none()
                    && !param.rest
                    && hint.as_ref().is_some_and(|h| h.is_param_optional(index)));
            param_types.push(crate::ObjectField::widen_optional(is_optional, base));
        }
        let predicate = type_predicate
            .map(|predicate| {
                let signature_params = params
                    .iter()
                    .zip(&param_types)
                    .map(|(param, ty)| crate::Param::new(param.name.name.clone(), ty.clone()))
                    .collect::<Vec<_>>();
                self.resolve_type_predicate(predicate, &signature_params)
            })
            .transpose()?
            .flatten();
        let ret = return_type
            .map(|ty| self.resolve_type(ty))
            .transpose()?
            .or_else(|| hint.as_ref().map(|h| h.ret.clone()))
            .unwrap_or(Type::Unknown);
        let optional = params
            .iter()
            .enumerate()
            .rev()
            .skip_while(|(_, p)| p.rest)
            .take_while(|(index, p)| {
                p.is_omittable()
                    || (p.ty.is_none()
                        && hint.as_ref().is_some_and(|h| h.is_param_optional(*index)))
            })
            .count();
        Ok(Type::Function {
            generics: Default::default(),
            params: param_types,
            ret: Box::new(type_predicate.map_or(ret, |pred| pred.kind().return_type())),
            predicate: predicate.map(Box::new),
            has_rest,
            optional,
        })
    }

    /// The type a function's own declaration gives it: its annotated parameter
    /// and return types, with any it leaves out taken from `expected` or from
    /// a parameter's default initializer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn declared_function_signature(
        &mut self,
        params: &[ParamDecl],
        return_type: Option<&TypeAnnotation>,
        type_predicate: Option<&crate::TypePredicateAnnotation>,
        expected: Option<&Type>,
        invoked_types: &[Option<Type>],
        trial_mode: super::param_defaults::TrialMode,
        allow_nested_trial: bool,
        seed_trial: impl FnOnce(&mut Self) -> Result<(), CompilerFailure>,
    ) -> Result<DeclaredFunctionSignature, CompilerFailure> {
        let has_rest = params.last().is_some_and(|param| param.rest);
        let hint = self.contextual_function_hint(expected, params.len(), has_rest);
        // Resolve explicit annotations outside any trial so diagnostics on
        // unknown types are preserved.
        let sources: Vec<ParamTypeSource> = params
            .iter()
            .enumerate()
            .map(|(index, param)| {
                if let Some(ty) = param.ty.as_ref() {
                    Ok(ParamTypeSource::Annotated(self.resolve_type(ty)?))
                } else if let Some(hint_ty) = hint.as_ref().and_then(|hint| hint.params.get(index))
                {
                    Ok(ParamTypeSource::Hint(hint_ty.clone()))
                } else if let Some(Some(invoked_ty)) = invoked_types.get(index) {
                    Ok(ParamTypeSource::Hint(invoked_ty.clone()))
                } else if let Some(default) = param.default {
                    Ok(ParamTypeSource::Default(default))
                } else {
                    Ok(ParamTypeSource::Missing)
                }
            })
            .collect::<Result<_, CompilerFailure>>()?;
        // Nested trials stay bounded: function expressions skip nested trials
        // (since `infer_arrow` still infers their defaults), while nested
        // `function` declarations run once and pass `inferred_from_default` so
        // `define_nested_function` skips re-lowering inside the trial.
        let needs_default_trial = (allow_nested_trial || !self.prebinding_parameter_types)
            && sources
                .iter()
                .any(|source| matches!(source, ParamTypeSource::Default(_)));
        if needs_default_trial && self.prebinding_parameter_types && !self.type_limits.spend_work(1)
        {
            let span = params.first().map(|p| p.name.span);
            return self.type_size_checkpoint(span).and_then(|()| {
                let failure = super::inference_failure("parameter default trial budget exhausted");
                Err(match span {
                    Some(span) => failure.with_span(span),
                    None => failure,
                })
            });
        }
        let (resolved_params, inferred_from_default): (Vec<Type>, Vec<bool>) =
            if needs_default_trial {
                self.with_expression_trial(|this| {
                    this.prebinding_parameter_types = true;
                    this.scopes.push();
                    seed_trial(this)?;
                    this.scopes.push();
                    // Pre-seed parameter and destructured binding names before
                    // entering `trial_mode`'s narrow boundary so shadowed outer
                    // bindings do not synthesize unused narrow sources.
                    this.preseed_parameter_names(params)?;
                    this.with_trial(trial_mode, |this| {
                        this.probe_declared_function_defaults(params, &sources)
                    })
                })?
            } else {
                let resolved = sources
                    .iter()
                    .map(|source| match source {
                        ParamTypeSource::Annotated(ty) | ParamTypeSource::Hint(ty) => {
                            Ok(ty.clone())
                        }
                        ParamTypeSource::Default(default) => Ok(
                            super::forward_globals::stated_literal_type(self.ast, *default)?
                                .map_or(Type::Error, |ty| ty.widen_literal()),
                        ),
                        ParamTypeSource::Missing => Ok(Type::Error),
                    })
                    .collect::<Result<Vec<_>, CompilerFailure>>()?;
                let from_default = vec![false; params.len()];
                (resolved, from_default)
            };
        let mut param_types = Vec::with_capacity(params.len());
        let mut body_param_types = Vec::with_capacity(params.len());
        for (index, ((param, source), resolved)) in
            params.iter().zip(&sources).zip(resolved_params).enumerate()
        {
            let is_optional = param.is_omittable()
                || (param.ty.is_none()
                    && !param.rest
                    && hint.as_ref().is_some_and(|h| h.is_param_optional(index)));
            let callable_param = crate::ObjectField::widen_optional(is_optional, resolved.clone());
            // Keep unannotated defaulted parameters unwidened in the body's
            // expected signature so `infer_arrow` records the default's type as
            // the parameter's authored write type rather than `T | undefined`.
            let body_param = if matches!(source, ParamTypeSource::Default(_)) {
                resolved
            } else {
                callable_param.clone()
            };
            param_types.push(callable_param);
            body_param_types.push(body_param);
        }
        let predicate = type_predicate
            .as_ref()
            .map(|predicate| {
                let signature_params = params
                    .iter()
                    .zip(&param_types)
                    .map(|(param, ty)| crate::Param::new(param.name.name.clone(), ty.clone()))
                    .collect::<Vec<_>>();
                self.resolve_type_predicate(predicate, &signature_params)
            })
            .transpose()?
            .flatten();
        let ret = return_type
            .map(|ty| self.resolve_type(ty))
            .transpose()?
            .or_else(|| hint.as_ref().map(|hint| hint.ret.clone()))
            .unwrap_or(Type::Unknown);
        let optional = params
            .iter()
            .enumerate()
            .rev()
            .skip_while(|(_, p)| p.rest)
            .take_while(|(index, p)| {
                p.is_omittable()
                    || (p.ty.is_none()
                        && hint.as_ref().is_some_and(|h| h.is_param_optional(*index)))
            })
            .count();
        let ret_box = Box::new(type_predicate.map_or(ret, |pred| pred.kind().return_type()));
        let predicate_box = predicate.map(Box::new);
        let callable = Type::Function {
            generics: Default::default(),
            params: param_types,
            ret: ret_box.clone(),
            predicate: predicate_box.clone(),
            has_rest,
            optional,
        };
        let body_expected = Type::Function {
            generics: Default::default(),
            params: body_param_types,
            ret: ret_box,
            predicate: predicate_box,
            has_rest,
            optional,
        };
        Ok(DeclaredFunctionSignature {
            callable,
            body_expected,
            inferred_from_default,
        })
    }

    /// Resolve parameter types inside a trial scope whose parameter and
    /// destructured binding names have already been pre-seeded with
    /// `Type::Error`, re-probing errored forward defaults to a bounded fixpoint.
    fn probe_declared_function_defaults(
        &mut self,
        params: &[ParamDecl],
        sources: &[ParamTypeSource],
    ) -> Result<(Vec<Type>, Vec<bool>), CompilerFailure> {
        let mut resolved = Vec::with_capacity(params.len());
        let mut from_default = Vec::with_capacity(params.len());
        let mut default_indices = Vec::new();
        for (index, (param, source)) in params.iter().zip(sources).enumerate() {
            let (ty, skip_relower) = match source {
                ParamTypeSource::Annotated(ty) | ParamTypeSource::Hint(ty) => (ty.clone(), false),
                ParamTypeSource::Default(default) => {
                    default_indices.push((index, *default));
                    let (ty, wrote_binding) = self.probe_default_isolating_writes(*default)?;
                    (ty, !wrote_binding)
                }
                ParamTypeSource::Missing => (Type::Error, false),
            };
            let in_scope = crate::ObjectField::widen_optional(
                param.optional && param.default.is_none(),
                ty.clone(),
            );
            self.scopes
                .insert(param.name.name.clone(), in_scope, false, param.name.span);
            self.infer_parameter_destructuring(param, &mut Vec::new())?;
            resolved.push(ty);
            from_default.push(skip_relower);
        }
        for _ in 0..default_indices.len() {
            let mut changed = false;
            for &(index, default) in &default_indices {
                if !type_contains_error(&resolved[index]) {
                    continue;
                }
                let (ty, wrote_binding) = self.probe_default_isolating_writes(default)?;
                if ty != resolved[index] {
                    resolved[index] = ty.clone();
                    from_default[index] = !wrote_binding;
                    let param = &params[index];
                    self.scopes
                        .insert(param.name.name.clone(), ty, false, param.name.span);
                    self.infer_parameter_destructuring(param, &mut Vec::new())?;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Ok((resolved, from_default))
    }

    /// Bind a generic function literal's type parameters as rigid
    /// `GenericParam`s (preserving their resolved constraints and source-name
    /// mappings in `body_instantiations`). Callers must pair a `Some` result
    /// with `pop_body_generics()`.
    fn push_rigid_function_generics(
        &mut self,
        generics: &[crate::TypeParameterAnnotation],
    ) -> Result<Option<RigidFunctionGenerics>, CompilerFailure> {
        let Some(parameters) = self.push_function_type_generics(generics)? else {
            return Ok(None);
        };
        self.pop_body_generics();
        let own = self.push_body_generics(parameters.clone())?;
        if let Some(frame) = self.body_instantiations.last_mut() {
            for (annotation, name) in generics.iter().zip(&parameters.names) {
                if let Some(param) = own.get(name) {
                    frame.insert(annotation.name.clone(), param.clone());
                }
            }
        }
        let own_ids: BTreeMap<u32, String> = own
            .values()
            .filter_map(|param| match param {
                Type::GenericParam { id, name } => Some((*id, name.clone())),
                _ => None,
            })
            .collect();
        Ok(Some(RigidFunctionGenerics {
            parameters,
            own,
            own_ids,
        }))
    }

    /// Infer an unannotated parameter's `default` type in an isolated narrowing
    /// frame (matching `lower_default_capturing_writes`) and report whether
    /// evaluating `default` wrote to any in-scope binding.
    pub(super) fn probe_default_isolating_writes(
        &mut self,
        default: ExprId,
    ) -> Result<(Type, bool), CompilerFailure> {
        self.push_narrow_frame(super::narrowing::NarrowEnv::new());
        let probed = self.parameter_default_type(default);
        let (_, assigned) = self.pop_narrow_frame_capture()?;
        Ok((probed?, !assigned.is_empty()))
    }

    /// Contextual parameter and return types from `expected`, looking through
    /// call-signature interfaces and unions whose callable members agree on the
    /// leading parameter types. A rest parameter lines up only with a rest hint
    /// of the same arity.
    fn contextual_function_hint(
        &self,
        expected: Option<&Type>,
        param_count: usize,
        has_rest: bool,
    ) -> Option<ContextualFunctionHint> {
        let lines_up = |hint_params: &[Type], hint_rest: bool| {
            (hint_params.len() == param_count && has_rest == hint_rest) || !(has_rest || hint_rest)
        };
        let build = |hint_params: &[Type], hint_optional: usize, hint_rest: bool, ret: Type| {
            let leading = hint_params[..param_count.min(hint_params.len())].to_vec();
            let fixed = hint_params.len().saturating_sub(usize::from(hint_rest));
            let optional_start = fixed.saturating_sub(hint_optional);
            let optional_end = fixed.min(leading.len());
            ContextualFunctionHint {
                params: leading,
                optional_range: optional_start..optional_end,
                ret,
            }
        };
        match expected.map(crate::types::Type::peel) {
            Some(Type::Union(members)) => {
                let functions: Vec<_> = members
                    .iter()
                    .filter_map(|member| match self.contextual_call_signature(member) {
                        Some(Type::Function {
                            params: hp,
                            ret,
                            has_rest: hint_rest,
                            optional,
                            ..
                        }) if lines_up(&hp, hint_rest) => {
                            Some(build(&hp, optional, hint_rest, (*ret).clone()))
                        }
                        _ => None,
                    })
                    .collect();
                functions.first().and_then(|first| {
                    functions
                        .iter()
                        .all(|other| other.params == first.params)
                        .then(|| {
                            let optional_start = functions
                                .iter()
                                .map(|h| h.optional_range.start)
                                .max()
                                .unwrap_or(0);
                            let optional_end = functions
                                .iter()
                                .map(|h| h.optional_range.end)
                                .min()
                                .unwrap_or(0);
                            ContextualFunctionHint {
                                params: first.params.clone(),
                                optional_range: optional_start..optional_end,
                                ret: Type::union(functions.iter().map(|h| h.ret.clone()).collect()),
                            }
                        })
                })
            }
            Some(ty) => match self.contextual_call_signature(ty) {
                Some(Type::Function {
                    params: hp,
                    ret: hr,
                    has_rest: hint_rest,
                    optional,
                    ..
                }) if lines_up(&hp, hint_rest) => {
                    Some(build(&hp, optional, hint_rest, (*hr).clone()))
                }
                _ => None,
            },
            None => None,
        }
    }

    /// The function type a function literal is typed against under `ty`. A
    /// generic one gives none: its parameters name its own type parameters,
    /// which a literal without them can't share, so the literal's parameters
    /// need their own annotations.
    fn contextual_call_signature(&self, ty: &Type) -> Option<Type> {
        match ty.peel() {
            Type::Function { generics, .. } if !generics.is_empty() => None,
            function @ Type::Function { .. } => Some(function.clone()),
            interface @ Type::InterfaceRef { .. } => {
                super::assignable::expand_interface_call_signature(interface, self.resolver())
            }
            _ => None,
        }
    }

    /// A function literal with its own type parameters (`<T>(x: T) => x`, a
    /// generic object-literal method, `function<T>() {}`). Its body is checked
    /// under fresh `GenericParam`s, as a generic function's is, and its type
    /// is a generic function type over them. It takes no contextual type: a
    /// generic literal's parameters are annotated, as in tsc.
    #[allow(clippy::too_many_arguments)]
    fn infer_generic_arrow(
        &mut self,
        generics: &[crate::TypeParameterAnnotation],
        params: Vec<ParamDecl>,
        return_ty_ann: Option<TypeAnnotation>,
        type_predicate: Option<crate::TypePredicateAnnotation>,
        body: ArrowBody,
        keeps_returned_literals: bool,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let Some(RigidFunctionGenerics {
            parameters,
            own,
            own_ids,
        }) = self.push_rigid_function_generics(generics)?
        else {
            return Err(super::inference_failure(
                "a generic arrow has type parameters",
            ));
        };
        // Pre-inferred default types were erased back to signature `TypeVar`s
        // when `function_expression_signature` popped its generics; remap them
        // onto this body's rigid `GenericParam`s (`own`) before inferring.
        if let Some(pre) = self.pre_inferred_default_params.as_mut()
            && pre.span == span
        {
            let map: BTreeMap<String, Type> = pre
                .generic_names
                .iter()
                .zip(&parameters.names)
                .filter_map(|(old_name, new_name)| {
                    own.get(new_name).map(|ty| (old_name.clone(), ty.clone()))
                })
                .collect();
            if !map.is_empty() {
                for entry in pre.entries.iter_mut().flatten() {
                    entry.ty =
                        super::generic::substitute_or_record(&entry.ty, &map, &self.type_limits);
                }
            }
        }
        let exprs_before = self.typed_ast.exprs_len();
        let stmts_before = self.typed_ast.stmts_len();
        let inferred = self.infer_arrow(
            params,
            return_ty_ann,
            type_predicate,
            body,
            None,
            keeps_returned_literals,
            span,
        );
        self.pop_body_generics();
        let (mut kind, ty, _) = inferred?;
        for id in self
            .typed_ast
            .expr_ids()
            .map_err(crate::typechecker::arena_failure)?
            .skip(exprs_before)
        {
            super::generic::erase_generic_params_in_expr(
                self.typed_ast
                    .try_expr_mut(id)
                    .map_err(crate::typechecker::arena_failure)?,
            );
        }
        for id in self
            .typed_ast
            .stmt_ids()
            .map_err(crate::typechecker::arena_failure)?
            .skip(stmts_before)
        {
            super::generic::erase_generic_params_in_stmt(
                self.typed_ast
                    .try_stmt_mut(id)
                    .map_err(crate::typechecker::arena_failure)?,
            );
        }
        let erase_own = |ty: &Type| super::generic::erase_listed_generic_params(ty, &own_ids);
        if let TypedExprKind::Closure {
            generics: slot,
            runtime_generics,
            params,
            return_type,
            ..
        } = &mut kind
        {
            *slot = parameters.clone();
            runtime_generics.retain(|name| !parameters.names.contains(name));
            for param in params.iter_mut() {
                param.ty = erase_own(&param.ty);
            }
            *return_type = erase_own(return_type);
        }
        Ok((kind, erase_own(&ty).with_type_parameters(parameters)))
    }

    /// arrow function inference. Two-mode:
    /// * **Hint mode** — `expected` is `Some(Type::Function { … })` with
    ///   the same arity or more. The hint fills in any unannotated params and
    ///   provides the body's `expected` return-type hint. Annotated
    ///   params still typecheck against the hint and produce a
    ///   diagnostic on mismatch.
    /// * **No-hint mode** — every param needs an annotation (else
    ///   diagnostic). Expression-body return type comes from the body
    ///   itself; block-body return type is unified across all `return`
    ///   paths via the `inferred_returns` collector frame this method
    ///   pushes/pops. Block returns that no one return type covers
    ///   produce a diagnostic.
    ///
    /// Also returns whether the arrow's own errors already explain a mismatch
    /// with `expected`: with a function hint its parameters line up with, a
    /// mismatch can only be a parameter or a returned value, and each is
    /// reported where it is written. Without such a hint, the caller still
    /// reports the whole type.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_arrow(
        &mut self,
        params: Vec<ParamDecl>,
        return_ty_ann: Option<TypeAnnotation>,
        type_predicate: Option<crate::TypePredicateAnnotation>,
        body: ArrowBody,
        expected: Option<&Type>,
        keeps_returned_literals: bool,
        span: Span,
    ) -> Result<(TypedExprKind, Type, bool), CompilerFailure> {
        self.infer_arrow_with_inferred_defaults(
            params,
            return_ty_ann,
            type_predicate,
            body,
            expected,
            &[],
            keeps_returned_literals,
            span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_arrow_with_inferred_defaults(
        &mut self,
        params: Vec<ParamDecl>,
        return_ty_ann: Option<TypeAnnotation>,
        type_predicate: Option<crate::TypePredicateAnnotation>,
        body: ArrowBody,
        expected: Option<&Type>,
        pre_inferred_defaults: &[bool],
        keeps_returned_literals: bool,
        span: Span,
    ) -> Result<(TypedExprKind, Type, bool), CompilerFailure> {
        if let Some(spans) = self.soft_context_function_spans.as_mut() {
            spans.push(span);
        }
        let errors_before = self.error_count();
        let ArrowContext {
            immediately_invoked,
            is_cast_operand,
            returns_into_call,
            own_expected,
        } = self.arrow_context(span, expected);
        let expected = expected.or(own_expected.as_ref());
        // Arrow parameters never reach `resolve_params`, so the duplicate check
        // has to be repeated here rather than inherited.
        self.report_duplicate_params(params.iter().map(|p| &p.name));
        // Take a hint from `expected` when it's a function type whose
        // parameters the arrow's line up with: the arrow's take the hint's
        // leading types, and any past the hint's are reported, which is
        // clearer than asking each to be annotated. Only a rest parameter
        // needs an exact arity, and a hint with one of its own. We clone out
        // into owned data so we can continue mutating `self` without
        // borrow-checker complaints.
        // Peel aliases, and look through a `T | null`-style union to its
        // sole function member so an optional callback param (e.g. a
        // nullable `sort` comparator) still gives the arrow its contextual
        // parameter types.
        let arrow_rest = params.last().is_some_and(|p| p.rest);
        let hint_owned = self.contextual_function_hint(expected, params.len(), arrow_rest);

        let invoked_types = self.take_invoked_parameter_types(span);
        let pre_inferred_param_defaults = match self.pre_inferred_default_params.take() {
            Some(pre) if pre.span == span => pre.entries,
            other => {
                self.pre_inferred_default_params = other;
                Vec::new()
            }
        };
        self.scopes.push();
        let has_unannotated_default = params.iter().any(|p| p.ty.is_none() && p.default.is_some());
        if has_unannotated_default {
            self.preseed_parameter_names(&params)?;
        }
        let mut typed_params: Vec<TypedParam> = Vec::with_capacity(params.len());
        let mut inferred_from_default: Vec<bool> = Vec::with_capacity(params.len());
        let mut probed_default_indices: Vec<(usize, ExprId)> = Vec::new();
        let mut params_reported = false;
        for (i, p) in params.iter().enumerate() {
            let ann_ty = p.ty.as_ref().map(|t| self.resolve_type(t)).transpose()?;
            let mut from_default = pre_inferred_defaults.get(i).copied().unwrap_or(false);
            let ty = match (&ann_ty, hint_owned.as_ref()) {
                (Some(t), Some(hint)) => {
                    let hp = &hint.params;
                    // Parameters are **contravariant**: the call site
                    // will pass a value of type `hp[i]` into a slot
                    // declared as `t`, so we need `hp[i] ≤ t`. (Return
                    // type below is covariant — `user_ret ≤ hint_ret`.)
                    // `assignable` today is structural equality, so
                    // both directions agree; encoding the right
                    // variance here keeps the rule sound when
                    // structural subtyping / `unknown` land.
                    //
                    // When the hint param contains an unresolved
                    // generic (`(T) => U` from a generic call site),
                    // skip the check — the user's annotation is the
                    // source of truth for the closure body, and the
                    // call site's `TypeParamSubstitution::unify`
                    // walks the resulting closure type to bind T/U.
                    let own_ty = crate::ObjectField::widen_optional(p.is_omittable(), t.clone());
                    let (hint_param, own_param) = if p.rest {
                        (
                            hp.get(i).map(Type::rest_array_ignoring_readonly),
                            t.rest_array_ignoring_readonly(),
                        )
                    } else {
                        (hp.get(i), &own_ty)
                    };
                    if let Some(h) = hint_param
                        && !is_cast_operand
                        && !assignable(h, own_param, self.resolver())
                    {
                        // The caller passes `h`, so `h` is the value here.
                        self.error_type_mismatch(
                            p.name.span,
                            t,
                            h,
                            vec![format!(
                                "parameter `{}` is declared `{t}`, and the expected function \
                                 type passes it `{h}`",
                                p.name.name
                            )],
                        );
                        params_reported = true;
                    }
                    t.clone()
                }
                (Some(t), None) => t.clone(),
                (None, Some(hint)) => {
                    let hp = &hint.params;
                    if let Some(h) = hp.get(i) {
                        h.clone()
                    } else {
                        self.error_with_help(
                            p.name.span,
                            format!("parameter `{}` is never passed an argument", p.name.name),
                            vec![format!(
                                "the expected function type takes {} parameter(s)",
                                hp.len()
                            )],
                        );
                        params_reported = true;
                        Type::Error
                    }
                }
                (None, None) if let Some(Some(ty)) = invoked_types.get(i).cloned() => {
                    self.parameters_typed_by_arguments.insert(p.name.span);
                    ty
                }
                (None, None) if p.default.is_some() => {
                    if let Some(Some(pre)) = pre_inferred_param_defaults.get(i).cloned() {
                        from_default = pre.skip_relower;
                        pre.ty
                    } else {
                        let default = p.default.ok_or_else(|| {
                            super::inference_failure("default parameter lost its initializer")
                        })?;
                        let (ty, wrote_binding) =
                            self.with_closure_default_trial(span, immediately_invoked, |this| {
                                this.probe_default_isolating_writes(default)
                            })?;
                        from_default = !wrote_binding;
                        probed_default_indices.push((i, default));
                        ty
                    }
                }
                (None, None) => {
                    // A generic expected type gives no parameter types: the
                    // literal needs type parameters of its own.
                    let generic_target = expected
                        .map(super::narrowing::strip_nullish)
                        .filter(Type::is_generic_function);
                    let help = match &generic_target {
                        Some(target) => format!(
                            "the expected type `{target}` is generic, so the function needs its \
                             own type parameters, written out: `<T,>(x: T): T => …`"
                        ),
                        None => "(x: T, y: U) => …".to_string(),
                    };
                    let is_pattern = crate::lower_patterns::is_pattern_param(&p.name.name);
                    let fact = if is_pattern {
                        "a destructured parameter requires a type annotation".to_string()
                    } else {
                        format!("parameter `{}` requires a type annotation", p.name.name)
                    };
                    // tsc gives the function the expected type's type parameters.
                    let sentence = if generic_target.is_some() {
                        None
                    } else if is_pattern {
                        self.first_pattern_name(p.name.span)?
                            .map(|name| ts::binding_element_implicitly_any(name, "any"))
                    } else {
                        Some(ts::parameter_implicitly_any(&p.name.name, "any"))
                    };
                    self.error_with_fact(p.name.span, sentence, fact, vec![help]);
                    Type::Error
                }
            };
            let contextual_optional = ann_ty.is_none()
                && !p.rest
                && hint_owned.as_ref().is_some_and(|h| h.is_param_optional(i));
            let is_optional = p.is_omittable() || contextual_optional;
            self.record_authored_parameter_type(
                p.name.span,
                &crate::ObjectField::widen_optional(p.optional, ty.clone()),
            );
            let in_scope =
                crate::ObjectField::widen_optional(p.optional && p.default.is_none(), ty.clone());
            self.scopes
                .insert(p.name.name.clone(), in_scope, false, p.name.span);
            if has_unannotated_default {
                self.predeclare_parameter_destructuring(
                    std::slice::from_ref(p),
                    super::param_defaults::TrialMode::ClosureDefault {
                        span,
                        immediately_invoked,
                    },
                )?;
            }
            inferred_from_default.push(from_default);
            typed_params.push(TypedParam {
                name: p.name.clone(),
                optional: is_optional,
                ty: crate::ObjectField::widen_optional(is_optional, ty),
                boxed: false,
                // arrow rest flag rides from ParamDecl.rest
                // (set by `parse_arrow_param_list` once that arm lands).
                rest: p.rest,
                default: is_optional.then_some(crate::DefaultValue::Undefined),
            });
        }
        // Re-probe any unannotated default whose pass-1 type carried `Error`
        // (e.g. a forward closure default `(a = () => b, b = 1)` or reverse
        // chain `(a = () => b(), b = () => c, c = 1)`) to a bounded fixpoint
        // now that all parameters and destructured bindings are in scope.
        for _ in 0..probed_default_indices.len() {
            let mut changed = false;
            for &(idx, default) in &probed_default_indices {
                if !type_contains_error(&typed_params[idx].ty) {
                    continue;
                }
                let (ty, wrote_binding) =
                    self.with_closure_default_trial(span, immediately_invoked, |this| {
                        this.probe_default_isolating_writes(default)
                    })?;
                let p = &params[idx];
                let is_optional = typed_params[idx].optional;
                let widened = crate::ObjectField::widen_optional(is_optional, ty.clone());
                if widened != typed_params[idx].ty {
                    self.record_authored_parameter_type(
                        p.name.span,
                        &crate::ObjectField::widen_optional(p.optional, ty.clone()),
                    );
                    self.scopes
                        .insert(p.name.name.clone(), ty, false, p.name.span);
                    self.predeclare_parameter_destructuring(
                        std::slice::from_ref(p),
                        super::param_defaults::TrialMode::ClosureDefault {
                            span,
                            immediately_invoked,
                        },
                    )?;
                    inferred_from_default[idx] = !wrote_binding;
                    typed_params[idx].ty = widened;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        self.scopes.pop();
        // Decide the return-type hint. With an annotation: it always
        // wins (and must be assignable to the contextual hint when
        // present). Without an annotation but with a hint: use the
        // hint. Otherwise: pure inference (no hint), and we collect
        // returns for block bodies.
        //
        // track whether the hint came from the explicit
        // return-type annotation (`(): T => …`) or from a contextual
        // hint at the call site. Only the explicit annotation widens
        // the closure's *outer* type — a contextual hint with a
        // `TypeVar` left by a generic call (`arr.map(x => x * 2)`)
        // must NOT replace the body's inferred return type, since
        // the generic-arg unification reads the body type to bind
        // its `U`.
        let predicate = type_predicate
            .as_ref()
            .map(|pred| {
                let params = typed_params
                    .iter()
                    .map(|p| crate::Param::new(p.name.name.clone(), p.ty.clone()))
                    .collect::<Vec<_>>();
                self.resolve_type_predicate(pred, &params)
            })
            .transpose()?
            .flatten();
        let mut annotated_ret: Option<Type> = None;
        let ret_hint: Option<Type> = match (&return_ty_ann, hint_owned.as_ref()) {
            _ if let Some(pred) = &type_predicate => {
                annotated_ret = Some(pred.kind().return_type());
                Some(pred.kind().return_type())
            }
            (Some(ann), Some(hint)) => {
                let hr = &hint.ret;
                let t = self.resolve_type(ann)?;
                // After a parameter that doesn't fit, the hint's return is
                // moot: the whole function is already reported.
                // Skip when the hint return contains an unresolved
                // generic — same logic as the param contravariance
                // check above. The closure's annotation is the truth;
                // the call site's unify binds the var.
                if !params_reported
                    && !is_cast_operand
                    && !hr.is_void()
                    && !type_contains_type_var(hr)
                    && !assignable(&t, hr, self.resolver())
                {
                    self.error_type_mismatch(
                        ann.span,
                        hr,
                        &t,
                        vec!["this is the function's return type".to_string()],
                    );
                }
                annotated_ret = Some(t.clone());
                Some(t)
            }
            (Some(ann), None) => {
                let t = self.resolve_type(ann)?;
                annotated_ret = Some(t.clone());
                Some(t)
            }
            (None, Some(hint))
                if params_reported
                    || matches!(hint.ret.peel(), Type::TypeVar(_) | Type::Void)
                    || (is_cast_operand && !matches!(hint.ret.peel(), Type::Unknown)) =>
            {
                None
            }
            (None, Some(hint)) => Some(hint.ret.clone()),
            (None, None) => None,
        };

        // Read off `hint_owned` because `ret_hint` holds the annotation
        // whenever there is one. A call's context is not a function's: what
        // a function called on the spot returns is the call's value.
        let contextual_ret_is_void =
            !returns_into_call && hint_owned.as_ref().is_some_and(|h| h.ret.is_void());

        // Push scope, bind params.
        self.scopes.push();
        let input_types = typed_params
            .iter()
            .map(|p| p.ty.clone())
            .collect::<Vec<_>>();
        let default_prologue = self.infer_parameter_defaults_with_inferred(
            &params,
            &input_types,
            &inferred_from_default,
            super::param_defaults::TrialMode::ClosureDefault {
                span,
                immediately_invoked,
            },
        )?;
        // Fresh narrowing stack for the body, seeded with the `const`-rooted
        // narrowings that legally cross the boundary. Params must already be in
        // scope so a shadowed root is rejected. `pending_joins` is deliberately
        // left alone: a `break` inside the body snapshots an empty range over
        // the fresh, shorter stack.
        let returns_before_end =
            immediately_invoked && super::iife::returns_before_end(self.ast, &body)?;
        let narrow_seed = self.enter_closure_narrow_boundary(span, immediately_invoked)?;
        // The body's own `return`s end its flow, not the enclosing one's.
        let prev_reachable = self.enter_body_reachability();
        // Nor can its `break`/`continue` reach a loop or switch outside it.
        let prev_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
        let prev_switch_depth = std::mem::replace(&mut self.switch_depth, 0);
        let prev_nested = std::mem::replace(&mut self.in_nested_function, true);
        let prev_predicate = std::mem::replace(
            &mut self.current_type_predicate,
            predicate
                .as_ref()
                .filter(|pred| pred.subject.is_parameter())
                .map(|pred| {
                    let parameter =
                        typed_params
                            .get(pred.parameter_index as usize)
                            .ok_or_else(|| {
                                super::inference_failure(
                                    "closure predicate parameter index is invalid",
                                )
                                .with_span(span)
                            })?;
                    Ok::<_, CompilerFailure>((pred.clone(), parameter.name.clone()))
                })
                .transpose()?,
        );

        // Save / set return-type frames. Stack-based so nested arrows
        // restore correctly.
        let prev_return = std::mem::replace(&mut self.current_return, ret_hint.clone());
        let prev_returns_into_void_context =
            std::mem::replace(&mut self.returns_into_void_context, contextual_ret_is_void);
        let prev_keeps_returned_literals = std::mem::replace(
            &mut self.returns_keep_literals,
            keeps_returned_literals && annotated_ret.is_none(),
        );
        let prev_collect = if annotated_ret.is_none() {
            self.inferred_returns.replace(Vec::new())
        } else {
            // Annotated body uses `current_return` for checking; clear
            // the collector frame to avoid attributing inner-arrow
            // returns to an outer collector.
            self.inferred_returns.take()
        };

        // The fresh literal types the body returns, once it is a block, which a generic call
        // taking this function literal may infer from (see
        // `function_literal_returned_literals`).
        let mut returned_fresh: Option<std::collections::BTreeSet<Type>> = None;
        let (typed_body, body_ret) = match body {
            ArrowBody::Expr(e) => {
                let (id, t) = self.infer_returned_value(e, ret_hint.as_ref())?;
                // A declared return type that names `undefined` takes a
                // missing value, as a `return` statement's does.
                if let Some(declared) = &annotated_ret {
                    self.absorb_missing_into(id, declared)?;
                }
                let id = self.check_type_guard_return(id, span)?;
                // Re-emit the seeded regions inside the body, over a fresh read
                // of the `const` — the closure then captures the ordinary
                // binding and re-checks the cast per call.
                let id = self.wrap_narrow_exprs(id, &narrow_seed, span)?;
                (ClosureBody::Expr(id), t)
            }
            ArrowBody::Block(b) => {
                let id = self.infer_stmt(b)?.ok_or_else(|| {
                    super::inference_failure("arrow block body is a Block, never a type-only decl")
                })?;
                let id = self.wrap_narrow_regions(id, &narrow_seed, span)?;
                let returned = self.inferred_returns.take().unwrap_or_default();
                returned_fresh = Some(
                    returned
                        .iter()
                        .flat_map(|value| value.fresh.iter().cloned())
                        .collect(),
                );
                let normalizing = if ret_hint.is_none() {
                    object_normalization::return_normalization(self.ast, &returned)?
                } else {
                    None
                };
                let mut collected = returned_value_types(returned);
                if let Some(normalizing) = normalizing
                    && let Some((_, return_span)) = collected.first()
                {
                    let return_span = *return_span;
                    let reduced = self.without_fresh_subtypes_preserving_literals(
                        collected.iter().map(|(ty, _)| ty.clone()).collect(),
                    );
                    collected = vec![(
                        object_normalization::normalized(&reduced, &normalizing),
                        return_span,
                    )];
                }
                let t = self.block_body_return_type(
                    annotated_ret.as_ref(),
                    collected,
                    ret_hint.as_ref(),
                    contextual_ret_is_void,
                    span,
                );
                (ClosureBody::Block(id), t)
            }
        };

        if immediately_invoked {
            self.invoked_body_exit = Some(self.capture_invoked_body_exit(returns_before_end));
        }
        let typed_body = if default_prologue.is_empty() {
            typed_body
        } else {
            let body = match typed_body {
                ClosureBody::Block(body) => body,
                ClosureBody::Expr(value) => {
                    returned_fresh = Some(self.fresh_literals(value)?);
                    self.typed_ast
                        .try_push_stmt(crate::TypedStmt {
                            kind: crate::TypedStmtKind::Return(Some(value)),
                            span,
                        })
                        .map_err(super::arena_failure)?
                }
            };
            ClosureBody::Block(self.prepend_parameter_defaults(default_prologue, body)?)
        };
        if let (ClosureBody::Block(body), Some(fresh)) = (&typed_body, returned_fresh) {
            self.record_closure_returned_fresh(*body, fresh);
        }
        // Restore frames.
        self.exit_closure_narrow_boundary()?;
        self.restore_reachability(prev_reachable);
        self.loop_depth = prev_loop_depth;
        self.switch_depth = prev_switch_depth;
        self.in_nested_function = prev_nested;
        self.current_type_predicate = prev_predicate;
        self.inferred_returns = prev_collect;
        self.current_return = prev_return;
        self.returns_into_void_context = prev_returns_into_void_context;
        self.returns_keep_literals = prev_keeps_returned_literals;
        self.scopes.pop();

        // when the arrow has an explicit return-type
        // annotation (`(): T | null => null`), use it as the
        // closure's effective return type — both for `expr.ty.ret`
        // (consulted by call-site cast emission) and for the typed
        // AST's `return_type` field (codegen's closure-body return
        // boxing). The body's inferred type stays as the literal /
        // expression's narrow type for validation but doesn't widen
        // the closure's outer surface. Contextual hints (without an
        // explicit annotation) DO NOT widen — the body's actual
        // type must flow out so generic-arg unification at the call
        // site can bind type variables from it.
        //
        // One exception: `never` occupies a value slot, so a closure returning
        // it cannot lower into a `void` funcref signature, which has no result
        // at all. `never` is assignable to everything, so adopting the hint is
        // unobservable to the typechecker — and only a `void` hint is safe to
        // adopt, since a hint still holding a `TypeVar` has to bind against the
        // body's own type.
        let declared_ret = annotated_ret.unwrap_or_else(|| body_ret.clone());
        let effective_ret = if contextual_ret_is_void && matches!(declared_ret.peel(), Type::Never)
        {
            Type::Void
        } else {
            declared_ret
        };
        // A return the call's context rejected is reported in the body, so the
        // call's result must not be reported against that context again.
        let call_result_reported = returns_into_call && self.error_count() > errors_before;
        let arrow_ty = Type::Function {
            generics: Default::default(),
            params: typed_params.iter().map(|p| p.ty.clone()).collect(),
            ret: Box::new(if call_result_reported {
                Type::Error
            } else {
                effective_ret.clone()
            }),
            predicate: predicate.map(Box::new),
            // arrows can declare rest params via
            // `(...xs: T[]) => …`; the parser lowers that into a
            // `TypedParam` with `rest: true` at the trailing slot.
            has_rest: typed_params.last().is_some_and(|p| p.rest),
            optional: typed_params
                .iter()
                .rev()
                .skip_while(|p| p.rest)
                .take_while(|p| p.optional)
                .count(),
        };
        Ok((
            TypedExprKind::Closure {
                generics: Default::default(),
                runtime_generics: self
                    .body_instantiations
                    .iter()
                    .flat_map(|scope| scope.keys().cloned())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                params: typed_params,
                return_type: effective_ret,
                body: typed_body,
                // Filled in by the capture pass after the
                // typed AST is fully built. The inferer doesn't have a
                // function-boundary view of references, so it just
                // emits the empty vec here.
                captured: Vec::new(),
            },
            arrow_ty,
            hint_owned.is_some() && self.error_count() > errors_before,
        ))
    }

    /// The return type of a block-bodied function literal whose body has
    /// just been inferred, from its `annotated_ret`, the returns `collected`
    /// from it and the context's return type `ret_hint`. The rules apply in
    /// order: the annotation; an `unknown` context; a body that only throws;
    /// a context taking `undefined` for a body with no `return`; diverging
    /// returns beside a reachable end; a `void` context the returns don't
    /// agree under; the context joining the returns; and last the returns
    /// unified, with falling off the end at `span` returning `undefined`.
    fn block_body_return_type(
        &mut self,
        annotated_ret: Option<&Type>,
        mut collected: Vec<(Type, Span)>,
        ret_hint: Option<&Type>,
        contextual_ret_is_void: bool,
        span: Span,
    ) -> Type {
        let returns_into_unknown =
            ret_hint.is_some_and(|hint| matches!(hint.peel(), Type::Unknown));
        // TypeScript 5.1 infers `undefined` for a body with no `return` only
        // where the context's return type is `undefined` itself; a union such
        // as `string | undefined` or `void | string` leaves it `void`.
        let context_takes_undefined =
            ret_hint.is_some_and(|hint| matches!(hint.peel(), Type::Undefined));
        if let Some(t) = annotated_ret {
            t.clone()
        } else if returns_into_unknown && !collected.is_empty() {
            // Any return fits an `unknown` context, so the returns need
            // not agree and the body may fall off the end, as an
            // annotated `unknown` body may. A body with no `return`
            // stays `void`.
            Type::Unknown
        } else if collected.is_empty() && !self.reachable {
            // No `return`, and the end of the body can't be reached: the
            // closure only throws, so it never returns, as tsc infers.
            Type::Never
        } else if collected.is_empty() && context_takes_undefined {
            // `const done: () => undefined = () => {}`, as in TypeScript 5.1.
            Type::Undefined
        } else if self.reachable
            && collected
                .iter()
                .all(|(ty, _)| matches!(ty.peel(), Type::Never))
        {
            // Every `return` diverges, but the body can also end, which
            // returns nothing: tsc infers `void`, not `never`.
            Type::Void
        } else if contextual_ret_is_void && !self.returned_values_agree(&collected) {
            // A `void` context discards whatever the closure returns, so
            // returns that share no type are fine, as in tsc. The closure
            // returns `unknown`, so its values still reach a caller that
            // holds it as returning `unknown`.
            Type::Unknown
        } else {
            // Falling off the end returns `undefined`, as a bare `return;` does.
            if self.reachable && !collected.is_empty() {
                collected.push((Type::Undefined, span));
            }
            match self.returns_joined_by_context(&collected, ret_hint) {
                Some(joined) => joined,
                None => self.unify_returns(&collected),
            }
        }
    }

    /// Whether the returns other than `undefined`, `void` and `null` share
    /// one type the rest are assignable to, so they unify (see
    /// `join_nullish_returns`).
    fn returned_values_agree(&self, collected: &[(Type, Span)]) -> bool {
        let values: Vec<(Type, Span)> = collected
            .iter()
            .filter(|(ty, _)| !matches!(ty.peel(), Type::Undefined | Type::Void | Type::Null))
            .cloned()
            .collect();
        values.is_empty() || self.widest_return(&values).is_some()
    }

    /// The context a function literal at `span` takes besides `expected`:
    /// called on the spot, it returns into its call's context; the operand
    /// of a cast, it is checked as the cast's target.
    fn arrow_context(&mut self, span: Span, expected: Option<&Type>) -> ArrowContext {
        let immediately_invoked = self.immediately_invoked.take() == Some(span);
        let cast_target = self
            .cast_operand
            .take()
            .and_then(|(operand, target)| (operand == span).then_some(target));
        // A context that still holds a type parameter is the inference of
        // the call it is an argument of, which binds from the value itself.
        let invoked_ret = if immediately_invoked {
            self.invoked_return_hint
                .take()
                .filter(|ret| expected.is_none() && !type_contains_type_var(ret))
        } else {
            None
        };
        // tsc gives such a function no contextual signature, so the literals
        // it returns widen.
        let invoked_context = invoked_ret.map(|ret| Type::Function {
            generics: Default::default(),
            params: Vec::new(),
            optional: 0,
            ret: Box::new(ret.peel().widen_literal()),
            predicate: None,
            has_rest: false,
        });
        ArrowContext {
            immediately_invoked,
            is_cast_operand: cast_target.is_some(),
            returns_into_call: invoked_context.is_some(),
            own_expected: invoked_context.or(cast_target),
        }
    }

    /// Reduce the `(Type, Span)` entries collected during a block-body
    /// arrow's walk to a single return type. Empty → `Void`. Otherwise the
    /// return every other one is `assignable` to, in whichever order they
    /// appear; otherwise their union. A void value still needs a diagnostic
    /// because it cannot occupy a value slot.
    fn unify_returns(&mut self, collected: &[(Type, Span)]) -> Type {
        if collected.is_empty() {
            return Type::Void;
        }
        if let Some(joined) = self.join_nullish_returns(collected) {
            return joined;
        }
        if let Some(widest) = self.widest_return(collected) {
            return widest;
        }
        if collected.iter().any(|(ty, _)| ty.carries_void()) {
            self.report_conflicting_return(collected);
            return Type::Error;
        }
        Type::union(collected.iter().map(|(ty, _)| ty.clone()).collect())
    }

    /// The union of returns that share no one type but each fit the closure's
    /// contextual return type, as tsc infers a closure returning `null` on one
    /// path and a number on another where a `number | null` is expected.
    fn returns_joined_by_context(
        &self,
        collected: &[(Type, Span)],
        context: Option<&Type>,
    ) -> Option<Type> {
        let context = context?;
        if collected.is_empty()
            || type_contains_type_var(context)
            || self.widest_return(collected).is_some()
        {
            return None;
        }
        collected
            .iter()
            .all(|(ty, _)| !ty.carries_void() && assignable(ty, context, self.resolver()))
            .then(|| Type::union(collected.iter().map(|(ty, _)| ty.clone()).collect()))
    }

    /// The return every other one is a subtype of, if any.
    fn widest_return(&self, collected: &[(Type, Span)]) -> Option<Type> {
        collected
            .iter()
            .find(|(candidate, _)| {
                collected
                    .iter()
                    .all(|(other, _)| strict_subtype(other, candidate, self.resolver()))
            })
            .map(|(widest, _)| widest.clone())
    }

    /// `return 1; … return;` infers `number | undefined`, as in TypeScript: the
    /// nullish returns join the one type the others agree on. A bare `return;`
    /// returns `undefined`. `None` when no nullish return mixes with a value.
    fn join_nullish_returns(&mut self, collected: &[(Type, Span)]) -> Option<Type> {
        let (nullish, values): (Vec<_>, Vec<_>) = collected
            .iter()
            .partition(|(ty, _)| matches!(ty.peel(), Type::Undefined | Type::Void | Type::Null));
        if nullish.is_empty() {
            return None;
        }
        let absent = nullish.iter().map(|(ty, _)| match ty.peel() {
            Type::Null => Type::Null,
            _ => Type::Undefined,
        });
        if values.is_empty() {
            // `return;` with `return null;` is `null | undefined`; one kind alone
            // keeps its own spelling (a body of bare returns stays `void`).
            let kinds: BTreeSet<_> = absent.map(|ty| matches!(ty, Type::Null)).collect();
            return (kinds.len() > 1).then(|| Type::union(vec![Type::Null, Type::Undefined]));
        }
        let absent: Vec<Type> = absent.collect();
        let values: Vec<(Type, Span)> = values.into_iter().cloned().collect();
        let value = self.unify_returns(&values);
        if matches!(value, Type::Error) {
            return Some(Type::Error);
        }
        let mut members = vec![value];
        members.extend(absent);
        Some(Type::union(members))
    }

    /// Report the first return that fits neither way with the widest of the
    /// returns before it. Called only when no return covers them all.
    fn report_conflicting_return(&mut self, collected: &[(Type, Span)]) {
        let Some(((first, first_span), rest)) = collected.split_first() else {
            return;
        };
        let mut widest_so_far = first;
        for (other, span) in rest {
            if assignable(other, widest_so_far, self.resolver()) {
                continue;
            }
            if assignable(widest_so_far, other, self.resolver()) {
                widest_so_far = other;
                continue;
            }
            let returns_nothing = [other, widest_so_far]
                .iter()
                .any(|ty| matches!(ty.peel(), Type::Void));
            let fix = if returns_nothing {
                "return a value on every path or on none"
            } else {
                "annotate the closure's return type, or return one type on every path"
            };
            self.error_with_help(
                *span,
                ts::type_not_assignable(other, widest_so_far),
                vec![format!(
                    "return type `{other}` conflicts with earlier return `{widest_so_far}`; {fix}"
                )],
            );
            return;
        }
        // Each return fit the widest of those before it, one way or the
        // other, yet no return covers them all. `assignable` is not transitive
        // across an all-optional object type, so this is reachable. The closure
        // has no type; say so rather than leave `Type::Error` undiagnosed.
        self.error(
            *first_span,
            "cannot infer one return type for this closure; annotate its return type".to_string(),
        );
    }

    // Statement walker (`infer_stmt`, `infer_assign`) moved to
    // `super::stmt`.

    // ====================================================================
    // ternary, nullish coalescing,
    // optional chaining.
    // ====================================================================

    /// postfix `x++` / `x--` / `obj.f++` / `arr[i]++`.
    /// Dispatches on operand shape; rejects non-mutable / non-numeric
    /// targets with the same diagnostic style as `infer_assign`.
    /// Operand kinds other than `Identifier` / `FieldAccess` /
    /// `IndexAccess` are rejected with "requires an assignable
    /// target".
    fn infer_postfix_unary(
        &mut self,
        op: crate::PostfixOp,
        operand: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let op_symbol = match op {
            crate::PostfixOp::Inc => "++",
            crate::PostfixOp::Dec => "--",
            crate::PostfixOp::NonNullAssert => return self.infer_non_null_assert(operand),
        };
        let operand_kind = self
            .ast
            .try_expr(operand)
            .map_err(super::arena_failure)?
            .kind
            .clone();
        Ok(match operand_kind {
            ExprKind::Identifier(ident) => self.infer_postfix_ident(op, op_symbol, ident, span)?,
            ExprKind::FieldAccess { receiver, name } => {
                self.infer_postfix_field(op, op_symbol, receiver, name, span)?
            }
            ExprKind::IndexAccess { receiver, index } => {
                self.infer_postfix_index(op, op_symbol, receiver, index, span)?
            }
            _ => {
                let operand_span = self
                    .ast
                    .try_expr(operand)
                    .map_err(super::arena_failure)?
                    .span;
                self.error_with_help(
                    operand_span,
                    ts::update_operand_not_a_reference(),
                    vec!["operand must be an identifier, `obj.field`, or `arr[i]`".to_string()],
                );
                // Still infer the operand so any nested type errors surface.
                let (_, _) = self.infer_expr(operand, None)?;
                (
                    TypedExprKind::PostfixUnary {
                        op,
                        target: crate::PostfixTarget::Local {
                            ident: Ident {
                                name: String::new(),
                                span,
                            },
                            boxed: false,
                            target_ty: Type::Error,
                        },
                    },
                    Type::Error,
                )
            }
        })
    }

    fn infer_non_null_assert(
        &mut self,
        operand: ExprId,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (mut value, mut value_ty) = self.infer_expr(operand, None)?;
        // Only a reference right under the `!` reads at its declared type, as
        // in TypeScript: `(x)!` keeps the narrowing.
        let parenthesized = matches!(
            self.ast
                .try_expr(operand)
                .map_err(super::arena_failure)?
                .kind,
            ExprKind::Paren(_)
        );
        if !parenthesized && let Some(path) = self.nullish_narrowed_path(value, &value_ty)? {
            // As in TypeScript: a reference narrowed to `null` or `undefined`
            // reads at its declared type under `!`, which then throws at run
            // time.
            let outer = self.declared_read.replace(path);
            let reread = self.infer_expr(operand, None);
            self.declared_read = outer;
            (value, value_ty) = reread?;
        }
        let result_ty = non_null_assert_type(&value_ty);
        Ok((TypedExprKind::NonNullAssert { value }, result_ty))
    }

    /// The path of `value` when a narrowing left it only `null` or
    /// `undefined` and its declared type holds more.
    fn nullish_narrowed_path(
        &self,
        value: ExprId,
        value_ty: &Type,
    ) -> Result<Option<narrowing::ReferencePath>, CompilerFailure> {
        if !is_nullish_only(value_ty) {
            return Ok(None);
        }
        let typed = self
            .typed_ast
            .try_expr(value)
            .map_err(crate::typechecker::arena_failure)?;
        let Some(path) = self.expr_to_reference_path(typed)? else {
            return Ok(None);
        };
        let declared_holds_more = self
            .declared_path_ty(&path)
            .is_some_and(|declared| !is_nullish_only(&declared));
        Ok(declared_holds_more.then_some(path))
    }

    /// The span of `receiver.name`, from the receiver to the end of the name.
    fn member_span(&self, receiver: ExprId, name: Span) -> Result<Span, CompilerFailure> {
        let receiver = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        Ok(Span {
            start: receiver.start,
            ..name
        })
    }

    fn report_invalid_update(&mut self, span: Span, operand: Span, operator: &str, ty: &Type) {
        let help = if ty.spells_null() || ty.spells_undefined() {
            vec!["the value may be null or undefined: for an optional number use `value = value ?? 0`, or check the value before updating".to_string()]
        } else {
            Vec::new()
        };
        self.error_with_help(
            span,
            match ty.peel() {
                Type::Unknown => self.unknown_value_message(operand),
                _ if super::diagnostics::spells_nullish(ty) => {
                    self.possibly_absent_message(operand, ty)
                }
                _ => ts::arithmetic_operand_type(),
            },
            with_fact(
                format!("postfix `{operator}` expects `number` or `bigint`, found `{ty}`"),
                help,
            ),
        );
    }

    /// Whether `++`/`--` may write its result back to a slot of `target`. A
    /// `never` slot takes it, as in tsc: it holds no value unless an alias
    /// filled a `never[]`, and then the result is the number it would be.
    fn postfix_write_fits(&self, result: &Type, target: &Type) -> bool {
        matches!(target.peel(), Type::Never) || assignable(result, target, self.resolver())
    }

    fn infer_postfix_ident(
        &mut self,
        op: crate::PostfixOp,
        op_symbol: &'static str,
        target: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), crate::compiler_error::CompilerFailure> {
        // Function-local first, then top-level (mirrors `infer_assign`).
        if let Some(entry) = self.visible_local(&target.name).cloned() {
            self.report_unassigned_local_read(&target, target.span);
            if entry.is_const {
                self.report_const_local_write(&target, &entry);
            }
            let path = narrowing::ReferencePath::root(narrowing::BindingId::Local {
                name: target.name.clone(),
                decl_scope: entry.decl_scope,
            });
            let operand_ty = self.lookup_narrowed_view(&path).map_or_else(
                || entry.read_type().clone(),
                |view| view.narrowed_ty.clone(),
            );
            self.record_postfix_operand(&target, &operand_ty);
            if !takes_postfix(&operand_ty) {
                self.report_invalid_update(target.span, target.span, op_symbol, &operand_ty);
            }
            // the increment writes back a value of the same
            // numeric kind as the operand — `BigInt` for bigint
            // operands (so `1n + 1n: bigint` round-trips), otherwise
            // widened `Number` (so a `NumberLiteral`/literal-union
            // slot like `1 | 2 | 3` doesn't restrict the result).
            let result_ty = postfix_result_ty(&operand_ty);
            // For non-error declared types that aren't assignable from
            // the result, mirror `infer_assign`'s rejection.
            let fits = self.postfix_write_fits(&result_ty, &entry.ty);
            if !matches!(entry.ty, Type::Error) && !fits {
                self.error_type_mismatch(span, &entry.ty, &result_ty, vec![]);
            }
            // A rejected write leaves the declared type, as in TypeScript, and
            // so does a write to a `never` binding, which tsc keeps `never`.
            if !fits {
                self.invalidate_for_reassignment(path, target.span);
            } else if !matches!(entry.ty, Type::Error | Type::Never) {
                // Re-install assignment narrowing: result reads see the
                // post-increment type.
                self.install_assignment_narrowing(
                    path,
                    target.clone(),
                    result_ty.clone(),
                    target.span,
                )?;
            }
            return Ok((
                TypedExprKind::PostfixUnary {
                    op,
                    target: crate::PostfixTarget::Local {
                        // A local holding a maybe-missing read is stored as
                        // `T | undefined`.
                        // The binding's own type otherwise: a defaulted
                        // parameter's storage still admits the omission.
                        target_ty: entry.maybe_missing_storage().unwrap_or(entry.ty),
                        ident: target,
                        boxed: false,
                    },
                },
                result_ty,
            ));
        }
        let visible = self.top_symbol_visible(&target.name, target.span)?;
        let global = self.top_symbols.get(&target.name).filter(|_| visible);
        Ok(if let Some(entry) = global {
            let kind_clone = entry.kind.clone();
            let prev_span = entry.declaration_span;
            let mangled = entry.mangled_name.clone();
            if self.imported_values.contains(&target.name) {
                self.report_import_write(&target, prev_span);
                let target = crate::PostfixTarget::Global {
                    name: target,
                    mangled,
                    target_ty: Type::Error,
                };
                return Ok((TypedExprKind::PostfixUnary { op, target }, Type::Error));
            }
            match kind_clone {
                ValueKind::Let { ty, .. } => {
                    self.postfix_on_global(op, op_symbol, target, mangled, ty, span)?
                }
                ValueKind::Const { ty, .. } => {
                    self.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        span: target.span,
                        message: ts::cannot_assign_to_constant(&target.name),
                        help: vec![format!(
                            "declare with `let` if reassignment is required: `let {} = …;`",
                            target.name
                        )],
                        notes: vec![(prev_span, "declared as `const` here".to_string())],
                    });
                    (
                        TypedExprKind::PostfixUnary {
                            op,
                            target: crate::PostfixTarget::Global {
                                name: target,
                                mangled,
                                target_ty: ty,
                            },
                        },
                        Type::Number,
                    )
                }
                ValueKind::Function { .. } => {
                    self.error_with_help(
                        target.span,
                        ts::cannot_assign_to_function(&target.name),
                        vec![
                            "top-level functions are immutable; declare a `let f = …` binding \
                             to reassign"
                                .to_string(),
                        ],
                    );
                    (
                        TypedExprKind::PostfixUnary {
                            op,
                            target: crate::PostfixTarget::Global {
                                name: target,
                                mangled,
                                target_ty: Type::Error,
                            },
                        },
                        Type::Error,
                    )
                }
            }
        } else {
            self.report_unresolved_target(&target.name, target.span);
            (
                TypedExprKind::PostfixUnary {
                    op,
                    target: crate::PostfixTarget::Local {
                        ident: target,
                        boxed: false,
                        target_ty: Type::Error,
                    },
                },
                Type::Error,
            )
        })
    }

    fn infer_postfix_field(
        &mut self,
        op: crate::PostfixOp,
        op_symbol: &'static str,
        receiver: ExprId,
        name: Ident,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // A bare class name is not a value, so `ClassName.field++` must resolve
        // before the receiver is typed — same intercept the assignment forms use,
        // so all three write forms share one set of diagnostics.
        match self.resolve_static_field_write(receiver, &name)? {
            StaticWrite::NotClassName => {}
            StaticWrite::Rejected { .. } => return Ok((TypedExprKind::Null, Type::Error)),
            StaticWrite::Resolved {
                class_mangled,
                mangled,
                ty,
            } => {
                let result =
                    self.postfix_on_global(op, op_symbol, name.clone(), mangled, ty, span)?;
                self.invalidate_descendant_static_narrowings(&class_mangled, &name.name, name.span);
                return Ok(result);
            }
        }
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let rw_op = super::diagnostics::RwOp::Postfix(op);
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        let target_ty: Type = if let Type::ClassRef { mangled, args, .. } = receiver_ty.peel() {
            let mangled = mangled.clone();
            let class_args = args.clone();
            self.class_postfix_target(&mangled, &class_args, receiver, &receiver_ty, &name, rw_op)?
        } else if crate::typechecker::rules::array_writes::rejects_named_write(
            &receiver_ty,
            &name.name,
        ) {
            // The shared typed-tree rule reports the restriction for both front ends.
            Type::Error
        } else if self.try_report_method_assignment(name.span, &receiver_ty, &name.name) {
            Type::Error
        } else if let Some((prop_sig, _, _, _)) = self.find_property(&receiver_ty, &name.name) {
            if prop_sig.readonly {
                self.error_with_help(
                    name.span,
                    ts::read_only_property(&name.name),
                    vec![format!(
                        "cannot assign to readonly property `{}` on `{}`",
                        name.name, receiver_ty,
                    )],
                );
            }
            if self.try_report_nullable_rw_target(
                recv_span,
                &receiver_ty,
                &name,
                &prop_sig.ty,
                prop_sig.optional,
                rw_op,
            ) {
                Type::Error
            } else {
                prop_sig.ty
            }
        } else if matches!(receiver_ty, Type::Error) {
            Type::Error
        } else if let Some(fields) = self.assignment_target_fields(&receiver_ty) {
            if let Some(field) = fields.get(&name.name).cloned().or_else(|| {
                self.resolver()
                    .index_for_name(&receiver_ty, &name.name)
                    .map(|index| crate::ObjectField {
                        ty: *index.value,
                        optional: false,
                        readonly: index.readonly,
                        method: false,
                    })
            }) {
                if field.readonly {
                    self.error_with_help(
                        name.span,
                        ts::read_only_property(&name.name),
                        vec![format!(
                            "cannot assign to readonly property `{}` on `{}`",
                            name.name, receiver_ty,
                        )],
                    );
                }
                if self.try_report_nullable_rw_target(
                    recv_span,
                    &receiver_ty,
                    &name,
                    &field.ty,
                    field.optional,
                    rw_op,
                ) {
                    Type::Error
                } else {
                    field.ty.clone()
                }
            } else {
                let help = self.definition_help(&receiver_ty);
                self.error_with_help(
                    name.span,
                    self.property_does_not_exist(&receiver_ty, &name.name),
                    help,
                );
                Type::Error
            }
        } else {
            let recv_path = self.expr_to_reference_path(
                self.typed_ast
                    .try_expr(typed_receiver)
                    .map_err(crate::typechecker::arena_failure)?,
            )?;
            self.report_unassignable_field_target(
                recv_span,
                &name,
                &receiver_ty,
                recv_path.as_ref(),
                Some(rw_op),
            );
            Type::Error
        };
        if !takes_postfix(&target_ty) {
            self.report_invalid_update(
                name.span,
                self.member_span(receiver, name.span)?,
                op_symbol,
                &target_ty,
            );
        }
        let result_ty = postfix_result_ty(&target_ty);
        if !matches!(target_ty, Type::Error) && !self.postfix_write_fits(&result_ty, &target_ty) {
            self.error_type_mismatch(name.span, &target_ty, &result_ty, vec![]);
        }
        if let Some(mut path) = self.expr_to_reference_path(
            self.typed_ast
                .try_expr(typed_receiver)
                .map_err(crate::typechecker::arena_failure)?,
        )? {
            path.chain
                .push(narrowing::PathElem::Field(name.name.clone()));
            self.invalidate_for_write(path, name.span);
        }
        if self.property_access_may_run_code(&receiver_ty, &name.name) {
            self.invalidate_globals_after_call(span);
        }
        Ok((
            TypedExprKind::PostfixUnary {
                op,
                target: crate::PostfixTarget::Field {
                    receiver: typed_receiver,
                    name,
                    target_ty: target_ty.clone(),
                    private_name: None,
                },
            },
            if matches!(target_ty, Type::Error) {
                Type::Error
            } else {
                result_ty
            },
        ))
    }

    /// Record the narrowed type `++`/`--` reads binding `name` at, keyed by the
    /// name's span (see `TypedAst::postfix_operand_types`).
    fn record_postfix_operand(&mut self, name: &Ident, operand_ty: &Type) {
        self.typed_ast.postfix_operand_types.insert(
            (name.span.file.0, name.span.start, name.span.end),
            operand_ty.clone(),
        );
    }

    /// `g++` on a module global — shared by a module `let` and by a writable
    /// static field, which is the same global under a mangled key.
    fn postfix_on_global(
        &mut self,
        op: crate::PostfixOp,
        op_symbol: &'static str,
        name: Ident,
        mangled: crate::MangledName,
        ty: Type,
        span: Span,
    ) -> Result<(TypedExprKind, Type), crate::compiler_error::CompilerFailure> {
        let path = narrowing::ReferencePath::root(narrowing::BindingId::Global(mangled.clone()));
        let operand_ty = self
            .lookup_narrowed_view(&path)
            .map_or_else(|| ty.clone(), |view| view.narrowed_ty.clone());
        self.record_postfix_operand(&name, &operand_ty);
        if !takes_postfix(&operand_ty) {
            self.report_invalid_update(name.span, name.span, op_symbol, &operand_ty);
        }
        let result_ty = postfix_result_ty(&operand_ty);
        if !matches!(ty, Type::Error) && !self.postfix_write_fits(&result_ty, &ty) {
            self.error_type_mismatch(span, &ty, &result_ty, vec![]);
        }
        self.renarrow_global_after_write(&name, &mangled, &ty, result_ty.clone(), None)?;
        Ok((
            TypedExprKind::PostfixUnary {
                op,
                target: crate::PostfixTarget::Global {
                    name,
                    mangled,
                    target_ty: ty,
                },
            },
            result_ty,
        ))
    }

    /// The slot type `x.f++` reads and writes back on a class receiver.
    /// `Type::Error` (after reporting) when the target can't take a postfix.
    fn class_postfix_target(
        &mut self,
        mangled: &crate::MangledName,
        class_args: &[Type],
        receiver: ExprId,
        receiver_ty: &Type,
        name: &Ident,
        rw_op: super::diagnostics::RwOp,
    ) -> Result<Type, CompilerFailure> {
        // An accessor property has no data slot. Expression-position postfix
        // reads and writes that slot directly, with nowhere to hand its computed
        // value to a setter call; statement-position postfix desugars to an
        // assignment and could dispatch the setter, but the position isn't
        // visible here, so both are rejected together. A built-in class's
        // accessor pair (`RegExp#lastIndex`) is the exception: codegen reaches
        // it by name, through the getter and setter closures.
        let getter = self.class_getter(mangled, class_args, &name.name);
        let setter = self.class_setter(mangled, class_args, &name.name);
        let builtin_pair = getter.is_some()
            && setter.is_some()
            && self
                .property_owner(mangled, class_args, &name.name)
                .is_some_and(|owner| crate::mangle::is_builtin(&owner));
        if (getter.is_some() || setter.is_some()) && !builtin_pair {
            let delta = format!("{} 1", rw_op.sign());
            let op_symbol = rw_op.text();
            self.error_with_help(
                name.span,
                format!(
                    "postfix `{op_symbol}` is not supported on accessor property `{}`",
                    name.name,
                ),
                vec![format!(
                    "write `x.{n} = x.{n} {delta};` instead",
                    n = name.name
                )],
            );
            return Ok(Type::Error);
        }
        Ok(self
            .class_read_write_target(mangled, class_args, receiver, receiver_ty, name, rw_op)?
            .map_or(Type::Error, |rw| rw.read))
    }

    fn infer_postfix_index(
        &mut self,
        op: crate::PostfixOp,
        op_symbol: &'static str,
        receiver: ExprId,
        index: ExprId,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let recv_span = self
            .ast
            .try_expr(receiver)
            .map_err(super::arena_failure)?
            .span;
        let (typed_receiver, receiver_ty) = self.infer_expr(receiver, None)?;
        let (typed_receiver, receiver_ty) =
            self.constraint_receiver(typed_receiver, receiver_ty, recv_span)?;
        let object = receiver_ty.is_structural_object();
        let (typed_index, key_ty) = if object {
            self.infer_object_key(index)?
        } else {
            self.infer_numeric_index(index)?
        };
        let elem_ty = if object {
            self.object_index_write_type(
                &receiver_ty,
                &key_ty,
                self.ast.try_expr(index).map_err(super::arena_failure)?.span,
            )
        } else {
            self.indexed_write_elem_ty(&receiver_ty, recv_span, span)
        };
        let declared_read = if object {
            self.object_index_read_type(
                &receiver_ty,
                &key_ty,
                self.ast.try_expr(index).map_err(super::arena_failure)?.span,
            )
        } else {
            elem_ty.clone()
        };
        let read_ty = self.index_read_ty(typed_receiver, typed_index, &declared_read)?;
        if !takes_postfix(&read_ty) {
            self.report_invalid_update(span, span, op_symbol, &read_ty);
        }
        let result_ty = postfix_result_ty(&read_ty);
        if !matches!(elem_ty, Type::Error) && !self.postfix_write_fits(&result_ty, &elem_ty) {
            self.error_type_mismatch(span, &elem_ty, &result_ty, vec![]);
        }
        if object {
            self.invalidate_globals_after_call(span);
        }
        self.invalidate_index_write(typed_receiver, typed_index, span)?;
        Ok((
            TypedExprKind::PostfixUnary {
                op,
                target: crate::PostfixTarget::Index {
                    receiver: typed_receiver,
                    index: typed_index,
                    elem_ty: read_ty,
                },
            },
            if matches!(elem_ty, Type::Error) {
                Type::Error
            } else {
                result_ty
            },
        ))
    }

    /// `cond ? then_: else_`. `cond` is type-checked against
    /// `Boolean`; predicate narrowings flow into the two branches the
    /// same way `if`/`&&`/`||` already do.
    fn infer_ternary(
        &mut self,
        cond: ExprId,
        then_: ExprId,
        else_: ExprId,
        expected: Option<&Type>,
        _span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let (typed_cond, cond_ty) = self.infer_expr(cond, None)?;
        self.absorb_missing_in_test(typed_cond)?;
        let cond_span = self.ast.try_expr(cond).map_err(super::arena_failure)?.span;
        self.check_condition_ty(&cond_ty, cond_span);
        self.check_constant_truthiness(cond)?;
        let then_span = self.ast.try_expr(then_).map_err(super::arena_failure)?.span;
        self.check_condition_operands(cond, then_span)?;

        let (true_env, false_env) = self.predicate_envs(typed_cond)?;

        let (typed_then, then_ty, then_assigned) =
            self.infer_conditional_operand(then_, &true_env, expected)?;
        let wrapped_then = self.wrap_narrow_exprs(typed_then, &true_env, then_span)?;

        let (typed_else, else_ty, else_assigned) =
            self.infer_conditional_operand(else_, &false_env, expected)?;
        let else_span = self.ast.try_expr(else_).map_err(super::arena_failure)?.span;
        let wrapped_else = self.wrap_narrow_exprs(typed_else, &false_env, else_span)?;

        let assigned = if matches!(else_ty, Type::Never) || narrowing::is_never_falsy(&cond_ty) {
            then_assigned
        } else if matches!(then_ty, Type::Never)
            || matches!(narrowing::truthy_part(&cond_ty), Type::Never)
        {
            else_assigned
        } else {
            then_assigned
                .intersection(&else_assigned)
                .cloned()
                .collect()
        };
        if let Some(env) = self.narrow_scopes.last_mut() {
            env.definitely_assigned.extend(assigned);
        }
        let result_ty = self.ternary_result_type((then_, then_ty), (else_, else_ty), expected)?;
        Ok((
            TypedExprKind::Ternary {
                cond: typed_cond,
                then_: wrapped_then,
                else_: wrapped_else,
            },
            result_ty,
        ))
    }

    /// The type of a conditional whose branches have the given types.
    fn ternary_result_type(
        &self,
        (then_, then_ty): (ExprId, Type),
        (else_, else_ty): (ExprId, Type),
        expected: Option<&Type>,
    ) -> Result<Type, CompilerFailure> {
        // Fresh object literals join as an array literal's elements do:
        // `c ? { k: 1 } : { k: 2, m: 3 }` reads `m` from either.
        if expected.is_none()
            && let Some(normalizing) =
                object_normalization::conditional_normalization(self.ast, then_, else_)?
        {
            let reduced = self.without_fresh_subtypes(vec![then_ty, else_ty]);
            return Ok(object_normalization::normalized(&reduced, &normalizing));
        }
        if let Some(joined) = empty_literal_join(self.ast, (then_, &then_ty), (else_, &else_ty))? {
            return Ok(joined);
        }
        Ok(conditional_result_type(
            then_ty,
            else_ty,
            has_object_literal(self.ast, [then_, else_])?,
            self.resolver(),
        ))
    }

    /// The type of `a || b` or `a ?? b` when `a` decides the result: `a`'s own,
    /// as in TypeScript, if `b` fits `a`'s base type. `b` is compiled though it
    /// never runs, so it must fit `a`'s representation.
    fn deciding_left_type(&self, lhs_ty: &Type, rhs_ty: &Type) -> Option<Type> {
        assignable(rhs_ty, &lhs_ty.widen_literal(), self.resolver()).then(|| lhs_ty.clone())
    }

    /// The context `a || b` or `a ?? b` gives `a`, as TypeScript has it: the
    /// expression's own, joined with the values that fall through to `b`, so a
    /// branch that yields one (`(c ? [n, 1] : undefined) ?? [n, 2]`) still fits.
    fn left_operand_context(
        &self,
        lhs: ExprId,
        expected: Option<&Type>,
        falls_through: &[Type],
    ) -> Result<Option<Type>, CompilerFailure> {
        let Some(want) = expected else {
            return Ok(None);
        };
        if !self.shaped_by_context(lhs)? {
            return Ok(None);
        }
        let mut members = vec![want.clone()];
        members.extend_from_slice(falls_through);
        Ok(Some(Type::union(members)))
    }

    /// Whether a context TypeScript gives `expr` without requiring it (the left
    /// side of `||`, a spread's source) shapes its type here: a literal, or a
    /// conditional choosing between values. Any other expression types alone,
    /// since the context is no requirement on it: `maybe || "d"` with `maybe:
    /// number | null` is wrong as a whole, not in `maybe`.
    fn shaped_by_context(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        let id = peel_parens(self.ast, expr)?;
        Ok(is_context_typed_literal(self.ast, id)?
            || matches!(self.peeled_kind(id)?, ExprKind::Ternary { .. }))
    }

    /// The kind of `expr` inside any parentheses.
    fn peeled_kind(&self, expr: ExprId) -> Result<&ExprKind, CompilerFailure> {
        let id = peel_parens(self.ast, expr)?;
        Ok(&self.ast.try_expr(id).map_err(super::arena_failure)?.kind)
    }

    /// Infers `expr`, keeping its literal types, under a `context` that guides
    /// it without being a requirement: an expression that doesn't fit it is
    /// inferred again alone, so a mismatch is reported once, where the value
    /// is used. The context stays, errors and all, when every error is inside
    /// a function literal, whose body tsc checks under the context too (and
    /// re-inferring nested bodies would cost twice per level), or when `expr`
    /// writes: the writes have already narrowed what a second pass would read.
    fn infer_with_soft_context(
        &mut self,
        expr: ExprId,
        context: Option<Type>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let Some(context) = context else {
            return self.infer_expr_keeping_literals(expr, None, true);
        };
        let diagnostics_before = self.diagnostics.len();
        let errors_before = self.error_count();
        let rest_packed_before = self.typed_ast.rest_packed_calls.clone();
        let outermost = self.soft_context_function_spans.is_none();
        let spans_before = self
            .soft_context_function_spans
            .get_or_insert_with(Vec::new)
            .len();
        let hinted = self.infer_expr_keeping_literals(expr, Some(&context), true);
        let function_spans = if outermost {
            self.soft_context_function_spans.take().unwrap_or_default()
        } else {
            self.soft_context_function_spans
                .as_ref()
                .map(|spans| spans[spans_before..].to_vec())
                .unwrap_or_default()
        };
        let hinted = hinted?;
        if self.error_count() == errors_before {
            return Ok(hinted);
        }
        let only_inside_functions = self.diagnostics[diagnostics_before..]
            .iter()
            .filter(|diagnostic| diagnostic.severity == crate::Severity::Error)
            .all(|error| function_spans.iter().any(|span| span.encloses(error.span)));
        if only_inside_functions || !self.writes_nothing(expr)? {
            return Ok(hinted);
        }
        self.diagnostics.truncate(diagnostics_before);
        self.typed_ast.rest_packed_calls = rest_packed_before;
        self.infer_expr_keeping_literals(expr, None, true)
    }

    /// A spread's source in an object literal checked against `expected`. A
    /// literal or conditional there takes the literal's context, as in tsc, so
    /// `{ ...(c ? { kind: "circle" } : { kind: "square" }) }` keeps its kinds.
    /// A context still holding a type parameter is left to the call inferring
    /// it: a literal against one takes that context as its own type.
    fn infer_spread_source(
        &mut self,
        value: ExprId,
        expected: Option<&Type>,
        overwritten: &std::collections::BTreeSet<String>,
    ) -> Result<(ExprId, Type), CompilerFailure> {
        let Some(want) = expected.filter(|want| !type_contains_type_var(want)) else {
            return self.infer_expr(value, None);
        };
        if !self.shaped_by_context(value)? {
            return self.infer_expr(value, None);
        }
        if !self.holds_spread(value)? {
            let context = spread_source_context(want, overwritten);
            return self.infer_with_soft_context(value, Some(context));
        }
        // A literal with spreads of its own would take the context as its own
        // type, so only those spreads take it.
        if !matches!(self.peeled_kind(value)?, ExprKind::ObjectLiteral { .. }) {
            return self.infer_expr(value, None);
        }
        self.spread_context_for_next_literal = Some(spread_source_context(want, overwritten));
        let inferred = self.infer_expr(value, None);
        self.spread_context_for_next_literal = None;
        inferred
    }

    /// Whether `expr` is an object literal with a spread of its own, or a
    /// conditional with one as a branch. Such a literal takes its expected type
    /// as its own (see `own_object_literal_type`), so under a spread's
    /// all-optional context it would claim every field may be absent.
    fn holds_spread(&self, expr: ExprId) -> Result<bool, CompilerFailure> {
        Ok(match self.peeled_kind(expr)? {
            ExprKind::ObjectLiteral { members } => members
                .iter()
                .any(|member| matches!(member, crate::ObjectLiteralMember::Spread { .. })),
            ExprKind::Ternary { then_, else_, .. } => {
                self.holds_spread(*then_)? || self.holds_spread(*else_)?
            }
            _ => false,
        })
    }

    /// `a ?? b`. Result type is `union(strip_nullish(lhs), rhs)`.
    /// Emits a `Severity::Warning` when `lhs` is statically
    /// non-nullable (the `??` clause is unreachable). The right side takes
    /// the context, as a ternary's branches do.
    fn infer_nullish_coalesce(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let lhs_context =
            self.left_operand_context(lhs, expected, &[Type::Null, Type::Undefined])?;
        let (typed_lhs, lhs_ty) = self.infer_with_soft_context(lhs, lhs_context)?;
        // A left side that may be missing is `undefined` here when it is.
        let lhs_ty = if self.absorb_missing(typed_lhs)? {
            Type::union(vec![lhs_ty, Type::Undefined])
        } else {
            lhs_ty
        };
        // The right side runs only where the left is `null` or `undefined`.
        let rhs_env = self.nullish_operand_env(typed_lhs)?;
        // An unreachable right side is never the result, so it is not held
        // to the context. Without one, `tags ?? []` and `onDone ?? (() => {})`
        // take their type from the left operand, as in TypeScript; other
        // operands keep their own.
        let lhs_may_be_nullish = may_be_nullish(&lhs_ty, self.resolver());
        let rhs_expected = expected.filter(|_| lhs_may_be_nullish).cloned();
        let fallback_hint = (cannot_be_typed_alone(self.ast, rhs)?
            && !self
                .ast
                .tuple_pattern_sources
                .contains(&peel_parens(self.ast, rhs)?)
            && !matches!(
                lhs_ty.peel(),
                Type::Error | Type::Null | Type::Undefined | Type::Void
            ))
        .then(|| super::narrowing::strip_nullish(&lhs_ty));
        let (typed_rhs, rhs_ty, assigned) = self.infer_conditional_operand(
            rhs,
            &rhs_env,
            rhs_expected.as_ref().or(fallback_hint.as_ref()),
        )?;
        let rhs_span = self.ast.try_expr(rhs).map_err(super::arena_failure)?.span;
        let typed_rhs = self.wrap_narrow_exprs(typed_rhs, &rhs_env, rhs_span)?;
        if matches!(lhs_ty.peel(), Type::Null | Type::Undefined)
            && let Some(env) = self.narrow_scopes.last_mut()
        {
            env.definitely_assigned.extend(assigned);
        }

        // A poisoned operand has no knowable nullability, and naming it in the
        // message would print `<error>` at the user.
        let lhs_decides = !lhs_may_be_nullish && !matches!(lhs_ty.peel(), Type::Error);
        // The error for a left side whose syntax is never nullish says the same.
        let reported_constant = self.check_constant_nullishness(lhs)?;
        if lhs_decides && !reported_constant {
            self.diagnostics.push(crate::Diagnostic {
                severity: Severity::Warning,
                span,
                message: format!(
                    "`??` on non-nullable type `{lhs_ty}` — right side is unreachable",
                ),
                help: vec![],
                notes: vec![],
            });
        }

        // A left side that is *only* `null` or `undefined` always takes the
        // right, so the result is the right's type. Running it through
        // `strip_nullish` instead would yield `Error` — a poison type with no
        // diagnostic behind it, which reaches codegen and panics in
        // `value_type`.
        let result_ty = if matches!(lhs_ty.peel(), Type::Null | Type::Undefined) {
            rhs_ty
        } else if let Some(decided) = lhs_decides
            .then(|| self.deciding_left_type(&lhs_ty, &rhs_ty))
            .flatten()
        {
            decided
        } else {
            let present = super::narrowing::strip_nullish(&lhs_ty);
            match empty_literal_join(self.ast, (lhs, &present), (rhs, &rhs_ty))? {
                Some(joined) => joined,
                // TypeScript reduces `a ?? b` by subtype, so `{} | "d"` is `{}`.
                // A fresh `{}` literal is no supertype there: `o ?? {}` keeps `o`.
                None => match conditional_result_type(
                    present,
                    rhs_ty,
                    has_object_literal(self.ast, [lhs, rhs])?,
                    self.resolver(),
                ) {
                    Type::Union(members) if !is_empty_object_literal(self.ast, rhs)? => {
                        Type::union(crate::types::without_members_of_empty_object(members))
                    }
                    joined => joined,
                },
            }
        };
        Ok((
            TypedExprKind::NullishCoalesce {
                lhs: typed_lhs,
                rhs: typed_rhs,
            },
            result_ty,
        ))
    }

    /// Infers the chain, then lifts a trailing `!` off it.
    ///
    /// A `!` in the middle of a chain asserts the step before it, and the chain
    /// re-adds its own `| null` afterwards. At the tail there is no later step
    /// to feed, and the only null left to remove is the one the short-circuit
    /// adds — which no step-level assertion can reach. So a trailing `!` becomes
    /// an assertion over the whole chain, which is also how TypeScript parses
    /// `a?.b!`.
    fn infer_optional_chain(
        &mut self,
        mut base: ExprId,
        mut parts: Vec<ChainPart>,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        // Keep a method's receiver attached when `?.()` starts after its name.
        // Method values cannot be extracted, but the field/call pair can use
        // ordinary method dispatch and preserve its receiver.
        if matches!(parts.first(), Some(ChainPart::Call { optional: true, .. })) {
            let base_span = self.ast.try_expr(base).map_err(super::arena_failure)?.span;
            if let ExprKind::FieldAccess { receiver, name } =
                string_key_callee_as_field(self.ast, base)?
            {
                parts.insert(
                    0,
                    ChainPart::Field {
                        name,
                        optional: false,
                        span: base_span,
                    },
                );
                base = receiver;
            }
        }
        // `parts[0]` is the `?.` that opened the chain, so it is never a
        // `NonNull`; the bound only keeps the remaining walk non-empty.
        let mut asserts_chain = false;
        while parts.len() > 1 && matches!(parts.last(), Some(ChainPart::NonNull { .. })) {
            parts.pop();
            asserts_chain = true;
        }
        let (kind, ty) = self.infer_chain_steps(base, parts, asserts_chain, expected)?;
        if !asserts_chain {
            return Ok((kind, ty));
        }
        let value = self
            .typed_ast
            .try_push_expr(TypedExpr {
                kind,
                span,
                ty: ty.clone(),
            })
            .map_err(crate::typechecker::arena_failure)?;
        let result_ty = non_null_assert_type(&ty);
        Ok((TypedExprKind::NonNullAssert { value }, result_ty))
    }

    /// Walk the chain left-to-right: each step's receiver is the previous step's
    /// result, and only a `?.` step sees that receiver with `null` and
    /// `undefined` stripped — a plain step on a nullish receiver is rejected, as
    /// it would be outside a chain. Produces `tail_ty | undefined` overall when
    /// a step can short-circuit.
    ///
    /// For v1, supported part shapes: `Field` on `Type::Object` /
    /// `Type::InterfaceRef`; `Index` on `Type::Array`; `Call` on a
    /// closure-typed receiver; `Call` directly after a `Field` resolving to an
    /// interface method (lowered to `MethodCall`); `NonNull` anywhere.
    /// `asserts_tail`: a `!` follows the chain's last step.
    pub(super) fn infer_chain_steps(
        &mut self,
        base: ExprId,
        parts: Vec<ChainPart>,
        asserts_tail: bool,
        expected: Option<&Type>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        if let Some(inferred) = self.infer_evolving_chain(base, &parts, asserts_tail)? {
            return Ok(inferred);
        }
        let (typed_base, base_ty) = if matches!(parts.first(), Some(ChainPart::Field { name, .. }) if name.name == "length")
        {
            self.infer_array_operation_receiver(base)?
        } else {
            self.infer_expr(base, None)?
        };
        // A base that may be missing is checked by the `?.` after it. The
        // chain keeps the type tsc gives it, so the missing value is decided
        // where the chain goes, as for the base itself; see `missing_reads`.
        let base_may_miss =
            parts.first().is_some_and(ChainPart::is_optional) && self.may_be_missing(typed_base);
        // The namespace rejection subsumes the redundancy warning — a namespace
        // receiver is non-nullable too, and two diagnostics for one `?` is noise.
        if !self.reported_namespace_chain_base(base, &base_ty, &parts)? && !base_may_miss {
            self.warn_redundant_leading_optional(
                &base_ty,
                self.ast.try_expr(base).map_err(super::arena_failure)?.span,
                &parts,
            );
        }

        let mut receiver_ty = base_ty.clone();
        // The path the steps have walked so far, rooted at the base. Field-path
        // narrowings are keyed on it, so a step whose path a guard has already
        // proven reads at the narrowed type, the way the same `o.b.y` does
        // outside a chain. `None` once a step has no path form.
        let mut step_path = self.expr_to_reference_path(
            self.typed_ast
                .try_expr(typed_base)
                .map_err(crate::typechecker::arena_failure)?,
        )?;
        let mut typed_parts: Vec<TypedChainPart> = Vec::with_capacity(parts.len());
        // Set by a `Field` step that resolved to a method, consumed by the
        // `Call` step that lifts the pair into a `MethodCall`.
        let mut pending_method: Option<ChainMethod> = None;
        // Every step from the first `?.` on may be skipped, so a write in one
        // (`c?.m(x = 5)`) must not narrow what follows the chain; see
        // `infer_conditional_operand`.
        let mut short_circuit_span: Option<Span> = None;

        // A step right under a `!` reads at its declared type, as a reference
        // under a `!` outside a chain does.
        let asserted: Vec<bool> = (0..parts.len())
            .map(|index| match parts.get(index + 1) {
                Some(next) => matches!(next, ChainPart::NonNull { .. }),
                None => asserts_tail,
            })
            .collect();
        // A step whose element or key may be missing gives `undefined` where
        // the chain's result already has room for it: at the last step, or
        // before a `?.` that short-circuits on it.
        let ends_or_short_circuits: Vec<bool> = (0..parts.len())
            .map(|index| parts.get(index + 1).is_none_or(ChainPart::is_optional))
            .collect();
        // Whether the current step's receiver may be a missing value: the
        // base, or a step before it. A `?.` on it checks it, but adds no
        // `undefined` to the chain's type, which stays tsc's.
        let mut receiver_may_miss = base_may_miss;
        // The steps whose result may be missing and reaches a check: the
        // `?.` after it, or one around the whole chain for the last step.
        // Each reads as `T | undefined` once a check takes the chain.
        let mut missing_steps: Vec<usize> = Vec::new();
        // Whether a `?.` can short-circuit on a `null` or `undefined` its
        // receiver's type allows, which adds `undefined` to the chain's type.
        let mut adds_undefined = false;
        let part_count = parts.len();
        let call_expected = expected.map(super::param_defaults::without_undefined);
        for (index, ((part, asserted), ends_or_short_circuits)) in parts
            .into_iter()
            .zip(asserted)
            .zip(ends_or_short_circuits)
            .enumerate()
        {
            let authored_optional = part.is_optional();
            let checks_missing_receiver = part.is_optional() && receiver_may_miss;
            let apparent = self.constraint_receiver_type(&receiver_ty, part.span())?;
            self.report_unreadable_form(&receiver_ty, &apparent, part.span());
            if apparent != receiver_ty {
                // A receiver this step's `?.` checks may be missing: the view
                // keeps room for `undefined`, which the `?.` then skips.
                // `receiver_ty` stays the bound, so the chain's type stays
                // tsc's.
                let result_ty = if checks_missing_receiver {
                    Type::union(vec![apparent.clone(), Type::Undefined])
                } else {
                    apparent.clone()
                };
                typed_parts.push(TypedChainPart::Constraint {
                    result_ty,
                    span: part.span(),
                });
                receiver_ty = apparent;
            }
            // A `?.` whose receiver can't be `null` or `undefined` never
            // short-circuits, so it is the plain step and adds no
            // `| undefined`, as in tsc. A method's `?.()` can short-circuit
            // although its function type isn't nullish: the method may be
            // optional, or an interface alias may clear it.
            let may_skip_method_call = matches!(part, ChainPart::Call { .. })
                && pending_method.as_ref().is_some_and(|method| {
                    method.sig.optional
                        || self.class_method_has_mutable_payload(&method.receiver_ty, &method.name)
                });
            let part = if part.is_optional()
                && !may_skip_method_call
                && !checks_missing_receiver
                && !type_admits_nullish(&receiver_ty, self.resolver())
            {
                part.as_plain_step()
            } else {
                part
            };
            // A receiver whose type also allows `null` or `undefined` can
            // short-circuit on those too.
            adds_undefined |= part.is_optional()
                && (!checks_missing_receiver || type_admits_nullish(&receiver_ty, self.resolver()));
            if part.is_optional() && short_circuit_span.is_none() {
                short_circuit_span = Some(part.span());
                self.push_narrow_frame(super::narrowing::NarrowEnv::new());
            }
            // A method step is only legal as the callee of the `Call` that
            // follows it; anything else means the user wrote a bare method
            // reference, which is not a value here. Poisoning the receiver stops
            // *this* step from also reporting a missing member on the method's
            // function type.
            if !matches!(part, ChainPart::Call { .. })
                && let Some(dangling) = pending_method.take()
            {
                receiver_ty = self.reject_chain_method_reference(&dangling);
            }
            // Must run before the receiver guards below: `!` reads no member,
            // so it accepts the `null` and `unknown` receivers they reject —
            // exactly as the non-chain postfix `!` does.
            if let ChainPart::NonNull { span } = part {
                let result_ty = non_null_assert_type(&receiver_ty);
                receiver_ty = result_ty.clone();
                typed_parts.push(TypedChainPart::NonNull { result_ty, span });
                continue;
            }
            // `null`, `undefined` and `unknown` carry no member to dispatch on
            // and no Wasm lowering: `strip_nullish` of a nullish type yields
            // `Error`, and every member of `unknown` resolves to `unknown`.
            // Reject here, while the member name is still in hand.
            if matches!(
                receiver_ty.peel(),
                Type::Null | Type::Undefined | Type::Unknown
            ) {
                self.reject_undispatchable_chain_receiver(&receiver_ty, &part)?;
                break;
            }
            // Only `?.` short-circuits, so only `?.` may see the receiver with
            // `null` and `undefined` removed.
            if !part.is_optional() && type_admits_nullish(&receiver_ty, self.resolver()) {
                self.reject_nullable_chain_step(&receiver_ty, step_path.as_ref(), &part)?;
                break;
            }
            let effective_recv = if part.is_optional() {
                super::narrowing::strip_nullish(&receiver_ty)
            } else {
                receiver_ty.clone()
            };
            // `infer_chain_part` may rewrite the previous part
            // (InterfaceProperty + Call → MethodCall), so it gets
            // `&mut typed_parts` rather than a borrow of the last
            // element. It returns the new part to push and the
            // resulting type.
            self.pending_read = None;
            let part_span = part.span();
            let invokes = matches!(part, ChainPart::Call { .. });
            let (mut typed_part, mut next_ty) = self.infer_chain_part(
                &effective_recv,
                step_path.as_ref(),
                part,
                &mut typed_parts,
                &mut pending_method,
                if index + 1 == part_count {
                    call_expected.as_ref()
                } else {
                    None
                },
            )?;
            if invokes {
                self.invalidate_globals_after_call(part_span);
            }
            // Static nullability controls inference, but a live property can
            // later be missing. Preserve authored member short-circuiting for
            // emission when runtime value tracking widens its receiver.
            if authored_optional {
                match &mut typed_part {
                    TypedChainPart::Field { optional, .. }
                    | TypedChainPart::Index { optional, .. }
                    | TypedChainPart::Call { optional, .. }
                    | TypedChainPart::InterfaceProperty { optional, .. } => *optional = true,
                    _ => {}
                }
            }
            // Each chain step is a member read, just like a standalone expression:
            // expand recursive alias back-edges before the next step uses them.
            next_ty = self
                .rehydrate_and_evaluate(&next_ty)
                .map_err(super::type_limit_at(part_span))?;
            typed_part.set_result_ty(next_ty.clone());
            let missable = matches!(self.pending_read.take(), Some(PendingRead::Missable))
                && !asserted
                && !next_ty.holds_undefined()
                && !matches!(next_ty.peel(), Type::Error | Type::Never);
            receiver_may_miss = false;
            if missable && ends_or_short_circuits {
                if adds_undefined {
                    // The chain's result already has room for `undefined`.
                    next_ty = Type::union(vec![next_ty, Type::Undefined]);
                    typed_part.set_result_ty(next_ty.clone());
                } else {
                    // Its index among the typed parts, which a method call
                    // folds with its callee.
                    missing_steps.push(typed_parts.len());
                    receiver_may_miss = true;
                }
            }
            step_path = self.extend_chain_path(step_path, &typed_part)?;
            receiver_ty = self.narrow_step_result(
                step_path.as_ref(),
                &pending_method,
                asserted,
                &mut typed_part,
                next_ty,
            );
            typed_parts.push(typed_part);
        }
        if let Some(span) = short_circuit_span {
            let (_, assigned) = self.pop_narrow_frame_capture()?;
            self.merge_assigned_into_outer(assigned, span);
        }
        // A method named by the chain's last step never sees a `Call` at all.
        if let Some(dangling) = pending_method.take() {
            receiver_ty = self.reject_chain_method_reference(&dangling);
        }

        // A chain with no step left that can short-circuit has no `undefined`
        // branch to add.
        let final_ty = if adds_undefined {
            Type::union(vec![receiver_ty, Type::Undefined])
        } else {
            receiver_ty
        };
        if final_ty.holds_undefined() {
            // The chain's result has room for a missing value's `undefined`.
            if base_may_miss {
                self.absorb_missing(typed_base)?;
            }
            super::missing_reads::widen_missing_steps(&mut typed_parts, &missing_steps);
        } else if base_may_miss || !missing_steps.is_empty() {
            // A chain whose base or a step may find no value is itself a read
            // a check around it can catch; see `missing_reads`.
            self.pending_read = Some(PendingRead::Chain(super::missing_reads::MissableChain {
                base: base_may_miss,
                steps: missing_steps,
            }));
        }
        for part in &typed_parts {
            if matches!(part, TypedChainPart::MethodCall { .. }) {
                self.record_runtime_type_test(part.result_ty())
                    .map_err(|failure| failure.with_span(part.span()))?;
            }
        }
        Ok((
            TypedExprKind::OptionalChain {
                base: typed_base,
                parts: typed_parts,
            },
            final_ty,
        ))
    }

    /// A chain step that dispatches on the receiver — every kind but `!`, which
    /// `infer_chain_steps` handles itself because it reads no member. Mirrors
    /// the shape decisions `infer_field_access` /
    /// `infer_index_access` / `infer_call` make on the non-optional path.
    fn infer_chain_part(
        &mut self,
        receiver_ty: &Type,
        receiver_path: Option<&super::narrowing::ReferencePath>,
        part: ChainPart,
        typed_parts: &mut Vec<TypedChainPart>,
        pending_method: &mut Option<ChainMethod>,
        expected: Option<&Type>,
    ) -> Result<(TypedChainPart, Type), CompilerFailure> {
        Ok(match string_key_as_field(self.ast, part)? {
            ChainPart::NonNull { .. } => {
                return Err(super::inference_failure(
                    "`!` steps never reach the member-dispatch path",
                ));
            }
            ChainPart::Field {
                name,
                optional,
                span,
            } => {
                if let Some(index) = array_index_key(&name.name)
                    && let Some(ty) = numeric_key_element(receiver_ty, index)
                {
                    let idx = self.push_synthetic_expr(
                        TypedExprKind::Number(index),
                        Type::Number,
                        name.span,
                    )?;
                    if numeric_key_may_miss(receiver_ty, index) {
                        self.note_missable_read();
                    }
                    *pending_method = None;
                    return Ok((
                        TypedChainPart::Index {
                            idx,
                            optional,
                            result_ty: ty.clone(),
                            span,
                        },
                        ty,
                    ));
                }
                if self.reject_unsupported_array_call(receiver_ty, &name) {
                    *pending_method = None;
                    let typed_part = TypedChainPart::Field {
                        name,
                        optional,
                        result_ty: Type::Error,
                        span,
                    };
                    return Ok((typed_part, Type::Error));
                }
                let resolved = self.lookup_chain_field(receiver_ty, receiver_path, &name, span);
                *pending_method = resolved.method;
                let result_ty = resolved.ty;
                let typed_part = if let Some(iface_name) = resolved.iface {
                    TypedChainPart::InterfaceProperty {
                        iface: iface_name,
                        name,
                        optional,
                        result_ty: result_ty.clone(),
                        span,
                    }
                } else {
                    TypedChainPart::Field {
                        name,
                        optional,
                        result_ty: result_ty.clone(),
                        span,
                    }
                };
                (typed_part, result_ty)
            }
            ChainPart::Index {
                idx,
                optional,
                span,
            } => {
                // `o?.[k]` on a type parameter reads `T[K]` by name, as `o[k]`.
                if self.is_generic_index_receiver(receiver_ty) {
                    let Some((typed_idx, key_ty)) = self.generic_index_key(receiver_ty, idx)?
                    else {
                        return Ok((
                            TypedChainPart::Index {
                                idx,
                                optional,
                                result_ty: Type::Error,
                                span,
                            },
                            Type::Error,
                        ));
                    };
                    self.invalidate_globals_after_call(span);
                    let ty = Type::indexed_access(generic_receiver(receiver_ty).clone(), key_ty);
                    let result_ty = self.chain_read_result_type(&ty);
                    return Ok((
                        TypedChainPart::Index {
                            idx: typed_idx,
                            optional,
                            result_ty,
                            span,
                        },
                        ty,
                    ));
                }
                let (typed_idx, idx_ty) = if receiver_ty.is_structural_object()
                    || matches!(receiver_ty.peel(), Type::ClassRef { .. })
                {
                    self.infer_object_key(idx)?
                } else {
                    self.infer_expr(idx, None)?
                };
                let idx_span = self.ast.try_expr(idx).map_err(super::arena_failure)?.span;
                if receiver_ty.is_structural_object()
                    || matches!(receiver_ty.peel(), Type::ClassRef { .. })
                {
                    self.invalidate_globals_after_call(span);
                    let (ty, result_ty) =
                        if let Some(ty) = self.generic_key_read(receiver_ty, &idx_ty, idx_span) {
                            let result_ty = self.chain_read_result_type(&ty);
                            (ty, result_ty)
                        } else {
                            let ty = self.object_index_read_type(receiver_ty, &idx_ty, idx_span);
                            (ty.clone(), ty)
                        };
                    return Ok((
                        TypedChainPart::Index {
                            idx: typed_idx,
                            optional,
                            result_ty,
                            span,
                        },
                        ty,
                    ));
                }
                if !matches!(
                    idx_ty.peel(),
                    Type::Number | Type::NumberLiteral(_) | Type::Error
                ) {
                    self.error_with_help(
                        idx_span,
                        ts::index_not_a_number(),
                        vec![format!("array index must be `number`, got `{idx_ty}`")],
                    );
                }
                let elem_ty = match receiver_ty.peel() {
                    ty if ty.is_regexp_match_array() => Type::String,
                    Type::Array(elem) => *elem.clone(),
                    Type::Uint8Array => Type::Number,
                    Type::Tuple(elements) => {
                        let literal_idx =
                            match &self.ast.try_expr(idx).map_err(super::arena_failure)?.kind {
                                ExprKind::Number(n)
                                    if n.is_finite() && n.fract() == 0.0 && *n >= 0.0 =>
                                {
                                    Some(*n as usize)
                                }
                                _ => None,
                            };
                        if elements.is_variadic() {
                            match literal_idx {
                                Some(slot) => elements
                                    .element_at(slot)
                                    .unwrap_or_else(|| elements.element_union()),
                                None => elements.element_union(),
                            }
                        } else if let Some(slot) = literal_idx {
                            elements.get(slot).cloned().unwrap_or_else(|| {
                                self.error(
                                    idx_span,
                                    ts::tuple_index_out_of_range(receiver_ty, elements.len(), slot),
                                );
                                Type::Error
                            })
                        } else {
                            self.error(
                                idx_span,
                                "tuple index must be a non-negative integer literal".into(),
                            );
                            Type::Error
                        }
                    }
                    Type::Union(members) if receiver_ty.is_array_like_union() => {
                        self.array_like_union_element(members, idx, None)?
                    }
                    Type::Error => Type::Error,
                    Type::Unknown => Type::Unknown,
                    _ if receiver_ty.is_string_shaped() => Type::String,
                    other => {
                        self.error_with_help(
                            span,
                            ts::implicit_any_index(&idx_ty, other),
                            vec![format!("cannot index into `{other}` (expected an array)")],
                        );
                        Type::Error
                    }
                };
                if index_read_may_miss(self.ast, receiver_ty, idx)? {
                    self.note_missable_read();
                }
                (
                    TypedChainPart::Index {
                        idx: typed_idx,
                        optional,
                        result_ty: elem_ty.clone(),
                        span,
                    },
                    elem_ty,
                )
            }
            ChainPart::Call {
                args,
                type_args,
                optional,
                span,
            } => {
                let resolved_method = pending_method.take();
                if let Some(method) = &resolved_method
                    && method.sig.optional
                    && !optional
                {
                    self.error_with_help(
                        method.span,
                        ts::invokes_possibly_undefined(),
                        vec![
                            format!("method `{}` may be undefined", method.name),
                            format!("call it with `?.()`: `receiver.{}?.(…)`", method.name),
                        ],
                    );
                }
                if let Some(method) = &resolved_method
                    && (!method.sig.overloads.is_empty()
                        || (type_args.is_some() && method.sig.generics.is_empty())
                        || self
                            .find_method(&method.receiver_ty, &method.name)
                            .is_some_and(|(_, _, iface, _)| {
                                self.is_runtime_generic_host(&crate::mangle::extend(
                                    &iface,
                                    &method.name,
                                ))
                            })
                        || (method.name == "flat"
                            && method.receiver_ty.interface_routing().is_some_and(
                                |(owner, _, _, _)| owner == crate::mangle::prelude("Array"),
                            )))
                {
                    return self.infer_instantiated_chain_method_call(
                        method,
                        type_args,
                        args,
                        typed_parts,
                        optional,
                        expected,
                        span,
                    );
                }

                // The call form of a method-level-generic method: genuinely
                // unimplemented, unlike the bare reference `chain_method_field`
                // defers to us. Falls through rather than returning so the
                // arguments still typecheck; the `Error` field type keeps the
                // lift below from firing, so no second diagnostic follows.
                if let Some(m) = &resolved_method
                    && !m.sig.generics.is_empty()
                {
                    self.error(
                        m.span,
                        format!(
                            "method `{}` with method-level generics is not yet \
                             supported in chain position",
                            m.name,
                        ),
                    );
                }

                // when the preceding part is an
                // InterfaceProperty whose resolved type is a function,
                // lift the InterfaceProperty + Call pair into a single
                // `MethodCall` part. The prelude exposes a method
                // wrapper at `<iface>#<method>` (consumed by
                // `emit_method_call_with_receiver_on_stack`) but no
                // separate property-getter wrapper that would let the
                // two-step shape (property-load → call_ref) work for
                // methods.
                if let Some(TypedChainPart::InterfaceProperty {
                    result_ty: prop_result_ty,
                    ..
                }) = typed_parts.last()
                    && matches!(prop_result_ty.peel(), Type::Function { .. })
                {
                    let Some(TypedChainPart::InterfaceProperty {
                        iface,
                        name,
                        optional: prop_optional,
                        result_ty: fn_ty,
                        span: prop_span,
                    }) = typed_parts.pop()
                    else {
                        return Err(super::inference_failure(
                            "matched on InterfaceProperty above",
                        ));
                    };
                    if resolved_method.is_none()
                        && type_args.as_ref().is_some_and(|args| !args.is_empty())
                    {
                        self.error(
                            span,
                            ts::type_argument_count(0, type_args.as_ref().map_or(0, Vec::len)),
                        );
                    }
                    if resolved_method.is_none()
                        && let Some(rejected) =
                            self.reject_generic_chain_call(&fn_ty, &args, optional, span)?
                    {
                        return Ok(rejected);
                    }
                    let Type::Function {
                        params,
                        ret,
                        has_rest,
                        ..
                    } = fn_ty.peel()
                    else {
                        return Err(super::inference_failure(
                            "guarded by `matches!(.., Function)` above",
                        ));
                    };
                    let (param_tys, ret_ty, has_rest) =
                        (params.clone(), (**ret).clone(), *has_rest);
                    // Keep the full property/call span for method diagnostics.
                    let combined_span = Span {
                        file: prop_span.file,
                        start: prop_span.start.min(span.start),
                        end: prop_span.end.max(span.end),
                    };
                    // A method resolved through `find_method` binds against its
                    // full signature; a function-typed *property* has only the
                    // structural type to bind against.
                    let typed_args = match &resolved_method {
                        Some(m) => self.bind_param_call_args(
                            &m.params,
                            &ret_ty,
                            CallLift::Method {
                                receiver_ty: &m.receiver_ty,
                                member: crate::MemberKey::Named(&name.name),
                                sig: &m.sig,
                            },
                            &args,
                            combined_span,
                        )?,
                        None => self.bind_fn_type_call_args(
                            &param_tys,
                            &ret_ty,
                            has_rest,
                            CallLift::Anon { ty: &fn_ty },
                            &args,
                            combined_span,
                        )?,
                    };
                    if optional
                        && let Some(method) = &resolved_method
                        && self.class_method_has_mutable_payload(&method.receiver_ty, &method.name)
                    {
                        // An interface alias can replace a class method with
                        // undefined. Read the method value before the optional
                        // call so arguments are skipped, retaining its receiver.
                        typed_parts.push(TypedChainPart::Field {
                            name,
                            optional: prop_optional,
                            result_ty: crate::ObjectField::widen_optional(
                                method.sig.optional,
                                fn_ty,
                            ),
                            span: prop_span,
                        });
                        return Ok((
                            TypedChainPart::Call {
                                args: typed_args,
                                optional: true,
                                result_ty: ret_ty.clone(),
                                union_signature: None,
                                span: combined_span,
                            },
                            ret_ty,
                        ));
                    }
                    return Ok((
                        TypedChainPart::MethodCall {
                            iface,
                            member: crate::Member::Named(name),
                            args: typed_args,
                            type_args: Vec::new(),
                            optional: prop_optional,
                            result_ty: ret_ty.clone(),
                            span: combined_span,
                        },
                        ret_ty,
                    ));
                }

                if let Some(call_part) = self.infer_chain_call_signature(
                    receiver_ty,
                    &args,
                    type_args.clone(),
                    optional,
                    span,
                )? {
                    return Ok(call_part);
                }

                // Closure-typed receiver: ordinary `Call` part.
                let union_signature = self.union_signature_of(receiver_ty, Some(args.len()));
                let callee_ty = union_signature.as_ref().unwrap_or(receiver_ty);
                if type_args.as_ref().is_some_and(|args| !args.is_empty())
                    && matches!(callee_ty.peel(), Type::Function { generics, .. } if generics.is_empty())
                {
                    self.error(
                        span,
                        ts::type_argument_count(0, type_args.as_ref().map_or(0, Vec::len)),
                    );
                }
                if let Some(rejected) =
                    self.reject_generic_chain_call(callee_ty, &args, optional, span)?
                {
                    return Ok(rejected);
                }
                let (ret_ty, typed_args) = match callee_ty.peel() {
                    Type::Function {
                        params,
                        ret,
                        has_rest,
                        ..
                    } => {
                        let (param_tys, ret_ty, has_rest) =
                            (params.clone(), (**ret).clone(), *has_rest);
                        let typed_args = self.bind_fn_type_call_args(
                            &param_tys,
                            &ret_ty,
                            has_rest,
                            CallLift::Anon { ty: callee_ty },
                            &args,
                            span,
                        )?;
                        (ret_ty, typed_args)
                    }
                    other => {
                        let ret_ty = match other {
                            Type::Error => Type::Error,
                            Type::Unknown => Type::Unknown,
                            _ => {
                                self.error_with_help(
                                    span,
                                    ts::not_callable(),
                                    vec![not_callable_reason(other)],
                                );
                                Type::Error
                            }
                        };
                        let typed_args = args
                            .iter()
                            .map(|&a| Ok::<_, CompilerFailure>(self.infer_expr(a, None)?.0))
                            .collect::<Result<_, _>>()?;
                        (ret_ty, typed_args)
                    }
                };
                if super::union_call::union_has_interface_member(receiver_ty)
                    && union_signature.is_some()
                {
                    return Ok((
                        TypedChainPart::MethodCall {
                            iface: crate::mangle::prelude("Object"),
                            member: crate::Member::CallSignature(span),
                            args: typed_args,
                            type_args: Vec::new(),
                            optional,
                            result_ty: ret_ty.clone(),
                            span,
                        },
                        ret_ty,
                    ));
                }
                (
                    TypedChainPart::Call {
                        args: typed_args,
                        optional,
                        result_ty: ret_ty.clone(),
                        union_signature,
                        span,
                    },
                    ret_ty,
                )
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_instantiated_chain_method_call(
        &mut self,
        method: &ChainMethod,
        type_args: Option<Vec<TypeAnnotation>>,
        args: Vec<ExprId>,
        typed_parts: &mut Vec<TypedChainPart>,
        optional: bool,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedChainPart, Type), CompilerFailure> {
        let Some((sig, bindings, iface, _)) = self.find_method(&method.receiver_ty, &method.name)
        else {
            return Err(
                super::inference_failure("resolved chain method has no declaration")
                    .with_span(span),
            );
        };
        let combined_span = match typed_parts.last() {
            Some(
                TypedChainPart::InterfaceProperty {
                    span: field_span, ..
                }
                | TypedChainPart::Field {
                    span: field_span, ..
                },
            ) => Span {
                file: span.file,
                start: field_span.start.min(span.start),
                end: field_span.end.max(span.end),
            },
            _ => span,
        };
        // The synthetic receiver supplies only a type to call inference.
        // The chain retains and evaluates its real receiver.
        let receiver = self.push_synthetic_expr(
            TypedExprKind::Undefined,
            method.receiver_ty.clone(),
            combined_span,
        )?;
        let (call, ret_ty) = self.infer_generic_method_call(
            receiver,
            iface.clone(),
            crate::Member::Named(Ident {
                name: method.name.clone(),
                span: method.span,
            }),
            sig,
            bindings,
            type_args,
            args,
            expected,
            combined_span,
        )?;
        let rest_packed = self.typed_ast.is_rest_packed_call(combined_span);
        let (args, type_args) = match call {
            TypedExprKind::MethodCall { args, .. } => (args, Vec::new()),
            TypedExprKind::GenericMethodCall {
                args, type_args, ..
            } => (args.into_iter().map(|arg| arg.expr).collect(), type_args),
            TypedExprKind::Undefined | TypedExprKind::Null if ret_ty == Type::Error => {
                (Vec::new(), Vec::new())
            }
            _ => {
                return Err(
                    super::inference_failure("call inference produced a non-method call")
                        .with_span(span),
                );
            }
        };
        let Some(
            TypedChainPart::InterfaceProperty {
                name,
                optional: field_optional,
                span: field_span,
                ..
            }
            | TypedChainPart::Field {
                name,
                optional: field_optional,
                span: field_span,
                ..
            },
        ) = typed_parts.pop()
        else {
            return Err(
                super::inference_failure("chain method has no preceding field").with_span(span),
            );
        };
        if optional && method.sig.optional {
            let params = args
                .iter()
                .map(|arg| {
                    self.typed_ast
                        .try_expr(*arg)
                        .map(|expr| expr.ty.clone())
                        .map_err(super::arena_failure)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let function = Type::Function {
                generics: Default::default(),
                params,
                ret: Box::new(ret_ty.clone()),
                predicate: None,
                has_rest: rest_packed,
                optional: 0,
            };
            typed_parts.push(TypedChainPart::Field {
                name,
                optional: field_optional,
                result_ty: crate::ObjectField::widen_optional(true, function),
                span: field_span,
            });
            return Ok((
                TypedChainPart::Call {
                    args,
                    optional: true,
                    result_ty: ret_ty.clone(),
                    union_signature: None,
                    span: combined_span,
                },
                ret_ty,
            ));
        }
        Ok((
            TypedChainPart::MethodCall {
                iface,
                member: crate::Member::Named(name),
                args,
                type_args,
                optional: field_optional,
                result_ty: ret_ty.clone(),
                span: combined_span,
            },
            ret_ty,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_overloaded_chain_call(
        &mut self,
        receiver_ty: &Type,
        signature: MethodSig,
        bindings: BTreeMap<String, Type>,
        iface: crate::MangledName,
        args: &[ExprId],
        type_args: Option<Vec<TypeAnnotation>>,
        optional: bool,
        span: Span,
    ) -> Result<(TypedChainPart, Type), CompilerFailure> {
        let receiver =
            self.push_synthetic_expr(TypedExprKind::Undefined, receiver_ty.clone(), span)?;
        let member = crate::Member::CallSignature(span);
        let (call, ret_ty) = self.infer_overloaded_method_call(
            receiver,
            iface.clone(),
            member.clone(),
            signature,
            bindings,
            type_args,
            args.to_vec(),
            None,
            span,
        )?;
        let args = match call {
            TypedExprKind::MethodCall { args, .. } => args,
            TypedExprKind::GenericMethodCall { args, .. } => {
                args.into_iter().map(|arg| arg.expr).collect()
            }
            TypedExprKind::Undefined if ret_ty == Type::Error => Vec::new(),
            _ => {
                return Err(super::inference_failure(
                    "overload inference produced a non-callable chain",
                )
                .with_span(span));
            }
        };
        Ok((
            TypedChainPart::MethodCall {
                iface,
                member,
                args,
                type_args: Vec::new(),
                optional,
                result_ty: ret_ty.clone(),
                span,
            },
            ret_ty,
        ))
    }

    fn infer_chain_call_signature(
        &mut self,
        receiver_ty: &Type,
        args: &[ExprId],
        type_args: Option<Vec<TypeAnnotation>>,
        optional: bool,
        span: Span,
    ) -> Result<Option<(TypedChainPart, Type)>, CompilerFailure> {
        if matches!(receiver_ty.peel(), Type::Intersection(_))
            && let Some(signature) = self.resolver().callable_method_signature(receiver_ty)
        {
            return self
                .infer_overloaded_chain_call(
                    receiver_ty,
                    signature,
                    BTreeMap::new(),
                    crate::mangle::prelude("Object"),
                    args,
                    type_args,
                    optional,
                    span,
                )
                .map(Some);
        }
        if !matches!(receiver_ty.peel(), Type::InterfaceRef { .. }) {
            return Ok(None);
        }
        let Some((sig, interface_bindings, iface_mangled, _dispatch)) =
            self.find_call_signature(receiver_ty)
        else {
            return Ok(None);
        };
        if !sig.overloads.is_empty() {
            return self
                .infer_overloaded_chain_call(
                    receiver_ty,
                    sig,
                    interface_bindings,
                    iface_mangled,
                    args,
                    type_args,
                    optional,
                    span,
                )
                .map(Some);
        }
        if !sig.generics.is_empty() {
            self.error(
                span,
                "optional call signature with method-level generics is not yet \
                 supported in chain position"
                    .to_string(),
            );
            return self.rejected_chain_call(args, optional, span).map(Some);
        }
        if type_args.as_ref().is_some_and(|args| !args.is_empty()) {
            self.error(
                span,
                ts::type_argument_count(0, type_args.as_ref().map_or(0, Vec::len)),
            );
        }
        let params: Vec<crate::Param> = sig
            .params
            .iter()
            .map(|p| crate::Param {
                ty: super::generic::substitute_or_record(
                    &p.ty,
                    &interface_bindings,
                    &self.type_limits,
                ),
                ..p.clone()
            })
            .collect();
        let ret_ty =
            super::generic::substitute_or_record(&sig.ret, &interface_bindings, &self.type_limits);
        let typed_args = self.bind_param_call_args(
            &params,
            &ret_ty,
            CallLift::Method {
                receiver_ty,
                member: crate::MemberKey::Call,
                sig: &sig,
            },
            args,
            span,
        )?;
        Ok(Some((
            TypedChainPart::MethodCall {
                iface: iface_mangled,
                member: crate::Member::CallSignature(span),
                args: typed_args,
                type_args: Vec::new(),
                optional,
                result_ty: ret_ty.clone(),
                span,
            },
            ret_ty,
        )))
    }

    /// A static-dispatch interface is a namespace, not a value: its binding
    /// lowers to an inert typed null that every call site drops. A `?.` on it
    /// would see that null, short-circuit, and yield `null` where the member was
    /// asked for — so reject the form rather than compile that meaning.
    fn reported_namespace_chain_base(
        &mut self,
        base: ExprId,
        base_ty: &Type,
        parts: &[ChainPart],
    ) -> Result<bool, CompilerFailure> {
        let Some(first) = parts.first() else {
            return Ok(false);
        };
        if !first.is_optional() {
            return Ok(false);
        }
        let Type::InterfaceRef { mangled, name, .. } = base_ty.peel() else {
            return Ok(false);
        };
        let Some(sym) = self.resolver().lookup(mangled, name) else {
            return Ok(false);
        };
        if !matches!(
            &sym.kind,
            crate::TypeKind::Interface {
                dispatch: crate::Dispatch::Static,
                ..
            }
        ) {
            return Ok(false);
        }
        // The declared interface is `NumberConstructor` / `InstantConstructor`,
        // which is not a name in scope — so a fix naming it would not compile.
        // Quote the path the source wrote, and where there is none (a ternary,
        // a call result), name no replacement at all rather than a wrong one.
        let base_expr = self.ast.try_expr(base).map_err(super::arena_failure)?;
        let (subject, help) = match self.dotted_path(base)? {
            Some(written) => {
                let help = match namespace_fix_forms(&written, first)? {
                    Some((fixed, wrote)) => {
                        format!("a namespace is never null — write `{fixed}`, not `{wrote}`")
                    }
                    None => NAMESPACE_DROP_HELP.to_string(),
                };
                (format!("`{written}`"), help)
            }
            None => (
                "this expression".to_string(),
                NAMESPACE_DROP_HELP.to_string(),
            ),
        };
        self.error_with_help(
            base_expr.span,
            format!("{subject} is a namespace, not a value — `?.` has nothing to guard"),
            vec![help],
        );
        Ok(true)
    }

    /// The dotted name an expression spells (`Number`, `Temporal.Instant`), if
    /// it is one. A namespace is always reached by a path of plain identifiers,
    /// so anything else has no name to quote back at the user.
    fn dotted_path(&self, expr: ExprId) -> Result<Option<String>, CompilerFailure> {
        Ok(
            match &self.ast.try_expr(expr).map_err(super::arena_failure)?.kind {
                ExprKind::Identifier(ident) => Some(ident.name.clone()),
                ExprKind::FieldAccess { receiver, name } => Some(format!(
                    "{}.{}",
                    match self.dotted_path(*receiver)? {
                        Some(path) => path,
                        None => return Ok(None),
                    },
                    name.name
                )),
                // `(Number)?.x` is a shape an LLM writes; the parens are not part
                // of the name.
                ExprKind::Paren(inner) => self.dotted_path(*inner)?,
                _ => None,
            },
        )
    }

    /// A `?.` on a base that can never be null does nothing. Warn only for the
    /// *leading* `?.`, where the base's type is the user's own annotation —
    /// mid-chain the same shape comes from a member's declared type, which the
    /// user may not control.
    fn warn_redundant_leading_optional(
        &mut self,
        base_ty: &Type,
        base_span: Span,
        parts: &[ChainPart],
    ) {
        if parts.first().is_none_or(|p| !p.is_optional()) {
            return;
        }
        // A poisoned receiver has no knowable nullability, and naming it in the
        // message would print `<error>` at the user.
        if may_be_nullish(base_ty, self.resolver()) || matches!(base_ty.peel(), Type::Error) {
            return;
        }
        self.diagnostics.push(crate::Diagnostic {
            severity: Severity::Warning,
            span: base_span,
            message: format!("optional chain on non-nullable receiver `{base_ty}` is redundant"),
            help: vec![],
            notes: vec![],
        });
    }

    /// Report a chain step whose receiver has no member to dispatch on.
    /// `unknown` gets the same "narrow first" help the non-chain field-access
    /// path gives, since narrowing away `null` — whether by `?.` or a guard —
    /// leaves the dynamic type just as unknown.
    fn reject_undispatchable_chain_receiver(
        &mut self,
        receiver_ty: &Type,
        part: &ChainPart,
    ) -> Result<(), CompilerFailure> {
        let ChainStepPhrasing { action, span, .. } = chain_step_phrasing(part)?;
        let index = match part {
            ChainPart::Index { idx, .. } => {
                let index = self.ast.try_expr(*idx).map_err(super::arena_failure)?;
                matches!(index.kind, ExprKind::Number(_) | ExprKind::String(_))
                    .then(|| self.short_source(index.span))
                    .flatten()
            }
            _ => None,
        };
        if matches!(receiver_ty.peel(), Type::Unknown) {
            self.error_with_fact(
                span,
                chain_step_miss_message(part, "{}", index),
                format!("cannot {action} a value of type `unknown`"),
                vec![
                    "narrow first with `typeof x === \"…\"`, `Array.isArray(x)`, \
                     or a user-defined type guard — a null check alone leaves \
                     the type `unknown`"
                        .to_string(),
                ],
            );
            return Ok(());
        }
        let shown = match receiver_ty.peel() {
            Type::Undefined | Type::Void => "undefined",
            _ => "null",
        };
        self.error_with_fact(
            span,
            chain_step_miss_message(part, "never", index),
            format!(
                "cannot {action} a value of type `{shown}` — the receiver is always \
                 {shown}, so give it a type that can hold a value"
            ),
            vec![],
        );
        Ok(())
    }

    /// TypeScript's sentence for a plain chain step on a receiver that may be
    /// absent.
    fn absent_chain_receiver_message(
        &self,
        receiver_ty: &Type,
        receiver_path: Option<&super::narrowing::ReferencePath>,
        part: &ChainPart,
    ) -> String {
        if matches!(part, ChainPart::Call { .. }) {
            return Self::possibly_absent_call_message(receiver_ty);
        }
        let name = receiver_path.map(narrowing::ReferencePath::render);
        super::diagnostics::possibly_absent_sentence(receiver_ty, name.as_deref())
    }

    /// Report a plain `.`/`[]`/`()` step whose receiver can be null. The earlier
    /// `?.` short-circuits its own step only; every step after it is an ordinary
    /// access and needs its own null handling.
    /// A step whose receiver still admits `null`. `receiver_path` is that
    /// receiver's path, when it has one: a step is admitted on the strength of a
    /// narrowing, so the *absence* of one is often the whole reason this fires,
    /// and the hint that names what killed it is the actionable half. Without it
    /// the `?.` suggestion silences a dropped narrowing rather than fixing it.
    fn reject_nullable_chain_step(
        &mut self,
        receiver_ty: &Type,
        receiver_path: Option<&super::narrowing::ReferencePath>,
        part: &ChainPart,
    ) -> Result<(), CompilerFailure> {
        let ChainStepPhrasing {
            action,
            optional_form,
            span,
        } = chain_step_phrasing(part)?;
        let mut help = vec![format!(
            "continue the chain with `{optional_form}`, or assert non-null with `!`"
        )];
        let mut notes = Vec::new();
        if let Some((extra_help, extra_notes)) =
            receiver_path.and_then(|p| self.narrowing_hint_for_path(p))
        {
            help.extend(extra_help);
            notes.extend(extra_notes);
        }
        self.error_with_help_and_notes(
            span,
            self.absent_chain_receiver_message(receiver_ty, receiver_path, part),
            with_fact(
                format!("cannot {action} a value of type `{receiver_ty}`"),
                help,
            ),
            notes,
        );
        Ok(())
    }

    /// A chain step named a method but no `Call` consumed it. Left admitted,
    /// the step lowers to an argument-less invocation of the method wrapper.
    ///
    /// Returns the type the chain continues with: poisoned, so the step that
    /// follows doesn't also report a miss on the method's function type, and a
    /// trailing reference doesn't hand that type to the binding.
    fn reject_chain_method_reference(&mut self, method: &ChainMethod) -> Type {
        self.report_method_reference(method.span, &method.receiver_ty, &method.name, &method.sig);
        Type::Error
    }

    /// `s.field` on a union of object types, interfaces, classes or built-ins.
    /// Accepts iff every member has `field`; the
    /// result is the canonical union of each member's field type. The members may
    /// lay the field out at different slots, so there is no static index — the
    /// read resolves by name through the receiver's carrier. Object shapes and
    /// classes scan `$ObjectShape.field_names`; built-ins call their getter.
    ///
    /// Reports the first member that cannot back the field and returns
    /// `Type::Error`. `receiver_path` anchors the "what killed the narrowing"
    /// hint; `None` omits it.
    ///
    /// A plain object member whose field names are one of `fresh_shapes`, the
    /// fresh object literals the receiver may evaluate to, reads a field it
    /// lacks as `undefined`, as tsc's normalization of such a literal has it.
    /// Codegen reads a union's field by name, finds no slot in that member at
    /// run time, and yields `undefined`. A name every object inherits, such as
    /// `valueOf`, is not lacking: the literal reads the inherited member.
    fn union_field_read_ty(
        &mut self,
        span: Span,
        receiver_path: Option<&super::narrowing::ReferencePath>,
        receiver_ty: &Type,
        members: &[Type],
        name: &str,
        fresh_shapes: &[BTreeSet<String>],
    ) -> Type {
        let fresh_shapes = if OBJECT_PROTOTYPE_MEMBERS.contains(&name) {
            &[][..]
        } else {
            fresh_shapes
        };
        let mut per_member_tys: Vec<Type> = Vec::with_capacity(members.len());
        let mut through_index_signature = false;
        for m in members {
            match self.union_member_field_read_ty(m, name) {
                Ok(ty) => {
                    through_index_signature |= self.reads_through_index_signature(m, name);
                    per_member_tys.push(ty);
                }
                Err(_) if is_fresh_literal_member(m, fresh_shapes) => {
                    per_member_tys.push(Type::Undefined);
                }
                Err(miss) => {
                    let missing = m.clone();
                    self.report_union_field_miss(
                        span,
                        receiver_path,
                        receiver_ty,
                        &missing,
                        name,
                        miss,
                    );
                    return Type::Error;
                }
            }
        }
        // A member that backs the name with its index signature may not have it.
        if through_index_signature {
            self.note_missable_read();
        }
        Type::union(per_member_tys)
    }

    /// The field names of each fresh object literal the typed `expr` may
    /// evaluate to through `||`, `??`, `&&` and conditionals. tsc normalizes
    /// such a literal against the other object types it joins, so a field only
    /// they declare reads from it as `undefined`: `(options || {}).a` is
    /// `string | undefined` for an `options?: { a: string }`.
    ///
    /// A receiver member with a literal's shape could instead hold a value the
    /// join folded into it, so the rule applies only when it can tell them
    /// apart: every non-literal operand is a plain object type or nullish
    /// (`object`, a generic `T`, a class or a refinement may fold into a
    /// literal's type), every operand's object type is itself still a member of
    /// the receiver, and a literal's shape is not one a non-literal declares.
    fn fresh_literal_shapes(
        &self,
        expr: ExprId,
        receiver_members: &[Type],
    ) -> Result<Vec<BTreeSet<String>>, CompilerFailure> {
        let mut literals = Vec::new();
        let mut non_literals = Vec::new();
        self.collect_joined_operands(expr, &mut literals, &mut non_literals)?;
        let Some(non_literal_members) = plain_object_members(&non_literals) else {
            return Ok(Vec::new());
        };
        let Some(literal_members) = plain_object_members(&literals) else {
            return Ok(Vec::new());
        };
        let is_kept = |member: &Type| {
            receiver_members
                .iter()
                .any(|kept| kept.without_aliases() == member.without_aliases())
        };
        if !non_literal_members
            .iter()
            .chain(&literal_members)
            .all(|(member, _)| is_kept(member))
        {
            return Ok(Vec::new());
        }
        Ok(literal_members
            .into_iter()
            .map(|(_, names)| names)
            .filter(|names| {
                !non_literal_members
                    .iter()
                    .any(|(_, declared_names)| declared_names == names)
            })
            .collect())
    }

    /// Splits the operands `expr` joins through `||`, `??`, `&&` and
    /// conditionals into the types of fresh object literals and of everything
    /// else. An `&&` left operand contributes only what may be falsy
    /// ([`may_be_falsy_part`]), the part that can reach the result.
    ///
    /// A literal with a spread counts as a non-literal: the spread copies
    /// whatever fields its source has at run time.
    fn collect_joined_operands(
        &self,
        expr: ExprId,
        literals: &mut Vec<Type>,
        non_literals: &mut Vec<Type>,
    ) -> Result<(), CompilerFailure> {
        let typed = self
            .typed_ast
            .try_expr(expr)
            .map_err(crate::typechecker::arena_failure)?;
        match &typed.kind {
            TypedExprKind::Narrowed { inner, .. } => {
                self.collect_joined_operands(*inner, literals, non_literals)
            }
            TypedExprKind::Binary {
                op: BinOp::And,
                lhs,
                rhs,
            } => {
                let lhs_ty = &self
                    .typed_ast
                    .try_expr(*lhs)
                    .map_err(crate::typechecker::arena_failure)?
                    .ty;
                non_literals.push(may_be_falsy_part(lhs_ty));
                self.collect_joined_operands(*rhs, literals, non_literals)
            }
            TypedExprKind::Binary {
                op: BinOp::Or,
                lhs,
                rhs,
            }
            | TypedExprKind::NullishCoalesce { lhs, rhs } => {
                self.collect_joined_operands(*lhs, literals, non_literals)?;
                self.collect_joined_operands(*rhs, literals, non_literals)
            }
            TypedExprKind::Ternary { then_, else_, .. } => {
                self.collect_joined_operands(*then_, literals, non_literals)?;
                self.collect_joined_operands(*else_, literals, non_literals)
            }
            TypedExprKind::ObjectLiteral { members, .. } if !has_spread(members) => {
                literals.push(typed.ty.clone());
                Ok(())
            }
            _ => {
                non_literals.push(typed.ty.clone());
                Ok(())
            }
        }
    }

    /// Look up a field on an optional-chain receiver. The resolution carries
    /// the field's type, (for interface receivers) the owner's mangled name so
    /// the typed chain part can be tagged `InterfaceProperty` vs `Field`, and
    /// (for methods) the signature a following `Call` binds its arguments to.
    fn lookup_chain_field(
        &mut self,
        receiver_ty: &Type,
        receiver_path: Option<&super::narrowing::ReferencePath>,
        name: &Ident,
        span: Span,
    ) -> ChainField {
        if self.property_access_may_run_code(receiver_ty, &name.name) {
            self.invalidate_globals_after_call(span);
        }
        if name.name == "length"
            && let Some(length_ty) = tuple_receiver_length_type(receiver_ty)
        {
            return ChainField::property(length_ty, crate::mangle::prelude("Array"));
        }
        // A union of one interface's instances offers that interface's methods
        // (see `find_interface_instances_method`); check them before the union
        // field rule below, which reads only fields.
        if receiver_ty.interface_instance_union_members().is_some()
            && let Some(found) = self.chain_method_lookup(receiver_ty, name, span)
        {
            return found;
        }
        if self.is_composite_callable_member(receiver_ty, &name.name)
            && let Some(method) = self.chain_method_lookup(receiver_ty, name, span)
        {
            return method;
        }
        match receiver_ty.peel() {
            // An object literal carries the prelude `Object` interface's members
            // (`toJson`, …) beside its own fields, so a miss on the field map is
            // not yet a miss on the receiver.
            Type::Object { fields, .. } => {
                if let Some(f) = fields.get(&name.name) {
                    let ty = if f.optional {
                        Type::union(vec![f.ty.clone(), Type::Undefined])
                    } else {
                        f.ty.clone()
                    };
                    return ChainField::plain(ty);
                }
                if let Some(index) = self.resolver().index_for_name(receiver_ty, &name.name) {
                    self.note_missable_read();
                    return ChainField::plain(index.read_ty());
                }
                if let Some(found) = self.chain_method_lookup(receiver_ty, name, span) {
                    return found;
                }
                self.report_missing_object_field(span, receiver_ty, &name.name);
                ChainField::plain(Type::Error)
            }
            // A hybrid reads its properties from its object members.
            Type::Intersection(_) if assignable::is_hybrid(receiver_ty) => {
                let field = assignable::hybrid_parts(receiver_ty)
                    .and_then(|(_, mut fields)| fields.remove(&name.name));
                let Some(f) = field else {
                    self.report_missing_object_field(span, receiver_ty, &name.name);
                    return ChainField::plain(Type::Error);
                };
                ChainField::plain(f.read_ty())
            }
            Type::Error => ChainField::plain(Type::Error),
            Type::Unknown => ChainField::plain(Type::Unknown),
            // A union reads the same way it does off a chain; `union_field_read_ty`
            // owns the rule, and this arm exists so `u?.v` and `u.v` agree. A
            // chain receiver is not checked for fresh literals, so
            // `(o || {})?.a` still rejects a field the literal lacks.
            Type::Union(members)
                if members
                    .iter()
                    .all(|member| self.can_read_union_field(member, &name.name)) =>
            {
                let ty = self.union_field_read_ty(
                    span,
                    receiver_path,
                    receiver_ty,
                    members,
                    &name.name,
                    &[],
                );
                ChainField::plain(ty)
            }
            // Class receivers resolve against the class field map before the
            // interface/method attempts below — `lookup_interface_property`
            // rejects a class outright and `find_method` only covers methods,
            // so without this a `?.` on a class field reports it as missing.
            // Same authority as `infer_property_access`, so the same fields are
            // visible (inherited, generic-substituted, module-scoped privacy).
            Type::ClassRef { mangled, args, .. } => {
                let mangled = mangled.clone();
                let class_args = args.clone();
                if let Some(read_ty) = self.class_field_read_ty(&mangled, &class_args, name) {
                    return ChainField::plain(read_ty);
                }
                // Statics after instance members, for the reason
                // `infer_property_access`'s `ClassRef` arm spells out.
                if let Some(found) = self.chain_method_lookup(receiver_ty, name, span) {
                    return found;
                }
                if self.report_static_on_instance(receiver_ty, &mangled, name) {
                    return ChainField::plain(Type::Error);
                }
                self.report_missing_field(span, receiver_ty, &name.name);
                ChainField::plain(Type::Error)
            }
            // interface receivers — mirror
            // `InterfacePropertyAccess`'s `find_property` lookup. Returns
            // the iface mangled name so the chain part lifts to
            // `InterfaceProperty`. If the name doesn't resolve as a
            // property, try `find_method` so chains like `s?.toUpperCase()`
            // get a function-typed `InterfaceProperty` step that
            // [`infer_chain_part`]'s `Call` branch can lift to
            // `MethodCall`.
            _ => {
                if let Some((prop_sig, bindings, iface_mangled, dispatch)) =
                    self.lookup_interface_property(receiver_ty, &name.name)
                {
                    let resolved_ty = if bindings.is_empty() {
                        prop_sig.ty
                    } else {
                        super::generic::substitute_or_record(
                            &prop_sig.ty,
                            &bindings,
                            &self.type_limits,
                        )
                    };
                    if dispatch == crate::Dispatch::VTable {
                        let read_ty = if prop_sig.optional {
                            Type::union(vec![resolved_ty, Type::Undefined])
                        } else {
                            resolved_ty
                        };
                        return ChainField::plain(read_ty);
                    }
                    return ChainField::property(resolved_ty, iface_mangled);
                }
                if let Some(found) = self.chain_method_lookup(receiver_ty, name, span) {
                    return found;
                }
                if let Some(index) = self.resolver().index_for_name(receiver_ty, &name.name) {
                    self.note_missable_read();
                    return ChainField::plain(index.read_ty());
                }
                self.report_missing_field(span, receiver_ty, &name.name);
                ChainField::plain(Type::Error)
            }
        }
    }

    fn is_composite_callable_member(&self, receiver: &Type, member: &str) -> bool {
        let Some((mangled, _, name, _)) = receiver.interface_routing() else {
            return false;
        };
        matches!(self.resolver().lookup(&mangled, name).map(|symbol| &symbol.kind), Some(crate::TypeKind::Interface { methods, properties, .. }) if methods.contains_key(member) && properties.contains_key(member))
    }

    /// The name resolved as a method on `receiver_ty`, in the form a chain step
    /// takes. Every receiver kind tries this after its own member map, so a
    /// method never reports as a missing field.
    fn chain_method_lookup(
        &mut self,
        receiver_ty: &Type,
        name: &Ident,
        span: Span,
    ) -> Option<ChainField> {
        let (method_sig, bindings, iface_mangled, _dispatch) =
            self.find_method(receiver_ty, &name.name)?;
        Some(self.chain_method_field(
            receiver_ty,
            method_sig,
            &bindings,
            iface_mangled,
            name,
            span,
        ))
    }

    /// A step whose path a guard has already narrowed yields the narrowed type,
    /// admitting what the same `receiver.field` admits outside a chain. Rewrites
    /// the step in place so the next step's receiver follows. `result_path` is
    /// the path *including* this step — the referent being read.
    ///
    /// The two paths can still disagree on the *value*: outside a chain the read
    /// is rewritten to the guard's shadow local, while a step re-reads the slot.
    /// Where a narrowing has gone stale — a call, a loop back edge — the shadow
    /// holds what the guard saw and the step sees what is there now.
    ///
    /// A method step is skipped: its function type is not something the narrowing
    /// store keys, and rewriting it would strand the `Call` step that consumes it.
    ///
    /// Literal index steps consume the same path narrowing as ordinary element
    /// reads. Computed indices have no reference path and remain conservative.
    ///
    /// A step a `!` follows (`asserted`) keeps its declared type where a guard
    /// left it only `null` or `undefined`, as a reference under `!` does
    /// outside a chain.
    fn narrow_step_result(
        &self,
        result_path: Option<&super::narrowing::ReferencePath>,
        pending_method: &Option<ChainMethod>,
        asserted: bool,
        part: &mut TypedChainPart,
        step_ty: Type,
    ) -> Type {
        if pending_method.is_some() {
            return step_ty;
        }
        let Some(view) = result_path.and_then(|p| self.lookup_narrowed_view(p)) else {
            return step_ty;
        };
        if asserted && is_nullish_only(&view.narrowed_ty) {
            return step_ty;
        }
        let narrowed = view.narrowed_ty.clone();
        part.set_result_ty(narrowed.clone());
        narrowed
    }

    /// Extends the chain's reference path by one step, keying the field-path
    /// narrowings a step may read at.
    ///
    /// A call has no path form at all, and a computed index has none we can key
    /// a narrowing on; both drop the path, so the steps after them read their
    /// declared types. A literal index extends the path.
    ///
    /// `!` steps never reach here; [`infer_chain_steps`] handles them before it
    /// dispatches. Its arm records the rule the exhaustive match needs anyway:
    /// `!` asserts the referent, it does not move to a new one.
    fn extend_chain_path(
        &self,
        path: Option<super::narrowing::ReferencePath>,
        part: &TypedChainPart,
    ) -> Result<Option<super::narrowing::ReferencePath>, crate::compiler_error::CompilerFailure>
    {
        let Some(mut path) = path else {
            return Ok(None);
        };
        Ok(match part {
            TypedChainPart::Field { name, .. } | TypedChainPart::InterfaceProperty { name, .. } => {
                path.chain
                    .push(super::narrowing::PathElem::Field(name.name.clone()));
                Some(path)
            }
            TypedChainPart::Index { idx, .. } => {
                let Some(element) = self.index_path_elem(*idx)? else {
                    return Ok(None);
                };
                path.chain.push(element);
                Some(path)
            }
            TypedChainPart::NonNull { .. } | TypedChainPart::Constraint { .. } => Some(path),
            TypedChainPart::Call { .. } | TypedChainPart::MethodCall { .. } => None,
        })
    }

    /// A method resolved in chain position: its function type plus the owner's
    /// mangled name, so [`infer_chain_part`]'s `Call` branch can lift the step
    /// to a `MethodCall`, plus the substituted signature so that branch can
    /// bind the call's arguments to it.
    ///
    /// A method with method-level generics gets an `Error` field type and no
    /// owner, and carries its `ChainMethod` anyway: which diagnostic it earns
    /// depends on whether a `Call` follows, which only the driver knows. A bare
    /// reference is permanently illegal and takes
    /// [`reject_chain_method_reference`]; the call form is the one that is
    /// merely unimplemented, and the `Call` branch reports it.
    fn chain_method_field(
        &mut self,
        receiver_ty: &Type,
        method_sig: crate::MethodSig,
        bindings: &std::collections::BTreeMap<String, Type>,
        owner_mangled: crate::MangledName,
        name: &Ident,
        span: Span,
    ) -> ChainField {
        let params: Vec<crate::Param> = method_sig
            .params
            .iter()
            .map(|p| crate::Param {
                ty: super::generic::substitute_or_record(&p.ty, bindings, &self.type_limits),
                ..p.clone()
            })
            .collect();
        // The `Error` field type is load-bearing beyond poisoning the step: it
        // also keeps the `Call` branch off the `InterfaceProperty` lift, which
        // cannot represent an un-bound method-level generic.
        let (ty, iface) = if method_sig.generics.is_empty() {
            let ret =
                super::generic::substitute_or_record(&method_sig.ret, bindings, &self.type_limits);
            let has_rest = params.last().is_some_and(|p| p.rest);
            let fn_ty = Type::Function {
                generics: Default::default(),
                params: params.iter().map(callable_parameter_type).collect(),
                ret: Box::new(ret),
                predicate: None,
                has_rest,
                optional: crate::package_declaration::optional_parameter_count(&params),
            };
            (fn_ty, Some(owner_mangled))
        } else {
            (Type::Error, None)
        };
        ChainField {
            ty,
            iface,
            method: Some(ChainMethod {
                receiver_ty: receiver_ty.clone(),
                sig: method_sig,
                params,
                name: name.name.clone(),
                span,
            }),
        }
    }

    /// Whether `x as T` would compile for an `x` of type `source`, asked exactly
    /// as [`infer_as`](Self::infer_as) asks it — so a diagnostic offering a cast
    /// can neither name a target the cast rejects nor withhold one it accepts.
    ///
    /// Both halves matter. A proven upcast emits no runtime test, so it does not
    /// need a runtime-verifiable target: a method-bearing or recursive interface
    /// is an illegal *check* target and still a legal cast from a source already
    /// assignable to it. Otherwise the target is reduced to its structural shape
    /// and put to the same predicate `infer_as` uses.
    pub(super) fn is_legal_cast_target(&self, source: &Type, target: &Type) -> bool {
        let shape = self.reduce_cast_target(target);
        if super::assignable::assignable(source, target, self.resolver())
            || super::assignable::assignable(source, &shape, self.resolver())
        {
            return true;
        }
        unsupported_cast_target_reason(&shape, self.resolver(), &mut Vec::new()).is_none()
    }

    /// A call of `callee`, a value of a generic function type: its type
    /// arguments are inferred as a generic function's, then bound for the
    /// call.
    fn infer_generic_value_call(
        &mut self,
        name: Ident,
        callee: ExprId,
        signature: MethodSig,
        call: CallSiteArgs<'_>,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        self.infer_generic_call(
            name,
            signature.generics,
            signature.params,
            signature.ret,
            crate::mangle::prelude("@value"),
            signature.predicate,
            call.type_args,
            call.args,
            call.expected,
            call.span,
            super::generic::GenericCallee::Value(callee),
        )
    }

    /// Reports a call of a value of a generic function type in an optional
    /// chain, and returns the part to continue with: the chain doesn't infer
    /// the call's type arguments, so the closure would run without them. The
    /// arguments are still inferred, as for other rejected chain calls.
    fn reject_generic_chain_call(
        &mut self,
        callee_ty: &Type,
        args: &[ExprId],
        optional: bool,
        span: Span,
    ) -> Result<Option<(TypedChainPart, Type)>, CompilerFailure> {
        if !super::narrowing::strip_nullish(callee_ty).is_generic_function() {
            return Ok(None);
        }
        self.error_with_help(
            span,
            format!(
                "a call of the generic function `{callee_ty}` in an optional chain is not \
                 supported yet"
            ),
            vec![
                "narrow first and call it outside the chain: `if (o !== undefined) { o.f(x); }`"
                    .into(),
            ],
        );
        self.rejected_chain_call(args, optional, span).map(Some)
    }

    /// The part a rejected call in an optional chain continues with: its
    /// arguments inferred, its result an error.
    fn rejected_chain_call(
        &mut self,
        args: &[ExprId],
        optional: bool,
        span: Span,
    ) -> Result<(TypedChainPart, Type), CompilerFailure> {
        let args = args
            .iter()
            .map(|arg| self.infer_expr(*arg, None).map(|(id, _)| id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((
            TypedChainPart::Call {
                args,
                optional,
                result_ty: Type::Error,
                union_signature: None,
                span,
            },
            Type::Error,
        ))
    }

    /// typecheck `x as T`. Resolves the target, infers the operand, validates the static
    /// relationship, and decides the runtime check:
    ///
    /// - Relatedness: one assignable direction must hold, also considering the source
    ///   with literals widened as TypeScript does. Interfaces use their structural shape.
    /// - `as` is the language's runtime-validation boundary. When the source is **not** a
    ///   static subtype of the target (`unknown`, downcasts), emit a deep structural check
    ///   (`Cast.check = Some(shape)`); codegen verifies fields/elements/literals and throws
    ///   on mismatch. A statically-proven upcast carries `check = None` (repr-only narrow).
    ///
    /// `check`'s shape has all interfaces reduced to their structural data form, so codegen
    /// walks plain object/array/primitive types and never needs interface knowledge.
    fn infer_as(
        &mut self,
        inner: ExprId,
        ty: TypeAnnotation,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let target_ty = self.resolve_type_in_flow(&ty)?;
        // An empty `[]` has no element type of its own, so it takes the target's
        // array element type, as under an annotation, also as a ternary branch or
        // nested in an array literal. Other operands infer unhinted: a hint is
        // enforced (an object literal rejects fields the target lacks), while a
        // cast only needs one type assignable to the other.
        let operand_hint = if holds_empty_array_literal(self.ast, inner)? {
            empty_array_cast_hint(&target_ty)
        } else {
            if let Some(function) = function_literal(self.ast, inner)? {
                // A function literal's unannotated parameters have no type until
                // a context gives one, and tsc takes the target as that context.
                let function_span = self
                    .ast
                    .try_expr(function)
                    .map_err(super::arena_failure)?
                    .span;
                self.cast_operand = Some((function_span, target_ty.clone()));
            }
            None
        };
        let (inner_id, inner_ty) = self.infer_expr(inner, operand_hint)?;
        // A generic function value cast to a non-generic function type it
        // fits is instantiated there, as at any other conversion.
        if let Some((type_args, target)) = self.instantiation(&inner_ty, &target_ty, span)? {
            for argument in &type_args {
                self.record_runtime_type_test(argument)?;
            }
            return Ok((
                TypedExprKind::InstantiateFunction {
                    value: inner_id,
                    type_args,
                },
                target,
            ));
        }
        // Error escape — already in error state; produce a Cast so
        // downstream passes see a sensible node, but don't emit more
        // diagnostics on top.
        if matches!(target_ty.peel(), Type::Error) || matches!(inner_ty.peel(), Type::Error) {
            return Ok((
                TypedExprKind::Cast {
                    value: inner_id,
                    target_ty: target_ty.clone(),
                    check: None,
                },
                target_ty,
            ));
        }
        // Relate against both `target_ty` (so callable sub-interfaces and functions
        // satisfy weak/callable interface targets) and its reduced structural data shape
        // (so `unknown` and plain-object sources relate to data-only interfaces).
        let shape = self.reduce_cast_target(&target_ty);
        let widened_inner = widen_assertion_source(&inner_ty);
        let inner_to_target = assignable(&inner_ty, &target_ty, self.resolver())
            || assignable(&inner_ty, &shape, self.resolver());
        let target_to_inner = assignable(&target_ty, &inner_ty, self.resolver())
            || assignable(&shape, &inner_ty, self.resolver());
        let target_to_widened = assignable(&target_ty, &widened_inner, self.resolver())
            || assignable(&shape, &widened_inner, self.resolver());
        if !inner_to_target
            && !target_to_inner
            && !target_to_widened
            && !self.union_members_overlap(&inner_ty, &target_ty)
            && !self.union_members_overlap(&inner_ty, &shape)
        {
            let blockers = optional_vs_required_blockers(&inner_ty, &shape, self.resolver());
            if let Some(first) = blockers.first() {
                let (subj, verb) = if blockers.len() == 1 {
                    ("field", "is")
                } else {
                    ("fields", "are")
                };
                let list = blockers
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.error_with_help(
                    span,
                    format!(
                        "cannot cast `{inner_ty}` to `{target_ty}`: {subj} {list} {verb} \
                         optional on the source but required on the target"
                    ),
                    vec![format!(
                        "you don't need a cast — use the value directly and narrow the \
                         optional field before access, e.g. `if (x.{first} !== null)` or \
                         `x.{first}!`"
                    )],
                );
                return Ok((TypedExprKind::Null, Type::Error));
            }
            self.error_with_help(
                span,
                ts::conversion_may_be_a_mistake(&inner_ty, &target_ty),
                vec![format!(
                    "re-check the target — a typed value is usually usable directly. For a \
                     deliberate dynamic reinterpretation, cast through `unknown`: \
                     `x as unknown as {target_ty}`"
                )],
            );
            return Ok((TypedExprKind::Null, Type::Error));
        }
        let inner_id = self.as_object_for(inner_id, &inner_ty, Some(&target_ty), span)?;
        // Deep check only when the source isn't a proven subtype of the target.
        // A proven upcast emits no runtime test, so it doesn't need the target
        // to be runtime-verifiable — `m as Map<K, V>` on an `m` that already is
        // one must compile even though a `Map` can't be structurally checked.
        let check = if inner_to_target {
            None
        } else {
            let shape = match self.as_check_shape(&target_ty) {
                Ok(shape) => shape,
                Err(reason) => {
                    let (message, help) = if reason == HOST_BACKED_TARGET {
                        (
                            format!("`as` can't produce a `{target_ty}`: {reason}"),
                            HOST_BACKED_HELP,
                        )
                    } else {
                        (
                            format!("`as` to `{target_ty}` is not yet supported: {reason}"),
                            "supported targets: primitives (`number`, `string`, `boolean`, \
                         `null`), `bigint`, arrays, tuples, `Uint8Array`, object shapes \
                         (`{ a: T }`), interfaces, closures, `unknown`, and unions of these",
                        )
                    };
                    self.error_with_help(span, message, vec![help.to_string()]);
                    return Ok((TypedExprKind::Null, Type::Error));
                }
            };
            self.record_runtime_type_test(&shape)?;
            Some(Box::new(shape))
        };
        Ok((
            TypedExprKind::Cast {
                value: inner_id,
                target_ty: target_ty.clone(),
                check,
            },
            target_ty,
        ))
    }

    /// Whether some member of `source` and some member of `target` pass one of the
    /// assertion directions [`infer_as`](Self::infer_as) asks of the whole types.
    /// This is tsc's comparability for a union on either side, at the top level
    /// only (a union inside a field or an element still needs a whole-type match):
    /// `str as S[] | S` is accepted for `type S = "a" | "b"` because `string`
    /// overlaps `S`, and `(number | boolean) as string | number` because `number`
    /// overlaps `number`.
    fn union_members_overlap(&self, source: &Type, target: &Type) -> bool {
        if !matches!(source.peel(), Type::Union(_)) && !matches!(target.peel(), Type::Union(_)) {
            return false;
        }
        // An already-reported error inside the source (an empty `[]` with no
        // element type) relates to anything, so it can't show an overlap.
        if has_error_component(source) {
            return false;
        }
        let resolver = self.resolver();
        let target_members = narrowing::union_members(target);
        narrowing::union_members(source)
            .into_iter()
            .any(|source_member| {
                let widened = widen_assertion_source(source_member);
                target_members.iter().any(|target_member| {
                    assignable(source_member, target_member, resolver)
                        || assignable(target_member, source_member, resolver)
                        || assignable(target_member, &widened, resolver)
                })
            })
    }

    /// `x instanceof Foo` — a runtime class test. `Foo` must name a class (interfaces aren't
    /// runtime types in v1), and `x`'s static type must be related to `Foo` by subtyping in
    /// either direction; an unrelated pair is an always-false test and a hard error. Lowers
    /// to the nominal vtable-identity walk (`emit_nominal_instance_test`) — shape can't
    /// carry the answer, same-shape classes canonicalize together — and feeds the
    /// narrowing engine.
    fn infer_instanceof(
        &mut self,
        value: ExprId,
        ty: TypeAnnotation,
        span: Span,
    ) -> Result<(TypedExprKind, Type), CompilerFailure> {
        let class_ty = match self.report_non_class_test(&ty) {
            true => Type::Error,
            false => self.resolve_runtime_class_test(&ty)?,
        };
        let (value_id, value_ty) = self.infer_expr(value, None)?;

        // Already in an error state (unknown type name or bad operand) — produce a node so
        // downstream passes stay happy, but don't pile on diagnostics.
        if matches!(class_ty.peel(), Type::Error) || matches!(value_ty.peel(), Type::Error) {
            return Ok((
                TypedExprKind::InstanceOf {
                    value: value_id,
                    class: class_ty,
                },
                Type::Boolean,
            ));
        }

        // `Uint8Array` keeps its own type variant rather than becoming a class
        // the way Map/Set did — the variant carries byte-array semantics across
        // a dozen typechecker sites. It still tests soundly: `$Uint8Array` is
        // canonically unique, so codegen reaches it with the structural
        // `ref.test` that `is`/`as` already use.
        if !matches!(class_ty.peel(), Type::ClassRef { .. } | Type::Uint8Array) {
            let sentence = match class_ty.peel() {
                // TypeScript has constructors of these names.
                Type::InterfaceRef { name, mangled, .. }
                    if crate::mangle::is_builtin(mangled) && name != "Console" =>
                {
                    None
                }
                Type::InterfaceRef { .. } | Type::Object { .. } => Some(
                    self.short_source(ty.span)
                        .map_or_else(ts::instanceof_right_type, ts::type_used_as_value),
                ),
                _ => Some(ts::instanceof_right_type()),
            };
            self.error_with_fact(
                ty.span,
                sentence,
                format!(
                    "`instanceof` requires a class on the right-hand side, but `{class_ty}` is \
                     not a class",
                ),
                vec!["interfaces aren't runtime types in v1 — test against a class".to_string()],
            );
            return Ok((
                TypedExprKind::InstanceOf {
                    value: value_id,
                    class: Type::Error,
                },
                Type::Boolean,
            ));
        }

        let class_ty = self.refine_class_test_target(&class_ty, &value_ty);
        // Relatedness is per-member on both sides: `x: Box<number> | string`
        // can still be a `Sub<number>`, and the test may narrow to any of
        // several instantiations. Requiring every pairing would wrongly call
        // that always-false.
        //
        // A target parameter the operand didn't determine probes as a
        // wildcard rather than as `unknown`: `Shaped` (an interface) can hold
        // some `Box<T>`, and `unknown` would compare against the interface's
        // concrete member types and say otherwise. A genuinely impossible
        // pair — `Box<number>` against `StrBox extends Box<string>` — has no
        // undetermined parameters and is still caught.
        let probes: Vec<Type> = class_members(&class_ty)
            .iter()
            .map(wildcard_undetermined_args)
            .collect();
        let related = class_members(&value_ty).iter().any(|m| {
            probes
                .iter()
                .any(|t| assignable(m, t, self.resolver()) || assignable(t, m, self.resolver()))
        });
        if !related && !super::narrowing::has_erased_member(&value_ty) {
            self.error_with_help(
                span,
                if is_primitive(&value_ty)
                    || super::literal_freshness::is_primitive_union(&value_ty)
                {
                    ts::instanceof_left_type()
                } else {
                    format!(
                        "`{value_ty} instanceof {class_ty}` is always false: the types are not \
                         related"
                    )
                },
                vec![format!(
                    "`{value_ty}` can never be an instance of `{class_ty}` — widen to \
                     `unknown` first if a dynamic test is intended",
                )],
            );
            return Ok((
                TypedExprKind::InstanceOf {
                    value: value_id,
                    class: Type::Error,
                },
                Type::Boolean,
            ));
        }

        Ok((
            TypedExprKind::InstanceOf {
                value: value_id,
                class: class_ty,
            },
            Type::Boolean,
        ))
    }

    /// Resolve an annotation used as a **runtime class test** — the RHS of
    /// `instanceof`, or a `catch` clause's type. The runtime check is the
    /// nominal vtable-identity walk, which cannot see type arguments, so a
    /// generic class is written bare and narrows at `unknown` args (the
    /// `Array.isArray` precedent).
    ///
    /// Explicit arguments are rejected however they are spelled: directly,
    /// through a namespace, or behind an alias. Accepting them would narrow a
    /// value to an instantiation the test never checked.
    /// A class test names a class, which is a value, so lowering leaves a
    /// local interface or alias there under its source name: a class of the
    /// name wins. With no type of the name at module level, the local type in
    /// scope is what the name means, renamed to its key.
    fn local_class_test_target(&self, ty: &TypeAnnotation) -> Option<TypeAnnotation> {
        let crate::TypeAnnotationKind::Name { name, args } = &ty.kind else {
            return None;
        };
        if self.lookup_named_type(&name.name).is_some() {
            return None;
        }
        let key = self.local_type_in_scope(name)?;
        // The pass passes a local type its lifted parameters, the leading ones
        // of its declaration, by their own names.
        let generics = match &self.lookup_named_type(key)?.kind {
            crate::TypeKind::Interface { generics, .. }
            | crate::TypeKind::Alias { generics, .. } => generics.clone(),
            _ => Default::default(),
        };
        let written = crate::lower_local_types::written_type_args(key, &generics).len();
        let lifted = generics.len().saturating_sub(written);
        let lifted_args = generics.iter().take(lifted).map(|param| TypeAnnotation {
            kind: crate::TypeAnnotationKind::Name {
                name: crate::Ident {
                    name: param.clone(),
                    span: name.span,
                },
                args: Vec::new(),
            },
            span: name.span,
        });
        Some(TypeAnnotation {
            kind: crate::TypeAnnotationKind::Name {
                name: crate::Ident {
                    name: key.to_string(),
                    span: name.span,
                },
                args: lifted_args.chain(args.iter().cloned()).collect(),
            },
            span: ty.span,
        })
    }

    /// Report an `instanceof` against `Array` or against a value, such as a
    /// function, which TypeScript takes as a constructor.
    fn report_non_class_test(&mut self, ty: &TypeAnnotation) -> bool {
        let (name, sentence, repair) = if let Some(name) = self.value_only_name(ty) {
            let is_function = self
                .lookup_value_type(name)
                .is_none_or(|ty| matches!(ty.peel(), Type::Function { .. }));
            (
                name,
                (!is_function).then(ts::instanceof_right_type),
                "test against a class".to_string(),
            )
        } else if let crate::TypeAnnotationKind::Name { name, args } = &ty.kind
            && name.name == "Array"
            && args.is_empty()
        {
            (
                "Array",
                None,
                "test an array with `Array.isArray(x)`".to_string(),
            )
        } else {
            return false;
        };
        let fact = format!(
            "`instanceof` requires a class on the right-hand side, but `{name}` is not a class"
        );
        self.error_with_fact(ty.span, sentence, fact, vec![repair]);
        true
    }

    pub(super) fn resolve_runtime_class_test(
        &mut self,
        ty: &TypeAnnotation,
    ) -> Result<Type, CompilerFailure> {
        let local_target = self.local_class_test_target(ty);
        let ty = local_target.as_ref().unwrap_or(ty);
        // The bare form is resolved first because `resolve_class_reference`
        // would reject its arity before this function saw it.
        if let Some((package, name, mangled, arity)) = self.bare_generic_class_target(ty) {
            return Ok(Type::class_ref(
                package,
                name,
                mangled,
                vec![Type::Unknown; arity],
            ));
        }
        let resolved = self.resolve_type(ty)?;
        let Type::ClassRef { args, .. } = resolved.peel() else {
            return Ok(resolved);
        };
        if args.iter().all(|a| matches!(a, Type::Unknown)) {
            return Ok(resolved);
        }
        // Report the spelling the source used — the class's own name may not
        // even be in scope here (`ns.Box`), and behind an alias it never
        // appears on the line at all.
        let Type::ClassRef { name, .. } = resolved.peel() else {
            return Ok(resolved);
        };
        let class_name = name.clone();
        let spelled = self
            .annotation_type_name(ty)
            .unwrap_or_else(|| class_name.clone());
        // `ns.Box` is already the testable spelling; an alias is not, so point
        // at the class it names.
        let bare = if spelled == class_name || spelled.ends_with(&format!(".{class_name}")) {
            spelled.clone()
        } else {
            class_name
        };
        let erased = args
            .iter()
            .map(|_| "unknown")
            .collect::<Vec<_>>()
            .join(", ");
        let help = if bare == spelled {
            format!(
                "type arguments are erased at runtime — test the class itself: \
                 `{bare}` (the value narrows to `{bare}<{erased}>`)"
            )
        } else {
            format!(
                "`{spelled}` names one instantiation, and type arguments are erased at \
                 runtime — test the class itself: `{bare}` (the value narrows to \
                 `{bare}<{erased}>`)"
            )
        };
        self.error_with_help(
            ty.span,
            ts::instanceof_instantiation_expression(),
            vec![
                format!("`{spelled}` cannot be tested at a specific instantiation"),
                help,
            ],
        );
        Ok(Type::Error)
    }

    /// Bind a runtime class test's erased type arguments from the operand.
    ///
    /// `x instanceof Sub` resolves `Sub` at `unknown` args because the runtime
    /// walk carries none. When `x` is already a `Box<number>` and `Sub<T>`
    /// extends `Box<T>`, though, a successful test proves `Sub<number>` — so
    /// solve the target's parameters against the operand rather than narrowing
    /// to an unrelated `Sub<unknown>`, which relates to nothing and drops the
    /// narrowing entirely.
    fn refine_class_test_target(&self, target: &Type, operand: &Type) -> Type {
        let Type::ClassRef { args, .. } = target.peel() else {
            return target.clone();
        };
        if args.is_empty() || !args.iter().all(|a| matches!(a, Type::Unknown)) {
            return target.clone();
        }
        // Only refine when every union member the target could descend from
        // agrees on the instantiation. Picking one of several would claim
        // something the runtime tag never proved — and because same-shape
        // classes canonicalize to one WasmGC type, reading a value at the
        // wrong type would not even trap. Disagreement leaves the arguments
        // erased, which stays sound and narrows to `unknown` members.
        let members = class_members(operand);
        let refined: Vec<Type> = members
            .iter()
            .filter_map(|m| self.solve_class_test_target(target, m))
            .collect();
        match refined.split_first() {
            Some((first, rest)) if rest.iter().all(|r| r == first) => first.clone(),
            _ => target.clone(),
        }
    }

    /// Solve `target`'s type parameters so that its `extends` chain reaches
    /// `operand`'s class at `operand`'s arguments. `None` when `operand` is not
    /// a class the target descends from.
    fn solve_class_test_target(&self, target: &Type, operand: &Type) -> Option<Type> {
        use crate::typechecker::type_param_substitution::TypeParamSubstitution;

        let Type::ClassRef {
            mangled: target_mangled,
            package,
            name,
            ..
        } = target.peel()
        else {
            return None;
        };
        let Type::ClassRef {
            mangled: operand_mangled,
            args: operand_args,
            ..
        } = operand.peel()
        else {
            return None;
        };
        let crate::TypeKind::Class { generics, .. } = &self
            .lookup_structural_type(target_mangled, name)
            .map(|s| &s.kind)?
        else {
            return None;
        };
        let identity: Vec<Type> = generics.iter().map(|g| Type::TypeVar(g.clone())).collect();
        // The args the target's own parameters take on where its chain reaches
        // the operand's class — `[T]` for `Sub<T> extends Box<T>`.
        let at_operand =
            self.resolver()
                .class_args_at_ancestor(target_mangled, &identity, operand_mangled)?;
        let mut sub = TypeParamSubstitution::new();
        for (from_target, actual) in at_operand.iter().zip(operand_args) {
            let _ = sub.unify(from_target, actual, self.resolver());
        }
        let solved: Vec<Type> = identity
            .iter()
            .map(|t| {
                let applied = sub.apply_or_record(t, &self.type_limits);
                // A parameter the operand doesn't constrain stays erased.
                if type_contains_type_var(&applied) {
                    Type::Unknown
                } else {
                    applied
                }
            })
            .collect();
        Some(Type::class_ref(
            package.clone(),
            name.clone(),
            target_mangled.clone(),
            solved,
        ))
    }

    /// How the source spelled a type annotation's name: `Box`, or the dotted
    /// `ns.Box`. Type arguments are a separate part of the annotation and are
    /// not included.
    pub(super) fn annotation_type_name(&self, annot: &TypeAnnotation) -> Option<String> {
        match &annot.kind {
            crate::TypeAnnotationKind::Name { name, .. } => Some(name.name.clone()),
            crate::TypeAnnotationKind::Qualified { path, .. } => Some(
                path.iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<&str>>()
                    .join("."),
            ),
            _ => None,
        }
    }

    /// A bare (argument-less) mention of a generic class, spelled either
    /// directly or through a namespace import. `None` for anything else,
    /// including an alias — an alias names an instantiation, so it must go
    /// through the normal resolver and be rejected there.
    fn bare_generic_class_target(
        &mut self,
        ty: &TypeAnnotation,
    ) -> Option<(crate::Package, String, crate::MangledName, usize)> {
        let generic_class = |sym: &crate::TypeSymbol| match &sym.kind {
            crate::TypeKind::Class { generics, .. } if !generics.is_empty() => {
                Some((sym.mangled_name.clone(), generics.len()))
            }
            _ => None,
        };
        match &ty.kind {
            crate::TypeAnnotationKind::Name { name, args } if args.is_empty() => {
                let text = name.name.clone();
                // A type parameter shadows a class of the same name, exactly as
                // it does in `resolve_type`.
                if self.lookup_body_gp(&text).is_some() || self.is_generic_in_scope(&text) {
                    return None;
                }
                let (mangled, arity) = self.lookup_named_type(&text).and_then(generic_class)?;
                let package = self.type_package(&text);
                Some((package, text, mangled, arity))
            }
            crate::TypeAnnotationKind::Qualified { path, args } if args.is_empty() => {
                let (root_name, rest) = path.split_first()?;
                let root = root_name.name.as_str();
                let ns = self.namespace_bindings.get(root)?;
                let member = rest
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<&str>>()
                    .join(".");
                let package = crate::Package(ns.members.package_name().to_string());
                let (mangled, arity) = ns.members.type_symbol(&member).and_then(generic_class)?;
                let display: String = path
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<&str>>()
                    .join(".");
                Some((package, display, mangled, arity))
            }
            _ => None,
        }
    }

    /// Recursively replace every **data-only** `InterfaceRef` in `ty` with its structural
    /// shape (`Type::Object` of the interface's properties). Method-bearing interfaces
    /// (`Map`, `Iterator`, …) are nominal — a structural check can't verify their vtable —
    /// so they stay `InterfaceRef` and relate nominally instead. Recurses through object
    /// fields, arrays, tuples, and unions. `seen` guards against recursive/mutually-recursive
    /// interfaces: a re-encountered interface is left as `InterfaceRef`.
    pub(super) fn reduce_interfaces_to_shapes(&self, ty: &Type) -> Type {
        self.reduce_interfaces(ty, false)
    }

    /// [`reduce_interfaces_to_shapes`](Self::reduce_interfaces_to_shapes) for a
    /// cast target, the shape its runtime check walks. A host-backed interface
    /// stays an `InterfaceRef`: a parsed object of its shape would pass the
    /// check and fail on the first read. That and any other leftover
    /// `InterfaceRef` is rejected by `unsupported_cast_target_reason` when a
    /// runtime check is actually needed. An alias or interface keeps its name
    /// around its reduced body, so a failed check names the type the program
    /// wrote. A member naming an interface declared after its own (`k: keyof
    /// B`) stays lazy while declarations bind, so it is evaluated here.
    fn reduce_cast_target(&self, ty: &Type) -> Type {
        let reduced = self.reduce_interfaces(ty, true);
        self.type_limits
            .type_or_error(super::utility_types::normalize(&reduced, self.resolver()))
    }

    fn reduce_interfaces(&self, ty: &Type, cast_target: bool) -> Type {
        let mut budget = self.type_limits.budget();
        self.type_limits.type_or_error(self.reduce_interfaces_rec(
            ty,
            cast_target,
            &mut Vec::new(),
            1,
            &mut budget,
        ))
    }

    /// [`reduce_interfaces_to_shapes`](Self::reduce_interfaces_to_shapes) for
    /// the node at `depth` of the result. Expanding a reference inlines the
    /// interface, so a chain of interfaces becomes a type as deep as the chain;
    /// it builds under `budget` like any substitution.
    fn reduce_interfaces_rec(
        &self,
        ty: &Type,
        cast_target: bool,
        seen: &mut Vec<String>,
        depth: u32,
        budget: &mut TypeBudget<'_>,
    ) -> Result<Type, TypeTooLarge> {
        let child = depth.saturating_add(1);
        if cast_target
            && let Type::Alias {
                mangled,
                package,
                name,
                args,
                ty: body,
            } = ty
        {
            budget.charge(depth)?;
            let body = self.reduce_interfaces_rec(body, cast_target, seen, child, budget)?;
            return Ok(named(mangled, package, name, args, body));
        }
        match ty.peel_preserving_readonly() {
            interface @ Type::InterfaceRef {
                mangled,
                package,
                name,
                args,
            } => {
                let data_shape = if seen.iter().any(|n| n == name)
                    || (cast_target
                        && (assignable::is_host_backed_interface(interface)
                            || interface.is_regexp_match_array()))
                {
                    None
                } else {
                    self.interface_data_shape(mangled, name, args)
                };
                let Some(fields) = data_shape else {
                    budget.charge_copy(ty.peel(), depth)?;
                    return Ok(ty.peel().clone());
                };
                budget.charge(depth)?;
                seen.push(name.clone());
                let reduced = fields
                    .into_iter()
                    .map(|(k, f)| {
                        Ok((
                            k,
                            crate::ObjectField {
                                ty: self.reduce_interfaces_rec(
                                    &f.ty,
                                    cast_target,
                                    seen,
                                    child,
                                    budget,
                                )?,
                                optional: f.optional,
                                readonly: f.readonly,
                                method: f.method,
                            },
                        ))
                    })
                    .collect::<Result<_, TypeTooLarge>>()?;
                let indexes = self
                    .resolver()
                    .index_signatures(ty)
                    .iter()
                    .map(|i| {
                        i.try_map_types(|value| {
                            self.reduce_interfaces_rec(value, cast_target, seen, child, budget)
                        })
                    })
                    .collect::<Result<_, TypeTooLarge>>()?;
                seen.pop();
                let (index, more_indexes) = crate::split_index_signatures(indexes);
                let shape = Type::Object {
                    more_indexes,
                    index,
                    fields: reduced,
                };
                if !cast_target {
                    return Ok(shape);
                }
                Ok(named(mangled, package, name, args, shape))
            }
            peeled @ (Type::Object { .. }
            | Type::Array(_)
            | Type::Readonly(_)
            | Type::Tuple(_)
            | Type::Union(_)) => {
                budget.charge(depth)?;
                map_children(peeled, |inner| {
                    self.reduce_interfaces_rec(inner, cast_target, seen, child, budget)
                })
            }
            other => {
                budget.charge_copy(other, depth)?;
                Ok(other.clone())
            }
        }
    }

    /// Replace every enum in a cast's runtime check with the union of its
    /// variant values: a value is one of the enum's members exactly when it
    /// equals one of them. Relatedness is decided before this, against the
    /// enum itself, because a member literal is not assignable to its enum.
    /// An alias keeps its name around its reduced body, and a whole enum
    /// names its members, so a failed check still names the written type.
    fn reduce_enums_to_members(&self, ty: &Type) -> Type {
        if let Type::Alias {
            mangled,
            package,
            name,
            args,
            ty: body,
        } = ty
        {
            let body = self.reduce_enums_to_members(body);
            return named(mangled, package, name, args, body);
        }
        let peeled = ty.peel_preserving_readonly();
        if let Some(members) = self.enum_runtime_members(peeled) {
            return match peeled {
                Type::NumberEnum {
                    mangled,
                    package,
                    name,
                    member: None,
                }
                | Type::StringEnum {
                    mangled,
                    package,
                    name,
                    member: None,
                } => named(mangled, package, name, &[], members),
                _ => members,
            };
        }
        if !matches!(
            peeled,
            Type::Object { .. }
                | Type::Array(_)
                | Type::Readonly(_)
                | Type::Tuple(_)
                | Type::Union(_)
        ) {
            return ty.clone();
        }
        crate::type_size::map_children_infallible(peeled, |inner| {
            self.reduce_enums_to_members(inner)
        })
    }

    /// regex literal inference. Runs the JS→regex-crate
    /// translator (`runtime::prelude::regex::engine::translate_js_pattern`) and the
    /// underlying `RegexBuilder::new` call at compile time so
    /// unsupported features (lookarounds, backreferences) and
    /// malformed patterns surface as `Diagnostic`s with source
    /// caret, not runtime traps — matches AGENTS.md "LLM-native
    /// errors" §1 + §3 (always show source context; name the fix).
    ///
    /// On success the type currently resolves to `Type::Error` as a
    /// placeholder; PR 4 wires the `RegExp` prelude
    /// interface and codegen lowering, at which point this returns
    /// `Type::Named("RegExp")` and a `TypedExprKind::Regex` variant.
    fn infer_regex(&mut self, source: String, flags: String, span: Span) -> (TypedExprKind, Type) {
        // validator (translator + `RegexBuilder::new`) runs
        // at compile time, so lookarounds / backreferences /
        // malformed patterns surface as `Diagnostic`s with source
        // caret + a self-contained `help:` block explaining the
        // Submilli subset and the rewrite path. Per AGENTS.md
        // "LLM-native errors" §1 + §3: the help is enough for an
        // LLM to fix the regex in one shot without any external
        // reference.
        use crate::runtime::prelude::regex::engine::TranslateError;
        match crate::runtime::prelude::regex::engine::build_regex(&source, &flags) {
            Ok(_) => (
                TypedExprKind::Regex { source, flags },
                Type::prelude_class("RegExp", Vec::new()),
            ),
            Err(e) => {
                let mut help = regex_error_help(&e);
                // `d` and `v` are flags JavaScript has and Submilli doesn't.
                let message = match &e {
                    TranslateError::InvalidFlag(flag) if !matches!(flag, 'd' | 'v') => {
                        help.insert(0, e.to_string());
                        ts::unknown_regexp_flag()
                    }
                    TranslateError::DuplicateFlag(_) => {
                        help.insert(0, e.to_string());
                        ts::duplicate_regexp_flag()
                    }
                    _ => e.to_string(),
                };
                self.error_with_help(span, message, help);
                (TypedExprKind::Null, Type::Error)
            }
        }
    }
}

/// return `Some(reason)` when `target_ty` is a cast target
/// the runtime emission can't yet discriminate against, or
/// `None` when the cast is emittable. Peels aliases. Recurses into
/// unions — every member must be supported.
/// per-variant help for regex-translation errors. Built so
/// an LLM (the primary consumer of compile diagnostics — see
/// AGENTS.md "LLM-native errors") can fix the regex in one shot
/// without any external documentation reference.
///
/// Each variant returns a multi-line `help:` block that:
/// - states the constraint
/// - gives a concrete rewrite example where one exists
/// - lists the supported feature set so the fix doesn't drift into
///   another unsupported corner
fn regex_error_help(e: &crate::runtime::prelude::regex::engine::TranslateError) -> Vec<String> {
    use crate::runtime::prelude::regex::engine::TranslateError as E;
    match e {
        E::Lookahead => vec![
            "the Submilli regex engine uses linear-time matching (Rust `regex` crate) \
             and does not support lookahead. Rewrite by capturing the following text \
             explicitly and checking it after the match — e.g. instead of \
             `\\d+(?=px)`, use `(\\d+)px` and read capture group 1."
                .to_string(),
            "supported regex features: literal characters, character classes \
             (`[a-z]`, `[^...]`), `\\d`/`\\w`/`\\s` (ASCII without `u` flag, Unicode \
             with), anchors (`^`, `$`, `\\b`), alternation (`a|b`), quantifiers \
             (`*`, `+`, `?`, `{n,m}`), non-capturing groups (`(?:...)`), named \
             capture groups (`(?<name>...)`), and flags `g`/`i`/`m`/`s`/`u`/`y`."
                .to_string(),
        ],
        E::Lookbehind => vec![
            "the Submilli regex engine uses linear-time matching (Rust `regex` crate) \
             and does not support lookbehind. Rewrite to match the prefix as part of \
             the pattern with a capture group, then use only the capture — e.g. \
             instead of `(?<=\\$)\\d+`, use `\\$(\\d+)` and read capture group 1."
                .to_string(),
            "supported regex features: literal characters, character classes \
             (`[a-z]`, `[^...]`), `\\d`/`\\w`/`\\s` (ASCII without `u` flag, Unicode \
             with), anchors (`^`, `$`, `\\b`), alternation (`a|b`), quantifiers \
             (`*`, `+`, `?`, `{n,m}`), non-capturing groups (`(?:...)`), named \
             capture groups (`(?<name>...)`), and flags `g`/`i`/`m`/`s`/`u`/`y`."
                .to_string(),
        ],
        E::Backreference => vec![
            "the Submilli regex engine does not support backreferences (`\\1`, \
             `\\k<name>`) — they would force exponential-time matching. Restructure \
             the pattern so it does not need to re-match the same captured text, or \
             do the equality check in code after running `exec` (compare \
             `m.groups[0]` with `m.groups[1]` etc.)."
                .to_string(),
            "supported regex features: literal characters, character classes, \
             `\\d`/`\\w`/`\\s`, anchors (`^`, `$`, `\\b`), alternation, quantifiers, \
             non-capturing groups (`(?:...)`), named capture groups (`(?<name>...)`), \
             and flags `g`/`i`/`m`/`s`/`u`/`y`."
                .to_string(),
        ],
        E::InvalidFlag(c) => vec![
            format!(
                "valid flags: `g` (global / stateful `lastIndex`), `i` \
                 (case-insensitive), `m` (multiline — `^`/`$` match line boundaries), \
                 `s` (dot-all — `.` matches newlines), `u` (Unicode — \
                 `\\d`/`\\w`/`\\s` are Unicode classes), `y` (sticky — anchor at \
                 `lastIndex`). `{c}` is none of these.",
            ),
            "note: Submilli does not support the ES2022 `d` (hasIndices) flag.".to_string(),
        ],
        E::DuplicateFlag(c) => vec![format!(
            "remove the duplicate `{c}` — each flag may appear at most once."
        )],
        E::InvalidPattern(_) => vec![
            "the message above is from the underlying regex engine (Rust `regex` \
             crate, linear-time). Common causes: unbalanced parens, malformed \
             quantifier, unterminated character class."
                .to_string(),
            "supported regex features: literal characters, character classes \
             (`[a-z]`, `[^...]`), `\\d`/`\\w`/`\\s` (ASCII without `u` flag, Unicode \
             with), anchors (`^`, `$`, `\\b`), alternation (`a|b`), quantifiers \
             (`*`, `+`, `?`, `{n,m}`), non-capturing groups (`(?:...)`), named \
             capture groups (`(?<name>...)`), and flags `g`/`i`/`m`/`s`/`u`/`y`. \
             Lookarounds and backreferences are NOT supported."
                .to_string(),
        ],
    }
}

/// Explains a rejected `as` whose two types are *almost* related: the source would satisfy
/// the target but for fields that are optional on the source and required on the target
/// (the common "`x as Subset`" over an MCP result with `foo?` fields). Returns those field
/// names so the diagnostic can say "narrow, don't cast". Empty when optionality isn't the
/// sole blocker — a missing field or an incompatible field type makes the two genuinely
/// unrelated, and the generic message applies. Peels matching array layers so `T[] as U[]`
/// is judged by its element types.
fn optional_vs_required_blockers(
    source: &Type,
    target: &Type,
    types: super::assignable::TypeResolver,
) -> Vec<String> {
    // A cast target keeps its alias and interface names around each shape.
    let (mut s, mut t) = (source, target.peel());
    while let (Type::Array(se), Type::Array(te)) = (s, t) {
        s = &**se;
        t = te.peel();
    }
    let (
        Type::Object {
            fields: s_fields, ..
        },
        Type::Object {
            fields: t_fields, ..
        },
    ) = (s, t)
    else {
        return Vec::new();
    };
    let mut blockers = Vec::new();
    for (name, t_field) in t_fields {
        let Some(s_field) = s_fields.get(name) else {
            return Vec::new();
        };
        if !assignable(&s_field.ty, &t_field.ty, types) {
            return Vec::new();
        }
        if s_field.optional && !t_field.optional {
            blockers.push(name.clone());
        }
    }
    blockers
}

/// `body` under the name of the alias, interface or enum the program wrote, so
/// a failed cast check names that type rather than its reduced shape.
fn named(
    mangled: &crate::MangledName,
    package: &crate::Package,
    name: &str,
    args: &[Type],
    body: Type,
) -> Type {
    Type::alias_ty(
        package.clone(),
        name,
        mangled.clone(),
        args.to_vec(),
        Box::new(body),
    )
}

/// Why a cast target holding a host-backed interface such as `http.Response` is
/// rejected: `as` would have to accept an object of its shape, and reads of one
/// need the host's backing struct.
const HOST_BACKED_TARGET: &str = "only the standard library builds values of a host-backed \
     interface, and an object of the same shape can't stand in for one";

/// What to do instead of checking a value against a host-backed interface.
const HOST_BACKED_HELP: &str = "keep the value the standard-library function returned, narrowing \
     a `T | null` with `!` or an `if` check; for data you parse, store or ask a model for, \
     declare an interface with the fields you need";

/// The help for a cast gate that rejected its target for `reason`: `general`,
/// unless the target holds a host-backed interface, which no check produces.
fn cast_gate_help(reason: &str, general: String) -> Vec<String> {
    if reason == HOST_BACKED_TARGET {
        vec![HOST_BACKED_HELP.to_string()]
    } else {
        vec![general]
    }
}

/// Recurses the cast-target shape from [`Inferer::reduce_cast_target`] so the
/// compile-time gate matches exactly what `emit_structural_test` can verify at
/// runtime. A leftover `InterfaceRef` here is one that reduction keeps: a
/// host-backed interface, which no cast can produce, or one it could not
/// expand, method-bearing (nominal) or recursive/mutually-recursive.
fn unsupported_cast_target_reason(
    target_ty: &Type,
    types: super::assignable::TypeResolver,
    seen: &mut Vec<Type>,
) -> Option<&'static str> {
    // `Uppercase<string>` is a `string` the mapping leaves unchanged, a set no
    // run-time string test describes.
    if super::utility_types::symbolic_chain(target_ty).is_some() {
        return Some("string mapping types have no run-time check");
    }
    let peeled = target_ty.peel();
    match peeled {
        Type::TemplateLiteral { .. } => None,
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Uint8Array
        | Type::Function { .. }
        | Type::Unknown
        | Type::NonPrimitive => None,
        Type::Object {
            fields,
            index,
            more_indexes,
        } => fields
            .values()
            .map(|f| &f.ty)
            .chain(crate::stored_index_signatures(index, more_indexes).map(|i| i.value.as_ref()))
            .find_map(|ty| unsupported_cast_target_reason(ty, types, seen)),
        Type::Array(elem) => unsupported_cast_target_reason(elem, types, seen),
        Type::Tuple(elems) => elems
            .elements
            .iter()
            .find_map(|e| unsupported_cast_target_reason(e, types, seen))
            .or_else(|| {
                let variadic = elems.variadic.as_ref()?;
                match variadic.ty.peel() {
                    Type::Array(elem) => unsupported_cast_target_reason(elem, types, seen),
                    _ => Some("variadic tuple casts require an array spread element"),
                }
            }),
        Type::Union(members) => members
            .iter()
            .find_map(|m| unsupported_cast_target_reason(m, types, seen)),
        Type::InterfaceRef { mangled, name, .. } => {
            if peeled.is_regexp_match_array() {
                None
            } else if assignable::is_host_backed_interface(peeled) {
                Some(HOST_BACKED_TARGET)
            } else if types.interface_has_methods(mangled, name) {
                Some(
                    "interfaces with methods are nominal — a plain structural check \
                     can't verify their vtable at runtime",
                )
            } else {
                Some("recursive interface types aren't supported as `as` targets")
            }
        }
        Type::ClassRef { .. } => Some("class types aren't yet supported as `as` targets"),
        // A recursion back-edge: expand the alias and check its body once.
        // `seen` breaks the cycle so a re-encounter is assumed supported,
        // matching the per-alias recursive validator codegen emits.
        // A utility over a type parameter is erased like the parameter.
        Type::AliasRef { mangled, args, .. }
            if super::utility_types::utility(mangled).is_some()
                && args.iter().any(super::utility_types::holds_type_parameter) =>
        {
            Some("generic type parameters are erased at runtime")
        }
        Type::AliasRef { .. } => {
            if seen.iter().any(|s| s == peeled) {
                return None;
            }
            seen.push(peeled.clone());
            let expanded = assignable::expand_alias_ref(peeled, types);
            if matches!(expanded, Type::AliasRef { .. }) {
                return Some("recursive type targets need a recursive structural check at runtime");
            }
            unsupported_cast_target_reason(&expanded, types, seen)
        }
        // Infer reduces an enum to its variant values before asking, so one
        // left here sits behind a recursive alias it doesn't expand.
        Type::NumberEnum { .. } | Type::StringEnum { .. } => {
            Some("enum targets need a per-variant value check at runtime")
        }
        Type::TypeVar(_)
        | Type::GenericParam { .. }
        | Type::KeyOf(_)
        | Type::IndexedAccess { .. }
        | Type::Mapped { .. }
        | Type::Conditional { .. } => Some("generic type parameters are erased at runtime"),
        Type::Intersection(_) => Some("intersection types have no run-time check"),
        Type::Never => Some("`never` has no runtime values"),
        Type::Error => None,
        Type::Alias { ty: underlying, .. }
        | Type::Refined { ty: underlying, .. }
        | Type::Readonly(underlying) => unsupported_cast_target_reason(underlying, types, seen),
    }
}

/// Render `variants: \`E.A\`, \`E.B\`, …` for an unknown-variant
/// diagnostic. Returns an empty help block when the enum has no
/// variants (which only happens on a malformed decl that already
/// emitted its own diagnostic).
pub(super) fn enum_variant_help<'a>(
    enum_name: &str,
    variant_names: impl Iterator<Item = &'a String>,
) -> Vec<String> {
    let enum_name = display_type_name(enum_name);
    let list: Vec<String> = variant_names
        .map(|v| format!("`{enum_name}.{v}`"))
        .collect();
    if list.is_empty() {
        Vec::new()
    } else {
        vec![format!("variants: {}", list.join(", "))]
    }
}

/// `ty`, the widened type of `value`, with the literal types `context` admits
/// put back: a literal keeps its own type where the context has a literal of
/// its kind, and an object literal's fields recurse into the context's.
fn contextual_literal_type(
    ast: &crate::Ast,
    value: ExprId,
    ty: Type,
    context: &Type,
) -> Result<Type, CompilerFailure> {
    let value = peel_parens(ast, value)?;
    if let Some(literal) = super::forward_globals::stated_literal_type(ast, value)? {
        return Ok(if admits_literal_of(context, &literal) {
            literal
        } else {
            ty
        });
    }
    let ExprKind::ObjectLiteral { members } =
        &ast.try_expr(value).map_err(super::arena_failure)?.kind
    else {
        return Ok(ty);
    };
    let (
        Type::Object {
            index,
            more_indexes,
            mut fields,
        },
        Type::Object {
            fields: context_fields,
            ..
        },
    ) = (ty.clone(), context.peel())
    else {
        return Ok(ty);
    };
    for member in members {
        let crate::ObjectLiteralMember::Field(field) = member else {
            continue;
        };
        let (Some(slot), Some(context_field)) = (
            fields.get_mut(&field.name.name),
            context_fields.get(&field.name.name),
        ) else {
            continue;
        };
        slot.ty = contextual_literal_type(ast, field.value, slot.ty.clone(), &context_field.ty)?;
    }
    Ok(Type::Object {
        index,
        more_indexes,
        fields,
    })
}

/// Whether [`contextual_literal_type`] may put a literal type back into
/// `value`'s: a stated literal's, or an object literal's fields'.
fn may_keep_literal(ast: &crate::Ast, value: ExprId) -> Result<bool, CompilerFailure> {
    let value = peel_parens(ast, value)?;
    Ok(
        super::forward_globals::stated_literal_type(ast, value)?.is_some()
            || matches!(
                ast.try_expr(value).map_err(super::arena_failure)?.kind,
                ExprKind::ObjectLiteral { .. }
            ),
    )
}

/// Whether `context` has a literal of `literal`'s kind, so a value of that
/// literal type keeps it, as TypeScript's `isLiteralOfContextualType` decides.
fn admits_literal_of(context: &Type, literal: &Type) -> bool {
    match context.peel() {
        Type::Union(members) => members
            .iter()
            .any(|member| admits_literal_of(member, literal)),
        Type::StringLiteral(_) => matches!(literal, Type::StringLiteral(_)),
        Type::NumberLiteral(_) => matches!(literal, Type::NumberLiteral(_)),
        Type::BooleanLiteral(_) | Type::Boolean => matches!(literal, Type::BooleanLiteral(_)),
        _ => false,
    }
}

/// What a numeric key reads on a tuple member of a union with an array: the
/// element at an integer `slot`, none past its end, and with no slot
/// (`"-1"`, `"1.5"`, `"NaN"`) any element, its number index.
fn tuple_key_element(tuple: &crate::types::TupleType, slot: Option<usize>) -> Option<Type> {
    if let Some(slot) = slot {
        return tuple.element_at(slot);
    }
    let mut elements = vec![tuple.element_union()];
    if tuple.optional > 0 {
        elements.push(Type::Undefined);
    }
    Some(Type::union(elements))
}

/// Whether an index read of `receiver` at `index` may find no element: any
/// read of an array (alone or in a union with tuples), string or
/// `Uint8Array`, and a regex match group other than the whole match `[0]`,
/// whose group may not have taken part. A tuple's index is a literal the
/// typechecker has already checked against its arity.
fn index_read_may_miss(
    ast: &crate::Ast,
    receiver: &Type,
    index: ExprId,
) -> Result<bool, CompilerFailure> {
    let receiver = receiver.peel();
    if receiver.is_regexp_match_array() {
        let whole_match = matches!(
            ast.try_expr(peel_parens(ast, index)?).map_err(super::arena_failure)?.kind,
            ExprKind::Number(n) if n == 0.0
        );
        return Ok(!whole_match);
    }
    Ok(match receiver {
        Type::Array(_) | Type::Uint8Array => true,
        Type::Union(members) => members.iter().any(|member| {
            matches!(member.peel(), Type::Array(_))
                || matches!(member.peel(), Type::Tuple(tuple) if tuple.is_variadic())
        }),
        Type::Tuple(tuple) if tuple.is_variadic() => {
            let guaranteed_prefix = tuple.required_prefix_len();
            !matches!(
                ast.try_expr(peel_parens(ast, index)?)
                    .map_err(super::arena_failure)?
                    .kind,
                ExprKind::Number(n)
                    if n.is_finite()
                        && n.fract() == 0.0
                        && n >= 0.0
                        && (n as usize) < guaranteed_prefix
            )
        }
        Type::Tuple(_) => false,
        other => other.is_string_shaped(),
    })
}

/// Whether `receiver["<index>"]`, a numeric key read, may find no element,
/// as [`index_read_may_miss`] decides for an index.
fn numeric_key_may_miss(receiver: &Type, index: f64) -> bool {
    match receiver.peel() {
        ty if ty.is_regexp_match_array() => index != 0.0,
        Type::Tuple(tuple) if tuple.is_variadic() => {
            let guaranteed_prefix = tuple.required_prefix_len();
            !(index.is_finite()
                && index.fract() == 0.0
                && index >= 0.0
                && (index as usize) < guaranteed_prefix)
        }
        Type::Tuple(_) => false,
        Type::Union(members) => members.iter().any(|member| {
            matches!(member.peel(), Type::Array(_))
                || matches!(member.peel(), Type::Tuple(tuple) if tuple.is_variadic())
        }),
        _ => true,
    }
}

fn numeric_key_element(receiver_ty: &Type, index: f64) -> Option<Type> {
    let slot = (index >= 0.0 && index.fract() == 0.0).then_some(index as usize);
    let elem_ty = match receiver_ty.peel() {
        // A match group reads as `string` too; see `index_read_may_miss`.
        _ if receiver_ty.is_string_shaped() || receiver_ty.is_regexp_match_array() => Type::String,
        Type::Array(elem) => (**elem).clone(),
        Type::Uint8Array => Type::Number,
        // A tuple has no element at a key that names no slot, as tsc
        // reports.
        Type::Tuple(tuple) => tuple.element_at(slot?)?,
        // A union of arrays and tuples reads each member's element, as
        // `infer_index_access` does with a numeric literal. With an
        // array among them, a key that names no slot reads the number
        // index every member has.
        Type::Union(members) if receiver_ty.is_array_like_union() => {
            if slot.is_none()
                && !members
                    .iter()
                    .any(|member| matches!(member.peel(), Type::Array(_)))
            {
                return None;
            }
            let elements: Option<Vec<Type>> = members
                .iter()
                .map(|member| match member.peel() {
                    Type::Array(elem) => Some((**elem).clone()),
                    Type::Tuple(tuple) => tuple_key_element(tuple, slot),
                    _ => None,
                })
                .collect();
            Type::union(elements?)
        }
        _ => return None,
    };
    Some(elem_ty)
}

/// The number a numeric key names, as tsc reads one: a key that is a
/// number's own spelling (`"0"`, `"-1"`, `"1.5"`), not `"01"` or `"1.0"`.
fn array_index_key(key: &str) -> Option<f64> {
    let index: f64 = key.parse().ok()?;
    (crate::runtime::number::format_number_js(index) == key).then_some(index)
}

/// The member a string-literal key names: `o["content-type"]` reads field
/// `content-type` wherever `o.name` would read `name`. `None` for any other key.
pub(super) fn string_key_name(
    ast: &crate::Ast,
    key: ExprId,
) -> Result<Option<Ident>, CompilerFailure> {
    let key = ast.try_expr(key).map_err(super::arena_failure)?;
    let ExprKind::String(name) = &key.kind else {
        return Ok(None);
    };
    Ok(Some(Ident {
        name: name.clone(),
        span: key.span,
    }))
}

/// `o["m"](…)` calls method `m`, exactly as `o.m(…)` does: every call path in
/// `infer_call` dispatches on a `FieldAccess` callee.
pub(super) fn string_key_callee_as_field(
    ast: &crate::Ast,
    callee: ExprId,
) -> Result<ExprKind, CompilerFailure> {
    let kind = ast
        .try_expr(callee)
        .map_err(super::arena_failure)?
        .kind
        .clone();
    if let ExprKind::IndexAccess { receiver, index } = kind
        && let Some(name) = string_key_name(ast, index)?
    {
        return Ok(ExprKind::FieldAccess { receiver, name });
    }
    Ok(kind)
}

/// `o?.["content-type"]` reads a field, exactly as `o["content-type"]` does.
fn string_key_as_field(ast: &crate::Ast, part: ChainPart) -> Result<ChainPart, CompilerFailure> {
    if let ChainPart::Index {
        idx,
        optional,
        span,
    } = part
        && let Some(name) = string_key_name(ast, idx)?
    {
        return Ok(ChainPart::Field {
            name,
            optional,
            span,
        });
    }
    Ok(part)
}

/// The type of an expression that evaluates to one of two operands: the union
/// of their types reduced by tsc's strict subtype relation, as tsc reduces
/// `c ? a : b`, `a || b` and `a ?? b`. `object_literal_operand` says whether
/// either operand is an object literal, which tsc normalizes rather than
/// reduces, so distinct object shapes stay apart.
fn conditional_result_type(
    left: Type,
    right: Type,
    either_is_object_literal: bool,
    types: super::assignable::TypeResolver<'_>,
) -> Type {
    // `c ? 1 : {}` is `1 | {}` in TypeScript; only widening reduces it to `{}`.
    let one_is_empty_object = left.is_empty_object() != right.is_empty_object();
    let distinct_object_shapes = matches!(left.peel(), Type::Object { .. })
        && matches!(right.peel(), Type::Object { .. })
        && left.peel() != right.peel();
    if one_is_empty_object || (distinct_object_shapes && either_is_object_literal) {
        Type::union(vec![left, right])
    } else if matches!(left.peel(), Type::Error) || matches!(right.peel(), Type::Error) {
        // `Error` relates to everything both ways, so the subtype checks below
        // would let an operand that already failed decide the result; the
        // right operand's type keeps later diagnostics about the valid side.
        right
    } else if strict_subtype(&right, &left, types) {
        left
    } else if strict_subtype(&left, &right, types) {
        right
    } else {
        Type::union(vec![left, right])
    }
}

/// Whether either of `operands` is an object literal, under any parentheses.
fn has_object_literal(ast: &crate::Ast, operands: [ExprId; 2]) -> Result<bool, CompilerFailure> {
    for operand in operands {
        let id = peel_parens(ast, operand)?;
        if matches!(
            &ast.try_expr(id).map_err(super::arena_failure)?.kind,
            ExprKind::ObjectLiteral { .. }
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An empty object literal reads as none of an all-optional object's fields,
/// so it joins with that object as the object itself, as in tsc: `t ? {} : opts`
/// is `opts`. Only a literal: a value typed `{}` may hold any object, with
/// fields of other types.
fn empty_literal_join(
    ast: &crate::Ast,
    left: (ExprId, &Type),
    right: (ExprId, &Type),
) -> Result<Option<Type>, CompilerFailure> {
    for ((literal, _), (_, other)) in [(left, right), (right, left)] {
        if is_empty_object_literal(ast, literal)? && has_only_optional_fields(other) {
            return Ok(Some(other.clone()));
        }
    }
    Ok(None)
}

/// Whether `member` is the type of a fresh object literal with one of
/// `shapes`' sets of field names.
fn is_fresh_literal_member(member: &Type, shapes: &[BTreeSet<String>]) -> bool {
    plain_object_field_names(member).is_some_and(|names| shapes.contains(&names))
}

/// The object members of `operands` with their field names, skipping the
/// nullish ones and `never`, or `None` when one is not a plain object type.
fn plain_object_members(operands: &[Type]) -> Option<Vec<(&Type, BTreeSet<String>)>> {
    let mut members = Vec::new();
    for member in operands.iter().flat_map(|ty| narrowing::union_members(ty)) {
        if matches!(
            member.peel(),
            Type::Null | Type::Undefined | Type::Void | Type::Never
        ) {
            continue;
        }
        members.push((member, plain_object_field_names(member)?));
    }
    Some(members)
}

/// The fields of a plain object type: one with no index signature and no
/// refinement (`T & {}` may hold any field), so these fields are all it
/// declares and two such members compare by their names.
fn plain_object_fields(ty: &Type) -> Option<&ObjectFields> {
    let mut plain = ty;
    while let Type::Alias { ty, .. } | Type::Readonly(ty) = plain {
        plain = ty;
    }
    match plain {
        Type::Object {
            fields,
            index: None,
            ..
        } => Some(fields),
        _ => None,
    }
}

fn plain_object_field_names(ty: &Type) -> Option<BTreeSet<String>> {
    plain_object_fields(ty).map(|fields| fields.keys().cloned().collect())
}

/// `ty` less the plain object types with a required field: those are truthy,
/// while `{}`, a weak type or an interface may hold a falsy primitive.
fn may_be_falsy_part(ty: &Type) -> Type {
    Type::union(
        narrowing::union_members(ty)
            .into_iter()
            .filter(|member| !is_truthy_plain_object(member))
            .cloned()
            .collect(),
    )
}

fn is_truthy_plain_object(ty: &Type) -> bool {
    plain_object_fields(ty).is_some_and(|fields| fields.values().any(|field| !field.optional))
}

fn has_spread(members: &[crate::TypedObjectMember]) -> bool {
    members
        .iter()
        .any(|member| matches!(member, crate::TypedObjectMember::Spread { .. }))
}

fn is_empty_object_literal(ast: &crate::Ast, expr: ExprId) -> Result<bool, CompilerFailure> {
    let id = peel_parens(ast, expr)?;
    Ok(matches!(
        &ast.try_expr(id).map_err(super::arena_failure)?.kind,
        ExprKind::ObjectLiteral { members } if members.is_empty()
    ))
}

fn has_only_optional_fields(ty: &Type) -> bool {
    matches!(
        ty.peel(),
        Type::Object { fields, index: None, .. } if fields.values().all(|field| field.optional)
    )
}

/// The hint an empty array literal cast to `ty` takes its element type from: `ty`
/// itself when it is an array or a union of arrays, which an array literal is
/// typed against as under an annotation. Otherwise a union's first array member,
/// which the empty literal then satisfies as it would any other.
fn empty_array_cast_hint(ty: &Type) -> Option<&Type> {
    match ty.peel() {
        Type::Array(_) => Some(ty),
        Type::Union(members) if !members.iter().any(|m| matches!(m.peel(), Type::Tuple(_))) => {
            members
                .iter()
                .any(|member| matches!(member.peel(), Type::Array(_)))
                .then_some(ty)
        }
        Type::Union(members) => members
            .iter()
            .find(|member| matches!(member.peel(), Type::Array(_))),
        _ => None,
    }
}

/// Where a function literal's context comes from (see
/// [`Inferer::arrow_context`]).
struct ArrowContext {
    immediately_invoked: bool,
    is_cast_operand: bool,
    /// It is called on the spot, and its returns are checked against the
    /// call's context.
    returns_into_call: bool,
    /// The function type standing for that context when `expected` gives
    /// none.
    own_expected: Option<Type>,
}

enum ParamTypeSource {
    Annotated(Type),
    Hint(Type),
    Default(ExprId),
    Missing,
}

/// A function declaration's callable signature alongside the expected signature
/// for inferring its own body. Unannotated defaulted parameters stay unwidened
/// in `body_expected` so `infer_arrow` keeps their authored write type
/// excluding `undefined`.
pub(super) struct DeclaredFunctionSignature {
    pub(super) callable: Type,
    pub(super) body_expected: Type,
    pub(super) inferred_from_default: Vec<bool>,
}

#[derive(Clone)]
pub(super) struct PreInferredDefaultParam {
    pub(super) ty: Type,
    pub(super) skip_relower: bool,
}

#[derive(Clone)]
pub(super) struct PreInferredDefaultParams {
    pub(super) span: Span,
    pub(super) generic_names: Vec<String>,
    pub(super) entries: Vec<Option<PreInferredDefaultParam>>,
}

struct RigidFunctionGenerics {
    parameters: crate::GenericParameters,
    own: BTreeMap<String, Type>,
    own_ids: BTreeMap<u32, String>,
}

struct FunctionExpressionSignature {
    callable: Type,
    /// Pre-inferred unannotated default parameter entries keyed to the wrapped
    /// arrow's span so `infer_arrow` uses the exact same parameter types as the
    /// `self` binding.
    body_param_defaults: Option<PreInferredDefaultParams>,
}

struct ContextualFunctionHint {
    params: Vec<Type>,
    /// Indices of trailing fixed parameters in `params` that the contextual
    /// function signature marks optional.
    optional_range: std::ops::Range<usize>,
    ret: Type,
}

impl ContextualFunctionHint {
    fn is_param_optional(&self, index: usize) -> bool {
        self.optional_range.contains(&index)
    }
}

#[derive(Clone, Copy)]
struct ElementJoin {
    /// Whether a later element may widen the element type: to its own, by the
    /// `null`/`undefined` it adds, or to the union of both.
    widens: bool,
    /// Whether an element that reported an error still joins as a union with
    /// elements it doesn't fit, as in an array of object literals or of arrays
    /// of them, which settles its type once every element is typed.
    joins_errored_element: bool,
}

/// A method `find_method` found: its signature, the receiver's type arguments,
/// its interface and its dispatch.
pub(super) type FoundMethod = (
    MethodSig,
    BTreeMap<String, Type>,
    crate::MangledName,
    crate::Dispatch,
);

/// The methods a union of strings with arrays or tuples (`arrays`, their
/// union) calls for one name, on each side.
struct StringOrArrayMethods {
    string_method: FoundMethod,
    arrays: Type,
    array_method: FoundMethod,
}

/// A method call's parts after its callee: what dispatch needs once the
/// receiver is typed.
#[derive(Clone)]
pub(super) struct MethodCallSite<'a> {
    pub(super) member: crate::Member,
    pub(super) type_args: Option<Vec<TypeAnnotation>>,
    pub(super) args: Vec<ExprId>,
    pub(super) expected: Option<&'a Type>,
    pub(super) span: Span,
}

/// For each member of an object literal, the names of the fields a later
/// member overwrites, which a spread at that member doesn't decide.
fn fields_written_after(
    members: &[crate::ObjectLiteralMember],
) -> Vec<std::collections::BTreeSet<String>> {
    let mut overwritten = std::collections::BTreeSet::new();
    let mut per_member: Vec<_> = members
        .iter()
        .rev()
        .map(|member| {
            let after = overwritten.clone();
            if let crate::ObjectLiteralMember::Field(field) = member {
                overwritten.insert(field.name.name.clone());
            }
            after
        })
        .collect();
    per_member.reverse();
    per_member
}

/// The expression inside any parentheses around `expr`.
pub(super) fn peel_parens(ast: &crate::Ast, expr: ExprId) -> Result<ExprId, CompilerFailure> {
    ast.try_peel_parens(expr).map_err(super::arena_failure)
}

/// The function literal `expr` is through parentheses: the arrow itself, or
/// the function of an anonymous function expression.
pub(super) fn function_literal(
    ast: &crate::Ast,
    expr: ExprId,
) -> Result<Option<ExprId>, CompilerFailure> {
    let id = peel_parens(ast, expr)?;
    Ok(
        match &ast.try_expr(id).map_err(super::arena_failure)?.kind {
            ExprKind::Arrow { .. } => Some(id),
            ExprKind::FunctionExpression { function, .. } => Some(*function),
            _ => None,
        },
    )
}

/// Whether `expr` is an empty `[]`, or holds one as a ternary branch or an
/// array literal's element, where it would take its type from `expr`'s hint.
fn holds_empty_array_literal(ast: &crate::Ast, expr: ExprId) -> Result<bool, CompilerFailure> {
    let id = peel_parens(ast, expr)?;
    Ok(
        match &ast.try_expr(id).map_err(super::arena_failure)?.kind {
            ExprKind::ArrayLiteral { elements } if elements.is_empty() => true,
            ExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    if holds_empty_array_literal(ast, element.value())? {
                        return Ok(true);
                    }
                }
                false
            }
            ExprKind::Ternary { then_, else_, .. } => {
                holds_empty_array_literal(ast, *then_)? || holds_empty_array_literal(ast, *else_)?
            }
            _ => false,
        },
    )
}

/// The type `!` yields for an operand of `value_ty`. An operand that is only
/// `null` or `undefined` never survives the assertion, so the result is
/// `never` rather than `strip_nullish`'s poisoned `Error`.
fn non_null_assert_type(value_ty: &Type) -> Type {
    if is_nullish_only(value_ty) {
        Type::Never
    } else {
        super::narrowing::strip_nullish(value_ty)
    }
}

/// Whether every value of `ty` is `null` or `undefined`, so it gives an array
/// literal's element type no shape of its own.
fn is_nullish_only(ty: &Type) -> bool {
    ty.all_members(&|member| matches!(member, Type::Null | Type::Undefined | Type::Void))
}

/// Whether `id` has no type of its own without context: an arrow, whose
/// parameters need one, or `[]`, whose elements do.
pub(super) fn cannot_be_typed_alone(ast: &crate::Ast, id: ExprId) -> Result<bool, CompilerFailure> {
    Ok(
        match &ast.try_expr(id).map_err(super::arena_failure)?.kind {
            ExprKind::Paren(inner) => cannot_be_typed_alone(ast, *inner)?,
            ExprKind::Arrow { .. } => true,
            ExprKind::ArrayLiteral { elements } => elements.is_empty(),
            _ => false,
        },
    )
}

/// Preserve primitive literals in a union of returns (`number | "neg"`),
/// while a single fresh literal still widens. Object fields retain the
/// widening determined when their expressions were inferred.
fn returned_value_types(returned: Vec<super::ReturnedValue>) -> Vec<(Type, Span)> {
    let returned_union = Type::union(returned.iter().map(|value| value.ty.clone()).collect());
    if returned_union.peel().is_literal_type() {
        return widened_returns(returned);
    }
    returned
        .into_iter()
        .map(|value| (value.ty, value.span))
        .collect()
}

fn widened_returns(returned: Vec<super::ReturnedValue>) -> Vec<(Type, Span)> {
    returned
        .into_iter()
        .map(|value| (value.widened, value.span))
        .collect()
}

/// The context a spread's source takes from its literal's expected type `ty`:
/// that type with every object field optional, since the fields written after
/// the spread may supply the rest. A field in `overwritten`, which a later
/// field replaces, takes any value.
fn spread_source_context(ty: &Type, overwritten: &std::collections::BTreeSet<String>) -> Type {
    match ty.peel() {
        Type::Object {
            index,
            more_indexes,
            fields,
        } => Type::Object {
            more_indexes: more_indexes.clone(),
            index: index.clone(),
            fields: fields
                .iter()
                .map(|(name, field)| {
                    let ty = if overwritten.contains(name) {
                        Type::Unknown
                    } else {
                        field.ty.clone()
                    };
                    let optional = crate::ObjectField {
                        ty,
                        optional: true,
                        ..field.clone()
                    };
                    (name.clone(), optional)
                })
                .collect(),
        },
        Type::Union(members) => Type::union(
            members
                .iter()
                .map(|member| spread_source_context(member, overwritten))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Whether `id` is a literal form that takes its type from context when it
/// has one: an arrow, an object literal or an array literal.
/// What a function expression or regular expression literal written as an
/// equality operand is: it makes a new object, which equals nothing the other
/// side can hold (tsc: TS2839). Unlike tsc, an object or array literal is left
/// out, since `===` compares them by value. An arrow is left out and parentheses
/// are not looked through, as in tsc.
fn fresh_reference_operand(
    ast: &crate::Ast,
    id: ExprId,
) -> Result<Option<&'static str>, CompilerFailure> {
    Ok(match ast.try_expr(id).map_err(super::arena_failure)?.kind {
        ExprKind::FunctionExpression { .. } => Some("a function expression makes a new function"),
        ExprKind::Regex { .. } => Some("a regular expression literal makes a new object"),
        _ => None,
    })
}

fn is_arrow(ast: &crate::Ast, id: ExprId) -> Result<bool, CompilerFailure> {
    Ok(
        match &ast.try_expr(id).map_err(super::arena_failure)?.kind {
            ExprKind::Paren(inner) => is_arrow(ast, *inner)?,
            ExprKind::Arrow { .. } => true,
            _ => false,
        },
    )
}

fn has_function_member(ty: &Type) -> bool {
    match ty.peel() {
        Type::Function { .. } => true,
        Type::Union(members) => members.iter().any(has_function_member),
        _ => false,
    }
}

fn is_context_typed_literal(ast: &crate::Ast, id: ExprId) -> Result<bool, CompilerFailure> {
    Ok(
        match &ast.try_expr(id).map_err(super::arena_failure)?.kind {
            ExprKind::Paren(inner) => is_context_typed_literal(ast, *inner)?,
            ExprKind::Arrow { .. }
            | ExprKind::ObjectLiteral { .. }
            | ExprKind::ArrayLiteral { .. } => true,
            _ => false,
        },
    )
}

/// The literal type of a number, with `-0` read as `0`: they are one value
/// under `===`.
pub(super) fn number_literal_type(value: f64) -> Type {
    let canonical = if value == 0.0 { 0.0 } else { value };
    Type::NumberLiteral(crate::types::LiteralF64(canonical))
}

/// The string a template spells, when every substitution has a constant text.
fn spelled_template(parts: &[String], substitutions: Vec<Option<String>>) -> Option<String> {
    let mut substitutions = substitutions.into_iter();
    let mut text = String::new();
    for part in parts {
        crate::literal_units::push_literal_text(&mut text, part);
        if let Some(substitution) = substitutions.next() {
            crate::literal_units::push_literal_text(&mut text, &substitution?);
        }
    }
    Some(text)
}

pub(super) fn literal_comparison_type(
    ast: &crate::TypedAst,
    expr: &TypedExpr,
) -> Result<Type, crate::compiler_error::CompilerFailure> {
    Ok(match &expr.kind {
        TypedExprKind::String(value) => Type::StringLiteral(value.clone()),
        TypedExprKind::Number(value) => Type::NumberLiteral(crate::types::LiteralF64(*value)),
        TypedExprKind::Boolean(value) => Type::BooleanLiteral(*value),
        TypedExprKind::BigInt(digits) => crate::types::bigint_literal_type(digits),
        TypedExprKind::Unary {
            op: op @ (UnOp::Neg | UnOp::Pos),
            operand,
        } => {
            let negative = matches!(op, UnOp::Neg);
            match &ast
                .try_expr(*operand)
                .map_err(crate::typechecker::arena_failure)?
                .kind
            {
                TypedExprKind::Number(value) => {
                    number_literal_type(if negative { -value } else { *value })
                }
                TypedExprKind::BigInt(digits) if negative => {
                    Type::BigIntLiteral(crate::types::negate_bigint_digits(digits))
                }
                _ => expr.ty.clone(),
            }
        }
        _ => expr.ty.clone(),
    })
}

pub(super) fn tuple_receiver_length_type(receiver: &Type) -> Option<Type> {
    match receiver.peel() {
        Type::Tuple(tuple) => Some(tuple_length_type(tuple)),
        Type::Union(members) => members
            .iter()
            .map(|member| match member.peel() {
                Type::Tuple(tuple) => Some(tuple_length_type(tuple)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(Type::union),
        _ => None,
    }
}

fn tuple_length_type(tuple: &crate::types::TupleType) -> Type {
    if tuple.is_variadic() {
        return Type::Number;
    }
    Type::union(
        (tuple.required_len()..=tuple.len())
            .map(|length| Type::NumberLiteral(crate::types::LiteralF64(length as f64)))
            .collect(),
    )
}

fn tuple_position_hint(tuple: &crate::types::TupleType, first: usize, last: usize) -> Option<Type> {
    let hints: Vec<_> = tuple
        .iter()
        .enumerate()
        .filter(|(index, _)| *index >= first && *index <= last)
        .map(|(_, ty)| ty.clone())
        .collect();
    (!hints.is_empty()).then(|| Type::union(hints))
}

/// Optional elements in an earlier spread shift each following element left.
/// Keep the possible types at each position and the minimum/maximum lengths.
fn append_tuple_literal_types(
    prefix: crate::types::TupleType,
    suffix: &crate::types::TupleType,
    limits: &crate::type_size::TypeLimits,
) -> Result<crate::types::TupleType, TypeTooLarge> {
    let length = prefix
        .len()
        .checked_add(suffix.len())
        .ok_or(TypeTooLarge::Nodes)?;
    if u64::try_from(length).map_err(|_| TypeTooLarge::Nodes)?
        >= crate::compiler_limits::MAX_TYPE_NODES
    {
        return Err(TypeTooLarge::Nodes);
    }
    let required = prefix
        .required_len()
        .checked_add(suffix.required_len())
        .ok_or(TypeTooLarge::Nodes)?;
    let mut budget = limits.budget();
    budget.charge(1)?;
    let mut elements = Vec::with_capacity(length);
    for index in 0..length {
        let mut candidates = Vec::new();
        if let Some(ty) = prefix.get(index) {
            budget.charge_copy(ty, 3)?;
            candidates.push(ty.clone());
        }
        for offset in prefix.required_len()..=prefix.len() {
            if !limits.spend_work(1) {
                return Err(TypeTooLarge::Work);
            }
            if let Some(ty) = index.checked_sub(offset).and_then(|i| suffix.get(i)) {
                budget.charge_copy(ty, 3)?;
                candidates.push(ty.clone());
            }
        }
        budget.charge(2)?;
        let ty = Type::union(candidates);
        elements.push(crate::ObjectField::widen_optional(index >= required, ty));
    }
    Ok(crate::types::TupleType {
        elements,
        optional: length.saturating_sub(required),
        variadic: None,
    })
}

impl Inferer<'_> {
    /// `ty`, a declaration's signature as a function type, with the
    /// declaration's own type parameters. A name that shadows a type
    /// parameter in scope is renamed, so the type keeps the bound-name
    /// contract of `Type::Function`.
    pub(super) fn with_function_generics(
        &mut self,
        ty: Type,
        generics: &crate::GenericParameters,
    ) -> Type {
        if generics.is_empty() {
            return ty;
        }
        let mut renames = BTreeMap::new();
        let mut names = Vec::with_capacity(generics.len());
        for name in &generics.names {
            let fresh = self.fresh_function_type_parameter(name, &names);
            if &fresh != name {
                renames.insert(name.clone(), Type::TypeVar(fresh.clone()));
            }
            names.push(fresh);
        }
        let rename =
            |ty: &Type| super::generic::substitute_or_record(ty, &renames, &self.type_limits);
        let mut constraints = BTreeMap::new();
        let mut defaults = BTreeMap::new();
        for (name, fresh) in generics.names.iter().zip(&names) {
            if let Some(bound) = generics.constraints.get(name) {
                constraints.insert(fresh.clone(), rename(bound));
            }
            if let Some(default) = generics.defaults.get(name) {
                defaults.insert(fresh.clone(), rename(default));
            }
        }
        rename(&ty).with_type_parameters(crate::GenericParameters {
            names,
            constraints: Box::new(constraints),
            defaults: Box::new(defaults),
        })
    }

    /// The name a function type's own type parameter `name` takes: itself,
    /// unless it shadows a type parameter in scope or one of `taken`, then
    /// `name_1`, `name_2`, …. This keeps the `Type::Function` bound-name
    /// contract: a function type's type parameters differ from every type
    /// parameter around it.
    pub(super) fn fresh_function_type_parameter(&self, name: &str, taken: &[String]) -> String {
        let mut fresh = name.to_string();
        let mut suffix = 0u32;
        while self.is_generic_in_scope(&fresh)
            || self.lookup_body_gp(&fresh).is_some()
            || taken.iter().any(|taken| taken == &fresh)
        {
            suffix = suffix.saturating_add(1);
            fresh = format!("{name}_{suffix}");
        }
        fresh
    }
}

/// The type of a top-level function read as a value. The rest flag comes from
/// the signature, so a reference (`const f = sum;`) keeps its variadic shape
/// for its callers.
fn function_value_type(
    params: &[crate::Param],
    ret: &Type,
    predicate: Option<&crate::TypePredicate>,
) -> Type {
    Type::Function {
        generics: Default::default(),
        params: params.iter().map(callable_parameter_type).collect(),
        ret: Box::new(ret.clone()),
        predicate: predicate.cloned().map(Box::new),
        has_rest: params.last().is_some_and(|p| p.rest),
        optional: crate::package_declaration::optional_parameter_count(params),
    }
}

pub(super) fn callable_parameter_type(param: &crate::Param) -> Type {
    crate::ObjectField::widen_optional(param.is_omittable(), param.ty.clone())
}

/// How many leading arguments a call must pass. As in tsc, a trailing
/// parameter whose type accepts `void` may be left out too: the call passes
/// `undefined`, which such a parameter holds.
pub(super) fn required_parameter_count(params: &[crate::Param]) -> usize {
    params
        .iter()
        .rposition(|p| !p.rest && !p.is_omittable() && !p.ty.carries_void())
        .map_or(0, |index| index + 1)
}

/// [`required_parameter_count`] for a function type's `params`, of which the
/// last `optional` fixed ones may be omitted. Shared by every arity check on
/// function types, so a trailing `void` parameter is optional in each, as in
/// tsc's minimum argument count.
pub(super) fn required_count_of_function_type(
    params: &[Type],
    optional: usize,
    has_rest: bool,
) -> usize {
    let fixed = if has_rest {
        &params[..params.len().saturating_sub(1)]
    } else {
        params
    };
    let required = fixed.len().saturating_sub(optional);
    fixed[..required]
        .iter()
        .rposition(|ty| !ty.carries_void())
        .map_or(0, |index| index + 1)
}

/// Human-readable operator symbol for diagnostics.
fn op_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Pow => "**",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::UnsignedShr => ">>>",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        BinOp::Eq => "===",
        BinOp::NotEq => "!==",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::In => "in",
        BinOp::NullishCoalesce => "??",
    }
}

/// The operand of a string concatenation that `+` converts to a string.
#[derive(Clone, Copy)]
enum ConcatOperand {
    Lhs,
    Rhs,
}

/// The pairs of the same kind `+` is defined for, and the result.
/// [`Inferer::plus_accepts`] adds the string concatenations that convert one side,
/// and is the single source of truth for both [`Inferer::infer_addition`] and the
/// narrowing hint it emits: a hint may only claim a guard is the fix when the
/// guarded pair is one it accepts.
pub(super) fn plus_result(lt: &Type, rt: &Type) -> Option<Type> {
    match never_operand_result(lt, rt, NeverPartners::NumericOrString) {
        NeverOperand::Accepted(result) => return Some(result),
        NeverOperand::Rejected => return None,
        NeverOperand::Absent => {}
    }
    match (lt.primitive_behavior(), rt.primitive_behavior()) {
        // A literal operand behaves as its base and yields the base, never a
        // literal: `1 + 1` is `number`, not `2`. Same rule as `ordering_accepts`.
        (Type::Number | Type::NumberLiteral(_), Type::Number | Type::NumberLiteral(_)) => {
            Some(Type::Number)
        }
        (Type::String | Type::StringLiteral(_), Type::String | Type::StringLiteral(_)) => {
            Some(Type::String)
        }
        // A `never` operand is in code that doesn't run, as TypeScript reads
        // `"bad: " + x` after every member of `x` was ruled out.
        (Type::String | Type::StringLiteral(_), Type::Never)
        | (Type::Never, Type::String | Type::StringLiteral(_)) => Some(Type::String),
        // Mixed `number` ↔ `bigint` is rejected, so no widening arm here.
        (Type::BigInt, Type::BigInt) => Some(Type::BigInt),
        _ => None,
    }
}

/// [`plus_result`] for `-`, `*`, `/`, `%`, `**` — same role, no string arm.
pub(super) fn arithmetic_result(lt: &Type, rt: &Type) -> Option<Type> {
    match never_operand_result(lt, rt, NeverPartners::NumericOnly) {
        NeverOperand::Accepted(result) => return Some(result),
        NeverOperand::Rejected => return None,
        NeverOperand::Absent => {}
    }
    match (lt.primitive_behavior(), rt.primitive_behavior()) {
        (Type::Number | Type::NumberLiteral(_), Type::Number | Type::NumberLiteral(_)) => {
            Some(Type::Number)
        }
        (Type::BigInt, Type::BigInt) => Some(Type::BigInt),
        _ => None,
    }
}

/// [`plus_result`] for `<`, `>`, `<=`, `>=`, which always yield `boolean` — strings
/// compare lexicographically, and literal types order as their widened base.
fn ordering_accepts(lt: &Type, rt: &Type) -> bool {
    // A `never` operand orders against numbers and bigints only: tsc rejects
    // `never < string`, unlike `never + string`.
    match never_operand_result(lt, rt, NeverPartners::NumericOnly) {
        NeverOperand::Accepted(_) => return true,
        NeverOperand::Rejected => return false,
        NeverOperand::Absent => {}
    }
    matches!(
        (lt.primitive_behavior(), rt.primitive_behavior()),
        (
            Type::Number | Type::NumberLiteral(_),
            Type::Number | Type::NumberLiteral(_)
        ) | (Type::BigInt, Type::BigInt)
            | (
                Type::String | Type::StringLiteral(_),
                Type::String | Type::StringLiteral(_),
            )
    )
}

/// [`plus_result`] for unary `-` / `+`. `unknown` is absent because the call site
/// answers it with its own "narrow first" diagnostic before asking this.
fn unary_arith_result(op: UnOp, ty: &Type) -> Option<Type> {
    if matches!(op, UnOp::BitNot) {
        return bitnot_result(ty);
    }
    match ty.primitive_behavior() {
        // JavaScript's `+` throws on a bigint (tsc: TS2736); `-` negates it.
        Type::BigInt | Type::BigIntLiteral(_) if matches!(op, UnOp::Pos) => None,
        Type::BigInt | Type::BigIntLiteral(_) => Some(Type::BigInt),
        Type::Number | Type::NumberLiteral(_) | Type::Never | Type::Error => Some(Type::Number),
        // `+s` is JS's explicit string→number coercion and the one TS keeps; it
        // lowers to the same parse `Number(s)` does (`NaN` when the text isn't a
        // number). Unary `-` on a string stays rejected: it reads as arithmetic,
        // not a conversion.
        t if matches!(op, UnOp::Pos) && t.is_string_shaped() => Some(Type::Number),
        // `number | string`: each member converts to a number, so the union does.
        Type::Union(members)
            if matches!(op, UnOp::Pos)
                && members
                    .iter()
                    .all(|member| matches!(unary_arith_result(op, member), Some(Type::Number))) =>
        {
            Some(Type::Number)
        }
        _ => None,
    }
}

/// What a binary operator makes of a `never` operand.
enum NeverOperand {
    /// Neither operand is `never`; the operator's ordinary rules apply.
    Absent,
    Accepted(Type),
    Rejected,
}

/// Which partners of a `never` operand an operator accepts besides numbers and
/// bigints.
#[derive(Clone, Copy)]
enum NeverPartners {
    NumericOnly,
    /// `+`, which also concatenates.
    NumericOrString,
}

/// A `never` value can't exist, so the operator is accepted whenever some operand type
/// would be, and its result comes from the other operand as tsc's does: `never + string`
/// is `string`, `never - bigint` is `bigint`, and `never` with `never` is `number`.
fn never_operand_result(lt: &Type, rt: &Type, partners: NeverPartners) -> NeverOperand {
    let other = match (lt.peel(), rt.peel()) {
        (Type::Never, _) => rt,
        (_, Type::Never) => lt,
        _ => return NeverOperand::Absent,
    };
    match (other.primitive_behavior(), partners) {
        (Type::Never | Type::Number | Type::NumberLiteral(_), _) => {
            NeverOperand::Accepted(Type::Number)
        }
        (Type::BigInt, _) => NeverOperand::Accepted(Type::BigInt),
        (Type::String | Type::StringLiteral(_), NeverPartners::NumericOrString) => {
            NeverOperand::Accepted(Type::String)
        }
        _ => NeverOperand::Rejected,
    }
}

fn bitnot_result(ty: &Type) -> Option<Type> {
    match ty.peel() {
        Type::Unknown | Type::Null | Type::Undefined | Type::Void => None,
        Type::BigInt | Type::BigIntLiteral(_) => Some(Type::BigInt),
        Type::Never => Some(Type::Number),
        Type::Union(members) => {
            let results: Option<Vec<_>> = members.iter().map(bitnot_result).collect();
            results.map(Type::union)
        }
        _ => Some(Type::Number),
    }
}

/// Whether every value of `ty` is falsy: `null`, `undefined`, `false`, `0`,
/// `""`. tsc spreads such a value as `{}`, as JavaScript copies nothing from it.
fn is_definitely_falsy(ty: &Type) -> bool {
    match ty.peel() {
        Type::Null | Type::Undefined | Type::BooleanLiteral(false) => true,
        Type::NumberLiteral(value) => value.0 == 0.0,
        Type::StringLiteral(value) => value.is_empty(),
        _ => false,
    }
}

/// Whether `ty` is `{}` (or a narrowed `T & {}`), possibly with `null` and
/// `undefined` members: a type that holds any value. `unknown` and a bare type
/// parameter are not, though they strip to `{}`; a cast from them stays checked.
fn is_possibly_nullish_empty_object(ty: &Type) -> bool {
    let is_nullish = |member: &Type| matches!(member.peel(), Type::Null | Type::Undefined);
    match ty.peel() {
        Type::Union(members) => {
            members.iter().any(|member| member.peel().is_empty_object())
                && members
                    .iter()
                    .all(|member| is_nullish(member) || member.peel().is_empty_object())
        }
        other => other.is_empty_object(),
    }
}

/// Whether a value of type `ty` has its fields read as an object's: an
/// object type other than `{}` or an interface, possibly nullish.
fn reads_object_fields(ty: &Type) -> bool {
    let present = super::narrowing::strip_nullish(ty);
    let reads_fields = |member: &Type| {
        !member.is_empty_object()
            && matches!(
                member.lowered(),
                Type::Object { .. } | Type::InterfaceRef { .. }
            )
    };
    match present.peel() {
        Type::Union(members) => members.iter().all(reads_fields),
        other => reads_fields(other),
    }
}

/// Interpolations that convert at run time, as JavaScript's ToString does: a
/// value that may be `null` or `undefined`, or whose type is known only then.
/// A `toString` call would throw on the nullish ones.
fn interpolates_at_run_time(ty: &Type) -> bool {
    match ty.peel() {
        // `object` may hold a closure, which has no vtable `toString`.
        Type::Null
        | Type::Unknown
        | Type::NonPrimitive
        | Type::TypeVar(_)
        | Type::GenericParam { .. } => true,
        Type::Union(members) => members.iter().any(|member| {
            matches!(member.peel(), Type::Undefined | Type::Void)
                || interpolates_at_run_time(member)
        }),
        // `keyof T`, `T[K]` and a utility over `T` (`Exclude<keyof T, K>`)
        // hold what an instantiation holds.
        form => form.is_type_operator(),
    }
}

/// Types whose values reach a `toString` — the receivers `String(x)` and `${x}` accept.
fn has_to_string(ty: &Type) -> bool {
    if let Type::Union(members) = ty.peel() {
        return members.iter().all(has_to_string);
    }
    matches!(
        ty,
        Type::String
            | Type::Undefined
            | Type::Void
            | Type::StringLiteral(_)
            | Type::Number
            | Type::NumberLiteral(_)
            | Type::BigInt
            | Type::BigIntLiteral(_)
            | Type::Boolean
            | Type::BooleanLiteral(_)
            | Type::Array(_)
            // A tuple is an array at runtime, and answers `toString` as one.
            | Type::Tuple(_)
            | Type::Object { .. }
            // Class instances answer `toString` through vtable slot 0
            // (a user method fills it, else "[object Object]").
            | Type::ClassRef { .. }
            // An interface value is an object, whose vtable answers `toString`
            // whether the interface declares it as a method, a function-typed
            // property, or not at all.
            | Type::InterfaceRef { .. }
            | Type::TypeVar(_)
            | Type::GenericParam { .. }
            | Type::Unknown
            | Type::NonPrimitive
            | Type::Error
    )
}

type ObjectFields = BTreeMap<String, crate::ObjectField>;

/// The index signatures a spread source gives (see
/// `Inferer::spread_source_signatures`).
pub(super) struct SpreadSignatures {
    /// The signatures the spread result keeps.
    pub(super) kept: Vec<crate::IndexSignature>,
    /// Every signature an alternative has: a key it admits may overwrite an
    /// earlier field.
    pub(super) all: Vec<crate::IndexSignature>,
}

/// The fields a spread copies. `by_name`: the source has no one layout, so each
/// field is found by name at run time.
pub(super) struct SpreadFields {
    pub(super) fields: ObjectFields,
    pub(super) by_name: bool,
}

/// A spread's field, merged over what an earlier member wrote to the same name.
///
/// An optional field may be absent, and then the earlier value stays: `{ a: 1,
/// ...{} }` keeps `a: 1`. So the field holds either value, and is optional only
/// if the earlier one was. Omitted optional slots count as absent, matching `in`.
///
/// The earlier values form a boxed chain, one fallback link per optional spread
/// that overrides an earlier value, which later phases walk recursively.
fn merge_spread_field(
    earlier: Option<(crate::ObjectField, crate::TypedObjectFieldSource)>,
    field: crate::ObjectField,
    origin: crate::TypedObjectFieldSource,
) -> Result<(crate::ObjectField, crate::TypedObjectFieldSource), CompilerFailure> {
    let keeps_earlier = field.optional;
    let Some((earlier_field, earlier_origin)) = earlier.filter(|_| keeps_earlier) else {
        return Ok((field, origin));
    };
    if overriding_spreads(&earlier_origin) >= crate::compiler_limits::MAX_SPREAD_FALLBACK_CHAIN {
        return Err(CompilerFailure::Limit {
            stage: crate::compiler_error::CompilerStage::Infer,
            span: None,
            message: format!(
                "an object literal overrides one field with more than {} optional spreads",
                crate::compiler_limits::MAX_SPREAD_FALLBACK_CHAIN
            ),
            help: vec!["merge the spread sources into intermediate objects".into()],
        });
    }
    let mut origin = origin;
    if let crate::TypedObjectFieldSource::Spread { fallback, .. } = &mut origin {
        *fallback = Some(Box::new(earlier_origin));
    }
    Ok((merge_spread_field_type(Some(earlier_field), field), origin))
}

/// Optional spreads in `origin`'s chain that override an earlier value: its
/// fallback links, whatever supplied the first value.
fn overriding_spreads(origin: &crate::TypedObjectFieldSource) -> u32 {
    let mut overrides = 0u32;
    let mut next = origin;
    while let crate::TypedObjectFieldSource::Spread {
        fallback: Some(fallback),
        ..
    } = next
    {
        overrides = overrides.saturating_add(1);
        next = fallback;
    }
    overrides
}

fn merge_spread_field_type(
    earlier: Option<crate::ObjectField>,
    field: crate::ObjectField,
) -> crate::ObjectField {
    let Some(earlier) = earlier.filter(|_| field.optional) else {
        return field;
    };
    // Without `exactOptionalPropertyTypes`, `a?: T` and `a?: T | undefined`
    // are one type, so the spread adds `T` either way, as in TypeScript.
    crate::ObjectField {
        ty: Type::union(vec![
            earlier.ty,
            super::param_defaults::without_undefined(&field.ty),
        ]),
        optional: earlier.optional,
        readonly: false,
        method: false,
    }
}

fn collect_union_members(ty: &Type, out: &mut Vec<Type>) {
    match ty.peel() {
        Type::Union(members) => {
            for member in members {
                collect_union_members(member, out);
            }
        }
        other => out.push(other.clone()),
    }
}

/// One object type a spread's source may be, with its index signatures.
#[derive(PartialEq)]
struct SpreadAlternative {
    fields: ObjectFields,
    indexes: Vec<crate::IndexSignature>,
}

/// The fields of a spread whose source is one of several object types: every
/// field any of them has, optional where some lack it or have it optional. An
/// alternative with an index signature can hold a field it doesn't name, so
/// that field may also hold the index signature's value type.
fn merge_spread_alternatives(
    alternatives: &[SpreadAlternative],
    limits: &crate::type_size::TypeLimits,
) -> ObjectFields {
    let names: std::collections::BTreeSet<&String> = alternatives
        .iter()
        .flat_map(|alternative| alternative.fields.keys())
        .collect();
    names
        .into_iter()
        .map(|name| {
            let present: Vec<&crate::ObjectField> = alternatives
                .iter()
                .filter_map(|alternative| alternative.fields.get(name))
                .collect();
            let optional =
                present.len() < alternatives.len() || present.iter().any(|field| field.optional);
            let index_values = alternatives
                .iter()
                .filter(|alternative| !alternative.fields.contains_key(name))
                .flat_map(|alternative| {
                    alternative
                        .indexes
                        .iter()
                        .filter(|index| {
                            crate::property_keys::matches_name(&index.key, name, limits)
                        })
                        .map(|index| (*index.value).clone())
                });
            let ty = Type::union(
                present
                    .iter()
                    .map(|field| field.ty.clone())
                    .chain(index_values)
                    .collect(),
            );
            (
                name.clone(),
                crate::ObjectField {
                    ty,
                    optional,
                    readonly: false,
                    method: false,
                },
            )
        })
        .collect()
}

/// TypeScript compares assertion targets against the source's widened literals.
/// This only relaxes acceptance: the original source still determines whether
/// the cast needs a runtime check.
fn widen_assertion_source(source: &Type) -> Type {
    match source.peel() {
        Type::Union(members) => Type::union(members.iter().map(widen_assertion_source).collect()),
        source => source.widen_literal(),
    }
}

/// The placeholder for a name that doesn't resolve to a value. `Type::Error`
/// suppresses downstream cascades, so the reference kind doesn't matter.
fn unresolved_ref(ident: Ident) -> (TypedExprKind, Type) {
    (
        TypedExprKind::LocalRef {
            ident,
            boxed: false,
        },
        Type::Error,
    )
}

/// The arguments of a call site, passed on together.
struct CallSiteArgs<'e> {
    type_args: Option<Vec<crate::TypeAnnotation>>,
    args: Vec<ExprId>,
    expected: Option<&'e Type>,
    span: Span,
}

/// The signature of `ty` when it is a generic function type.
fn generic_value_signature(ty: &Type) -> Option<MethodSig> {
    if !ty.is_generic_function() {
        return None;
    }
    MethodSig::from_function_type(ty, false)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        nth_decl_value_ty, nth_expr_stmt_ty, run, run_clean, run_with_packages,
    };
    use crate::{ClosureBody, Type, TypedAst, TypedExprKind, TypedParam, TypedStmtKind};

    #[test]
    fn optional_class_method_calls_keep_receiver_and_call_guards() {
        for method_optional in [false, true] {
            for receiver_optional in [false, true] {
                let method_mark = if method_optional { "?" } else { "" };
                let receiver_mark = if receiver_optional { "?" } else { "" };
                let receiver_type = if receiver_optional {
                    "Box | null"
                } else {
                    "Box"
                };
                let source = format!(
                    "class Box {{ read{method_mark}(): number {{ return 8; }} }}
                     function invoke(box: {receiver_type}): number | undefined {{
                       return box{receiver_mark}.read?.();
                     }}"
                );
                let (typed, diagnostics) = run(&source);
                assert!(diagnostics.is_empty(), "{diagnostics:?}");
                let parts = typed
                    .expr_ids()
                    .unwrap()
                    .find_map(|id| match &typed.try_expr(id).unwrap().kind {
                        TypedExprKind::OptionalChain { parts, .. } => Some(parts),
                        _ => None,
                    })
                    .expect("optional class method chain");
                let [
                    crate::TypedChainPart::Field {
                        optional,
                        result_ty,
                        ..
                    },
                    crate::TypedChainPart::Call { optional: true, .. },
                ] = parts.as_slice()
                else {
                    panic!("expected field read followed by optional call: {parts:?}");
                };
                assert_eq!(*optional, receiver_optional);
                let includes_undefined = matches!(result_ty, Type::Union(members)
                    if members.contains(&Type::Undefined));
                assert_eq!(includes_undefined, method_optional);
            }
        }
    }

    #[test]
    fn optional_universal_methods_keep_vtable_dispatch() {
        for receiver_type in ["Error", "Empty"] {
            let source = format!(
                "class Empty {{}}
                 function invoke(value: {receiver_type} | null): string | undefined {{
                   return value?.toString?.();
                 }}"
            );
            let (typed, diagnostics) = run(&source);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let parts = typed
                .expr_ids()
                .unwrap()
                .find_map(|id| match &typed.try_expr(id).unwrap().kind {
                    TypedExprKind::OptionalChain { parts, .. } => Some(parts),
                    _ => None,
                })
                .expect("optional universal method chain");
            assert!(matches!(
                parts.as_slice(),
                [crate::TypedChainPart::MethodCall { optional: true, .. }]
            ));
        }
    }

    #[test]
    fn this_outside_class_reports_once_per_occurrence() {
        for body in ["return this.x;", "const x = this.x;", "this.x;"] {
            let (_, diagnostics) = run(&format!("function main(): void {{ {body} }}"));
            let count = diagnostics
                .iter()
                .filter(|d| d.message.contains("'this' implicitly has type 'any'"))
                .count();
            assert_eq!(count, 1, "{body}: {diagnostics:?}");
        }
    }

    /// Typecheck `source` against the real `submilli:session` declaration.
    fn run_with_session(source: &str) -> (TypedAst, Vec<crate::Diagnostic>) {
        let session = crate::stdlib::session::declaration::package_declaration();
        run_with_packages(source, &[&session])
    }

    /// Every `session.get` call in `ta`, as (is wrapped in a `Cast`, its type
    /// arguments, its `return_cast`).
    fn session_get_calls(ta: &TypedAst) -> Vec<(bool, Vec<Type>, Option<Type>)> {
        let mut wrapped = std::collections::BTreeSet::new();
        for i in 0..ta.exprs_len() {
            if let TypedExprKind::Cast { value, .. } =
                &ta.try_expr(crate::ExprId(i as u32)).unwrap().kind
            {
                wrapped.insert(*value);
            }
        }
        let mut out = Vec::new();
        for i in 0..ta.exprs_len() {
            let id = crate::ExprId(i as u32);
            let expr = ta.try_expr(id).unwrap();
            let TypedExprKind::GenericCall {
                mangled,
                type_args,
                return_cast,
                ..
            } = &expr.kind
            else {
                continue;
            };
            if crate::stdlib::session::declaration::is_checked_get(mangled) {
                out.push((
                    wrapped.contains(&id),
                    type_args.clone(),
                    return_cast.clone(),
                ));
            }
        }
        out
    }

    /// The soundness invariant of the checked read: a `get<T>` is a plain
    /// generic call whose type argument is `T` — its descriptor's predicate is
    /// what the host tests the stored value against — with no `Cast` around
    /// it, since the host throws before a mismatch reaches the guest, and its
    /// `return_cast` is the `T | undefined` slot the host returns into.
    #[test]
    fn typed_session_get_passes_t_and_is_not_wrapped_in_a_cast() {
        let src = "import session from \"submilli:session\"; \
                   interface P { step: number; } \
                   function main(): void { const p = session.get<P>(\"k\"); }";
        let (ta, diags) = run_with_session(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");

        let shapes = session_get_calls(&ta);
        assert_eq!(shapes.len(), 1, "expected one get, got {shapes:?}");
        let (wrapped, type_args, return_cast) = &shapes[0];
        assert!(
            !wrapped,
            "get<P> is verified by the host, not by a cast around it"
        );
        assert!(
            matches!(type_args.as_slice(), [Type::InterfaceRef { name, .. }] if name == "P"),
            "get<P> passes `P` as its one type argument: {type_args:?}",
        );
        assert!(
            matches!(return_cast, Some(Type::Union(_))),
            "get<P> returns into its `P | undefined` slot: {return_cast:?}",
        );
    }

    /// The same invariant across every import form: the gate matches the
    /// package-export mangled name, so an alias, a named import, and a
    /// namespace import all land on the checked path.
    #[test]
    fn every_import_form_of_session_get_is_a_checked_read() {
        let src = "import session from \"submilli:session\"; \
                   import kv from \"submilli:session\"; \
                   import { get } from \"submilli:session\"; \
                   interface P { step: number; } \
                   function main(): void { \
                     const a = session.get<P>(\"k\"); \
                     const b = kv.get<P>(\"k\"); \
                     const c = get<P>(\"k\"); }";
        let (ta, diags) = run_with_session(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let shapes = session_get_calls(&ta);
        assert_eq!(shapes.len(), 3, "{shapes:?}");
        for (wrapped, type_args, _) in &shapes {
            assert!(!wrapped, "{shapes:?}");
            assert_eq!(type_args.len(), 1, "{shapes:?}");
        }
    }

    /// A bare `get(key)` keeps its pre-generic meaning — an unchecked read of
    /// `unknown` — rather than erroring on an uninferable `T`.
    #[test]
    fn untyped_session_get_defaults_to_unknown_without_erroring() {
        let src = "import session from \"submilli:session\"; \
                   function main(): void { const v = session.get(\"k\"); }";
        let (_, diags) = run_with_session(src);
        assert!(diags.is_empty(), "bare get should not error: {diags:?}");
    }

    /// Only a *written* `<unknown>` is rejected; the message names the fix.
    #[test]
    fn explicit_unknown_type_argument_is_rejected() {
        let src = "import session from \"submilli:session\"; \
                   function main(): void { const v = session.get<unknown>(\"k\"); }";
        let (_, diags) = run_with_session(src);
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("would not verify anything")),
            "expected the unknown-target rejection, got: {diags:?}",
        );
    }

    /// A generic forwards its own `T`: the call passes the caller's descriptor,
    /// whose predicate tests the type the caller named.
    #[test]
    fn a_generic_forwards_its_type_parameter_to_session_get() {
        let src = "import session from \"submilli:session\"; \
                   function load<T>(k: string): T | undefined { return session.get<T>(k); } \
                   function main(): void { const n = load<number>(\"k\"); }";
        let (_, diags) = run_with_session(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    /// The narrowing hint may only fire when dropping `null` actually makes the
    /// operator legal. `boolean + boolean` is rejected either way, so advising a
    /// guard there would send the reader after a fix that leaves the same error.
    #[test]
    fn narrowing_hint_skips_operators_a_guard_cannot_fix() {
        let src = "function main(): void { \
                   let v: boolean | null = true; \
                   if (v !== null) { const f = (): boolean => v + true; } }";
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Operator '+' cannot be applied to types 'boolean' and 'boolean'.")),
            "expected the operator error, got: {diags:?}",
        );
        assert!(
            !diags
                .iter()
                .any(|d| d.help.iter().any(|h| h.contains("closure boundary"))),
            "narrowing hint fired where narrowing is not the fix: {diags:?}",
        );
    }

    /// The counterpart: same shape, an operator a guard *does* fix.
    #[test]
    fn narrowing_hint_fires_when_a_guard_would_fix_the_operator() {
        let src = "function main(): void { \
                   let v: number | null = 1; \
                   if (v !== null) { const f = (): number => v + 1; v = null; } }";
        let (_, diags) = run(src);
        assert!(
            diags
                .iter()
                .any(|d| d.help.iter().any(|h| h.contains("closure boundary"))),
            "expected the narrowing hint, got: {diags:?}",
        );
    }

    #[test]
    fn nullable_string_concatenation_needs_no_guard_across_a_closure() {
        run_clean(
            "function main(): void { \
             let v: string | null = \"a\"; \
             if (v !== null) { const f = (): string => v + \"!\"; v = null; } }",
        );
    }

    // ----------------------- Literals / identifiers -----------------------

    #[test]
    fn literal_types() {
        let ta = run_clean(r#"42; "s"; true; null;"#);
        assert_eq!(nth_expr_stmt_ty(&ta, 0), Type::Number);
        assert_eq!(nth_expr_stmt_ty(&ta, 1), Type::String);
        assert_eq!(nth_expr_stmt_ty(&ta, 2), Type::Boolean);
        assert_eq!(nth_expr_stmt_ty(&ta, 3), Type::Null);
    }

    #[test]
    fn identifier_resolves_to_global() {
        let ta = run_clean("let x: number = 1; let y: number = x;");
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::Number);
    }

    #[test]
    fn identifier_resolves_to_local_param() {
        let ta = run_clean("function f(n: number): number { return n; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Return(Some(ret_val)) = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Return(Some)");
        };
        let ret_expr = ta.try_expr(*ret_val).unwrap();
        assert_eq!(ret_expr.ty, Type::Number);
        assert!(matches!(ret_expr.kind, TypedExprKind::LocalRef { .. }));
    }

    #[test]
    fn identifier_resolves_to_local_let() {
        let ta = run_clean("function f(): number { let n: number = 1; return n; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Return(Some(ret_val)) = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Return(Some)");
        };
        assert_eq!(ta.try_expr(*ret_val).unwrap().ty, Type::Number);
    }

    #[test]
    fn unresolved_identifier_diagnoses() {
        let (ta, diags) = run("let y: number = q;");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Cannot find name 'q'.");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Error);
    }

    // ----------------------- LocalRef / GlobalRef split -----------------------

    #[test]
    fn function_local_let_is_local_ref() {
        let ta = run_clean("function f(): number { let n: number = 1; return n; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Return(Some(ret_val)) = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Return(Some)");
        };
        assert!(matches!(
            ta.try_expr(*ret_val).unwrap().kind,
            TypedExprKind::LocalRef { boxed: false, .. }
        ));
    }

    #[test]
    fn param_reference_is_local_ref() {
        let ta = run_clean("function f(n: number): number { return n; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Return(Some(ret_val)) = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Return(Some)");
        };
        assert!(matches!(
            ta.try_expr(*ret_val).unwrap().kind,
            TypedExprKind::LocalRef { boxed: false, .. }
        ));
    }

    #[test]
    fn top_level_let_reference_is_global_ref() {
        // The reference `r` inside `f`'s body resolves to the top-level
        // `let r`, so it's a GlobalRef.
        let ta = run_clean("let r: number = 1; function f(): number { return r; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Return(Some(ret_val)) = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Return(Some)");
        };
        assert!(matches!(
            ta.try_expr(*ret_val).unwrap().kind,
            TypedExprKind::GlobalRef { .. }
        ));
    }

    #[test]
    fn call_to_top_level_function_is_static_with_mangled_name() {
        let ta = run_clean("function g(x: number): number { return x; } let r: number = g(1);");
        // top_level: [Let r (uses g), Function g]
        let assign = ta.top_level_statements[0];
        let TypedStmtKind::AssignGlobal { value, .. } = &ta.try_stmt(assign).unwrap().kind else {
            panic!("expected AssignGlobal");
        };
        // The call resolves to a static `Call` carrying the callee's
        // mangled name directly — no callee expression indirection.
        let TypedExprKind::Call { mangled, .. } = &ta.try_expr(*value).unwrap().kind else {
            panic!("expected static Call (not CallClosure)");
        };
        assert_eq!(mangled.as_str(), "main#g");
    }

    #[test]
    fn unresolved_is_local_ref_placeholder() {
        let (ta, diags) = run("let y: number = q;");
        assert_eq!(diags.len(), 1);
        let assign = ta.top_level_statements[0];
        let TypedStmtKind::AssignGlobal { value, .. } = &ta.try_stmt(assign).unwrap().kind else {
            panic!("expected AssignGlobal");
        };
        // Placeholder for unresolved names; downstream suppression via
        // Type::Error means the variant choice doesn't propagate.
        assert!(matches!(
            ta.try_expr(*value).unwrap().kind,
            TypedExprKind::LocalRef { boxed: false, .. }
        ));
        assert_eq!(ta.try_expr(*value).unwrap().ty, Type::Error);
    }

    // ----------------------- `+` -----------------------

    #[test]
    fn number_plus_number() {
        let ta = run_clean("let x: number = 1 + 2;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Number);
    }

    #[test]
    fn string_plus_string() {
        let ta = run_clean(r#"let x: string = "a" + "b";"#);
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::String);
    }

    #[test]
    fn number_plus_string_concatenates() {
        let ta = run_clean(r#"let x: string = 1 + "a";"#);
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::String);
    }

    #[test]
    fn string_plus_number_concatenates() {
        let ta = run_clean(r#"let x: string = "a" + 1;"#);
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::String);
    }

    #[test]
    fn string_plus_number_chain_concatenates() {
        run_clean(
            r#"
            interface Entry { kind: string; path: string; size: number; }
            function line(e: Entry): string { return e.kind + " " + e.path + " " + e.size; }
        "#,
        );
    }

    #[test]
    fn string_plus_error_concatenates() {
        run_clean(
            r#"
            class Oops extends TypeError {}
            function report(e: Error, o: Oops): string { return "err " + e + " " + o; }
        "#,
        );
    }

    #[test]
    fn string_plus_boolean_and_compound_assignment() {
        let (_, diags) = run(r#"function f(flag: boolean): string {
            let s = "seen: " + flag;
            s += flag;
            return flag + s;
        }"#);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn number_plus_assign_string_reports_once() {
        let (_, diags) = run(r#"function f(n: number): number { n += "a"; return n; }"#);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "Type 'string' is not assignable to type 'number'."
        );
    }

    #[test]
    fn string_plus_object_stays_rejected() {
        let (_, diags) = run(r#"function f(o: { a: number }): string { return "x" + o; }"#);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "`+` not defined for `string` and `{ a: number }`"
        );
    }

    #[test]
    fn array_spread_mismatch_keeps_the_source_type_and_span() {
        for source_type in [
            "string[]",
            "readonly string[]",
            "[string, string]",
            "string[] | boolean[]",
        ] {
            let source =
                format!("function f(source: {source_type}): number[] {{ return [...source]; }}");
            let (_, diagnostics) = run(&source);
            assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
            assert!(
                diagnostics[0].message.ends_with("type 'number[]'."),
                "{diagnostics:?}"
            );
            let span = diagnostics[0].span;
            assert_eq!(&source[span.start as usize..span.end as usize], "source");
        }
    }

    #[test]
    fn array_spread_mismatch_names_the_structured_array_types() {
        let (_, diagnostics) = run(
            "function f(source: { value: string }[]): { value: number }[] { return [...source]; }",
        );
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(
            diagnostics[0].message,
            "Type '{ value: string }[]' is not assignable to type '{ value: number }[]'."
        );
        assert!(diagnostics[0].help.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn iterable_spread_mismatch_reports_the_element_type() {
        let source = "function f(source: Set<string>): number[] { return [...source]; }";
        let (_, diagnostics) = run(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(
            diagnostics[0].message,
            "Type 'string' is not assignable to type 'number'."
        );
        let span = diagnostics[0].span;
        assert_eq!(&source[span.start as usize..span.end as usize], "...source");
    }

    #[test]
    fn module_used_without_import_names_the_import_once() {
        let fs = crate::stdlib::fs::package_declaration();
        let (_, diags) = run_with_packages(
            "function main(): string { const a = fs.list(\"/a\"); const b = fs.readText(\"/b\"); return \"\"; }",
            &[&fs],
        );
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "Cannot find name 'fs'.");
        assert_eq!(
            diags[0].help,
            vec!["`fs` is a module; import it first:\n  import fs from \"submilli:fs\";"]
        );
    }

    #[test]
    fn a_bare_name_that_matches_a_module_keeps_did_you_mean() {
        let url = crate::stdlib::url::package_declaration();
        let (_, diags) = run_with_packages(
            "function main(): string { const urls = [\"a\"]; const a = url; const b = url; return \"\"; }",
            &[&url],
        );
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert_eq!(diags[0].help, vec!["did you mean `urls`?"]);
    }

    #[test]
    fn module_import_help_survives_an_earlier_bare_use() {
        let fs = crate::stdlib::fs::package_declaration();
        let (_, diags) = run_with_packages(
            "function main(): boolean { const a = fs; const b = fs?.exists(\"/\"); return fs.exists(\"/\"); }",
            &[&fs],
        );
        let import = "`fs` is a module; import it first:\n  import fs from \"submilli:fs\";";
        assert_eq!(
            diags
                .iter()
                .filter(|d| d.help.iter().any(|h| h == import))
                .count(),
            1,
            "{diags:?}"
        );
        assert!(
            diags[1].help.iter().any(|h| h == import),
            "the `?.` use names it: {diags:?}"
        );
    }

    #[test]
    fn an_unresolved_await_names_the_fix() {
        for source in [
            "function main(): number { const a = await (1); return a; }",
            "function main(): number { const a = await [1]; return 0; }",
            "function main(): number { const a = await -1; return 0; }",
            "function main(): number { const a = await\n  1; return 0; }",
        ] {
            let (_, diags) = run(source);
            assert_eq!(
                diags[0].help,
                vec!["`await` is not supported: calls return their value directly; remove `await`"],
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn node_fs_names_suggest_the_submilli_function() {
        let fs = crate::stdlib::fs::package_declaration();
        for (source, suggestion) in [
            (
                "import * as fs from \"submilli:fs\"; const e = fs.readDir(\"/a\");",
                "did you mean `list`?",
            ),
            (
                "import * as fs from \"submilli:fs\"; const t = fs.readFileSync(\"/a\");",
                "did you mean `readText`?",
            ),
            (
                "import { existsSync } from \"submilli:fs\";",
                "did you mean `exists`?",
            ),
        ] {
            let (_, diags) = run_with_packages(source, &[&fs]);
            assert!(
                diags
                    .iter()
                    .flat_map(|d| &d.help)
                    .any(|line| line == suggestion),
                "{source}: {diags:?}"
            );
        }
    }

    #[test]
    fn unknown_where_a_type_is_expected_names_the_checked_cast() {
        let (_, diags) = run("function arr(): string[] { return JSON.parse(\"[]\"); }");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "Type 'unknown' is not assignable to type 'string[]'."
        );
        assert_eq!(
            diags[0].help.last().map(String::as_str),
            Some(
                "`JSON.parse(\"[]\")` returns `unknown`. Cast it to the type you expect, which checks the value at run time and throws a `TypeError` if it doesn't match: `JSON.parse(\"[]\") as string[]`"
            )
        );
    }

    #[test]
    fn annotated_json_parse_keeps_other_unknown_boundaries() {
        for source in [
            "const u = JSON.parse(\"[]\"); const xs: number[] = u;",
            "function f(): number[] { return JSON.parse(\"[]\"); }",
            "let xs: number[] = []; xs = JSON.parse(\"[]\");",
            "function f(xs: number[]): void {} f(JSON.parse(\"[]\"));",
            "function f(JSON: { parse: (s: string) => unknown }): void { const xs: number[] = JSON.parse(\"[]\"); }",
            "function f(): unknown { return 1; } const xs: number[] = f();",
        ] {
            let (_, diagnostics) = run(source);
            assert!(
                diagnostics.iter().any(|d| d
                    .message
                    .contains("ype 'unknown' is not assignable to ")
                    && d.message.ends_with("type 'number[]'.")),
                "{source}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn annotated_json_parse_preserves_shadowed_generic_context() {
        run_clean(
            "function f(JSON: { parse: <T>(s: string) => T }): number[] { const xs: number[] = JSON.parse(\"[]\"); return xs; }",
        );
    }

    /// Reading a field on a parsed value, directly or through the `const` it
    /// initialized, names the cast: to an array for `length`, to an object
    /// declaring the field otherwise. A built-in method's name (`map`, `values`,
    /// `toLowerCase`) could be a call or a key, so it keeps the narrowing
    /// advice, as does any other `unknown`, including a `let` that a later
    /// write could change.
    #[test]
    fn a_field_read_on_parsed_json_names_the_checked_cast() {
        let long = "{\\\"a_key_long_enough_to_push_the_call_past_sixty_bytes\\\": 1}";
        let (_, diags) = run(&format!(
            "function main(): void {{ \
                const body = JSON.parse(\"{{}}\"); \
                const a: unknown = body.items; \
                const b: unknown = JSON.parse(\"{{}}\").items; \
                const c: unknown = body[\"content-type\"]; \
                const d: unknown = body.length; \
                const e: unknown = body.map((x: unknown): unknown => x); \
                const f: unknown = body.values; \
                const g: unknown = body.toLowerCase(); \
                const h: unknown = JSON.parse(\"{long}\").items; \
                let later = JSON.parse(\"{{}}\"); \
                const i: unknown = later.items; \
                const other: unknown = 1; \
                const j: unknown = other.items; }}"
        ));
        let helps: Vec<&str> = diags
            .iter()
            .map(|d| d.help.last().map(String::as_str).unwrap_or_default())
            .collect();
        let cast = |call: &str, target: &str| {
            format!(
                "`{call}` returns `unknown`. Cast it to the type you expect, which checks \
                 the value at run time and throws a `TypeError` if it doesn't match: \
                 `{call} as {target}`"
            )
        };
        let parse = "JSON.parse(\"{}\")";
        let narrow = "narrow first with `typeof x === \"…\"`, `Array.isArray(x)`, `x === null`, \
                      or a user-defined type guard before reading fields";
        assert_eq!(
            helps,
            vec![
                cast(parse, "{ items: … }").as_str(),
                cast(parse, "{ items: … }").as_str(),
                cast(parse, "{ \"content-type\": … }").as_str(),
                cast(parse, "{ … }[]").as_str(),
                narrow,
                narrow,
                narrow,
                cast("JSON.parse(…)", "{ items: … }").as_str(),
                narrow,
                narrow,
            ],
            "{diags:?}"
        );
    }

    #[test]
    fn unknown_cast_help_is_parenthesized_and_only_for_castable_targets() {
        let (_, diags) = run(
            "function f(c: boolean): string[] { const xs: string[] = c ? JSON.parse(\"[]\") : JSON.parse(\"[1]\"); return xs; }",
        );
        assert!(
            diags.iter().flat_map(|d| &d.help).any(|h| h.contains("`(c ? JSON.parse(\"[]\") : JSON.parse(\"[1]\")) as string[]`")),
            "{diags:?}"
        );
        let (_, diags) =
            run("class Box { n: number = 0; } function b(): Box { return JSON.parse(\"{}\"); }");
        assert!(
            !diags[0].help.iter().any(|h| h.starts_with("cast it")),
            "{diags:?}"
        );
        let (_, diags) =
            run("class Box { n: number = 0; } const u: unknown = 1; const b: Box = u;");
        assert!(
            !diags[0].help.iter().any(|h| h.starts_with("cast it")),
            "{diags:?}"
        );
    }

    /// `r.json()` takes `T` from the expected type, so assigning it to a
    /// declared type is a checked read rather than an `unknown` mismatch; a
    /// call with neither reads `unknown`.
    #[test]
    fn response_json_takes_its_type_from_the_expected_type() {
        let http = crate::stdlib::http::package_declaration();
        let src = "import * as http from \"submilli:http\"; \
                   interface User { name: string; } \
                   function main(): void { \
                     const r = http.get(\"https://example.com\"); \
                     const u: User = r.json(); \
                     const v: User[] = http.get(\"https://example.com/a\").json(); \
                     const w = r.json(); \
                     const x = r.json<User>(); }";
        let (ta, diags) = run_with_packages(src, &[&http]);
        assert!(diags.is_empty(), "{diags:?}");
        let mut type_args = Vec::new();
        for i in 0..ta.exprs_len() {
            if let TypedExprKind::GenericMethodCall {
                member,
                type_args: args,
                ..
            } = &ta.try_expr(crate::ExprId(i as u32)).unwrap().kind
                && member.is_named("json")
            {
                type_args.push(args.iter().map(ToString::to_string).collect::<Vec<_>>());
            }
        }
        assert_eq!(
            type_args,
            vec![vec!["User"], vec!["User[]"], vec!["unknown"], vec!["User"]],
        );
    }

    #[test]
    fn chain_calls_reject_type_arguments_on_non_generic_signatures() {
        for source in [
            "function f(r: number[] | null): void { r?.join<number>(); }",
            "function f(r: { call: () => number } | null): void { r?.call<number>(); }",
            "interface F { (): number; } function f(r: { call: F } | null): void { r?.call<number>(); }",
            "function f(r: { call: (() => number) | (() => string) } | null): void { r?.call<number>(); }",
        ] {
            let (_, diagnostics) = run(source);
            assert!(
                diagnostics.iter().any(|diagnostic| diagnostic
                    .message
                    .contains("Expected 0 type arguments, but got 1.")),
                "{source}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn response_json_uses_ordinary_generic_type_arguments() {
        let http = crate::stdlib::http::package_declaration();
        let (_, diags) = run_with_packages(
            r#"import * as http from "submilli:http";
            class C { n: number = 0; }
            function read<T>(r: http.Response | null): T | undefined { return r?.json<T>(); }
            function main(): void {
                const r = http.get("https://example.com");
                r.json<unknown>(); r.json<C>();
                const c: C = r.json();
            }"#,
            &[&http],
        );
        assert!(diags.is_empty(), "{diags:?}");
    }

    /// A schema call's `T` from the expected type gets the same note when the
    /// schema gate rejects it.
    #[test]
    fn an_expected_type_a_schema_call_rejects_says_it_supplied_the_type() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const c: llm.Completion<Uint8Array> = llm.call(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(
            diags[0]
                .message
                .starts_with("`llm.call<Uint8Array>` has no JSON Schema"),
            "{diags:?}"
        );
        assert!(
            diags[0].help.iter().any(|h| h.starts_with(
                "no type argument is written, so the expected type supplies `Uint8Array`"
            )),
            "{diags:?}"
        );
    }

    /// A program's own `Response` interface keeps its own `json` method: only
    /// the http package's `Response#json` is the checked host method.
    #[test]
    fn a_user_response_interface_keeps_its_own_json_method() {
        let (_, diags) = run("interface Response { json(): number; } \
             function main(): void { \
               const r: Response = { json: () => 7 }; \
               const n: number = r.json(); }");
        assert!(diags.is_empty(), "{diags:?}");
    }

    /// No cast is offered for a parsed value where it could never pass, or
    /// would pass only to fail on the first read: a type JSON can't hold, or a
    /// `submilli:` host type anywhere in the target.
    #[test]
    fn parsed_json_gets_no_cast_where_it_cannot_work() {
        let http = crate::stdlib::http::package_declaration();
        let src = "import * as http from \"submilli:http\"; \
                   interface Box<T> { v: T; } \
                   interface Holder { s: http.Response; } \
                   interface Dir { [key: string]: http.Response; } \
                   interface Id { id: bigint; } \
                   function main(): void { \
                     const t = \"1\"; \
                     function f(): () => void { return JSON.parse(t); } \
                     function b(): bigint { return JSON.parse(t); } \
                     function s(): http.Response | null { return JSON.parse(t); } \
                     function o(): { s?: http.Response } { return JSON.parse(t); } \
                     function h(): Holder { return JSON.parse(t); } \
                     function g(): { a: Box<number>; b: Box<http.Response> } { return JSON.parse(t); } \
                     function d(): Dir { return JSON.parse(t); } \
                     function i(): Id { return JSON.parse(t); } \
                     function n(): Box<number> | undefined { return JSON.parse(t); } \
                     function e(): ErrorOptions { return JSON.parse(t); } \
                     function x(): number { return JSON.parse(\"a very long piece of text to parse, longer than the limit\"); } }";
        let (_, diags) = run_with_packages(src, &[&http]);
        let offered: Vec<_> = diags
            .iter()
            .filter(|d| d.help.iter().any(|h| h.contains("returns `unknown`")))
            .map(|d| {
                (
                    d.message.as_str(),
                    d.help.last().map(String::as_str).unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(offered.len(), 3, "{diags:?}");
        let any_cast = diags
            .iter()
            .filter(|d| d.help.iter().any(|h| h.contains(" as ")))
            .count();
        assert_eq!(
            any_cast, 3,
            "a withheld cast came back in other words: {diags:?}"
        );
        assert!(
            offered.iter().any(|(message, _)| *message
                == "Type 'unknown' is not assignable to type 'Box<number> | undefined'."),
            "{offered:?}"
        );
        // A prelude data interface is no host type: a parsed object serves it.
        assert!(
            offered.iter().any(|(message, _)| *message
                == "Type 'unknown' is not assignable to type 'ErrorOptions'."),
            "{offered:?}"
        );
        assert!(
            offered
                .iter()
                .any(|(_, help)| help.ends_with("`JSON.parse(…) as number`")),
            "{offered:?}"
        );
    }

    #[test]
    fn promise_names_the_synchronous_rewrite() {
        let (_, diags) = run("function main(): Promise<string> { return \"\"; }");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "Cannot find name 'Promise'.");
        assert_eq!(
            diags[0].help,
            vec![
                "`Promise` is not supported",
                "calls return their value directly: write `string` instead of `Promise<string>`"
            ]
        );
        let (_, diags) = run("const all = Promise.all;");
        assert_eq!(diags[0].message, "Cannot find name 'Promise'.", "{diags:?}");
    }

    #[test]
    fn plus_with_number_hint_propagates() {
        let _ = run_clean("function f(n: number): number { return n + 1; }");
    }

    #[test]
    fn plus_with_string_hint_propagates() {
        let _ = run_clean(r#"function f(s: string): string { return s + "!"; }"#);
    }

    // ----------------------- Other binary / unary -----------------------

    #[test]
    fn arith_sub_correct() {
        let ta = run_clean("let x: number = 1 - 2;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Number);
    }

    #[test]
    fn arith_sub_wrong_operand() {
        let (_, d) = run(r#"let x: number = "a" - 2;"#);
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].message,
            "The left-hand side of an arithmetic operation must be of type 'any', 'number', 'bigint' or an enum type."
        );
    }

    #[test]
    fn arith_mul_div_rem() {
        let _ = run_clean("let x: number = 2 * 3; let y: number = 4 / 2; let z: number = 5 % 2;");
    }

    #[test]
    fn comparison_lt_correct() {
        let ta = run_clean("let x: boolean = 1 < 2;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Boolean);
    }

    #[test]
    fn comparison_lt_wrong_operand() {
        let (_, d) = run(r#"let x: boolean = "a" < 2;"#);
        assert_eq!(d.len(), 1);
        // comparison accepts `number × number`, `bigint × bigint`,
        // or `string × string`; mismatch names both operands.
        assert_eq!(
            d[0].message,
            "Operator '<' cannot be applied to types 'string' and 'number'."
        );
    }

    #[test]
    fn comparison_lt_strings_ok() {
        let ta = run_clean(r#"let x: boolean = "apple" < "banana";"#);
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Boolean);
    }

    #[test]
    fn equality_same_type_correct() {
        let ta = run_clean("let x: boolean = 1 === 1;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Boolean);
    }

    #[test]
    fn equality_different_type_diagnoses() {
        let (_, d) = run(r#"let x: boolean = 1 === "a";"#);
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].message,
            "This comparison appears to be unintentional because the types '1' and '\"a\"' have no overlap."
        );
    }

    #[test]
    fn logical_and_correct() {
        let ta = run_clean("let x: boolean = true && false;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::BooleanLiteral(false));
    }

    #[test]
    fn logical_and_keeps_literal_operands() {
        // A `let` initializer keeps its literal types, as in TypeScript: `1`
        // is never falsy, so the result is the right side's `true`.
        let ta = run_clean("let x: number | boolean = 1 && true;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::BooleanLiteral(true));
    }

    #[test]
    fn logical_or_string_fallback_returns_value() {
        let ta = run_clean(r#"let s: string = "name"; let x: string = s || "Unknown";"#);
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::String);
    }

    #[test]
    fn logical_or_nullable_lhs_strips_null() {
        let ta = run_clean(
            r#"function name(): string | null { return null; } let s: string | null = name(); let x: string = s || "d";"#,
        );
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::String);
    }

    #[test]
    fn logical_and_nullable_lhs_keeps_null_in_result() {
        let ta = run_clean(
            "function items(): number[] | null { return null; } let xs: number[] | null = items(); let x: number | null = xs && xs.length;",
        );
        assert_eq!(
            nth_decl_value_ty(&ta, 1),
            Type::union(vec![Type::Number, Type::Null])
        );
    }

    #[test]
    fn unary_not_correct() {
        // As in TypeScript, `!` of a value whose truthiness its type decides
        // is a literal type.
        let ta = run_clean("let x: boolean = !true;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::BooleanLiteral(false));
        let ta = run_clean("let b: boolean = 1 > 2; let x: boolean = !b;");
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::Boolean);
    }

    #[test]
    fn unary_not_truthiness_operands() {
        let ta = run_clean("let x: boolean = !1;");
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::BooleanLiteral(false));
        let ta = run_clean("let xs: number[] = [1]; let x: boolean = !xs;");
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::BooleanLiteral(false));
        let ta = run_clean("let n: number = 1; let x: boolean = !n;");
        assert_eq!(nth_decl_value_ty(&ta, 1), Type::Boolean);
    }

    #[test]
    fn unary_neg_of_a_literal_is_its_literal_type() {
        let ta = run_clean("let x: number = -1;");
        assert_eq!(
            nth_decl_value_ty(&ta, 0),
            Type::NumberLiteral(crate::types::LiteralF64(-1.0))
        );
    }

    #[test]
    fn unary_neg_wrong_operand() {
        let (_, d) = run(r#"let x: number = -"a";"#);
        assert_eq!(d.len(), 1);
        // unary `-` / `+` accept number OR bigint; the
        // catch-all phrasing names the operand type that failed.
        assert_eq!(d[0].message, "unary `-` not defined for `string`");
    }

    // ----------------------- Calls -----------------------

    #[test]
    fn call_correct_args() {
        let src = r#"
            function f(a: number, b: string): boolean { return true; }
            let x: boolean = f(1, "s");
        "#;
        let _ = run_clean(src);
    }

    #[test]
    fn call_arity_mismatch() {
        let src = r#"
            function f(a: number, b: string): boolean { return true; }
            let x: boolean = f(1);
        "#;
        let (_, d) = run(src);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].message, "Expected 2 arguments, but got 1.");
    }

    #[test]
    fn call_arg_type_mismatch() {
        let src = r#"
            function f(a: number, b: string): boolean { return true; }
            let x: boolean = f(1, 2);
        "#;
        let (_, d) = run(src);
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].message,
            "Argument of type 'number' is not assignable to parameter of type 'string'."
        );
    }

    #[test]
    fn call_return_type_propagates() {
        let src = r#"
            function f(a: number, b: string): boolean { return true; }
            let x: boolean = f(1, "s");
        "#;
        let ta = run_clean(src);
        assert_eq!(nth_decl_value_ty(&ta, 0), Type::Boolean);
    }

    #[test]
    fn call_non_function_diagnoses() {
        let (_, d) = run("let x: number = 1; let y: number = x(1);");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].message, "This expression is not callable.");
    }

    #[test]
    fn call_nested() {
        let src = r#"
            function g(x: number): number { return x; }
            let r: number = g(g(1));
        "#;
        let _ = run_clean(src);
    }

    // ----------------------- object & array inference -----------------------

    fn point_ty() -> Type {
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
    fn object_literal_no_annotation_infers_shape() {
        let ta = run_clean("function main(): void { let p = { x: 1, y: 2 }; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Let");
        };
        assert_eq!(*ty, point_ty());
    }

    #[test]
    fn object_literal_with_annotation_uses_hint() {
        let (ta, d) =
            run("function main(): void { let p: { x: number; y: number } = { y: 2, x: 1 }; }");
        assert!(d.is_empty(), "unexpected diagnostics: {d:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Let");
        };
        assert_eq!(*ty, point_ty());
    }

    #[test]
    fn object_literal_missing_field_diagnoses() {
        let (_, d) = run("function main(): void { let p: { x: number; y: number } = { x: 1 }; }");
        assert!(
            d.iter()
                .any(|x| x.message.contains("Property 'y' is missing in type '{ x: number }' but required in type '{ x: number; y: number }'.")),
            "expected missing-field diag, got: {d:?}"
        );
    }

    #[test]
    fn object_literal_missing_fields_collapse_to_one_error() {
        let (_, d) =
            run("function main(): void { let p: { x: number; y: number; z: number } = { x: 1 }; }");
        let missing: Vec<_> = d
            .iter()
            .filter(|x| x.message.contains("is missing the following properties"))
            .collect();
        assert_eq!(missing.len(), 1, "expected one collapsed diag, got: {d:?}");
        assert!(
            missing[0].message.ends_with(": y, z"),
            "collapsed diag should list every missing field: {:?}",
            missing[0].message,
        );
    }

    #[test]
    fn fresh_object_literal_extra_field_diagnoses() {
        let (_, d) = run("function main(): void { let p: { x: number } = { x: 1, y: 2 }; }");
        assert!(
            d.iter().any(|x| x.message.contains("Object literal may only specify known properties, and 'y' does not exist in type '{ x: number }'.")),
            "expected excess-field diagnostic, got: {d:?}"
        );
    }

    #[test]
    fn intermediate_object_extra_field_is_accepted_via_width_sub() {
        let (_, d) = run("function takesX(p: { x: number }): void { }\n\
             function main(): void { let p = { x: 1, y: 2 }; takesX(p); }");
        assert!(
            d.is_empty(),
            "expected no diagnostics for non-fresh width subtyping, got: {d:?}"
        );
    }

    #[test]
    fn array_literal_infers_element_type() {
        let ta = run_clean("function main(): void { let xs = [1, 2, 3]; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Let");
        };
        assert_eq!(*ty, Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn array_literal_of_mixed_elements_infers_their_union() {
        let ta = run_clean(r#"function main(): void { let xs = [1, "two"]; }"#);
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Let");
        };
        let element = Type::union(vec![Type::Number, Type::String]);
        assert_eq!(*ty, Type::Array(Box::new(element)));
    }

    #[test]
    fn empty_array_without_hint_is_never_array() {
        let (_, d) = run("function main(): void { let xs = []; console.log(xs.length); }");
        assert!(d.is_empty(), "expected no diagnostics, got: {d:?}");
    }

    #[test]
    fn empty_array_that_grows_infers_its_element_type() {
        let (_, d) =
            run("function main(): void { let xs = []; xs.push(1); const value: number = xs[0]; }");
        assert!(d.is_empty(), "unexpected diagnostics: {d:?}");
    }

    #[test]
    fn empty_array_with_hint_succeeds() {
        let (ta, d) = run("function main(): void { let xs: number[] = []; }");
        assert!(d.is_empty(), "unexpected diagnostics: {d:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Let");
        };
        assert_eq!(*ty, Type::Array(Box::new(Type::Number)));
    }

    #[test]
    fn field_access_returns_field_type() {
        let ta = run_clean("function main(): void { let p = { x: 1 }; let q = p.x; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Let");
        };
        assert_eq!(*ty, Type::Number);
    }

    #[test]
    fn field_access_missing_field_diagnoses() {
        let (_, d) = run("function main(): void { let p = { x: 1 }; let q = p.y; }");
        assert!(
            d.iter().any(|x| x.message.contains("does not exist")),
            "expected missing-field diag, got: {d:?}"
        );
    }

    #[test]
    fn field_access_on_non_object_diagnoses() {
        let (_, d) = run("function main(): void { let n = 1; let q = n.x; }");
        assert!(
            d.iter().any(|x| x
                .message
                .contains("Property 'x' does not exist on type 'number'.")),
            "expected non-object diag, got: {d:?}"
        );
    }

    #[test]
    fn index_access_returns_element_type() {
        let ta = run_clean("function main(): void { let xs = [1, 2, 3]; let q = xs[0]; }");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block");
        };
        let TypedStmtKind::Let { ty, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Let");
        };
        // The read is `number`. The local holds it maybe missing, so it is
        // stored as `number | undefined` (see `missing_reads`).
        assert_eq!(*ty, Type::union(vec![Type::Number, Type::Undefined]));
    }

    #[test]
    fn index_reads_are_typed_as_their_element_and_a_check_joins_the_default() {
        let ta = run_clean(
            "function main(): void {
                const r: Record<string, number> = {};
                const k: string = 'a';
                const joined = r[k] ?? 'd';
                const element: number = r[k];
                const dotted: number = r.key;
                const m = /(a)/.exec('a');
                if (m !== null) { const group: string = m[1]; }
            }",
        );
        let const_ty = |wanted: &str| {
            (0..ta.stmts_len())
                .find_map(
                    |i| match &ta.try_stmt(crate::StmtId(i as u32)).unwrap().kind {
                        TypedStmtKind::Const { name, ty, .. } if name.name == wanted => {
                            Some(ty.clone())
                        }
                        _ => None,
                    },
                )
                .unwrap_or_else(|| panic!("no const `{wanted}`"))
        };
        assert_eq!(
            const_ty("joined"),
            Type::union(vec![Type::Number, Type::StringLiteral("d".into())])
        );
        assert_eq!(const_ty("element"), Type::Number);
        assert_eq!(const_ty("dotted"), Type::Number);
        assert_eq!(const_ty("group"), Type::String);
    }

    #[test]
    fn index_access_on_non_array_diagnoses() {
        let (_, d) = run("function main(): void { let n = 1; let q = n[0]; }");
        assert!(
            d.iter().any(|x| x.message.contains("Element implicitly has an 'any' type because expression of type 'number' can't be used to index type 'number'.")),
            "expected non-array diag, got: {d:?}"
        );
    }

    // ----------------------- Integration snapshot -----------------------

    #[test]
    fn snapshot_mixed_program() {
        let src = r#"
function add(a: number, b: number): number { return a + b; }
let result: number = add(1, 2);
function main(): void { if (result < 10) { } }
"#;
        let ta = run_clean(src);
        insta::assert_debug_snapshot!(ta);
    }

    // ----------------------- number coercions -----------------------

    // `Number` / `String` are now regular prelude `Const`
    // values typed as `NumberConstructor` / `StringConstructor`, so
    // they're legal in value position (a const holding the
    // constructor object — same shape as `console` / `Uint8Array`).
    #[test]
    fn number_is_a_value_of_constructor_interface() {
        let (_, diags) = run("function main(): void { let f = Number; }");
        assert!(
            diags.is_empty(),
            "expected no diagnostics for `Number` as a value, got: {diags:?}"
        );
    }

    #[test]
    fn string_is_a_value_of_constructor_interface() {
        let (_, diags) = run("function main(): void { let f = String; }");
        assert!(
            diags.is_empty(),
            "expected no diagnostics for `String` as a value, got: {diags:?}"
        );
    }

    #[test]
    fn bare_to_string_is_unresolved() {
        let (_, diags) = run("function main(): void { let s = toString(42); }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Cannot find name 'toString'. Did you mean 'String'?")),
            "expected unresolved identifier diagnostic, got: {diags:?}"
        );
    }

    // `null` remains outside Number's accepted argument union, even though
    // JavaScript also converts it to a number.
    #[test]
    fn number_call_with_wrong_type_diagnoses() {
        let (_, diags) = run("function main(): void { let n = Number(null); }");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("Argument of type 'null' is not assignable to parameter of type 'number | bigint | string | boolean | undefined'."), "{diags:?}");
    }

    #[test]
    fn string_call_on_string_is_identity() {
        let (_, diags) = run(r#"function main(): void { let s = String("x"); }"#);
        assert!(
            diags.is_empty(),
            "String(\"x\") should typecheck cleanly, got: {diags:?}"
        );
    }

    #[test]
    fn to_string_on_string_receiver_typechecks() {
        let (_, diags) = run(r#"function main(): void { let s = "hi".toString(); }"#);
        assert!(
            diags.is_empty(),
            "\"hi\".toString() should typecheck cleanly, got: {diags:?}"
        );
    }

    // ----------------------- console.log -----------------------

    #[test]
    fn console_value_typechecks_as_console_interface_ref() {
        let (_, diags) = run("function main(): void { let c = console; }");
        assert!(
            diags.is_empty(),
            "console-as-value should typecheck cleanly, got: {diags:?}"
        );
    }

    #[test]
    fn console_log_member_call_resolves_to_variadic_method() {
        let (ta, diags) = run(r#"function main(): void { console.log("hi"); }"#);
        assert!(diags.is_empty(), "expected clean typecheck, got {diags:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Expr(call_id) = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected expression statement");
        };
        let TypedExprKind::MethodCall { member, args, .. } = &ta.try_expr(*call_id).unwrap().kind
        else {
            panic!(
                "expected MethodCall, got {:?}",
                ta.try_expr(*call_id).unwrap().kind,
            );
        };
        assert!(member.is_named("log"));
        assert_eq!(args.len(), 1);
        let rest = args[0];
        let TypedExprKind::ArrayLiteral { elements, .. } = &ta.try_expr(rest).unwrap().kind else {
            panic!(
                "expected packed rest ArrayLiteral, got {:?}",
                ta.try_expr(rest).unwrap().kind
            );
        };
        assert_eq!(elements.len(), 1);
    }

    #[test]
    fn console_log_multi_arg_packs_rest_array() {
        let (ta, diags) = run(r#"function main(): void { console.log("a", 1, true); }"#);
        assert!(diags.is_empty(), "expected clean typecheck, got {diags:?}");
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected block body");
        };
        let TypedStmtKind::Expr(call_id) = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected expression statement");
        };
        let TypedExprKind::MethodCall { member, args, .. } = &ta.try_expr(*call_id).unwrap().kind
        else {
            panic!(
                "expected MethodCall, got {:?}",
                ta.try_expr(*call_id).unwrap().kind,
            );
        };
        assert!(member.is_named("log"));
        assert_eq!(args.len(), 1);
        let rest = args[0];
        let TypedExprKind::ArrayLiteral {
            elements,
            element_ty,
        } = &ta.try_expr(rest).unwrap().kind
        else {
            panic!(
                "expected packed rest ArrayLiteral, got {:?}",
                ta.try_expr(rest).unwrap().kind
            );
        };
        assert_eq!(elements.len(), 3);
        assert_eq!(*element_ty, Type::Unknown);
    }

    #[test]
    fn console_log_accepts_zero_args() {
        let (_, diags) = run("function main(): void { console.log(); }");
        assert!(diags.is_empty(), "expected clean typecheck, got {diags:?}");
    }

    // ----------------------- Equality -----------------------

    #[test]
    fn mixed_type_equality_rejected() {
        let (_, diags) = run(
            r#"function main(): void { let n: number = 1; let s: string = "1"; let b = n === s; }"#,
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("This comparison appears to be unintentional because the types 'number' and 'string' have no overlap.")),
            "expected mixed-type equality diagnostic, got: {diags:?}"
        );
    }

    // ============================================================
    // Arrow function inference
    // ============================================================

    /// Pull a `Closure` typed-expr out of `function main(): void { let f = <arrow>; }`.
    fn closure_in_main_let(ta: &TypedAst) -> (Vec<TypedParam>, Type, ClosureBody) {
        let main_fn = ta
            .functions
            .iter()
            .find(|f| f.name.name == "main")
            .expect("main not found");
        let body_id = main_fn.body;
        let stmts = match &ta.try_stmt(body_id).unwrap().kind {
            TypedStmtKind::Block(stmts) => stmts.clone(),
            _ => panic!("expected block body"),
        };
        let let_stmt = stmts
            .into_iter()
            .find(|&sid| {
                matches!(
                    &ta.try_stmt(sid).unwrap().kind,
                    TypedStmtKind::Let { .. } | TypedStmtKind::Const { .. }
                )
            })
            .expect("expected let/const in main body");
        let value = match &ta.try_stmt(let_stmt).unwrap().kind {
            TypedStmtKind::Let { value, .. } | TypedStmtKind::Const { value, .. } => *value,
            _ => unreachable!(),
        };
        let expr = ta.try_expr(value).unwrap();
        match &expr.kind {
            TypedExprKind::Closure {
                params,
                return_type,
                body,
                ..
            } => (params.clone(), return_type.clone(), body.clone()),
            other => panic!("expected Closure, got {other:?}"),
        }
    }

    #[test]
    fn arrow_with_typed_param_infers_expr_body_return() {
        let ta = run_clean("function main(): void { let f = (x: number) => x * 2; }");
        let (params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].ty, Type::Number);
        assert_eq!(ret, Type::Number);
    }

    #[test]
    fn arrow_with_typed_param_block_body_unifies_single_return() {
        let ta = run_clean("function main(): void { let f = (x: number) => { return x * 2; }; }");
        let (_params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(ret, Type::Number);
    }

    #[test]
    fn arrow_block_body_two_compatible_returns_unifies() {
        let ta = run_clean(
            "function main(): void { let f = (x: number) => { if (x > 0) { return x; } return 0; }; }",
        );
        let (_params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(ret, Type::Number);
    }

    #[test]
    fn arrow_block_body_unrelated_returns_infer_union() {
        let ta = run_clean(
            r#"function main(): void { let f = (x: number) => { if (x > 0) { return x; } return "y"; }; }"#,
        );
        let (_params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(
            ret,
            Type::union(vec![Type::Number, Type::StringLiteral("y".into())])
        );
    }

    #[test]
    fn arrow_bare_ident_without_hint_errors() {
        let (_, diags) = run("function main(): void { let f = x => x; }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Parameter 'x' implicitly has an 'any' type.")),
            "expected `parameter requires a type annotation`, got: {diags:?}"
        );
    }

    #[test]
    fn arrow_with_explicit_return_annotation_used() {
        let ta = run_clean("function main(): void { let f = (x: number): number => x; }");
        let (_params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(ret, Type::Number);
    }

    #[test]
    fn arrow_block_body_void_when_no_returns() {
        let ta = run_clean(
            "function main(): void { let f = (x: number) => { console.log(x.toString()); }; }",
        );
        let (_params, ret, _body) = closure_in_main_let(&ta);
        assert_eq!(ret, Type::Void);
    }

    /// A failing field read that is itself a method call's receiver used to be
    /// reported twice: the method-dispatch path infers the receiver, and the
    /// fall-through then re-infers the whole callee. Presence is not the property
    /// under test — the count is, which no fixture directive can express.
    #[test]
    fn failing_receiver_of_a_method_call_reports_once() {
        let (_, diags) =
            run("function main(): string { let n: number = 3; return n.nope.toString(); }");
        let reads = diags
            .iter()
            .filter(|d| d.message.contains("Property 'nope' does not exist"))
            .count();
        assert_eq!(reads, 1, "expected one read diagnostic, got {diags:?}");
    }

    /// The arguments of a call on a poisoned receiver are still walked, so a real
    /// error in one is not lost with the duplicate.
    #[test]
    fn poisoned_receiver_still_checks_its_arguments() {
        let (_, diags) =
            run("function main(): string { let n: number = 3; return n.nope.toString(missing); }");
        assert!(
            diags.iter().any(|d| d.message.contains("missing")),
            "argument diagnostic lost: {diags:?}"
        );
    }

    // ============================================================
    // `unknown` rejection diagnostics
    // ============================================================

    #[test]
    fn field_access_on_unknown_diagnoses() {
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = x.length; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected field-on-unknown diag, got: {diags:?}",
        );
        assert!(
            diags
                .iter()
                .any(|d| d.help.iter().any(|h| h.contains("narrow first"))),
            "expected narrow-first help, got: {diags:?}",
        );
    }

    #[test]
    fn index_access_on_unknown_diagnoses() {
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = x[0]; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected index-on-unknown diag, got: {diags:?}",
        );
    }

    #[test]
    fn call_on_unknown_diagnoses() {
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = x(); }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected call-on-unknown diag, got: {diags:?}",
        );
    }

    #[test]
    fn add_on_unknown_diagnoses() {
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = x + 1; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected add-on-unknown diag, got: {diags:?}",
        );
    }

    #[test]
    fn arithmetic_on_unknown_diagnoses() {
        for op in ["-", "*", "/", "%"] {
            let src = format!("function main(): void {{ let x: unknown = 1; let y = x {op} 1; }}");
            let (_, diags) = run(&src);
            assert!(
                diags
                    .iter()
                    .any(|d| d.message == "'x' is of type 'unknown'."
                        && d.help[0] == format!("cannot apply `{op}` to `unknown`")),
                "{op}: expected unknown-arith diag, got: {diags:?}",
            );
        }
    }

    #[test]
    fn ordering_on_unknown_diagnoses() {
        for op in ["<", ">", "<=", ">="] {
            let src = format!("function main(): void {{ let x: unknown = 1; let y = x {op} 1; }}");
            let (_, diags) = run(&src);
            assert!(
                diags
                    .iter()
                    .any(|d| d.message == "'x' is of type 'unknown'."
                        && d.help[0] == format!("cannot apply `{op}` to `unknown`")),
                "{op}: expected unknown-ordering diag, got: {diags:?}",
            );
        }
    }

    #[test]
    fn boolean_context_on_unknown_diagnoses() {
        // `if (x)` where `x: unknown` rejects with a "narrow first"
        // hint, not a generic "expected boolean" mismatch.
        let (_, diags) = run("function main(): void { let x: unknown = 1; if (x) { } }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("cannot use `unknown` as a condition")),
            "expected unknown-as-condition diag, got: {diags:?}",
        );
        // `&&` operand:
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = x && true; }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("cannot use `unknown` in a boolean context")),
            "expected unknown-in-bool diag, got: {diags:?}",
        );
        // Unary `!`:
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = !x; }");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("cannot use `unknown` in a boolean context")),
            "expected unknown-in-not diag, got: {diags:?}",
        );
    }

    #[test]
    fn unary_arithmetic_on_unknown_diagnoses() {
        let (_, diags) = run("function main(): void { let x: unknown = 1; let y = -x; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected unknown-unary-arith diag, got: {diags:?}",
        );
    }

    #[test]
    fn typeof_narrowing_lets_unknown_through() {
        // typeof x === "string" narrows unknown to string; the body
        // can then use it as a string.
        let (_, diags) = run("function main(): void { let x: unknown = \"hi\"; \
             if (typeof x === \"string\") { let n: number = x.length; } }");
        assert!(
            diags.is_empty(),
            "expected clean typecheck after typeof narrowing, got: {diags:?}",
        );
    }

    #[test]
    fn anything_assigns_into_unknown() {
        // Every concrete type flows into an `unknown` slot.
        let (_, diags) = run("function main(): void { \
             let a: unknown = 1; \
             let b: unknown = \"hi\"; \
             let c: unknown = true; \
             let d: unknown = null; \
             let e: unknown = [1, 2]; }");
        assert!(
            diags.is_empty(),
            "expected all upcasts to typecheck, got: {diags:?}"
        );
    }

    #[test]
    fn cast_optional_to_required_field_suggests_narrowing() {
        // The MCP-result footgun: casting a value with an optional `foo?` field to
        // a type that requires it. Steer toward narrowing, not `as unknown as T`.
        let src = "interface Row { commit: { message: string }; } \
                   function main(): void { \
                     const x: { commit?: { message: string }; sha: string } = { sha: \"a\" }; \
                     const y = x as Row; \
                   }";
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("`commit` is optional on the source but required on the target")),
            "expected an optionality-specific cast error, got: {diags:?}",
        );
        assert!(
            diags.iter().any(|d| d
                .help
                .iter()
                .any(|h| h.contains("narrow the optional field"))),
            "expected a narrow-don't-cast help block, got: {diags:?}",
        );
        assert!(
            !diags
                .iter()
                .any(|d| d.message.contains("types are not related")),
            "the old misleading message must be gone: {diags:?}",
        );
    }

    #[test]
    fn cast_between_unrelated_types_keeps_the_generic_message() {
        let src = "function main(): void { \
                     const x: { a: string } = { a: \"x\" }; \
                     const y = x as { b: number }; \
                   }";
        let (_, diags) = run(src);
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Conversion of type '{ a: string }' to type '{ b: number }' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.")),
            "expected the generic unrelated-cast message, got: {diags:?}",
        );
    }

    #[test]
    fn tostring_on_unknown_typechecks() {
        // the universal `$Object`-vtable methods
        // (`toString`, `toJson`) are callable on un-narrowed
        // `unknown`. Spec §2.11.
        let (_, diags) =
            run("function main(): void { let x: unknown = 1; let s: string = x.toString(); }");
        assert!(
            diags.is_empty(),
            "expected toString on unknown to typecheck, got: {diags:?}",
        );
    }

    #[test]
    fn tojson_on_unknown_typechecks() {
        let (_, diags) =
            run("function main(): void { let x: unknown = 1; let s: string = x.toJson(); }");
        assert!(
            diags.is_empty(),
            "expected toJson on unknown to typecheck, got: {diags:?}",
        );
    }

    #[test]
    fn non_vtable_method_on_unknown_still_rejects() {
        // `length` isn't on the `$Object` vtable — still rejected
        // with the "narrow first" hint. Confirms the universal-
        // method allowlist hasn't accidentally opened the door
        // for arbitrary member access.
        let (_, diags) = run("function main(): void { let x: unknown = 1; let n = x.length; }");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("'x' is of type 'unknown'.")),
            "expected length-on-unknown to reject, got: {diags:?}",
        );
    }

    // ----------------------- Template literals -----------------------

    /// Recursively collect every `MethodCall { name: "toString" }`
    /// reachable from `id`. Used by the elision tests below — string
    /// interpolations must produce zero such nodes; primitive
    /// interpolations must produce exactly one per slot.
    fn collect_to_string_calls(ta: &TypedAst, id: crate::ExprId) -> Vec<crate::ExprId> {
        fn walk(ta: &TypedAst, id: crate::ExprId, out: &mut Vec<crate::ExprId>) {
            let e = ta.try_expr(id).unwrap();
            if let TypedExprKind::MethodCall { member, .. } = &e.kind
                && member.is_named("toString")
            {
                out.push(id);
            }
            match &e.kind {
                TypedExprKind::Binary { lhs, rhs, .. } => {
                    walk(ta, *lhs, out);
                    walk(ta, *rhs, out);
                }
                TypedExprKind::MethodCall { receiver, args, .. } => {
                    walk(ta, *receiver, out);
                    for &a in args {
                        walk(ta, a, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(ta, id, &mut out);
        out
    }

    #[test]
    fn template_literal_number_interpolation_wraps_in_to_string() {
        let ta = run_clean(
            r#"function main(): void { const n: number = 1; const s: string = `n=${n}`; }"#,
        );
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        // stmts[0] = const n; stmts[1] = const s
        let TypedStmtKind::Const { value, ty, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Const for s")
        };
        assert_eq!(*ty, Type::String);
        assert_eq!(ta.try_expr(*value).unwrap().ty, Type::String);
        let calls = collect_to_string_calls(&ta, *value);
        assert_eq!(
            calls.len(),
            1,
            "expected one toString call for number interpolation, got {}",
            calls.len()
        );
        // Confirm the resolved iface is the Number interface.
        let TypedExprKind::MethodCall { iface, .. } = &ta.try_expr(calls[0]).unwrap().kind else {
            unreachable!();
        };
        assert_eq!(iface.as_str(), crate::mangle::prelude("Number").as_str());
    }

    #[test]
    fn template_interpolation_conversion_spans_its_substitution() {
        let src =
            r#"function main(): void { const n: number = 1; const s: string = `a${n}${ n }`; }"#;
        let ta = run_clean(src);
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        let TypedStmtKind::Const { value, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Const for s")
        };
        let text = |span: crate::Span| &src[span.start as usize..span.end as usize];
        let spans: Vec<(&str, &str)> = collect_to_string_calls(&ta, *value)
            .into_iter()
            .map(|call| {
                let call_expr = ta.try_expr(call).unwrap();
                let TypedExprKind::MethodCall { receiver, .. } = &call_expr.kind else {
                    unreachable!();
                };
                (
                    text(call_expr.span),
                    text(ta.try_expr(*receiver).unwrap().span),
                )
            })
            .collect();
        assert_eq!(spans, vec![("${n}", "n"), ("${ n }", "n")]);
    }

    #[test]
    fn template_literal_string_interpolation_elides_to_string() {
        // The acceptance criterion: when the interpolation is
        // already string-typed, no `.toString()` wrapping is emitted.
        let ta = run_clean(
            r#"function main(): void { const x: string = "x"; const s: string = `s=${x}`; }"#,
        );
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        let TypedStmtKind::Const { value, ty, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Const for s")
        };
        assert_eq!(*ty, Type::String);
        let calls = collect_to_string_calls(&ta, *value);
        assert!(
            calls.is_empty(),
            "expected no toString call for string interpolation, got {}",
            calls.len()
        );
    }

    #[test]
    fn template_literal_boolean_interpolation_wraps_in_to_string() {
        let ta = run_clean(
            r#"function main(): void { const b: boolean = true; const s: string = `b=${b}`; }"#,
        );
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        let TypedStmtKind::Const { value, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Const for s")
        };
        let calls = collect_to_string_calls(&ta, *value);
        assert_eq!(calls.len(), 1);
        let TypedExprKind::MethodCall { iface, .. } = &ta.try_expr(calls[0]).unwrap().kind else {
            unreachable!();
        };
        assert_eq!(iface.as_str(), crate::mangle::prelude("Boolean").as_str());
    }

    #[test]
    fn template_literal_lone_interpolation_skips_empty_parts() {
        // `` `${n}` `` has empty head and tail. After elision the
        // chain is a single operand (the toString call) — no Binary
        // wrapper.
        let ta = run_clean(
            r#"function main(): void { const n: number = 1; const s: string = `${n}`; }"#,
        );
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        let TypedStmtKind::Const { value, .. } = &ta.try_stmt(stmts[1]).unwrap().kind else {
            panic!("expected Const for s")
        };
        // The top expression is the toString MethodCall itself
        // (no Binary wrapping with empty-string operands).
        match &ta.try_expr(*value).unwrap().kind {
            TypedExprKind::MethodCall { member, .. } => {
                assert!(member.is_named("toString"));
            }
            other => panic!("expected lone MethodCall, got {other:?}"),
        }
    }

    #[test]
    fn spread_object_literal_keeps_its_own_type_under_an_expected_type() {
        // tsc types the literal by its spreads: a conditional spread's fields
        // are optional, a plain one's keep their own optionality.
        let ta = run_clean(
            "interface P { a?: number; b?: number; c?: number }\n\
             const flag = Math.random() > 0.5;\n\
             const conditional: P = { ...(flag && { a: 1 }), b: 2 };\n\
             const plain: P = { ...{ a: 1 } };\n\
             function main(): void {}",
        );
        assert_eq!(
            nth_decl_value_ty(&ta, 1).to_string(),
            "{ a?: number; b: number }"
        );
        assert_eq!(nth_decl_value_ty(&ta, 2).to_string(), "{ a: number }");
    }

    #[test]
    fn closure_literal_return_widens_unless_its_context_names_a_literal() {
        // tsc keeps a returned literal only where the contextual return type
        // names a literal of its kind, whatever the context's other members.
        let ta = run_clean(
            "const a = 100;\n\
             const plain: () => number = () => a;\n\
             const nullable: (() => number) | undefined = () => a;\n\
             const named: () => 0 | 100 = () => a;\n\
             const mixed: () => \"q\" | number = () => a;\n\
             function main(): void {}",
        );
        let returned = |n| nth_decl_value_ty(&ta, n).to_string();
        assert_eq!(returned(1), "() => number");
        assert_eq!(returned(2), "() => number");
        assert_eq!(returned(3), "() => 100");
        assert_eq!(returned(4), "() => number");
    }

    #[test]
    fn template_literal_no_substitution_collapses_to_string_literal() {
        // No-substitution templates lower to `ExprKind::String` at the
        // parser level — by the time we reach the typechecker, they
        // are indistinguishable from `"plain"`.
        let ta = run_clean(r#"function main(): void { const s: string = `plain`; }"#);
        let body = ta.functions[0].body;
        let TypedStmtKind::Block(stmts) = &ta.try_stmt(body).unwrap().kind else {
            panic!("expected Block")
        };
        let TypedStmtKind::Const { value, .. } = &ta.try_stmt(stmts[0]).unwrap().kind else {
            panic!("expected Const")
        };
        assert!(matches!(
            &ta.try_expr(*value).unwrap().kind,
            TypedExprKind::String(s) if s == "plain"
        ));
    }

    #[test]
    fn template_literal_nullish_interpolation_converts_at_run_time() {
        let (typed, diags) = run(
            r#"function show(n: string | null, u: number | undefined): string { return `${n} ${u}`; }"#,
        );
        assert!(diags.is_empty(), "{diags:?}");
        let conversions = typed
            .expr_ids()
            .unwrap()
            .filter(|id| {
                matches!(
                    typed.try_expr(*id).unwrap().kind,
                    TypedExprKind::IntrinsicCall {
                        kind: crate::Intrinsic::ToString,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(conversions, 2);
    }

    // ----------------------- namespace-member calls -----------------------

    /// Synthetic package exercising the three argument shapes a namespace
    /// call must bind: a trailing optional (defaulted) param, a rest param,
    /// and a generic. No stdlib package carries a rest param, so the shapes
    /// are declared directly here.
    fn ns_test_package() -> crate::PackageDeclaration {
        use crate::{DefaultValue, Param, Span, ValueKind, ValueSymbol};

        fn func(name: &str, generics: Vec<String>, params: Vec<Param>, ret: Type) -> ValueSymbol {
            ValueSymbol {
                name: name.to_string(),
                mangled_name: crate::mangle::package_symbol("test:ns", name),
                declaration_span: Span::at(crate::FileId(0)),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: crate::GenericParameters::unconstrained(generics),
                    params,
                    ret,
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            }
        }

        let mut defs = crate::PackageDeclaration::with_package("test:ns");
        defs.values.insert(
            "opt".to_string(),
            func(
                "opt",
                Vec::new(),
                vec![
                    Param::new("a", Type::Number),
                    Param::with_default("b", Type::Number, DefaultValue::Number(5.0)),
                ],
                Type::Number,
            ),
        );
        defs.values.insert(
            "sum".to_string(),
            func(
                "sum",
                Vec::new(),
                vec![Param::rest("nums", Type::Array(Box::new(Type::Number)))],
                Type::Number,
            ),
        );
        defs.values.insert(
            "identity".to_string(),
            func(
                "identity",
                vec!["T".to_string()],
                vec![Param::new("x", Type::TypeVar("T".to_string()))],
                Type::TypeVar("T".to_string()),
            ),
        );
        defs
    }

    /// First call-shaped node in the typed AST (namespace calls lower to a
    /// `Call` or, when generic, a `GenericCall`).
    fn first_call_arg_count(ta: &TypedAst) -> usize {
        for i in 0..ta.exprs_len() {
            match &ta.try_expr(crate::ExprId(i as u32)).unwrap().kind {
                TypedExprKind::Call { args, .. } => return args.len(),
                TypedExprKind::GenericCall { args, .. } => return args.len(),
                _ => {}
            }
        }
        panic!("no call node found");
    }

    #[test]
    fn namespace_call_omits_trailing_optional_arg() {
        let pkg = ns_test_package();
        let (ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(): void { const r: number = ns.opt(1); }"#,
            &[&pkg],
        );
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        // the defaulted `b = 5` is synthesized, so the lowered call is arity-2.
        assert_eq!(first_call_arg_count(&ta), 2);
    }

    #[test]
    fn namespace_call_binds_rest_param() {
        let pkg = ns_test_package();
        let (ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(): void { const r: number = ns.sum(1, 2, 3); }"#,
            &[&pkg],
        );
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        // the three trailing args pack into one rest array, so arity-1.
        assert_eq!(first_call_arg_count(&ta), 1);
    }

    #[test]
    fn namespace_call_to_generic_function_infers_return() {
        let pkg = ns_test_package();
        let (ta, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(): void { const r: number = ns.identity(42); }"#,
            &[&pkg],
        );
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        // `T` binds to `number` from the argument; the call lowers to a
        // `GenericCall` (single arg, no spurious arity rejection).
        assert_eq!(first_call_arg_count(&ta), 1);
    }

    #[test]
    fn namespace_call_too_few_args_still_errors() {
        let pkg = ns_test_package();
        let (_, diags) = run_with_packages(
            r#"import ns from "test:ns";
               function main(): void { const r: number = ns.opt(); }"#,
            &[&pkg],
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Expected 1-2 arguments, but got 0.")),
            "expected arity diagnostic, got: {diags:?}",
        );
    }

    /// Typecheck `source` against the real `submilli:llm` declaration.
    fn run_with_llm(source: &str) -> (TypedAst, Vec<crate::Diagnostic>) {
        let llm = crate::stdlib::llm::declaration::package_declaration();
        run_with_packages(source, &[&llm])
    }

    /// Every `llm.call`/`llm.batch` in `ta`, as (it passes one type argument,
    /// the call's `return_cast`). Mirrors `session_get_calls`.
    fn llm_calls(ta: &TypedAst) -> Vec<(bool, Option<Type>)> {
        let mut out = Vec::new();
        for i in 0..ta.exprs_len() {
            let expr = ta.try_expr(crate::ExprId(i as u32)).unwrap();
            let TypedExprKind::GenericCall {
                mangled,
                type_args,
                return_cast,
                ..
            } = &expr.kind
            else {
                continue;
            };
            if !is_llm_call(mangled) {
                continue;
            }
            out.push((type_args.len() == 1, return_cast.clone()));
        }
        out
    }

    /// How many llm calls sit directly under a `Cast`: the old lowering,
    /// which the envelope made unnecessary.
    fn llm_calls_wrapped_in_cast(ta: &TypedAst) -> usize {
        let mut count = 0;
        for i in 0..ta.exprs_len() {
            let expr = ta.try_expr(crate::ExprId(i as u32)).unwrap();
            let TypedExprKind::Cast { value, .. } = &expr.kind else {
                continue;
            };
            if let TypedExprKind::GenericCall { mangled, .. } = &ta.try_expr(*value).unwrap().kind
                && is_llm_call(mangled)
            {
                count += 1;
            }
        }
        count
    }

    /// A typed llm call: the declared `call`/`batch`.
    fn is_llm_call(mangled: &crate::MangledName) -> bool {
        crate::stdlib::llm::declaration::is_checked_call(mangled)
            || crate::stdlib::llm::declaration::is_checked_batch(mangled)
    }

    /// The argument count of every typed llm call, in call order: the public
    /// parameters are all a call carries.
    fn llm_argument_counts(ta: &TypedAst) -> Vec<usize> {
        let mut out = Vec::new();
        for i in 0..ta.exprs_len() {
            let expr = ta.try_expr(crate::ExprId(i as u32)).unwrap();
            if let TypedExprKind::GenericCall { mangled, args, .. } = &expr.kind
                && is_llm_call(mangled)
            {
                out.push(args.len());
            }
        }
        out
    }

    /// The schema each `llm.call`/`llm.batch` in `ta` sends, in call order:
    /// the one recorded for its `T`, which every descriptor of that type
    /// carries.
    fn llm_schemas(ta: &TypedAst) -> Vec<Option<String>> {
        let mut out = Vec::new();
        for i in 0..ta.exprs_len() {
            let expr = ta.try_expr(crate::ExprId(i as u32)).unwrap();
            let TypedExprKind::GenericCall {
                mangled, type_args, ..
            } = &expr.kind
            else {
                continue;
            };
            if !is_llm_call(mangled) {
                continue;
            }
            out.push(
                type_args
                    .first()
                    .and_then(|ty| crate::codegen::descriptor_schema::schema_of(ta, ty)),
            );
        }
        out
    }

    const SEVERITY: &str = "interface Severity { level: string; score: number; }";

    /// R5: a typed call passes `T`, and the schema codegen emits for `T` is a
    /// fully inlined compile-time constant.
    #[test]
    fn typed_llm_call_passes_t_and_its_type_has_a_schema() {
        let src = format!(
            "import llm from \"submilli:llm\"; {SEVERITY} \
             function main(): void {{ const s = llm.call<Severity>(\"m\", \"p\"); }}"
        );
        let (ta, diags) = run_with_llm(&src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");

        let shapes = llm_calls(&ta);
        assert_eq!(shapes.len(), 1, "expected one call, got {shapes:?}");
        assert!(shapes[0].0, "call<Severity> passes its type argument");

        let schemas = llm_schemas(&ta);
        assert_eq!(schemas.len(), 1, "expected one call, got {schemas:?}");
        let schema = schemas[0].as_deref().expect("a typed call sends a schema");
        let parsed: serde_json::Value = serde_json::from_str(schema).expect("schema is JSON");
        assert_eq!(parsed["type"], "object", "schema: {schema}");
        assert_eq!(parsed["properties"]["level"]["type"], "string");
        assert_eq!(parsed["properties"]["score"]["type"], "number");
        assert!(
            !schema.contains("$ref") && !schema.contains("$defs"),
            "the schema must be fully inlined (KTD5): {schema}",
        );
    }

    /// Nested and optional fields are carried into the schema and into the
    /// check, rather than being flattened to a bare `object`.
    #[test]
    fn nested_and_optional_fields_reach_the_schema_and_the_check() {
        let src = "import llm from \"submilli:llm\"; \
                   interface Inner { tag: string; } \
                   interface Outer { inner: Inner; note?: string; } \
                   function main(): void { const o = llm.call<Outer>(\"m\", \"p\"); }";
        let (ta, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");

        let schema = llm_schemas(&ta)[0].clone().expect("schema emitted");
        let parsed: serde_json::Value = serde_json::from_str(&schema).expect("schema is JSON");
        // The nested interface is inlined in full, not referenced.
        assert_eq!(
            parsed["properties"]["inner"]["properties"]["tag"]["type"], "string",
            "nested field lost its shape: {schema}",
        );
        // An optional field is present but not required; a required-only
        // `inner` is what distinguishes the two.
        let required: Vec<&str> = parsed["required"]
            .as_array()
            .expect("required list")
            .iter()
            .map(|v| v.as_str().expect("string"))
            .collect();
        assert!(required.contains(&"inner"), "schema: {schema}");
        assert!(
            !required.contains(&"note"),
            "an optional field must not be required: {schema}",
        );

        let shapes = llm_calls(&ta);
        assert_eq!(shapes, vec![(true, None)], "shapes: {shapes:?}");
    }

    /// The soundness invariant, and the one most at risk of silently
    /// regressing: a `call<T>` keeps the declared `call` as its callee with
    /// exactly the written arguments — the descriptor is the call's environment,
    /// never a parameter — the call must NOT carry a `return_cast` (a
    /// `ref.cast`, a representation-only narrow that verifies nothing), and
    /// no `Cast` wraps the call, since the host stores in `value` only what
    /// the descriptor accepted.
    #[test]
    fn typed_llm_call_keeps_its_declared_arguments_and_never_a_return_cast() {
        let src = format!(
            "import llm from \"submilli:llm\"; {SEVERITY} \
             function main(): void {{ const s = llm.call<Severity>(\"m\", \"p\"); }}"
        );
        let (ta, diags) = run_with_llm(&src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");

        let shapes = llm_calls(&ta);
        assert_eq!(shapes.len(), 1, "expected one checked call, got {shapes:?}");
        assert!(shapes[0].0, "call<Severity> passes its type argument");
        assert_eq!(
            shapes[0].1, None,
            "call<Severity> kept an unsound return_cast: {shapes:?}",
        );
        assert_eq!(
            llm_argument_counts(&ta),
            vec![3],
            "a typed call carries only the model, the prompt and the defaulted files"
        );
        assert_eq!(
            llm_calls_wrapped_in_cast(&ta),
            0,
            "an envelope call needs no cast around it"
        );
    }

    /// The same invariant across every import form. The gate matches the
    /// package-export mangled name, so an alias, a named import, and a
    /// namespace import must all land on the checked path identically —
    /// mirroring `fixtures/imports/session_*`.
    #[test]
    fn no_import_form_of_llm_call_keeps_a_return_cast() {
        let src = format!(
            "import llm from \"submilli:llm\"; \
             import ai from \"submilli:llm\"; \
             import {{ call }} from \"submilli:llm\"; \
             import * as everything from \"submilli:llm\"; {SEVERITY} \
             function main(): void {{ \
               const a = llm.call<Severity>(\"m\", \"p\"); \
               const b = ai.call<Severity>(\"m\", \"p\"); \
               const c = call<Severity>(\"m\", \"p\"); \
               const d = everything.call<Severity>(\"m\", \"p\"); }}"
        );
        let (ta, diags) = run_with_llm(&src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(
            llm_calls(&ta),
            vec![(true, None), (true, None), (true, None), (true, None)],
            "every import form must produce a checked, uncast call",
        );

        // And no raw `GenericCall` on the symbol survives with a `return_cast`,
        // whichever form produced it.
        for i in 0..ta.exprs_len() {
            let expr = ta.try_expr(crate::ExprId(i as u32)).unwrap();
            if let TypedExprKind::GenericCall {
                mangled,
                return_cast,
                ..
            } = &expr.kind
                && is_llm_call(mangled)
            {
                assert_eq!(*return_cast, None, "an llm call kept a return_cast");
            }
        }
    }

    /// Every import form also records the same schema — the gate is not
    /// keyed on the receiver, so an aliased or namespace import must not
    /// silently fall through to the untyped path.
    #[test]
    fn every_import_form_emits_the_same_schema() {
        let src = format!(
            "import llm from \"submilli:llm\"; \
             import ai from \"submilli:llm\"; \
             import {{ call }} from \"submilli:llm\"; \
             import * as everything from \"submilli:llm\"; {SEVERITY} \
             function main(): void {{ \
               const a = llm.call<Severity>(\"m\", \"p\"); \
               const b = ai.call<Severity>(\"m\", \"p\"); \
               const c = call<Severity>(\"m\", \"p\"); \
               const d = everything.call<Severity>(\"m\", \"p\"); }}"
        );
        let (ta, diags) = run_with_llm(&src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");

        let schemas = llm_schemas(&ta);
        assert_eq!(schemas.len(), 4, "expected four calls, got {schemas:?}");
        let first = schemas[0].as_deref().expect("a typed call sends a schema");
        for (i, s) in schemas.iter().enumerate() {
            assert_eq!(
                s.as_deref(),
                Some(first),
                "import form {i} emitted a different schema",
            );
        }
    }

    /// `batch<T>` takes the same path: `T` passed, no `return_cast`, and a
    /// schema for one response rather than for the array.
    #[test]
    fn typed_llm_batch_passes_t_and_sends_one_response_schema() {
        let src = format!(
            "import llm from \"submilli:llm\"; {SEVERITY} \
             function main(): void {{ const s = llm.batch<Severity>(\"m\", [\"p\"]); }}"
        );
        let (ta, diags) = run_with_llm(&src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(llm_calls(&ta), vec![(true, None)]);
        assert_eq!(llm_calls_wrapped_in_cast(&ta), 0);

        let schema = llm_schemas(&ta)[0].clone().expect("schema emitted");
        let parsed: serde_json::Value = serde_json::from_str(&schema).expect("schema is JSON");
        assert_eq!(parsed["type"], "object", "schema: {schema}");
        assert_eq!(parsed["properties"]["level"]["type"], "string");
    }

    /// `T` has no default. With nothing to supply it, the call is an error
    /// whose help names the text form, rather than a silent `unknown`.
    #[test]
    fn an_llm_call_without_its_type_argument_is_an_error_naming_the_text_form() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const c = llm.call(\"m\", \"p\"); }";
        let (ta, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("`llm.call` needs its type argument"))
            .unwrap_or_else(|| panic!("expected the missing-T error, got: {diags:?}"));
        assert!(
            d.help.iter().any(|h| h.contains("llm.text(model, prompt)")),
            "{:?}",
            d.help
        );
        assert!(llm_schemas(&ta).is_empty(), "the call is not built");
    }

    /// `llm.batch` names itself and its own text form, `llm.texts`.
    #[test]
    fn an_llm_batch_without_its_type_argument_names_texts() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const c = llm.batch(\"m\", [\"p\"]); }";
        let (_, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("`llm.batch` needs its type argument"))
            .unwrap_or_else(|| panic!("expected the missing-T error, got: {diags:?}"));
        assert!(
            d.help
                .iter()
                .any(|h| h.contains("llm.texts(model, prompts)")),
            "{:?}",
            d.help
        );
    }

    /// A call already reported for its arguments is not reported again for
    /// its type argument.
    #[test]
    fn a_wrong_argument_count_is_the_only_diagnostic() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const c = llm.call(\"m\"); }";
        let (_, diags) = run_with_llm(src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(
            diags[0]
                .message
                .contains("Expected 2-3 arguments, but got 1."),
            "{diags:?}"
        );
    }

    /// `Completion<T>` is a generic alias: a binding expected as
    /// `Completion<V>` supplies `T = V` argument to argument, so `call` is
    /// typed the way `batch` is under `Completion<V>[]`.
    #[test]
    fn a_completion_annotation_supplies_the_type_argument_of_call() {
        let src = "import llm from \"submilli:llm\"; \
                   interface V { label: string; } \
                   function main(): void { \
                     const c: llm.Completion<V> = llm.call(\"m\", \"p\"); }";
        let (ta, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let schema = llm_schemas(&ta)[0]
            .clone()
            .expect("the annotation supplies `T` and the call sends its schema");
        assert!(schema.contains("\"label\""), "{schema}");
    }

    /// A union flattens the alias into its members, so an optional binding,
    /// `Completion<V> | undefined`, does not supply `T`: the program writes it.
    #[test]
    fn an_optional_completion_annotation_needs_a_written_type_argument() {
        let src = "import llm from \"submilli:llm\"; \
                   interface V { label: string; } \
                   function main(): void { \
                     let c: llm.Completion<V> | undefined = llm.call(\"m\", \"p\"); \
                     let d: llm.Completion<V> | undefined = llm.call<V>(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(
            diags[0].message.contains("needs its type argument"),
            "{diags:?}"
        );
    }

    /// An expected type supplies `T` whatever it is, `string` included: a
    /// call whose result is expected as `Completion<string>` is the typed
    /// `call<string>`, asking for a JSON string. The text is `llm.text`.
    #[test]
    fn an_expected_string_type_argument_is_still_a_typed_call() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { \
                     const xs: llm.Completion<string>[] = llm.batch(\"m\", [\"p\"]); }";
        let (ta, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(
            llm_schemas(&ta),
            vec![Some("{\"type\":\"string\"}".to_string())]
        );
    }

    /// An expected type that supplies `T` makes the call typed: the schema of
    /// `V` is recorded and sent, and each response is checked against it.
    /// Array element unification is what lets `batch` take `T` from the
    /// binding's annotation.
    #[test]
    fn a_type_argument_supplied_by_the_expected_type_is_a_typed_call() {
        let src = "import llm from \"submilli:llm\"; \
                   interface V { label: string; } \
                   function main(): void { \
                     const arr: llm.Completion<V>[] = llm.batch(\"m\", [\"p\"]); }";
        let (ta, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        let schema = llm_schemas(&ta)[0]
            .clone()
            .expect("the pinned `T` sends a schema");
        let parsed: serde_json::Value = serde_json::from_str(&schema).expect("schema is JSON");
        assert_eq!(parsed["properties"]["label"]["type"], "string", "{schema}");
    }

    /// The schema is a function of the type: `call<string>` records the
    /// schema of a JSON string under `string`, and the text form records
    /// nothing at all.
    #[test]
    fn the_text_form_records_no_descriptor_and_call_string_asks_for_json() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const a = llm.text(\"m\", \"p\"); \
                                           const b = llm.call<string>(\"m\", \"p\"); \
                                           if (a.ok) { const t: string = a.value; } }";
        let (ta, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert_eq!(
            llm_schemas(&ta),
            vec![Some("{\"type\":\"string\"}".to_string())],
            "only the typed call is a generic call with a schema",
        );
    }

    /// `texts` returns `Completion<string>[]`, so a per-element `ok` is
    /// readable.
    #[test]
    fn llm_texts_returns_completion_array() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const r = llm.texts(\"m\", [\"p\"]); \
                                           const ok = r[0].ok; }";
        let (_, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    /// R7: a *written* `<unknown>` is the error, because it asks for a check
    /// that cannot exist and a schema that would constrain nothing.
    #[test]
    fn written_unknown_type_argument_is_rejected() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const v = llm.call<unknown>(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("llm.call<unknown>"))
            .unwrap_or_else(|| panic!("expected an unknown rejection, got: {diags:?}"));
        assert!(
            d.message.contains("admits every value"),
            "message must say why: {}",
            d.message,
        );
        assert!(
            d.help.iter().any(|h| h.contains("llm.call<Severity>")),
            "help must show the fix: {:?}",
            d.help,
        );
    }

    /// A generic forwards its own `T` into `llm.call<T>` and `llm.batch<T>`:
    /// the schema is the caller's type's, carried by the descriptor the caller
    /// built, so nothing is gated here.
    #[test]
    fn a_generic_forwards_its_type_parameter_to_llm_calls() {
        let src = "import llm from \"submilli:llm\"; \
                   function classify<T>(p: string): llm.Completion<T> { return llm.call<T>(\"m\", p); } \
                   function each<T>(ps: string[]): llm.Completion<T>[] { return llm.batch<T>(\"m\", ps); } \
                   interface V { label: string; } \
                   function main(): void { const c = classify<V>(\"p\"); const d = each<V>([\"p\"]); }";
        let (_, diags) = run_with_llm(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    /// `session.get` needs only a predicate, and a descriptor built from a
    /// forwarded parameter tests through it, so `session.get<T[]>` inside a
    /// generic checks against the array of whatever its caller names.
    #[test]
    fn session_get_accepts_a_type_built_from_a_type_parameter() {
        let src = "import session from \"submilli:session\"; \
                   function loadAll<T>(k: string): T[] | undefined { return session.get<T[]>(k); } \
                   function main(): void { const n = loadAll<number>(\"k\"); }";
        let (_, diags) = run_with_session(src);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
    }

    /// A type built from a type parameter has no schema anywhere: its
    /// descriptor is assembled where the parameter is unknown. The error says
    /// to forward the parameter itself.
    #[test]
    fn a_type_built_from_a_type_parameter_is_rejected() {
        let src = "import llm from \"submilli:llm\"; \
                   function many<T>(p: string): llm.Completion<T[]> { return llm.call<T[]>(\"m\", p); } \
                   function main(): void { const c = many<number>(\"p\"); }";
        let (_, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("built from a type parameter"))
            .unwrap_or_else(|| panic!("expected the open-type rejection, got: {diags:?}"));
        assert!(
            d.help.iter().any(|h| h.contains("`llm.call<T>`")),
            "help names the forwarding form: {:?}",
            d.help,
        );
    }

    /// KTD5: the schema surface is strictly narrower than the cast surface. A
    /// `Uint8Array` field is a legal `as` target and has no JSON form, so only
    /// the schema gate catches it — and the diagnostic names the field.
    #[test]
    fn a_type_outside_the_schema_surface_is_rejected_naming_the_field() {
        let src = "import llm from \"submilli:llm\"; \
                   interface Blob { blob: Uint8Array; } \
                   function main(): void { const b = llm.call<Blob>(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("has no JSON Schema"))
            .unwrap_or_else(|| panic!("expected a schema rejection, got: {diags:?}"));
        assert!(
            d.message.contains("field `blob`"),
            "the diagnostic must name the offending field: {}",
            d.message,
        );

        // Control: the same type IS accepted by the cast gate, which is what
        // makes the second gate load-bearing rather than redundant.
        let cast_src = "interface Blob { blob: Uint8Array; } \
                        function main(): void { const v: unknown = null; const b = v as Blob; }";
        let (_, cast_diags) = run(cast_src);
        assert!(
            cast_diags.is_empty(),
            "`as Blob` must still be legal — otherwise the schema gate proves nothing: \
             {cast_diags:?}",
        );
    }

    /// A recursive type has no finite inlining, and the reject names the field
    /// that closes the cycle rather than only the type.
    #[test]
    fn a_recursive_type_is_rejected_naming_the_closing_field() {
        let src = "import llm from \"submilli:llm\"; \
                   interface Node { value: string; next: Node | null; } \
                   function main(): void { const n = llm.call<Node>(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        let d = diags
            .iter()
            .find(|d| d.message.contains("has no JSON Schema"))
            .unwrap_or_else(|| panic!("expected a schema rejection, got: {diags:?}"));
        assert!(
            d.message.contains("field `next`"),
            "must name the field that closes the cycle: {}",
            d.message,
        );
    }

    /// A `Type::Error` has already reported its own diagnostic. The schema
    /// emitter still rejects it — there is no schema — but the rejection is
    /// `cascading` and must stay silent rather than blame the same mistake
    /// twice.
    #[test]
    fn declared_builtins_do_not_change_the_checker() {
        let (_, diags) = run("let f: Function = (() => 1);");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("Cannot find name 'Function'.")),
            "{diags:?}"
        );
        let (_, diags) = run("const x = JSON;");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("compiler intrinsic")),
            "{diags:?}"
        );
        for source in [
            "function main(): string { return \"ab\"[0]; }",
            "function main(): number { const b = Uint8Array.fromArray([1]); return b[0]; }",
            "function main(): unknown { return JSON.parse(\"{}\"); }",
            "function main(): void { assert(true); }",
            "function main(): number { const f = (a: number, b: number) => a; return f.length; }",
            "function main(): bigint { return BigInt.fromString(\"1\"); }",
        ] {
            let (_, diags) = run(source);
            assert!(diags.is_empty(), "{source}\n{diags:?}");
        }
        // The declarations must not leak into mapped types, heritage, or the
        // constructor's structural members.
        for source in [
            "type P = Partial<String>; function f(p: P): string { return p[0]; }",
            "interface S extends String {} function f(s: S): string { return s[0]; }",
            "function f(k: keyof BigIntConstructor): void {} function main(): void { f(\"fromString\"); }",
        ] {
            let (_, diags) = run(source);
            assert!(!diags.is_empty(), "still rejected:\n{source}\n{diags:?}");
        }
    }

    #[test]
    fn a_cascading_schema_reject_emits_no_second_diagnostic() {
        let src = "import llm from \"submilli:llm\"; \
                   function main(): void { const x = llm.call<NoSuchType>(\"m\", \"p\"); }";
        let (_, diags) = run_with_llm(src);
        assert!(
            !diags
                .iter()
                .any(|d| d.message.contains("has no JSON Schema")),
            "an already-failed type must not cascade a schema diagnostic: {diags:?}",
        );
        assert_eq!(
            diags.len(),
            1,
            "exactly the original unresolved-type diagnostic: {diags:?}",
        );
    }
}

#[cfg(test)]
mod invariant_tests {
    use super::*;

    #[test]
    fn mismatched_template_and_nonnull_dispatch_return_internal_errors() {
        super::super::test_support::with_inferer(|tc| {
            let span = Span::at(crate::FileId(0));
            assert!(matches!(
                tc.lower_template_literal(Vec::new(), Vec::new(), Vec::new(), None, span),
                Err(CompilerFailure::Internal { .. })
            ));
            let part = ChainPart::NonNull { span };
            assert!(matches!(
                chain_step_phrasing(&part),
                Err(CompilerFailure::Internal { .. })
            ));
            assert!(matches!(
                namespace_fix_forms("Math", &part),
                Err(CompilerFailure::Internal { .. })
            ));
        });
    }
}

/// Whether `ty` holds an error type anywhere a cast compares, as `<error>[]` does.
fn has_error_component(ty: &Type) -> bool {
    match ty.peel() {
        Type::Error => true,
        Type::Array(inner) => has_error_component(inner),
        Type::Tuple(members) => members.all_types().any(has_error_component),
        Type::Union(members) => members.iter().any(has_error_component),
        _ => false,
    }
}
