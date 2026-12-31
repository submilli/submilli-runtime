//! The JSON Schema a type descriptor carries.
//!
//! Codegen computes it once per descriptor type, the way it builds the type's
//! predicate: from the type itself, the structural tests the typechecker
//! recorded for its named parts (`TypedAst::runtime_type_tests`), and the
//! declaration of a part it recorded no test for. A
//! data-only interface becomes the object of its members; the result is
//! described by the shared emitter, `typechecker::json_schema`, which also
//! backs the typechecker's gate on `llm.call<T>`. A type with no JSON Schema
//! (a function, `bigint`, `Uint8Array`, `unknown`, a class, an enum, a
//! recursive or method-bearing interface) has none, and its descriptor
//! carries `null`. So does a type whose schema would exceed
//! [`MAX_SCHEMA_BYTES`](crate::stdlib::json_schema::MAX_SCHEMA_BYTES), the
//! most a request may carry; the gate refuses a direct call at such a type
//! for the same reason, and
//! [`require_direct_schema`](crate::codegen::runtime_descriptors::require_direct_schema)
//! turns any remaining disagreement on a direct call into a compile-time
//! internal failure.

use std::collections::BTreeMap;

use crate::codegen::recursive_validators::ValidatorBodies;
use crate::mangle::MangledName;
use crate::stdlib::json_schema::MAX_SCHEMA_BYTES;
use crate::type_size::{TypeLimits, measure};
use crate::{
    FieldNarrowingTest, IndexSignature, InterfaceNarrowingTest, ObjectField, Type, TypedAst,
};

/// The JSON Schema of `ty`, or `None` when it has none or it is too large.
pub(crate) fn schema_of(ta: &TypedAst, bodies: &ValidatorBodies, ty: &Type) -> Option<String> {
    // The walk charges each node no more than the bytes it serializes to, so
    // a type that spends the budget is over the byte bound: the budget stops
    // an exponential inlining (an interface DAG) before it is built.
    let mut walk = Walk {
        ta,
        bodies,
        limits: TypeLimits::default(),
        open: Vec::new(),
        level: 0,
        bytes_left: MAX_SCHEMA_BYTES,
    };
    let structural = walk.structural(ty)?;
    let schema = crate::typechecker::json_schema::json_schema(&structural)
        .ok()?
        .to_string();
    (schema.len() <= MAX_SCHEMA_BYTES).then_some(schema)
}

struct Walk<'a> {
    ta: &'a TypedAst,
    bodies: &'a ValidatorBodies,
    limits: TypeLimits,
    /// The interfaces and aliases being inlined on this path, outermost first.
    open: Vec<OpenReference>,
    /// How many types are open around the current one.
    level: usize,
    /// A lower bound on the bytes the schema still has room for.
    bytes_left: usize,
}

struct OpenReference {
    ty: Type,
    /// The size of `ty` in type nodes.
    nodes: u64,
    /// How often the declaration was opened inside itself at larger type
    /// arguments, up to here.
    growths: u32,
}

/// The most times a declaration may be opened inside itself at larger type
/// arguments. A nest that ends opens it at smaller ones (`Box<Box<number>>`),
/// so one that keeps growing holds itself and has no end.
const MAX_GROWTHS: u32 = 32;

/// The fewest bytes an object schema serializes to:
/// `{"type":"object","properties":{},"required":[],"additionalProperties":false}`
/// is 76, so 64 is a safe floor.
const OBJECT_BYTES: usize = 64;

/// The most types open around one another, which bounds the native stack. A
/// front end's schema gate must admit no deeper nest.
const MAX_SCHEMA_LEVELS: usize = 2000;

impl Walk<'_> {
    /// `ty` with every data-only interface replaced by the object of its
    /// members, recursively, so the emitter sees only structural types.
    /// `None` when a part cannot be described (a method-bearing or recursive
    /// interface), the nest is too deep, or the budget runs out.
    fn structural(&mut self, ty: &Type) -> Option<Type> {
        if self.level >= MAX_SCHEMA_LEVELS {
            return None;
        }
        self.level += 1;
        let structural = self.structural_part(ty);
        self.level -= 1;
        structural
    }

    fn structural_part(&mut self, ty: &Type) -> Option<Type> {
        self.charge(1)?;
        Some(match ty {
            Type::InterfaceRef { .. } | Type::AliasRef { .. } => return self.named(ty),
            Type::Object {
                fields,
                index,
                more_indexes,
            } => self.object(fields, index, more_indexes)?,
            Type::Array(element) => Type::Array(Box::new(self.structural(element)?)),
            Type::Tuple(tuple) => Type::Tuple(
                tuple
                    .try_map(|element| self.structural(element).ok_or(()))
                    .ok()?,
            ),
            Type::Union(members) => Type::Union(
                members
                    .iter()
                    .map(|member| self.structural(member))
                    .collect::<Option<Vec<_>>>()?,
            ),
            Type::Alias { ty: body, .. } | Type::Readonly(body) => self.structural(body)?,
            // `T & { … }`: at a concrete `T`, the shape is only a part of it.
            Type::Refined { original, ty: body } => {
                if !original.lowers_to_erased_slot() {
                    return None;
                }
                self.structural(body)?
            }
            // Primitives, literals, and every type the emitter rejects on its own.
            other => other.clone(),
        })
    }

    /// The body of an interface or an alias. A front end need not record a test
    /// for one it only meets in the type arguments of another instance of an
    /// interface (`User` in `Box<Box<User>>`), so its declaration stands in.
    fn named(&mut self, ty: &Type) -> Option<Type> {
        let key = ty.lowered().clone();
        let body = match self.ta.runtime_type_tests.get(&key) {
            Some(FieldNarrowingTest::Interface(test)) => data_object(test)?,
            _ => self.bodies.plain_data_body(&key, &self.limits)?,
        };
        self.open(key)?;
        let body = self.structural(&body);
        self.open.pop();
        body
    }

    /// Opens the reference `ty`, or gives `None` when it holds itself.
    fn open(&mut self, ty: Type) -> Option<()> {
        let nodes = measure(&ty, u64::MAX, u32::MAX).ok()?.nodes;
        let is_open = |open: &OpenReference| open.nodes == nodes && open.ty == ty;
        if self.open.iter().any(is_open) {
            return None;
        }
        let enclosing = self
            .open
            .iter()
            .rfind(|open| declaration(&open.ty) == declaration(&ty));
        let growths = enclosing.map_or(0, |open| open.growths + u32::from(nodes > open.nodes));
        if growths > MAX_GROWTHS {
            return None;
        }
        self.open.push(OpenReference { ty, nodes, growths });
        Some(())
    }

    /// Spend `bytes` of the budget; `None` once it is gone.
    fn charge(&mut self, bytes: usize) -> Option<()> {
        self.bytes_left = self.bytes_left.checked_sub(bytes)?;
        Some(())
    }

    fn object(
        &mut self,
        fields: &BTreeMap<String, ObjectField>,
        index: &Option<IndexSignature>,
        more_indexes: &[IndexSignature],
    ) -> Option<Type> {
        self.charge(OBJECT_BYTES)?;
        let mut structural_fields = BTreeMap::new();
        for (name, field) in fields {
            // `"name":` in `properties`, at the least.
            self.charge(name.len() + 3)?;
            let ty = self.structural(&field.ty)?;
            structural_fields.insert(
                name.clone(),
                ObjectField {
                    ty,
                    optional: field.optional,
                    readonly: field.readonly,
                    method: field.method,
                },
            );
        }
        let mut indexes = Vec::new();
        for index in crate::stored_index_signatures(index, more_indexes) {
            indexes.push(IndexSignature {
                string_keyof_includes_number: index.string_keyof_includes_number,
                key: index.key.clone(),
                value: Box::new(self.structural(&index.value)?),
                readonly: index.readonly,
            });
        }
        let (index, more_indexes) = crate::split_index_signatures(indexes);
        Some(Type::Object {
            more_indexes,
            fields: structural_fields,
            index,
        })
    }
}

fn declaration(reference: &Type) -> Option<&MangledName> {
    match reference {
        Type::InterfaceRef { mangled, .. } | Type::AliasRef { mangled, .. } => Some(mangled),
        _ => None,
    }
}

/// The object of the members of a data-only interface; `None` for one that
/// has methods or a call signature, or that no plain object satisfies.
fn data_object(test: &InterfaceNarrowingTest) -> Option<Type> {
    (test.methods.is_empty() && test.call.is_none() && test.shape_allowed).then(|| Type::Object {
        fields: test.members.clone(),
        index: test.index.clone(),
        more_indexes: test.more_indexes.clone(),
    })
}

#[cfg(test)]
mod tests {
    use crate::codegen::recursive_validators::ValidatorBodies;
    use crate::{Type, TypedAst, TypedExprKind};

    /// The type argument of every `id<…>` call in `source`, in call order,
    /// with the typed AST they were inferred in.
    fn type_arguments(source: &str) -> (TypedAst, Vec<Type>) {
        let ta = super::super::tests::type_check(source);
        let mut out = Vec::new();
        for i in 0..ta.exprs_len() {
            if let TypedExprKind::GenericCall { type_args, .. } =
                &ta.try_expr(crate::ExprId(i as u32)).unwrap().kind
            {
                out.extend(type_args.iter().cloned());
            }
        }
        (ta, out)
    }

    fn schema_of(ta: &TypedAst, ty: &Type) -> Option<String> {
        let bodies = ValidatorBodies::collect(ta, []).expect("validator bodies");
        super::schema_of(ta, &bodies, ty)
    }

    fn schema(ta: &TypedAst, ty: &Type) -> Option<serde_json::Value> {
        schema_of(ta, ty).map(|text| serde_json::from_str(&text).expect("schema is JSON"))
    }

    /// Interfaces are inlined in full, nested ones included; an optional
    /// member is not required; records describe their values.
    #[test]
    fn data_interfaces_are_inlined_with_their_members() {
        let (ta, args) = type_arguments(
            "interface Inner { tag: string; } \
             interface Outer { inner: Inner; note?: string; counts: Record<string, number>; } \
             function id<T>(x: unknown): unknown { return x; } \
             function main(): void { id<Outer>(1); }",
        );
        let outer = schema(&ta, &args[0]).expect("Outer has a schema");
        assert_eq!(
            outer["properties"]["inner"]["properties"]["tag"]["type"],
            "string"
        );
        assert_eq!(
            outer["properties"]["counts"]["additionalProperties"]["type"],
            "number"
        );
        let required: Vec<&str> = outer["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|v| v.as_str().expect("name"))
            .collect();
        assert!(
            required.contains(&"inner") && !required.contains(&"note"),
            "{outer}"
        );
    }

    /// Unions, tuples, literals and primitives map directly.
    #[test]
    fn structural_types_map_directly() {
        let (ta, args) = type_arguments(
            "function id<T>(x: unknown): unknown { return x; } \
             function main(): void { id<string | null>(1); id<[number, \"a\" | \"b\"]>(1); }",
        );
        assert_eq!(
            schema(&ta, &args[0]).expect("a union"),
            serde_json::json!({ "anyOf": [{ "type": "string" }, { "type": "null" }] })
        );
        let tuple = schema(&ta, &args[1]).expect("a tuple");
        assert_eq!(tuple["prefixItems"][0]["type"], "number", "{tuple}");
    }

    /// A schema past the byte bound is none: an interface DAG that doubles at
    /// every level is refused by the budget instead of being inlined.
    #[test]
    fn a_schema_over_the_bound_is_none_and_stops_early() {
        let mut source = String::from("interface A0 { v: number; } ");
        for level in 1..=40 {
            source.push_str(&format!(
                "interface A{level} {{ a: A{prev}; b: A{prev}; }} ",
                prev = level - 1
            ));
        }
        source.push_str(
            "function id<T>(x: unknown): unknown { return x; } \
             function main(): void { id<A40>(1); id<A3>(1); }",
        );
        let (ta, args) = type_arguments(&source);
        let started = std::time::Instant::now();
        assert_eq!(schema_of(&ta, &args[0]), None, "the DAG is over the bound");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(
            schema_of(&ta, &args[1]).is_some(),
            "a small one still has a schema"
        );
    }

    /// A generic interface nested in its own type argument has the schema of
    /// the same shape written out, though only its generic form was recorded
    /// for the inner instance.
    #[test]
    fn an_interface_nested_in_its_own_type_argument_is_inlined() {
        let (ta, args) = type_arguments(
            "interface Box<T> { v: T; note?: T | null; } \
             interface Pair<A, B> { a: A; b: B[]; } \
             type Written<T> = { v: T; note?: T | null }; \
             type WrittenPair<A, B> = { a: A; b: B[] }; \
             function id<T>(x: unknown): unknown { return x; } \
             function main(): void { \
                 id<Box<Box<Box<number>>>>(1); id<Written<Written<Written<number>>>>(1); \
                 id<Pair<Pair<Pair<1, 2>, 3>, 4>>(1); \
                 id<WrittenPair<WrittenPair<WrittenPair<1, 2>, 3>, 4>>(1); }",
        );
        for [nested, written] in [[0, 1], [2, 3]] {
            let nested = schema(&ta, &args[nested]).expect("a finite nest has a schema");
            assert_eq!(Some(nested), schema(&ta, &args[written]));
        }
    }

    /// A nest of an interface holds the schema of whatever its innermost
    /// argument names, for which no test need be recorded.
    #[test]
    fn a_nested_type_argument_is_inlined_from_its_declaration() {
        let (ta, args) = type_arguments(
            "interface Box<T> { v: T; } \
             type Kind = \"a\" | \"b\"; \
             interface Base { id: number; } \
             interface Leaf extends Base { kind: Kind; note?: string; } \
             interface Counts { total: number; [key: string]: number; } \
             interface Derived extends Counts { extra: number; } \
             interface Page<T> { items: T[]; next?: string; } \
             type Written<T> = { v: T }; \
             type WrittenLeaf = { id: number; kind: Kind; note?: string }; \
             type WrittenCounts = { total: number; extra: number; [key: string]: number }; \
             type WrittenPage<T> = { items: T[]; next?: string }; \
             function id<T>(x: unknown): unknown { return x; } \
             function main(): void { \
                 id<Box<Box<Leaf>>>(1); id<Written<Written<WrittenLeaf>>>(1); \
                 id<Box<Box<Derived>>>(1); id<Written<Written<WrittenCounts>>>(1); \
                 id<Page<Page<Leaf>>>(1); id<WrittenPage<WrittenPage<WrittenLeaf>>>(1); }",
        );
        for nested in args.chunks(2) {
            let schemas = [&nested[0], &nested[1]]
                .map(|ty| schema(&without_tests(&ta), ty).expect("a finite nest has a schema"));
            assert_eq!(schemas[0], schemas[1], "{}", nested[0]);
        }
    }

    /// `ta` as a front end hands it over that recorded no test for its types.
    fn without_tests(ta: &TypedAst) -> TypedAst {
        let mut ta = ta.clone();
        ta.runtime_type_tests.clear();
        ta
    }

    /// An interface that holds itself at a growing type argument has no end,
    /// so it has no schema, and the search for one stops, within the stack.
    #[test]
    fn an_interface_at_a_growing_type_argument_has_no_schema() {
        let grow = "interface Box<T> { v: T; } \
             interface Grow<T> { v: T; left: Grow<Box<T>> | null; right: Grow<Box<T>> | null; } \
             function id<T>(x: unknown): unknown { return x; } \
             function main(): void { id<Grow<number>>(1); }"
            .to_owned();
        let wrapped = format!(
            "type Deep<T> = {}T{}; \
             interface Box<T> {{ v: T; }} \
             interface Grow<T> {{ next: Deep<Deep<Deep<Deep<Grow<Box<T>>>>>> | null; }} \
             function id<T>(x: unknown): unknown {{ return x; }} \
             function main(): void {{ id<Grow<number>>(1); }}",
            "[".repeat(30),
            "]".repeat(30)
        );
        for source in [grow, wrapped] {
            crate::compiler_thread::on_compiler_stack(|| {
                let (ta, args) = type_arguments(&source);
                let started = std::time::Instant::now();
                assert_eq!(schema_of(&ta, &args[0]), None);
                assert!(started.elapsed() < std::time::Duration::from_secs(5));
            })
            .expect("the search ends");
        }
    }

    /// Finding that a growing type has no schema costs little, however many
    /// such types a program names.
    #[test]
    fn many_growing_type_arguments_are_refused_quickly() {
        let calls: String = (0..100)
            .map(|i| format!("id<Grow<{i}>>(1); id<Small<{i}>>(1); "))
            .collect();
        let source = format!(
            "interface Grow<T> {{ n: Grow<Grow<T>> | null; x: T; }} \
             interface One<T> {{ v: T; }} \
             interface Small<T> {{ n: Small<One<T>> | null; }} \
             function id<T>(x: unknown): unknown {{ return x; }} \
             function main(): void {{ {calls} }}"
        );
        crate::compiler_thread::on_compiler_stack(|| {
            let (ta, args) = type_arguments(&source);
            let bodies = ValidatorBodies::collect(&ta, []).expect("validator bodies");
            let started = std::time::Instant::now();
            for ty in &args {
                assert_eq!(super::schema_of(&ta, &bodies, ty), None, "{ty}");
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
        })
        .expect("the search ends");
    }

    /// `T & { z: number }` at a concrete `T` is more than its shape.
    #[test]
    fn a_refined_type_has_a_schema_only_while_its_original_is_unknown() {
        let object = |name: &str| Type::Object {
            fields: [(
                name.to_owned(),
                crate::ObjectField {
                    ty: Type::Number,
                    optional: false,
                    readonly: false,
                    method: false,
                },
            )]
            .into(),
            index: None,
            more_indexes: Vec::new(),
        };
        let refined = |original: Type| Type::Refined {
            original: Box::new(original),
            ty: Box::new(object("z")),
        };
        let ta = TypedAst::new();
        assert!(schema_of(&ta, &refined(Type::TypeVar("T".into()))).is_some());
        assert_eq!(schema_of(&ta, &refined(object("id"))), None);
    }

    /// Types with no JSON form carry no schema rather than a wrong one.
    #[test]
    fn types_without_a_json_form_have_no_schema() {
        let (ta, args) = type_arguments(
            "interface WithMethod { name: string; greet(): string; } \
             interface Node { next: Node | null; } \
             interface Callable { (x: number): string; name2: string; } \
             interface Inherits extends Callable { more: number; } \
             function id<T>(x: unknown): unknown { return x; } \
             function main(): void { id<unknown>(1); id<Uint8Array>(1); id<bigint>(1); \
                                     id<WithMethod>(1); id<Node>(1); \
                                     id<Callable>(1); id<Inherits>(1); }",
        );
        for ty in &args {
            assert_eq!(schema_of(&ta, ty), None, "{ty} has no JSON Schema");
            assert_eq!(schema_of(&without_tests(&ta), ty), None, "{ty}");
        }
    }
}
