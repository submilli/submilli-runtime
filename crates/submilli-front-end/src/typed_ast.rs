use std::collections::BTreeMap;

use crate::arena::{self, ArenaError, ArenaKind};
use crate::narrowing::{CastInfo, ReferencePath};
use crate::{BinOp, BindingKind, ExprId, Ident, MangledName, Span, StmtId, Type, UnOp};

#[derive(Clone, Debug, PartialEq)]
pub struct TypedExpr {
    pub kind: TypedExprKind,
    pub span: Span,
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypedExprKind {
    Number(f64),
    /// bigint literal — no `n` suffix, no sign; negatives are `Unary { Neg, … }`.
    BigInt(String),
    String(String),
    Boolean(bool),
    Null,
    Undefined,
    /// `this` inside a class method or constructor body. A leaf; `TypedExpr.ty`
    /// carries the enclosing class's `Type::ClassRef`. Codegen lowers it to
    /// `local.get <this-slot>` (the receiver param for methods, the allocated
    /// instance local for constructors).
    This,
    Regex {
        source: String,
        flags: String,
    },
    /// The template object of one tagged template site (ECMAScript's
    /// GetTemplateObject): the first argument of `` tag`a${x}b` ``.
    ///
    /// It is an array whose elements are `cooked`, where `None` is `undefined`
    /// (an escape no string can hold, which only a tagged template allows). Its
    /// property `raw` holds the array of `raw`: each part's source text with
    /// escapes unprocessed and line terminators normalized to `\n`. Both arrays
    /// are frozen, so a write throws `TypeError`. `raw` is non-enumerable,
    /// non-writable and non-configurable: `Object.keys`, a spread, `for…in` and
    /// `JSON.stringify` see the elements only, and `"raw" in` it is `true`.
    ///
    /// `cooked.len() == raw.len()`, one more than the template's substitutions.
    /// The strings are encoded as `String`'s are: a lone surrogate is written
    /// with the marker encoding of `literal_units`.
    /// Every evaluation of one node gives the same object; two nodes give two
    /// objects, even with equal strings. `TypedExpr.ty` is `readonly string[]`.
    ///
    /// A front end writes the tagged template as the call node its tag takes,
    /// with this node as the first argument and the substitutions after it.
    /// The engine typechecker does not produce it.
    TemplateObject {
        cooked: Vec<Option<String>>,
        raw: Vec<String>,
    },
    LocalRef {
        ident: Ident,
        boxed: bool,
    },
    /// Narrowed shadow of a `LocalRef`/`GlobalRef`. `binding` holds the synthetic
    /// `#narrow_<N>` ident so tooling can recover `path` without string-matching the
    /// `#` prefix. No `boxed` field — shadows are region-scoped and never mutated.
    LocalNarrowRef {
        binding: Ident,
        path: crate::narrowing::ReferencePath,
    },
    GlobalRef {
        mangled: MangledName,
        name: Ident,
    },
    /// Top-level function, class static method, or package function read as a
    /// value — codegen lowers to a cached closure adapter, not `global.get`, so
    /// every read yields the same function value (`f === f`).
    ///
    /// For a single-signature function, `TypedExpr.ty` is its `Type::Function`.
    /// For an overloaded function (`ValueKind::Function { overloads }` or a
    /// local overloaded function), `TypedExpr.ty` is the `Type::Intersection`
    /// of its signatures' `Type::Function`s in overload order (or a single
    /// `Type::Function` when narrowed directly to one signature — any non-rest
    /// `Type::Function`, or a `has_rest: true` `Type::Function` matching the
    /// function's physical rest arity). Codegen binds it to the function's
    /// single merged implementation via one cached closure adapter.
    ///
    /// Calls through a callable intersection (`Type::Intersection` of
    /// `Type::Function`s) use either:
    /// - `Cast { check: None }` + `CallClosure`, or `TypedChainPart::Call` with
    ///   `union_signature`, targeting a non-rest `Type::Function` at the call
    ///   site's argument count; or
    /// - `MethodCall`/`GenericMethodCall`/`TypedChainPart::MethodCall` with
    ///   `Member::CallSignature` on `submilli:prelude#Object`, which supports
    ///   every overload shape (including rest parameters, spreads, and generic
    ///   overloads).
    ///
    /// Generic overloads may also be instantiated at a value flow with
    /// `InstantiateFunction`.
    FunctionRef {
        mangled: MangledName,
        name: Ident,
    },
    /// A class read as a value: `const M: unknown = Map`, `[Error, Map]`, a
    /// class passed where a constructor is expected. `class` is the class
    /// symbol's mangled name (any class: the script's, a package's or the
    /// prelude's).
    ///
    /// The expression's type is the front end's: `unknown`, or an interface
    /// type whose construct signature is the class's. The value behaves as
    /// JavaScript's constructor function: `typeof` is `"function"`, `String`
    /// gives `function C() { [native code] }`, JSON leaves it out, a call
    /// throws a `TypeError`, and every read is the same value. `new v(…)`
    /// through it is a `MethodCall` of `Member::ConstructSignature` (with
    /// `iface` the interface, or `prelude#Object` for a dynamic construct),
    /// which constructs the class.
    ///
    /// The value constructs without type arguments. Unless the front end
    /// records `runtime_class_contexts` for the class type without arguments
    /// (`ClassRef C []`), which then take precedence, codegen binds the
    /// generic declarations of the class's chain itself: each type argument an
    /// `extends` clause fixes, and a poisoned descriptor for each one the
    /// class's own type parameters name.
    ///
    /// The front end records the class's instance field guards in
    /// `runtime_field_guards` under `ClassRef C []`, with the
    /// `runtime_type_tests` their targets need, as it does for `new C()`. A
    /// guard target that names one of the class's own type parameters tests it
    /// as `unknown`: the value exposes only the class's `unknown`
    /// instantiation.
    ClassValue {
        class: MangledName,
    },
    /// Whether a private static field (`static #s = 1`) is defined yet: `true`
    /// once its initializer has run, `false` before. `mangled` is its global,
    /// as in [`TypedExprKind::GlobalRef`]. A `boolean` that evaluates nothing
    /// and never throws. It is the second half of a private static's brand
    /// check; see [`TypedClassDecl`].
    ///
    /// The field's initialization is an [`TypedStmtKind::AssignGlobal`] of its
    /// own in [`TypedAst::top_level_statements`], not nested in another
    /// statement, of an `Undefined` value when the source has no initializer.
    /// Codegen takes a field with no such statement as defined from the start.
    PrivateStaticDefined {
        mangled: MangledName,
    },
    /// Evaluate `effect`, discard its value, then yield `result`.
    ///
    /// The `void` operator lowers to this with an undefined result. It also
    /// lets a fold that decides an expression's *value* statically keep the
    /// computation that produced the operand: `typeof f() ===
    /// "number"` has a constant answer when `f`'s return type decides the tag,
    /// but JS evaluates the operand either way.
    EffectThen {
        effect: ExprId,
        result: ExprId,
    },
    /// Run `stmts` in order, then yield `result`. An assignment used as a value
    /// lowers to this: its assignment statement, then a read of what it assigned.
    /// `stmts` declares no binding that outlives the expression.
    Sequence {
        stmts: Vec<StmtId>,
        result: ExprId,
    },
    Binary {
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Unary {
        op: UnOp,
        operand: ExprId,
    },
    /// Static dispatch. Closure-through-value invocation goes through `CallClosure` instead.
    Call {
        mangled: MangledName,
        args: Vec<ExprId>,
        /// Guard or assertion predicate from callee's signature; codegen ignores it.
        type_predicate: Option<Box<crate::TypePredicate>>,
    },
    /// `call_ref` dispatch; distinct from `Call` (direct `call` instruction).
    CallClosure {
        callee: ExprId,
        /// Explicit `this`, evaluated after the callee and before the arguments.
        /// When absent, a property-reference callee supplies its own receiver.
        receiver: Option<ExprId>,
        args: Vec<ExprId>,
        /// The call's type arguments for the callee's static type when that
        /// is a generic function type, one per type parameter, in order;
        /// empty otherwise. A generic closure binds them by position.
        type_args: Vec<Type>,
    },
    /// `@mcp/<server>.<tool>(args)` or `@tools.<tool>(args)`: dispatched through
    /// the package's single host fn (`submilli:mcp.call`, `submilli:tools.call`)
    /// rather than a per-tool import. Carries the target and tool names directly,
    /// so codegen needs no mangled-name parsing. Known-return calls are wrapped in
    /// a normal `Cast` by typecheck.
    VirtualCall {
        target: crate::VirtualDispatch,
        tool: String,
        args: Vec<ExprId>,
    },
    /// Callee signature has bare `Type::TypeVar` slots. Per-position `is_generic` flags
    /// and `return_cast` drive box/cast at the call boundary. Always statically
    /// dispatched; a call through a generic function value is a `CallClosure`
    /// with `type_args`.
    GenericCall {
        mangled: MangledName,
        type_args: Vec<Type>,
        args: Vec<GenericArgument>,
        /// `Some(T)` when the unsubstituted return is a bare `TypeVar`; codegen emits a
        /// cast to materialize the call-site type. `None` when return is already concrete.
        return_cast: Option<crate::Type>,
        type_predicate: Option<Box<crate::TypePredicate>>,
    },
    /// Intrinsic recognised by name in the inferer; bypasses the normal `Call` path.
    IntrinsicCall {
        kind: Intrinsic,
        args: Vec<ExprId>,
    },
    /// Interface member dispatch. For a named method codegen composes
    /// `<iface>#<name>` to find the direct-dispatch thunk, falling back to
    /// vtable dispatch; a call or construct signature has its own symbol.
    MethodCall {
        receiver: ExprId,
        iface: MangledName,
        member: Member,
        args: Vec<ExprId>,
        type_predicate: Option<Box<crate::TypePredicate>>,
        /// `o.#m(…)`: the class that declares the private name; `None` for a
        /// member named by a string. See [`TypedClassDecl`].
        private_name: Option<MangledName>,
    },
    /// `super(...)` in a subclass constructor: a direct call of the parent's
    /// constructor *init* fn on the current `this` (self-first ABI). Codegen
    /// pushes `this` then the args. Type is `Void`.
    SuperCtorCall {
        parent: MangledName,
        args: Vec<ExprId>,
    },
    /// `super.method(...)`: a direct call of the parent body that *declares* the
    /// method (`owner`), skipping vtable dispatch so it doesn't re-resolve to the
    /// override. Codegen pushes `this` then the args. For `toString`, `owner` may
    /// also name a global-scope built-in prototype (`submilli:prelude#Error`, a
    /// built-in `Error` subclass, or `submilli:prelude#Object`).
    SuperMethodCall {
        owner: MangledName,
        name: Ident,
        args: Vec<ExprId>,
        /// The method's own type arguments at the call, by position, as
        /// `GenericMethodCall.type_args`; empty for a method without type
        /// parameters of its own. Codegen passes them as the body's `$types`
        /// environment.
        type_args: Vec<Type>,
    },
    /// `super.x`: a direct call of the base class's getter body (`owner`),
    /// skipping vtable dispatch so an override in the class itself or below is
    /// not called. `owner` is the nearest class in the base chain whose
    /// prototype declares `name`'s getter. Codegen pushes `this` and calls
    /// `owner`'s synthetic getter body; `TypedExpr.ty` is the getter's result
    /// type.
    ///
    /// Front ends supply this node directly; the engine typechecker does not
    /// produce it.
    SuperGet {
        owner: MangledName,
        name: Ident,
    },
    /// `MethodSig` has a bare `TypeVar` in args or return. HOF methods (`map`, `filter`, …)
    /// with `TypeVar` only inside composites stay as plain `MethodCall`. Variadic trailing
    /// args are pre-packed by the typechecker, so `args.len()` always matches `params.len()` 1:1.
    GenericMethodCall {
        receiver: ExprId,
        iface: MangledName,
        member: Member,
        /// The method's own type arguments, empty for a method without type
        /// parameters. A runtime-generic host method (`Response#json<T>`)
        /// and a program's generic method (a class method, a closure held in
        /// a field) take their descriptors by position.
        type_args: Vec<Type>,
        args: Vec<GenericArgument>,
        return_cast: Option<crate::Type>,
        /// Guard or assertion predicate after type-arg substitution; codegen ignores it.
        type_predicate: Option<Box<crate::TypePredicate>>,
        /// `o.#m<T>(…)`: the class that declares the private name; `None` for a
        /// member named by a string. See [`TypedClassDecl`].
        private_name: Option<MangledName>,
    },
    /// `fields` records the static shape in canonical order. `members` retains
    /// source evaluation order. In a spread literal, ordinary properties become
    /// singleton object sources so each source can be copied immediately.
    ObjectLiteral {
        /// Every expression the literal evaluates, in source order, as JavaScript
        /// evaluates them. A value a later member overwrites is still here: it is
        /// evaluated for its effects and then discarded. Each field's source
        /// refers to one of these.
        members: Vec<TypedObjectMember>,
        fields: Vec<TypedObjectFieldOrigin>,
    },
    /// `element_ty` lets codegen pick the wrapper struct's element type without re-running inference.
    ArrayLiteral {
        elements: Vec<TypedArrayElement>,
        element_ty: Type,
    },
    /// Same source syntax as `ArrayLiteral`; emitted when the expected type is `Type::Tuple`.
    /// `element_types` drives per-slot boxing in codegen.
    TupleLiteral {
        elements: Vec<ExprId>,
        element_types: Vec<Type>,
    },
    FieldAccess {
        receiver: ExprId,
        name: Ident,
        /// `o.#x`: the class that declares the private name; `None` for a
        /// member named by a string. See [`TypedClassDecl`].
        private_name: Option<MangledName>,
    },
    /// `delete receiver.name` (also `delete receiver["name"]` with a literal key).
    /// The front end must check that TypeScript accepts the operand and that
    /// the receiver's type declares `name` optional. Dynamic keys, array elements,
    /// and index-signature keys are not represented by this node.
    ///
    /// Evaluate `receiver` first, then remove its own property `name`. Subsequent
    /// reads yield `undefined` and `in` is false unless an inherited member
    /// remains. `Object.keys`, object spread, `for…in`, and `JSON.stringify`
    /// no longer see the removed own property. This is not assignment of
    /// `undefined`: the property becomes absent. The expression has type
    /// `Type::Boolean` and yields `true` on success. Script-defined fields are
    /// configurable; a non-configurable built-in property reached through an
    /// optional structural view throws `TypeError`.
    ///
    /// Front ends supply this node directly; the engine typechecker does not
    /// lower source-level `delete`.
    DeleteField {
        receiver: ExprId,
        name: Ident,
    },
    /// Distinct from `FieldAccess` — codegen composes `<iface>#<name>` rather than a struct field offset.
    InterfacePropertyAccess {
        receiver: ExprId,
        iface: MangledName,
        name: Ident,
    },
    /// Enum name is a compile-time namespace with no runtime representation; `value` is
    /// stored inline so codegen emits `i32.const N`.
    NumberEnumMember {
        enum_mangled: MangledName,
        variant: Ident,
        value: f64,
    },
    /// Codegen emits a string-pool reference rather than `i32.const`.
    StringEnumMember {
        enum_mangled: MangledName,
        variant: Ident,
        value: String,
    },
    IndexAccess {
        receiver: ExprId,
        index: ExprId,
    },
    /// `captured` is empty until the capture pass runs; codegen reads entries in order as env struct slots.
    Closure {
        /// The closure's own type parameters (`<T>(x: T) => x`, a generic
        /// object-literal method), bound by position from each call's type
        /// arguments or an `InstantiateFunction`. Empty for an ordinary
        /// closure.
        generics: crate::GenericParameters,
        /// Type parameters of the enclosing generic bodies the closure uses,
        /// whose descriptors it captures when it is created.
        runtime_generics: Vec<String>,
        params: Vec<TypedParam>,
        return_type: Type,
        body: ClosureBody,
        captured: Vec<CapturedVar>,
    },
    /// A value of a generic function type — or a callable `Type::Intersection`
    /// containing generic overload(s) — converted, at a value flow, to an
    /// instantiated `Type::Function` or callable `Type::Intersection`
    /// (`const f: (x: number) => number = id`, a callback argument, a cast).
    /// The expression's type is that target type. `type_args` instantiates the
    /// value's own type parameters, in order; they may name type parameters in
    /// scope. Codegen binds their descriptors into a copy of the underlying
    /// closure (`codegen::generic_binding`). A function is instantiated once:
    /// a later binding doesn't replace this one.
    InstantiateFunction {
        value: ExprId,
        type_args: Vec<Type>,
    },
    /// `typeof x === "<tag>"` check. Distinct from `Is` so primitive type-test codegen
    /// stays free of vtable/shape-disjunction logic (`Object` and `Function` need both).
    TypeofTag {
        value: ExprId,
        tag: TypeofTagKind,
    },
    /// Wraps the dependent side of `&&`/`||`/ternary. See `docs/narrowing.md` primitive #6.
    Narrowed {
        path: ReferencePath,
        source: ExprId,
        binding: Ident,
        cast_info: CastInfo,
        inner: ExprId,
    },
    /// Narrowing on `cond` flows into `then_` (true env) and `else_` (false env).
    Ternary {
        cond: ExprId,
        then_: ExprId,
        else_: ExprId,
    },
    /// `a ?? b`. Result type is `union(strip_null(lhs.ty), rhs.ty)`.
    NullishCoalesce {
        lhs: ExprId,
        rhs: ExprId,
    },
    /// Each part carries `result_ty` so codegen steps through without re-running inference.
    /// Containing `TypedExpr.ty` is `union(tail_result_ty, Null)`.
    OptionalChain {
        base: ExprId,
        parts: Vec<TypedChainPart>,
    },
    /// Statement-position uses are desugared into `AssignLocal`/`AssignGlobal`/etc. before
    /// codegen; only expression-position uses reach here.
    PostfixUnary {
        op: crate::PostfixOp,
        target: PostfixTarget,
    },
    /// `value!` — runtime-checked non-null assertion. Throws `Error` on `null`.
    NonNullAssert {
        value: ExprId,
    },
    /// `value as target_ty`. `check` carries the structural shape to validate at runtime
    /// (the target with interfaces reduced to object shapes) when the source isn't a static
    /// subtype of the target; `None` for a statically-proven upcast (repr-only narrow, no
    /// runtime test).
    Cast {
        value: ExprId,
        target_ty: Type,
        check: Option<Box<Type>>,
    },
    /// `x instanceof Foo` — lowers to `ref.test (ref $Foo)`. `class` is the resolved
    /// `Type::ClassRef`; the result type is `boolean`.
    InstanceOf {
        value: ExprId,
        class: Type,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PostfixTarget {
    /// `boxed` is set by Capture when an inner closure references this binding.
    Local {
        ident: Ident,
        boxed: bool,
        target_ty: Type,
    },
    /// Only `let` globals; `const` global targets are rejected by the inferer.
    Global {
        name: Ident,
        mangled: MangledName,
        target_ty: Type,
    },
    /// Receiver is cached in an anonymous local to avoid double-evaluating side effects.
    Field {
        receiver: ExprId,
        name: Ident,
        target_ty: Type,
        /// `o.#x++`: the class that declares the private name; `None` for a
        /// member named by a string. See [`TypedClassDecl`].
        private_name: Option<MangledName>,
    },
    /// Both `receiver` and `index` are cached in anonymous locals to avoid double-evaluation.
    Index {
        receiver: ExprId,
        index: ExprId,
        elem_ty: Type,
    },
}

/// `optional` drives short-circuit codegen; `result_ty` is the type after this part, without `| null`.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedChainPart {
    /// Representation-only view through a proven generic constraint. Unlike
    /// `NonNull`, this preserves nullish values for a following optional step.
    Constraint { result_ty: Type, span: Span },
    Field {
        name: Ident,
        optional: bool,
        result_ty: Type,
        span: Span,
    },
    InterfaceProperty {
        iface: MangledName,
        name: Ident,
        optional: bool,
        result_ty: Type,
        span: Span,
    },
    Index {
        idx: ExprId,
        optional: bool,
        result_ty: Type,
        span: Span,
    },
    Call {
        args: Vec<ExprId>,
        optional: bool,
        result_ty: Type,
        /// The one signature a union or callable intersection of function types
        /// is called through, which the receiver is cast up to; `None` when the
        /// receiver is already a single function type.
        union_signature: Option<Type>,
        span: Span,
    },
    MethodCall {
        iface: MangledName,
        member: Member,
        type_args: Vec<Type>,
        args: Vec<ExprId>,
        optional: bool,
        result_ty: Type,
        span: Span,
    },
    /// `!` applied to the step before it. A runtime-checked narrowing that throws
    /// `TypeError` on null, matching the non-chain `NonNullAssert` — not TS's
    /// unchecked assertion.
    NonNull { result_ty: Type, span: Span },
}

/// The member an interface call goes through: a named method, or the
/// interface's call or construct signature. Signatures have no name — any
/// string can name a method, so no name can stand for one.
#[derive(Clone, Debug, PartialEq)]
pub enum Member {
    Named(Ident),
    /// `f(args)` through the interface's call signature; `span` is the callee's.
    CallSignature(Span),
    /// `new f(args)` through the interface's construct signature.
    ConstructSignature(Span),
}

impl Member {
    /// The member without its span, as declarations name it.
    pub fn key(&self) -> MemberKey<'_> {
        match self {
            Member::Named(name) => MemberKey::Named(&name.name),
            Member::CallSignature(_) => MemberKey::Call,
            Member::ConstructSignature(_) => MemberKey::Construct,
        }
    }

    /// The method name, for a named member.
    pub fn as_named(&self) -> Option<&Ident> {
        match self {
            Member::Named(name) => Some(name),
            Member::CallSignature(_) | Member::ConstructSignature(_) => None,
        }
    }

    pub fn is_named(&self, name: &str) -> bool {
        self.key().is_named(name)
    }

    pub fn is_call_signature(&self) -> bool {
        matches!(self, Member::CallSignature(_))
    }

    /// The symbol of the member's host function on `interface`.
    pub fn symbol(&self, interface: &MangledName) -> MangledName {
        self.key().symbol(interface)
    }

    pub fn span(&self) -> Span {
        match self {
            Member::Named(name) => name.span,
            Member::CallSignature(span) | Member::ConstructSignature(span) => *span,
        }
    }
}

/// A [`Member`] without its span: what an interface declaration holds under a
/// name, or its call or construct signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKey<'a> {
    Named(&'a str),
    Call,
    Construct,
}

impl MemberKey<'_> {
    pub fn is_named(self, name: &str) -> bool {
        self == MemberKey::Named(name)
    }

    /// The symbol of the member's host function on `interface`:
    /// `<iface>#<name>` for a method, and the signature symbols of
    /// [`crate::mangle::call_signature`] and [`crate::mangle::construct_signature`].
    pub fn symbol(self, interface: &MangledName) -> MangledName {
        match self {
            MemberKey::Named(name) => crate::mangle::extend(interface, name),
            MemberKey::Call => crate::mangle::call_signature(interface),
            MemberKey::Construct => crate::mangle::construct_signature(interface),
        }
    }

    /// The member as diagnostics name it: "method `get`", "call signature".
    pub fn describe(self) -> String {
        match self {
            MemberKey::Named(name) => format!("method `{name}`"),
            MemberKey::Call => "call signature".to_string(),
            MemberKey::Construct => "construct signature".to_string(),
        }
    }
}

impl TypedChainPart {
    /// The type this step yields, which is the next step's receiver.
    pub fn result_ty(&self) -> &Type {
        match self {
            TypedChainPart::Field { result_ty, .. }
            | TypedChainPart::InterfaceProperty { result_ty, .. }
            | TypedChainPart::Index { result_ty, .. }
            | TypedChainPart::Call { result_ty, .. }
            | TypedChainPart::MethodCall { result_ty, .. }
            | TypedChainPart::NonNull { result_ty, .. }
            | TypedChainPart::Constraint { result_ty, .. } => result_ty,
        }
    }

    /// Replaces the type this step yields. Used when a chain step's path turns
    /// out to be narrowed: the step reads at the narrowed type, not the declared
    /// one, and the next step's receiver follows.
    pub fn set_result_ty(&mut self, ty: Type) {
        match self {
            TypedChainPart::Field { result_ty, .. }
            | TypedChainPart::InterfaceProperty { result_ty, .. }
            | TypedChainPart::Index { result_ty, .. }
            | TypedChainPart::Call { result_ty, .. }
            | TypedChainPart::MethodCall { result_ty, .. }
            | TypedChainPart::NonNull { result_ty, .. }
            | TypedChainPart::Constraint { result_ty, .. } => *result_ty = ty,
        }
    }

    /// Where this step is written.
    pub fn span(&self) -> crate::Span {
        match self {
            TypedChainPart::Field { span, .. }
            | TypedChainPart::InterfaceProperty { span, .. }
            | TypedChainPart::Index { span, .. }
            | TypedChainPart::Call { span, .. }
            | TypedChainPart::MethodCall { span, .. }
            | TypedChainPart::NonNull { span, .. }
            | TypedChainPart::Constraint { span, .. } => *span,
        }
    }

    /// Whether this step short-circuits on a null receiver (`?.`).
    pub fn is_optional(&self) -> bool {
        match self {
            TypedChainPart::Field { optional, .. }
            | TypedChainPart::InterfaceProperty { optional, .. }
            | TypedChainPart::Index { optional, .. }
            | TypedChainPart::Call { optional, .. }
            | TypedChainPart::MethodCall { optional, .. } => *optional,
            TypedChainPart::NonNull { .. } | TypedChainPart::Constraint { .. } => false,
        }
    }
}

/// `is_generic` = the callee's unsubstituted slot was a bare `TypeVar`; codegen emits `cast::emit_box` when set.
#[derive(Clone, Debug, PartialEq)]
pub struct GenericArgument {
    pub expr: ExprId,
    pub is_generic: bool,
}

/// `boxed: true` — env stores `(ref $box T)`, mutations go through box (let/param captures).
/// `boxed: false` — env stores the value directly (const captures, copied at construction).
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedVar {
    pub name: Ident,
    pub ty: Type,
    pub boxed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClosureBody {
    Expr(ExprId),
    Block(StmtId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedObjectLiteralField {
    pub name: Ident,
    pub value: ExprId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedObjectFieldOrigin {
    pub name: Ident,
    pub source: TypedObjectFieldSource,
    /// Carried so the shape collector and codegen build the object's struct
    /// with the right optional flags — an absent optional must read back
    /// `undefined` and be omitted by `JSON.stringify`.
    pub optional: bool,
    /// The field's declared type, not the source value's type. They diverge for
    /// an `undefined`-filled optional field (value is `Type::Undefined`, declared type is the
    /// real type) and for a literal widened to its hint. The shape collector and
    /// codegen must build the object's struct — and its `TypeInfo` — from this so
    /// `JSON.stringify` serializes by the declared type, not the fill value.
    pub ty: Type,
}

/// The structural type an object literal of type `ty` is built with. Its fields
/// come from `fields`, which hold the `undefined`-filled optional fields and the
/// declared field types a literal's own type can leave out or narrow. A type
/// with an index signature (from a spread) is already the layout.
pub fn object_literal_layout(ty: &Type, fields: &[TypedObjectFieldOrigin]) -> Type {
    if let Type::Object { index: Some(_), .. } = ty {
        return ty.clone();
    }
    let fields = fields
        .iter()
        .map(|field| {
            (
                field.name.name.clone(),
                crate::ObjectField {
                    ty: field.ty.clone(),
                    optional: field.optional,
                    readonly: false,
                    method: false,
                },
            )
        })
        .collect();
    Type::Object {
        index: None,
        more_indexes: Vec::new(),
        fields,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypedObjectFieldSource {
    Literal(ExprId),
    Absent(ExprId),
    /// `source_index` counts the literal's `Spread` members; `source_ty` is the
    /// spread's `Type::Object` so codegen can index by BTreeMap order.
    Spread {
        source_index: usize,
        field_name: String,
        source_ty: Type,
        /// Set when the source's field is optional and an earlier member wrote
        /// the same field: an absent field leaves that earlier value in place,
        /// as in JavaScript, where `{ a: 1, ...{} }` keeps `a: 1`.
        fallback: Option<Box<TypedObjectFieldSource>>,
    },
}

impl TypedObjectFieldSource {
    pub fn literal_expr_id(&self) -> Option<ExprId> {
        match self {
            TypedObjectFieldSource::Literal(id) | TypedObjectFieldSource::Absent(id) => Some(*id),
            TypedObjectFieldSource::Spread { .. } => None,
        }
    }
}

/// One member of an object literal, in source order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TypedObjectMember {
    Computed {
        key: ExprId,
        value: ExprId,
    },
    /// A field's value.
    Value(ExprId),
    /// A spread's source object. `by_name` is set when the source has no one
    /// layout — its type is a union of object types, or it is a conditional
    /// whose branches differ — so each field is found by name at run time, and
    /// one the object lacks reads as absent.
    Spread {
        source: ExprId,
        by_name: bool,
    },
}

impl TypedObjectMember {
    pub fn expressions(self) -> impl Iterator<Item = ExprId> {
        let key = match self {
            Self::Computed { key, .. } => Some(key),
            _ => None,
        };
        key.into_iter().chain(std::iter::once(self.expr_id()))
    }

    pub fn expr_id(self) -> ExprId {
        match self {
            TypedObjectMember::Value(id)
            | TypedObjectMember::Spread { source: id, .. }
            | TypedObjectMember::Computed { value: id, .. } => id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypedArrayElement {
    Value(ExprId),
    Spread(ExprId),
}

impl TypedArrayElement {
    pub fn expr_id(&self) -> ExprId {
        match self {
            TypedArrayElement::Value(id) | TypedArrayElement::Spread(id) => *id,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TypeofTagKind {
    Undefined,
    BigInt,
    Number,
    String,
    Boolean,
    /// `"object"` — includes `null` (the JS quirk) and arrays; excludes functions.
    Object,
    /// `"function"` — vtable equality check against shared `closure_vtable` global.
    Function,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Intrinsic {
    /// `assert(cond, msg)` — `unreachable` on false; will throw `Error` post-exceptions.
    Assert,
    /// `JSON.stringify(x)` — only the call form is accepted; bare `JSON` ref is rejected.
    JsonStringify,
    /// `JSON.parse(s)` — returns `unknown`; use `as T` for runtime validation.
    JsonParse,
    /// `BigInt.fromString(s)` — decimal parse via `submilli:bigint.fromString`; throws on failure.
    BigIntFromString,
    /// A template interpolation whose value may be `null`, `undefined` or of a
    /// type only known at run time — JavaScript's ToString, as `${x}` performs.
    ToString,
    /// A `{}` value flowing into an object type: a primitive or array becomes
    /// the object JavaScript reads its properties from, and an object stays
    /// itself.
    ToObject,
}

impl Intrinsic {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "assert" => Some(Intrinsic::Assert),
            _ => None,
        }
    }

    /// `JsonStringify` uses `Type::Error` as the value slot — typechecker accepts any
    /// non-`void` arg; only diagnostic formatting reads this.
    pub fn params(self) -> Vec<crate::Param> {
        use crate::{Param, Type};
        match self {
            Intrinsic::Assert => vec![
                Param::new("condition", Type::Boolean),
                Param {
                    name: "message".to_string(),
                    optional: true,
                    ty: Type::String,
                    default: Some(crate::DefaultValue::String("assertion failed".to_string())),
                    rest: false,
                },
            ],
            Intrinsic::BigIntFromString => vec![Param::new("value", Type::String)],
            Intrinsic::JsonStringify => vec![Param::new("value", Type::Error)],
            Intrinsic::JsonParse => vec![Param::new("text", Type::String)],
            Intrinsic::ToString | Intrinsic::ToObject => {
                vec![Param::new("value", Type::Unknown)]
            }
        }
    }

    /// `JsonParse` returns `unknown`.
    pub fn ret(self) -> crate::Type {
        match self {
            Intrinsic::Assert => crate::Type::Void,
            Intrinsic::BigIntFromString => crate::Type::BigInt,
            Intrinsic::JsonStringify => crate::Type::String,
            Intrinsic::JsonParse => crate::Type::Unknown,
            Intrinsic::ToString => crate::Type::String,
            Intrinsic::ToObject => crate::Type::Unknown,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Intrinsic::Assert => "assert",
            Intrinsic::BigIntFromString => "BigInt.fromString",
            Intrinsic::JsonStringify => "JSON.stringify",
            Intrinsic::JsonParse => "JSON.parse",
            Intrinsic::ToString => "String",
            Intrinsic::ToObject => "Object",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedStmt {
    pub kind: TypedStmtKind,
    pub span: Span,
}

/// Resolved at typecheck time so desugar doesn't re-run assignability. `Iterable` subsumes
/// `Map`/`Set` and any structurally-iterable interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForOfKind {
    Array,
    Iterator,
    Iterable,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypedStmtKind {
    /// Function-local only; top-level `let` is in `TypedAst::globals`.
    /// `ty` is the annotation when present, else the inferred type — annotation wins on mismatch.
    Let {
        name: Ident,
        ty: Type,
        value: ExprId,
        boxed: bool,
        doc: Option<crate::DocComment>,
    },
    /// Replace the box in `ident`'s slot with a fresh one holding the same value,
    /// so closures created from here on capture a cell nothing before them shares.
    ///
    /// Only the `for` lowering emits this, for the per-iteration binding a `let`
    /// head has in JS (ECMA-262 §14.7.4.4 CreatePerIterationEnvironment): each
    /// pass gets its own copy, which is why `for (let i …) fns.push(() => i)`
    /// yields `0,1,2` rather than three views of one slot. `ident` must name a
    /// *boxed* binding — an unboxed one is captured by value, so there is
    /// nothing to separate.
    ReboxLocal {
        ident: Ident,
        ty: Type,
    },
    /// Captured `const` bindings are copied into the closure env (no `boxed` field).
    /// Function-local only — see `Let`.
    Const {
        name: Ident,
        ty: Type,
        value: ExprId,
        doc: Option<crate::DocComment>,
    },
    If {
        condition: ExprId,
        then_block: StmtId,
        else_block: Option<StmtId>,
    },
    While {
        condition: ExprId,
        body: StmtId,
    },
    /// Pre-desugar; codegen never sees this variant.
    For {
        init: Vec<StmtId>,
        condition: Option<ExprId>,
        update: Option<StmtId>,
        body: StmtId,
    },
    /// Pre-desugar; codegen never sees this variant. `kind` lets desugar dispatch
    /// without re-running assignability.
    ForOf {
        binding_kind: BindingKind,
        name: Ident,
        element_ty: Type,
        iter: ExprId,
        body: StmtId,
        kind: ForOfKind,
    },
    /// Pre-desugar; lowers to a `while`-true whose head tests `cond` on every
    /// pass but the first, so a `continue` still reaches the test.
    DoWhile {
        body: StmtId,
        condition: ExprId,
    },
    /// Not lowered to if/else — first-class through desugar and codegen.
    /// `discriminant_ty` drives dispatch strategy. Case bodies are wrapped in
    /// `NarrowRegion` by the inferer for discriminated-union narrowing.
    Switch {
        discriminant: ExprId,
        discriminant_ty: Type,
        cases: Vec<TypedSwitchCase>,
        default: Option<StmtId>,
        /// For a `switch` without `default`, what its cases leave unmatched;
        /// `None` when they match every value or there is a `default`.
        unmatched: Option<UnmatchedCases>,
    },
    Break,
    /// Desugar injects the update step before the jump in `for`/`for-of`.
    /// A switch frame on the loop-contexts stack is skipped so `continue` inside
    /// `switch` reaches the enclosing loop.
    Continue,
    Return(Option<ExprId>),
    /// `throw <expr>`. Value must be `Error`; diverges in control-flow analysis.
    Throw {
        value: ExprId,
    },
    /// `catches` dispatch in declaration order on the thrown value's nominal
    /// class; an unmatched error re-raises. Codegen duplicates `finally` on
    /// normal/caught/uncaught paths.
    Try {
        body: StmtId,
        catches: Vec<TypedCatchClause>,
        finally: Option<StmtId>,
    },
    Expr(ExprId),
    Block(Vec<StmtId>),
    /// Function-scope binding assignment. `target_ty` is the slot's declared type;
    /// codegen coerces primitives into ref-typed slots (e.g. `number | null` boxes f64).
    AssignLocal {
        ident: Ident,
        target_ty: Type,
        value: ExprId,
        boxed: bool,
        /// When set, codegen materializes a shadow Wasm local of this narrowed type
        /// alongside the slot write. Subsequent `LocalNarrowRef` reads resolve to the
        /// shadow; it disappears at block exit.
        narrowed_shadow_ty: Option<Type>,
    },
    /// `const` and function targets are rejected. `target_ty` mirrors `AssignLocal.target_ty` for codegen coercion.
    AssignGlobal {
        ident: Ident,
        mangled: MangledName,
        target_ty: Type,
        value: ExprId,
    },
    AssignField {
        receiver: ExprId,
        name: Ident,
        value: ExprId,
        /// `o.#x = v`: the class that declares the private name; `None` for a
        /// member named by a string. See [`TypedClassDecl`].
        private_name: Option<MangledName>,
    },
    /// `super.x = value`: evaluates `value`, then directly calls `owner`'s
    /// setter body with the current `this` and the value, skipping vtable
    /// dispatch so an override in the class itself or below is not called.
    /// `owner` is the nearest class in the base chain whose prototype declares
    /// `name`'s setter.
    ///
    /// Compound writes (`super.x += 1`, `super.x++`, `super.x ??= v`) are
    /// lowered by the front end into a `SuperGet`, the operation, and a
    /// `SuperSet` of the held value. Front ends supply this node directly; the
    /// engine typechecker does not produce it.
    SuperSet {
        owner: MangledName,
        name: Ident,
        value: ExprId,
    },
    /// `elem_ty` is carried so codegen picks the boxing path without re-walking
    /// the receiver's `Type`.
    AssignIndex {
        receiver: ExprId,
        index: ExprId,
        value: ExprId,
        elem_ty: Type,
    },
    /// Wraps then/else blocks and switch case bodies. `path` is for diagnostics; codegen
    /// consults only `source`, `cast_info`, `binding`, and `body`.
    NarrowRegion {
        path: ReferencePath,
        source: ExprId,
        binding: Ident,
        cast_info: CastInfo,
        body: StmtId,
    },
}

/// `ty` is the binding's class type — the root `Error` class for untyped
/// `catch (e)`, or the annotated `Error` subclass (which filters at runtime);
/// `boxed` mirrors `Let.boxed` from the Capture pass.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedCatchClause {
    pub binding: Ident,
    pub ty: Type,
    pub body: StmtId,
    pub boxed: bool,
    pub span: Span,
}

/// What the cases of a `switch` without `default` leave unmatched: the values
/// that run past every case. Submilli's rules decide from it whether the
/// `switch` must list them.
#[derive(Clone, Debug, PartialEq)]
pub struct UnmatchedCases {
    /// The values no case matches. When `discriminant_key` names the
    /// discriminant of a union, the discriminant values held by the members
    /// no case matches. When the union is read from an expression that is no
    /// reference (`f().kind`), `discriminant_key` is `None` and these are the
    /// members themselves.
    pub values: Type,
    /// On a discriminated union read from a reference, the discriminant the
    /// `switch` reads off it: the field name (`kind`) or the tuple position
    /// (`[0]`).
    pub discriminant_key: Option<String>,
    /// The discriminant's type as the `switch` reads it. It differs from
    /// [`TypedStmtKind::Switch`]'s `discriminant_ty` only where the read may
    /// find no value: that one is widened with `undefined`, this one is not.
    pub discriminant_ty: Type,
    /// Whether the discriminant is a `typeof` value: the expression itself,
    /// or a binding declared with its type (all eight tags, however written).
    /// The rules don't ask such a `switch` to list every tag.
    pub reads_typeof: bool,
}

/// Multiple entries in `values` when consecutive `case` labels share a body.
/// `body` is wrapped in `NarrowRegion` by the inferer for discriminated unions.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedSwitchCase {
    pub values: Vec<TypedSwitchValue>,
    pub body: StmtId,
    pub span: Span,
}

impl TypedSwitchCase {
    /// The run-time comparisons of the clause's labels that aren't literals, which
    /// run before any clause body does.
    pub fn label_comparisons(&self) -> impl Iterator<Item = ExprId> + '_ {
        self.values.iter().filter_map(|value| match value {
            TypedSwitchValue::Expr { comparison, .. } => Some(*comparison),
            _ => None,
        })
    }
}

/// A `case` label. `span` anchors fallthrough and duplicate-case diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedSwitchValue {
    /// A label that isn't a literal, such as `case one:`, compared at run time.
    /// Walkers visit `comparison`, which holds `label`.
    Expr {
        label: ExprId,
        /// `discriminant === label`. The discriminant is read from the
        /// temporary the inferer binds it to, so the label can't re-run it.
        comparison: ExprId,
        /// The one value the label can have, when its type is a single literal:
        /// it then counts toward exhaustiveness as a literal label would.
        literal: Option<crate::narrowing::LiteralValue>,
        span: Span,
    },
    String {
        value: String,
        span: Span,
    },
    Number {
        value: f64,
        span: Span,
    },
    Boolean {
        value: bool,
        span: Span,
    },
    Null {
        span: Span,
    },
    Undefined {
        span: Span,
    },
    /// `value` is the lowered runtime representation.
    Enum {
        enum_name: MangledName,
        member: Ident,
        value: EnumVariantPayload,
        span: Span,
    },
}

/// Distinct from the top-level `Number`/`String` variants so the inferer can attach enum-identity diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub enum EnumVariantPayload {
    Number(f64),
    String(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedParam {
    pub name: Ident,
    /// Whether the caller may omit this parameter.
    pub optional: bool,
    pub ty: Type,
    /// Set by Capture when an inner closure captures this param. The Wasm signature
    /// is unaffected — codegen emits a body prologue that wraps the arg into
    /// `(ref $box T)` and shadows it; all subsequent reads/writes go through the box.
    pub boxed: bool,
    /// Callee sees `T[]`; call sites pre-pack trailing args. Only valid on the last param.
    pub rest: bool,
    /// Resolved default for an omitted argument, carried so `PackageDeclaration`
    /// can export it — without it, cross-module calls can't omit the arg.
    pub default: Option<crate::DefaultValue>,
}

/// A function-local binding that holds a read which may have found no value;
/// see [`TypedAst::maybe_missing_locals`].
#[derive(Clone, Debug)]
pub struct MaybeMissingLocal {
    /// What a use at `T` throws when the value is missing; it names the read.
    pub message: String,
    /// Whether codegen keeps a present flag beside the binding: one typed
    /// with a type parameter, whose instantiation may hold `undefined`, can't
    /// tell a missing read from a present `undefined` by its value. Recorded
    /// here because wide-slot erasure may type the binding `unknown` before
    /// codegen sees it.
    pub has_present_flag: bool,
}

/// Compiler intermediate representation, produced by type inference and consumed
/// by checking, capture analysis, desugaring, and code generation.
///
/// # Phase input contract
///
/// Public phase APIs accept compiler-produced trees at the appropriate pipeline
/// stage. Only continue compilation when inference and checking report no errors.
/// Public fields support compiler transformations and inspection; they do not
/// make arbitrary hand-built trees supported phase inputs. Transformations must
/// preserve the compiler's type, binding, and metadata invariants.
///
/// In particular, every embedded [`Type`] must stay within
/// [`crate::compiler_limits::MAX_TYPE_DEPTH`] and
/// [`crate::compiler_limits::MAX_TYPE_NODES`], including types in parameters,
/// declarations, shapes, captures, predicates, and runtime metadata. Inference
/// bounds annotation resolution, inferred expression types, and substitutions
/// before handing the tree to later phases. Replacing a payload invalidates that
/// guarantee; [`crate::type_size::check`] checks a replacement type's bounds, not
/// the semantic validity of the containing tree.
///
/// The engine's `tree_height::check_typed` checks arena structure, not these payload
/// invariants. Clone, formatting, and destruction can recurse through payloads,
/// including destruction when an owning phase returns an error. Keep their
/// bounds valid before transferring ownership, and perform phase work and
/// destruction on a [`crate::compiler_limits::COMPILER_STACK_BYTES`] stack.
#[derive(Default, Clone, Debug)]
pub struct TypedAst {
    /// Positional reads from a collected call-argument array return undefined for missing slots.
    pub call_spread_index_reads: std::collections::BTreeSet<ExprId>,
    /// Function-local `let`/`const` declarations, by name span, that hold a
    /// read which may have found no value, from their initializer or a later
    /// assignment, and the temporaries of assignment expressions that pass
    /// such a read on. The binding is stored as `T | undefined`, and a read
    /// of it that the typechecker left at `T` throws `MissingValueError` when
    /// the value is missing.
    pub maybe_missing_locals: std::collections::BTreeMap<Span, MaybeMissingLocal>,
    /// Every read that may find no value and reaches a check or a place
    /// that holds `undefined`, with its written type: the type tsc reports,
    /// before the typechecker widened it with `undefined` (unchanged where it
    /// already held `undefined`). A [`TypedExprKind::Undefined`] that initializes
    /// a binding of `maybe_missing_locals` may be listed too, with the written
    /// type `undefined`: the binding is then missing, as after a read that
    /// found no value. A front end writes one where it lowers `vs[i]?.v` to a
    /// branch of its own. Tools show the written type (see
    /// [`TypedAst::written_type`]); codegen takes a read listed here as a
    /// check of a maybe-missing local, and as a value that may clear a
    /// present flag. A use not listed tests the value, except a use of a
    /// local without a present flag typed with room for `undefined`, which
    /// takes the value as it is. When a listed value comes from a part of it
    /// (a branch of a conditional, an operand of `??`, `||` or `&&`, the last
    /// of a sequence, a cast's operand), a part not listed is present.
    pub widened_missing_reads: std::collections::BTreeMap<ExprId, Type>,
    /// Generic reads (`o[k]` typed `T[K]`) whose missing key reads
    /// `undefined`: every instantiation's property holds it (an optional
    /// field among `K`'s, or an unbounded `T`). Their type stays tsc's;
    /// codegen reads `undefined` for a missing key, as for a read typed with
    /// room for it.
    pub missing_reads_undefined: std::collections::BTreeSet<ExprId>,
    /// Declarations and assignment targets, by span, whose recorded type is
    /// the `T | undefined` storage of an unannotated local holding a
    /// maybe-missing read, though the local has the type `T`. Only tools that
    /// show types read it, the conformance harness among them; see
    /// [`TypedAst::written_binding_type`].
    pub widened_bindings: std::collections::BTreeSet<Span>,
    /// Typed operands written as spread arguments to a rest parameter.
    pub call_spread_values: std::collections::BTreeSet<ExprId>,
    /// Tuple sources expanded into positional call arguments; codegen evaluates each once.
    pub tuple_call_spread_sources: std::collections::BTreeSet<ExprId>,
    /// Number of parameter-initialization statements before a wrapped body.
    pub parameter_default_prologues: std::collections::BTreeMap<StmtId, usize>,
    /// Receiver types for ordinary function expressions; arrows capture their receiver.
    pub closure_this: std::collections::BTreeMap<ExprId, Type>,
    /// Named function-expression bindings, scoped to their closure body.
    pub closure_names: std::collections::BTreeMap<ExprId, Ident>,
    /// The closures nested function declarations become, by declared name, so
    /// a diagnostic about one can name it as the function it is.
    pub nested_function_names: std::collections::BTreeMap<ExprId, Ident>,
    /// Closures with empty bodies that hold a nested function's binding until
    /// its real closure is assigned. The typechecker rejects every use before
    /// then, so they are never called: a non-void one traps if it is.
    pub placeholder_closures: std::collections::BTreeSet<ExprId>,
    /// Arguments before omitted defaults and rest packing, keyed by call span.
    pub authored_arguments: std::collections::BTreeMap<(u32, u32, u32), Vec<TypedArrayElement>>,
    /// Call spans whose trailing arguments were pre-packed into a rest array
    /// slot by the typechecker.
    pub rest_packed_calls: std::collections::BTreeSet<(u32, u32, u32)>,
    /// Parameter declaration types before optional/default ABI input widening.
    pub authored_parameter_types: std::collections::BTreeMap<(u32, u32, u32), Type>,
    /// The type a binding's postfix `++`/`--` reads it at, keyed by the name's
    /// span: its narrowed type, where the target records the declared one.
    pub postfix_operand_types: std::collections::BTreeMap<(u32, u32, u32), Type>,
    /// Synthetic reads of incoming arguments before a parameter becomes initialized.
    pub parameter_inputs: std::collections::BTreeSet<ExprId>,
    /// Callee prologue statements that initialize parameters and pattern bindings.
    pub parameter_initializations: std::collections::BTreeSet<StmtId>,
    /// Authored expression types retained by runtime-value lowering for member
    /// selection. Physical slot types live on the lowered expressions.
    pub runtime_source_types: std::collections::BTreeMap<ExprId, Type>,
    pub runtime_chain_types: std::collections::BTreeMap<ExprId, Vec<Type>>,
    /// Retained for front-end contract compatibility; object spread copies all
    /// own enumerable properties without filtering by static union view, and
    /// codegen ignores this table.
    pub spread_mask_fields:
        std::collections::BTreeMap<ExprId, std::collections::BTreeMap<String, Type>>,
    /// For each spread source of an object rest, the names the rest leaves out
    /// whatever their value.
    pub spread_omitted_fields:
        std::collections::BTreeMap<ExprId, std::collections::BTreeSet<String>>,
    /// Static member reads and calls named through a subclass that inherits
    /// the member, with that subclass: `Sub.hello()` calls `Base`'s method but
    /// still uses `Sub`, which may not be initialized yet.
    pub inherited_static_receivers: std::collections::BTreeMap<ExprId, MangledName>,
    /// The discriminants of the `switch`es without a `default` whose cases the
    /// typechecker found match every value the discriminant can hold.
    pub exhaustive_switches: std::collections::BTreeSet<ExprId>,
    /// Module name used for mangling. Defaults to `USER_PACKAGE` (`"main"`).
    pub package_name: String,
    exprs: Vec<TypedExpr>,
    stmts: Vec<TypedStmt>,
    /// Slot definitions only; initializers are `AssignGlobal` in `top_level_statements`.
    pub globals: Vec<TypedGlobal>,
    /// The globals code can rebind after the package loads that this package
    /// declares or imports, each with how the source names it: a module `let`,
    /// its own or one another package exports, and a static field not declared
    /// `readonly`, as `Class.field`. Every static field is a `GlobalKind::Const`
    /// global, so `globals` alone cannot tell.
    pub rebindable_globals: std::collections::BTreeMap<MangledName, String>,
    /// Top-level function declarations. Hoisted — codegen doesn't depend on source order.
    pub functions: Vec<TypedFunction>,
    /// The parser's `Ast::unparsed_main`: a `main` was declared but did not parse.
    pub unparsed_main: bool,
    /// Source-order `_start` body — currently one `AssignGlobal` per global initializer.
    pub top_level_statements: Vec<StmtId>,
    /// Where each top-level class is declared: the index into
    /// `top_level_statements` of the first statement that runs after it.
    pub class_declaration_points: std::collections::BTreeMap<MangledName, usize>,
    /// Type declarations (`interface`, `enum`) — no Wasm representation, no body.
    /// Stored here so post-inference passes see member spans/types without re-exposing
    /// the inferer's `TypeNamespace`.
    pub types: Vec<TypedTypeDecl>,
    /// Distinct anonymous shapes (`Object`, `Array`, `Union`) reachable from the module.
    /// Built at end of inference; consumers read this instead of re-walking the AST.
    pub shapes: Vec<crate::Shape>,
    /// Public surface: one entry per `export`-marked declaration. Single source of
    /// truth for visibility — `TypedFunction`/`TypedGlobal` carry no `is_exported`
    /// flag. Built but not yet consumed for surface projection in single-file mode.
    pub exports: Vec<ExportEntry>,
    /// Root module path. Package rule checking requires it to report module
    /// diagnostics in path order; a script has `None`.
    pub package_root_module: Option<crate::ModulePath>,
    /// External package names that were resolved from explicit imports in this
    /// module. This is deliberately package-level, not symbol-level: embedders
    /// use it to install only the package modules the typed program imports.
    pub imported_packages: std::collections::BTreeSet<String>,
    /// What each non-entry module of a package exports, by module path. Package
    /// inference fills it and package compilation takes it before any later
    /// pass; only the package's own tests may import these.
    pub internal_modules: BTreeMap<crate::ModulePath, InternalModuleExports>,
    /// Exports a test build of a package adds to `exports`: the functions,
    /// globals and class statics of its non-entry modules, under their
    /// module-qualified mangled names. Empty outside a test build.
    pub test_exports: Vec<ExportEntry>,
    /// The check codegen emits for the argument of the package's valid
    /// `finalizer`, in the hidden export embedders call to restore it; `None`
    /// without one.
    pub finalizer_argument: Option<FinalizerArgumentCheck>,
    /// Host-invocation argument checks and return-encoding metadata for a
    /// `@functions/<name>` module's exported `run` function; `None` elsewhere.
    pub function_invoke: Option<FunctionInvokePlan>,
    /// Concrete runtime validators resolved while inference still has access to
    /// interface declarations and generic substitutions. Codegen consults this
    /// for narrowed reads instead of re-deriving type structure.
    pub runtime_type_tests: std::collections::BTreeMap<Type, FieldNarrowingTest>,
    /// Substituted data fields for generic-class runtime validation, without
    /// private names (see [`TypedClassDecl`]).
    pub runtime_class_fields: std::collections::BTreeMap<Type, Type>,
    pub runtime_class_contexts: std::collections::BTreeMap<Type, Vec<InstanceTypeContext>>,
    pub runtime_field_guards: std::collections::BTreeMap<Type, Vec<InstantiatedFieldGuard>>,
}

/// A finalizer's value type and the shape its argument is checked against,
/// as a `Cast` carries them.
#[derive(Clone, Debug, PartialEq)]
pub struct FinalizerArgumentCheck {
    pub target: Type,
    pub check: Type,
}

/// Non-generic host-invocation metadata recorded for a `@functions/<name>`
/// module's exported `run` function. Generic `run` exports leave
/// `TypedAst::function_invoke` as `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionInvokePlan {
    pub arguments: Vec<FunctionArgumentCheck>,
    pub return_type: Type,
}

/// How one parameter of a function's `run` export is checked when invoked from
/// the host with JSON arguments.
#[derive(Clone, Debug, PartialEq)]
pub enum FunctionArgumentCheck {
    /// Castable from `unknown` (`JSON.parse` output) via `value as T`.
    Checked(Box<FinalizerArgumentCheck>),
    /// Not runtime-castable from JSON (e.g. a closure or nominal class).
    /// Compilation still succeeds for guest `@functions` callers; direct host
    /// invocation rejects supplying this parameter with `InvalidArguments`.
    Uncastable { reason: String },
}

#[derive(Clone, Debug)]
pub struct InstanceTypeContext {
    pub declaration: MangledName,
    pub args: Vec<Type>,
}

/// The surface of one non-entry package module, as a sibling module sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InternalModuleExports {
    pub values: BTreeMap<String, crate::ValueSymbol>,
    pub types: BTreeMap<String, crate::TypeSymbol>,
    /// Names the module declares without exporting, to tell "add `export`"
    /// apart from a misspelling.
    pub unexported: std::collections::BTreeSet<String>,
}

/// A public export: maps a package-public mangled name onto the internal symbol
/// of this package's own tree that it refers to. In single-file packages
/// `public_name == target`. Re-exports of another package's class, function, or
/// variable live only in `PackageDeclaration` under that declaring package's
/// mangled name and produce no `ExportEntry` here.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportEntry {
    pub public_name: MangledName,
    pub target: MangledName,
    pub kind: ExportKind,
    /// Span of the `export` keyword (or re-export statement) that produced this entry.
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Function,
    Global,
    Type,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedGlobal {
    pub name: Ident,
    pub mangled_name: MangledName,
    pub ty: Type,
    pub kind: GlobalKind,
    pub doc: Option<crate::DocComment>,
    pub span: Span,
}

/// Codegen treats both identically at the Wasm-global level; the inferer enforces the `const` write diagnostic.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GlobalKind {
    Let,
    Const,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedFunction {
    pub name: Ident,
    pub mangled_name: MangledName,
    /// Body is type-checked under `Type::GenericParam` instantiations then erased
    /// to `Type::TypeVar` for the external view.
    pub generics: crate::GenericParameters,
    pub params: Vec<TypedParam>,
    pub return_type: Type,
    /// Guard or assertion predicate. When set, `return_type` is `Type::Boolean`
    /// for a guard and `Type::Void` for an assertion.
    pub type_predicate: Option<crate::TypePredicate>,
    pub body: StmtId,
    pub doc: Option<crate::DocComment>,
    pub span: Span,
}

/// Enums split by representation kind so the typed AST can't represent a mixed-kind enum.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedTypeDecl {
    Interface(TypedInterfaceDecl),
    Class(TypedClassDecl),
    NumberEnum(TypedNumberEnumDecl),
    StringEnum(TypedStringEnumDecl),
    Alias(TypedTypeAliasDecl),
}

/// A typechecked class. Method/constructor bodies are checked in the class-body
/// pass; codegen (SUB-480+) consumes the field layout, body IDs, and signatures.
///
/// # Private names
///
/// A member whose `private_name` flag is set is a JavaScript private name
/// (`#x = 0`, `#m()`, `get #x()`). Its name keeps the `#`, and its
/// `visibility` is `Private`. Each declaration is its own member: a
/// subclass's `#x` is another member than its base's `#x`, and both live on
/// one instance.
///
/// - A private field's slot is no property of the object: no key of
///   `Object.keys`, `Object.entries`, `for…in`, `JSON.stringify`, a spread or
///   `Object.assign`, and no read or `in` by name finds it.
/// - A private method or accessor runs the declaring class's body. A
///   subclass's member of the same name overrides nothing.
/// - An access reaches one only through its own `private_name`, which names
///   the class that declares it: the class whose body the access is in, or
///   the nearest enclosing one that declares the name, as TypeScript
///   resolves it ([`TypedExprKind::FieldAccess`], [`TypedStmtKind::AssignField`],
///   [`TypedExprKind::MethodCall`], [`TypedExprKind::GenericMethodCall`] and
///   [`PostfixTarget::Field`]). The name alone can't say it: inside `A`,
///   `b.#x` of a `b: B` whose class `B extends A` declares its own `#x` is
///   `A`'s, and `b["#x"]` is a property named by a string, which `B` or a
///   structural type may hold. Its receiver's type is an instance of that
///   class or a subclass (a [`Type::ClassRef`], through aliases); a front end
///   casts a receiver of any other type, such as a union of classes, to the
///   declaring class first.
/// - No part of an optional chain is a private name (TS18030 rejects
///   `o?.#x`). An optional call of one is written without a chain part:
///   `this.#m?.()` of a private method, which is always defined, is the
///   flagged `MethodCall`, and `this.#f?.()` of a private field is an
///   [`TypedExprKind::OptionalChain`] whose base is the flagged
///   `FieldAccess`.
/// - A private static (`static #s`, `static #m()`) is a `Private` static
///   whose name keeps its `#`, with its own global or function, which no
///   other package imports. A read through `this` in a static method
///   (`this.#s`) reaches it only when `this` is the declaring class itself,
///   and JavaScript throws `TypeError` when the method is called on a
///   subclass: a front end tests `this === C` before the read, or refuses it.
///   JavaScript defines a private static field when its initializer runs, so a
///   read or write before that throws `TypeError`, where one of a public
///   static throws `ReferenceError`. Codegen tells the two apart by the
///   `private_name` flag of the class's `static_fields` entry, which the
///   storage of a static auto-accessor sets too.
/// - `#x in o` is JavaScript's brand check. For an instance member it is
///   [`TypedExprKind::InstanceOf`] of the declaring class, which an instance
///   of the class or a subclass passes. For a private static it is whether
///   `o` is the declaring class itself (`o === C`), which neither an instance
///   nor a subclass is. A private static field must be defined as well:
///   `o === C && d`, where `d` is [`TypedExprKind::PrivateStaticDefined`]. A
///   private static method or accessor is defined before any initializer runs
///   and needs no such test.
/// - A package's declaration carries the flag on its [`crate::FieldSig`],
///   [`crate::AccessorSig`] and [`crate::MethodSig`], including a private
///   accessor's property field: a consumer needs the members to lay out a
///   subclass. They are not part of the class's TypeScript surface.
/// - [`TypedAst::runtime_class_fields`] leaves them out: a run-time check of
///   a class instance reads its fields by name, and no read by name finds a
///   private field.
///
/// A class can't declare both a private name and a member named by the same
/// string (`#x` and `"#x"`), because [`crate::TypeKind::Class`] keys its
/// members by name. A front end refuses such a class.
///
/// # Abstract members
///
/// `abstract_member` on a [`TypedClassMethod`] or a [`TypedClassAccessor`]
/// half, and on its [`crate::MethodSig`] or [`crate::AccessorSig`], marks an
/// abstract method or accessor (`abstract m(): T;`, `abstract get x(): T;`). As
/// in JavaScript, it defines nothing on its class's prototype, and its `body`
/// is ignored (a front end gives each its own empty block):
///
/// - A read of the name finds the instance's own property (a subclass's field,
///   which a front end marks `over_prototype`), else whatever the prototype
///   chain below holds: an ancestor's concrete member, or nothing. With nothing,
///   the read is `undefined`, `"m" in o` is `false`, a call throws `TypeError`,
///   and a write defines an own property.
/// - A subclass's method, accessor or field of the name implements it, and the
///   class's own calls (`this.m()`) dispatch to that implementation.
/// - An abstract accessor half doesn't replace the inherited descriptor: an
///   ancestor's other half stays.
/// - An optional abstract method (`abstract m?(): T;`) is not an abstract
///   member: it is a bodyless optional method, a [`TypedClassField`] with
///   `method_signature`, which already defines nothing.
///
/// A front end refuses what TypeScript refuses: an abstract member that is
/// private or a private name, or one read through `super`.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedClassDecl {
    pub name: Ident,
    pub generics: crate::GenericParameters,
    pub fields: Vec<TypedClassField>,
    /// Static member visibility retained for analyses that run after package
    /// declarations have been reduced to their runtime surface.
    pub static_methods: BTreeMap<String, crate::Visibility>,
    /// Static field signatures are lowered to globals, but their source-level
    /// visibility and callable types remain relevant to public-surface analysis.
    pub static_fields: BTreeMap<String, crate::FieldSig>,
    pub constructor: Option<TypedClassConstructor>,
    /// The signature a class with no `constructor` of its own exposes, taken
    /// from the nearest ancestor that declares one with the `extends` clause's
    /// type arguments already substituted. Empty when `constructor` is `Some`.
    ///
    /// This is what the package declaration exports and what a cross-package
    /// consumer imports, so the emitted constructor must use it rather than
    /// re-deriving the parent's unsubstituted parameters — the two disagree the
    /// moment a subclass fixes a generic parent's type argument.
    pub inherited_ctor_params: Vec<TypedParam>,
    pub methods: Vec<TypedClassMethod>,
    /// Accessor functions (`get`/`set`), one entry each — getter and setter are
    /// symmetric, neither is required (a property may be get-only, set-only, or
    /// both). They are *not* in `methods`; codegen synthesizes the vtable method
    /// per entry (see `codegen::classes`).
    pub accessors: Vec<TypedClassAccessor>,
    pub extends: Option<crate::ClassExtends>,
    pub implements: Vec<crate::MangledName>,
    pub mangled_name: crate::MangledName,
    pub doc: Option<crate::DocComment>,
}

/// One accessor function. Getter and setter are independent: the read type
/// (`ret_ty`) and write type (`param.ty`) need not match (TS 4.3+).
#[derive(Clone, Debug, PartialEq)]
pub enum TypedClassAccessor {
    Getter {
        name: Ident,
        ret_ty: Type,
        visibility: crate::Visibility,
        /// Ignored when `abstract_member` is set: a front end gives its own empty block.
        body: StmtId,
        /// A private name (`get #x()`). See [`TypedClassDecl`].
        private_name: bool,
        /// `abstract get x(): T;`: defines nothing on the prototype. See
        /// [`TypedClassDecl`].
        abstract_member: bool,
    },
    Setter {
        name: Ident,
        /// The setter parameter; `param.ty` is the property's write type.
        param: TypedParam,
        visibility: crate::Visibility,
        /// Ignored when `abstract_member` is set: a front end gives its own empty block.
        body: StmtId,
        /// A private name (`set #x(v)`). See [`TypedClassDecl`].
        private_name: bool,
        /// `abstract set x(v: T);`: defines nothing on the prototype. See
        /// [`TypedClassDecl`].
        abstract_member: bool,
    },
}

impl TypedClassAccessor {
    pub fn name(&self) -> &Ident {
        match self {
            TypedClassAccessor::Getter { name, .. } | TypedClassAccessor::Setter { name, .. } => {
                name
            }
        }
    }

    pub fn body(&self) -> StmtId {
        match self {
            TypedClassAccessor::Getter { body, .. } | TypedClassAccessor::Setter { body, .. } => {
                *body
            }
        }
    }

    pub fn visibility(&self) -> crate::Visibility {
        match self {
            TypedClassAccessor::Getter { visibility, .. }
            | TypedClassAccessor::Setter { visibility, .. } => *visibility,
        }
    }

    pub fn private_name(&self) -> bool {
        match self {
            TypedClassAccessor::Getter { private_name, .. }
            | TypedClassAccessor::Setter { private_name, .. } => *private_name,
        }
    }

    pub fn abstract_member(&self) -> bool {
        match self {
            TypedClassAccessor::Getter {
                abstract_member, ..
            }
            | TypedClassAccessor::Setter {
                abstract_member, ..
            } => *abstract_member,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedClassField {
    pub name: Ident,
    pub ty: Type,
    pub visibility: crate::Visibility,
    pub readonly: bool,
    pub optional: bool,
    pub initializer: Option<ExprId>,
    /// `true` for a parameter property (`constructor(public x: T)`): the field is
    /// assigned from the constructor parameter, so it's exempt from the
    /// definite-assignment check.
    pub auto_assigned: bool,
    /// Declared as a bodyless optional method (`f?(): T;`), which, as in
    /// TypeScript, emits nothing: it neither initializes nor resets the slot.
    pub method_signature: bool,
    /// `true` when this field shadows a method or accessor declared on a class
    /// in the inheritance chain.
    pub over_prototype: bool,
    /// Declared as an abstract property (`abstract x: T;`), which emits no
    /// storage at run time: an instance has no own property until a subclass
    /// defines it.
    pub abstract_property: bool,
    /// Set when this declaration *narrows* an inherited one. See
    /// [`FieldNarrowingCheck`]. Boxed because every class field carries this and
    /// almost none of them narrow.
    pub narrowing_check: Option<Box<FieldNarrowingCheck>>,
    /// A private name (`#x`). See [`TypedClassDecl`].
    pub private_name: bool,
    pub doc: Option<crate::DocComment>,
}

/// A read guard for a field whose subclass declaration narrows the inherited
/// one. The two declarations share one storage slot, so a write that goes
/// through the parent's — an inherited method, a parent-typed reference, the
/// parent's constructor — can leave the slot holding a value the subclass's
/// declaration does not admit. The language accepts the narrowing anyway
/// (spec.md §Classes, matching TypeScript), so the read is what has to check.
///
/// Without this the read's bare `ref.cast` raises an uncatchable `cast failure`
/// naming nothing the author wrote; with it, the read runs `test` first —
/// presence for a narrowing that only strips `null`, structural conformance
/// otherwise — and throws `message` as a catchable `TypeError`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldNarrowingCheck {
    #[serde(default)]
    pub declaration: Option<MangledName>,
    pub test: FieldNarrowingTest,
    /// A concrete declaration type whose ancestor alternatives need only a
    /// presence or representation check. Other read types still validate fully.
    #[serde(default)]
    pub minimal_test_target: Option<Type>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstantiatedFieldGuard {
    pub field: String,
    pub target: Type,
    pub check: FieldNarrowingCheck,
}

/// What a *redeclared* field's read guard verifies before it casts. The
/// typechecker selects the most precise test codegen can lower, falling back to
/// a read-time substituted test for erased class parameters.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FieldNarrowingTest {
    /// The two declarations differ only in admitting `null`, so presence is the
    /// whole check. Worth its own case: the structural walk below is O(size of
    /// the stored value), and this is both the commonest narrowing and the one
    /// where walking proves nothing. It also has no shape to lower, so it guards
    /// types `Shape` cannot — a recursive one, an interface with methods.
    ///
    /// Whether the test actually runs is settled at the read, not here: an
    /// erased type parameter's `v: T` is `string | null` at `Sub<string | null>`,
    /// where a `null` is legal, and `string` at `Sub<string>`, where it is not.
    /// `emit_narrowed_field_read` asks the substituted read type and skips the
    /// test when it admits `null`.
    NonNull,
    /// Structural conformance to this shape, which is restricted to what
    /// `cast_check::emit_structural_test` can lower.
    Shape(Type),
    /// Runtime member check for an interface. Methods are read through the
    /// object-shape getter (which can surface class vtable slots), while data
    /// properties use the ordinary accessor-aware conformance walk. The method
    /// set is empty for a data-only interface.
    Interface(InterfaceNarrowingTest),
    /// The declaration contains an erased class type parameter, so its concrete
    /// runtime shape is available only at the read. Codegen tests the
    /// substituted `result_ty` rather than silently falling back to a bare cast.
    Substituted,
    /// Only the target Wasm representation can be established. This still
    /// makes the following cast safe and turns mismatches into `TypeError`.
    Representation,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InterfaceNarrowingTest {
    pub index: Option<crate::IndexSignature>,
    /// The signatures beside `index`, as on `Type::Object`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_indexes: Vec<crate::IndexSignature>,
    pub members: std::collections::BTreeMap<String, crate::ObjectField>,
    pub methods: std::collections::BTreeSet<String>,
    /// The interface's call signature as a function type. A value satisfies
    /// it only by being callable: a closure, or an object shape that carries
    /// one (a hybrid built by `Object.assign(fn, props)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<Type>,
    pub non_shape_carriers: std::collections::BTreeSet<InterfaceCarrier>,
    /// Whether an ordinary `$ObjectShape` may satisfy the interface. Direct
    /// host dispatch requires its canonical carrier; vtable interfaces remain
    /// structurally implementable by user objects.
    #[serde(default = "interface_shape_allowed_default")]
    pub shape_allowed: bool,
    pub nullable: bool,
    #[serde(default)]
    pub undefined: bool,
}

fn interface_shape_allowed_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum InterfaceCarrier {
    Number,
    Boolean,
    String,
    BigInt,
    Uint8Array,
    ArrayAny,
    Array(Type),
    FunctionAny,
    Function(Type),
    MapAny,
    Map(Type, Type),
    SetAny,
    Set(Type),
    /// An instance of the prelude `RegExp` class or a subclass, the same test
    /// as `instanceof RegExp`. `RegExp` is a class, so a front end tests it
    /// with `InstanceOf` rather than through an interface's carriers.
    RegExp,
    RegExpMatch,
    RegExpMatchArray,
    /// An instance of the prelude `Temporal.Instant` class or a subclass, the
    /// same test as `instanceof Temporal.Instant`; each `Temporal*` carrier
    /// tests its class so. The Temporal types are classes, so a front end
    /// tests them with `InstanceOf` rather than through an interface's
    /// carriers.
    TemporalInstant,
    TemporalDuration,
    TemporalZonedDateTime,
    TemporalPlainDate,
    TemporalPlainTime,
    TemporalPlainDateTime,
    TemporalPlainYearMonth,
    TemporalPlainMonthDay,
    ObjectShape,
    Url,
    FsStat,
    FsPeek,
    FsDirEntry,
    FsInfo,
    FsMountInfo,
    FsFileWriter,
    HttpResponse,
    HttpDownloadResult,
    SessionEntry,
    SessionPage,
}

/// Whether codegen can validate every value admitted by `ty` with
/// `cast_check::emit_structural_test`. Keeping the allowlist beside the
/// serialized narrowing-test model gives typechecking and codegen one answer.
#[doc(hidden)]
pub fn runtime_type_is_testable(ty: &Type) -> bool {
    runtime_type_is_testable_inner(ty, false)
}

/// Field redeclaration guards can root generated validators at recursive alias
/// or interface back-edges. General expression descriptors cannot: polymorphic
/// recursion can grow its type arguments forever while enumerating every
/// expression type.
#[doc(hidden)]
pub fn field_runtime_type_is_testable(ty: &Type) -> bool {
    runtime_type_is_testable_inner(ty, true)
}

fn runtime_type_is_testable_inner(ty: &Type, allow_recursive_ref: bool) -> bool {
    match ty.peel() {
        Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Number
        | Type::NumberLiteral(_)
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::Uint8Array
        | Type::Unknown
        | Type::Function { .. }
        | Type::NumberEnum { .. }
        | Type::StringEnum { .. }
        | Type::ClassRef { .. } => true,
        Type::AliasRef { .. } | Type::InterfaceRef { .. } => allow_recursive_ref,
        Type::Array(elem) => runtime_type_is_testable_inner(elem, allow_recursive_ref),
        Type::Tuple(elems) => elems
            .elements
            .iter()
            .all(|elem| runtime_type_is_testable_inner(elem, allow_recursive_ref))
            && elems.variadic.as_ref().is_none_or(|variadic| {
                matches!(
                    variadic.ty.peel(),
                    Type::Array(elem) if runtime_type_is_testable_inner(elem, allow_recursive_ref)
                )
            }),
        Type::Union(elems) => elems
            .iter()
            .all(|elem| runtime_type_is_testable_inner(elem, allow_recursive_ref)),
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            crate::stored_index_signatures(index, more_indexes)
                .all(|i| runtime_type_is_testable_inner(&i.value, allow_recursive_ref))
                && fields
                    .values()
                    .all(|field| runtime_type_is_testable_inner(&field.ty, allow_recursive_ref))
        }
        _ => false,
    }
}

impl TypedClassDecl {
    /// The class `extends` names, without the type arguments it passes.
    pub fn parent(&self) -> Option<&crate::MangledName> {
        self.extends.as_ref().map(|extends| &extends.parent)
    }

    /// The constructor signature this class exposes: its own if it declares
    /// one, otherwise the inherited signature. Callers should prefer this over
    /// reading either field directly — `inherited_ctor_params` is meaningful
    /// only when `constructor` is `None`.
    pub fn effective_ctor_params(&self) -> &[TypedParam] {
        match &self.constructor {
            Some(c) => &c.params,
            None => &self.inherited_ctor_params,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedClassConstructor {
    pub doc: Option<Box<crate::DocComment>>,
    pub span: Span,
    pub params: Vec<TypedParam>,
    pub body: StmtId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedClassMethod {
    pub name: Ident,
    pub generics: crate::GenericParameters,
    pub params: Vec<TypedParam>,
    pub return_type: Type,
    /// Ignored when `abstract_member` is set: a front end gives its own empty block.
    pub body: StmtId,
    pub visibility: crate::Visibility,
    /// A private name (`#m()`). See [`TypedClassDecl`].
    pub private_name: bool,
    /// Declared abstract (`abstract m(): T;`): defines nothing on the
    /// prototype. See [`TypedClassDecl`].
    pub abstract_member: bool,
    pub doc: Option<crate::DocComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedInterfaceDecl {
    /// Complete property names, including inherited properties, for payload validation.
    pub property_names: std::collections::BTreeSet<String>,
    pub index: Option<crate::IndexSignature>,
    /// The signatures beside `index`, as on `Type::Object`.
    pub more_indexes: Vec<crate::IndexSignature>,
    pub name: Ident,
    pub generics: crate::GenericParameters,
    /// The bases the `extends` clause names, with their type arguments.
    pub extends: Vec<Type>,
    pub members: Vec<TypedInterfaceMember>,
    pub doc: Option<crate::DocComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypedInterfaceMember {
    Method {
        name: Ident,
        generics: crate::GenericParameters,
        params: Vec<TypedParam>,
        return_type: Type,
        doc: Option<crate::DocComment>,
    },
    /// `(params): ret;`. `span` covers the opening parenthesis.
    CallSignature {
        span: Span,
        generics: crate::GenericParameters,
        params: Vec<TypedParam>,
        return_type: Type,
        doc: Option<crate::DocComment>,
    },
    /// `new (params): ret;`. `span` covers the `new` keyword.
    ConstructSignature {
        span: Span,
        generics: crate::GenericParameters,
        params: Vec<TypedParam>,
        return_type: Type,
        doc: Option<crate::DocComment>,
    },
    Property {
        name: Ident,
        ty: Type,
        readonly: bool,
        /// Reads widen to `T | null`; may be omitted at construction.
        optional: bool,
        doc: Option<crate::DocComment>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedNumberEnumDecl {
    pub name: Ident,
    pub members: Vec<TypedNumberEnumMember>,
    pub doc: Option<crate::DocComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedNumberEnumMember {
    pub name: Ident,
    pub value: f64,
    pub doc: Option<crate::DocComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedStringEnumDecl {
    pub name: Ident,
    pub members: Vec<TypedStringEnumMember>,
    pub doc: Option<crate::DocComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypedStringEnumMember {
    pub name: Ident,
    pub value: String,
    pub doc: Option<crate::DocComment>,
}

/// `ty` is fully resolved; `Type::TypeVar(name)` placeholders correspond to `generics` entries.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedTypeAliasDecl {
    pub name: Ident,
    pub generics: crate::GenericParameters,
    pub ty: Type,
    pub doc: Option<crate::DocComment>,
}

impl TypedAst {
    #[doc(hidden)]
    pub fn has_string_index(&self, ty: &Type) -> bool {
        match ty.peel() {
            Type::Object { index, .. } => index.is_some(),
            Type::Union(members) => members.iter().any(|member| self.has_string_index(member)),
            Type::InterfaceRef { .. } => matches!(
                self.runtime_type_tests.get(ty.peel()),
                Some(FieldNarrowingTest::Interface(interface)) if interface.index.is_some()
            ),
            _ => false,
        }
    }

    pub fn new() -> Self {
        Self {
            package_name: crate::mangle::USER_PACKAGE.to_string(),
            ..Self::default()
        }
    }

    pub fn with_package(package_name: impl Into<String>) -> Self {
        Self {
            package_name: package_name.into(),
            ..Self::default()
        }
    }

    pub fn record_authored_arguments(&mut self, span: Span, args: Vec<TypedArrayElement>) {
        self.authored_arguments
            .insert((span.file.0, span.start, span.end), args);
    }

    pub fn authored_call_arguments(&self, span: Span) -> Option<&[TypedArrayElement]> {
        self.authored_arguments
            .get(&(span.file.0, span.start, span.end))
            .map(Vec::as_slice)
    }

    pub fn record_rest_packed_call(&mut self, span: Span) {
        self.rest_packed_calls
            .insert((span.file.0, span.start, span.end));
    }

    pub fn is_rest_packed_call(&self, span: Span) -> bool {
        self.rest_packed_calls
            .contains(&(span.file.0, span.start, span.end))
    }

    /// Checked allocation; failure leaves the arena unchanged.
    pub fn try_push_expr(&mut self, expr: TypedExpr) -> Result<ExprId, ArenaError> {
        arena::push(&mut self.exprs, expr, ArenaKind::TypedExpressions).map(ExprId)
    }

    /// Checked allocation; failure leaves the arena unchanged.
    pub fn try_push_stmt(&mut self, stmt: TypedStmt) -> Result<StmtId, ArenaError> {
        arena::push(&mut self.stmts, stmt, ArenaKind::TypedStatements).map(StmtId)
    }

    pub fn try_expr(&self, id: ExprId) -> Result<&TypedExpr, ArenaError> {
        arena::get(&self.exprs, id.0, ArenaKind::TypedExpressions)
    }

    pub fn try_stmt(&self, id: StmtId) -> Result<&TypedStmt, ArenaError> {
        arena::get(&self.stmts, id.0, ArenaKind::TypedStatements)
    }

    pub fn try_expr_mut(&mut self, id: ExprId) -> Result<&mut TypedExpr, ArenaError> {
        arena::get_mut(&mut self.exprs, id.0, ArenaKind::TypedExpressions)
    }

    pub fn try_stmt_mut(&mut self, id: StmtId) -> Result<&mut TypedStmt, ArenaError> {
        arena::get_mut(&mut self.stmts, id.0, ArenaKind::TypedStatements)
    }

    /// Snapshot of allocated expression IDs, usable while appending new nodes.
    pub fn expr_ids(&self) -> Result<impl DoubleEndedIterator<Item = ExprId> + use<>, ArenaError> {
        Ok(arena::ids(self.exprs.len(), ArenaKind::TypedExpressions)?.map(ExprId))
    }

    /// Snapshot of allocated statement IDs, usable while appending new nodes.
    pub fn stmt_ids(&self) -> Result<impl DoubleEndedIterator<Item = StmtId> + use<>, ArenaError> {
        Ok(arena::ids(self.stmts.len(), ArenaKind::TypedStatements)?.map(StmtId))
    }

    /// Body `StmtId`s of every class constructor + method — additional codegen
    /// roots alongside `functions` (the string/bigint/closure/box collection
    /// passes must walk these too).
    pub fn class_body_roots(&self) -> Vec<StmtId> {
        let mut roots = Vec::new();
        for decl in &self.types {
            if let TypedTypeDecl::Class(c) = decl {
                if let Some(ctor) = &c.constructor {
                    roots.push(ctor.body);
                }
                roots.extend(c.methods.iter().map(|m| m.body));
                roots.extend(c.accessors.iter().map(TypedClassAccessor::body));
            }
        }
        roots
    }

    /// Field-initializer expressions across all classes — `expr` roots that live
    /// outside any statement body, so analysis/erasure passes must visit them too.
    pub fn class_field_initializers(&self) -> Vec<ExprId> {
        let mut inits = Vec::new();
        for decl in &self.types {
            if let TypedTypeDecl::Class(c) = decl {
                inits.extend(c.fields.iter().filter_map(|f| f.initializer));
            }
        }
        inits
    }

    /// The type `id` has as written, before the typechecker widened a read
    /// that may find no value with `undefined` (see
    /// [`TypedAst::widened_missing_reads`]).
    pub fn written_type(&self, id: ExprId) -> Result<&Type, ArenaError> {
        let expr = self.try_expr(id)?;
        Ok(self.widened_missing_reads.get(&id).unwrap_or(&expr.ty))
    }

    /// The type a binding declared or assigned at `span` has as written, given
    /// the type its statement records: an unannotated local holding a
    /// maybe-missing read is stored as `T | undefined` but has the type `T`.
    pub fn written_binding_type(&self, span: Span, ty: &Type) -> Type {
        if !self.widened_bindings.contains(&span) {
            return ty.clone();
        }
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

    pub fn source_type(&self, id: ExprId) -> Result<&Type, ArenaError> {
        let expr = self.try_expr(id)?;
        Ok(self.runtime_source_types.get(&id).unwrap_or(&expr.ty))
    }

    /// Used by post-inference passes to iterate just-pushed IDs (e.g. GenericParam erasure).
    pub fn exprs_len(&self) -> usize {
        self.exprs.len()
    }

    pub fn stmts_len(&self) -> usize {
        self.stmts.len()
    }

    /// Whether evaluating `id` can be skipped without changing what the program
    /// does. Deliberately a short whitelist of leaves: everything else — a call,
    /// a field read that may hit an accessor, an operator that may throw — says
    /// `false`, so a caller that folds an expression's value away and relies on
    /// this to decide whether to keep the computation errs toward keeping it.
    pub fn is_effect_free(&self, id: ExprId) -> Result<bool, ArenaError> {
        Ok(matches!(
            self.try_expr(id)?.kind,
            TypedExprKind::Number(_)
                | TypedExprKind::BigInt(_)
                | TypedExprKind::String(_)
                | TypedExprKind::Boolean(_)
                | TypedExprKind::Null
                | TypedExprKind::Undefined
                | TypedExprKind::This
                | TypedExprKind::Regex { .. }
                | TypedExprKind::LocalRef { .. }
                | TypedExprKind::LocalNarrowRef { .. }
                | TypedExprKind::GlobalRef { .. }
                | TypedExprKind::FunctionRef { .. }
                | TypedExprKind::NumberEnumMember { .. }
                | TypedExprKind::StringEnumMember { .. }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{TypedAst, TypedExpr, TypedExprKind, TypedParam, TypedStmt, TypedStmtKind};
    use crate::{BinOp, Ident, Span, Type, UnOp};

    #[test]
    fn missing_read_side_tables_are_ordered() {
        let spans = [
            Span::new(crate::FileId(0), 1, 2).unwrap(),
            Span::new(crate::FileId(0), 1, 3).unwrap(),
            Span::new(crate::FileId(0), 4, 4).unwrap(),
            Span::at(crate::FileId(1)),
        ];
        let ids = [
            crate::ExprId(0),
            crate::ExprId(1),
            crate::ExprId(2),
            crate::ExprId(3),
        ];
        let mut forward = TypedAst::new();
        let mut reverse = TypedAst::with_package("main");
        for (ast, order) in [(&mut forward, [0, 1, 2, 3]), (&mut reverse, [3, 2, 1, 0])] {
            for index in order {
                let span = spans[index];
                ast.maybe_missing_locals.insert(
                    span,
                    super::MaybeMissingLocal {
                        message: format!("missing read {index}"),
                        has_present_flag: index == 0,
                    },
                );
                ast.widened_bindings.insert(span);
                ast.widened_missing_reads.insert(ids[index], Type::Number);
            }
        }
        assert_eq!(
            forward
                .maybe_missing_locals
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            spans
        );
        assert_eq!(
            forward
                .widened_missing_reads
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            forward.widened_bindings.iter().copied().collect::<Vec<_>>(),
            spans
        );
        assert_eq!(format!("{forward:?}"), format!("{reverse:?}"));
    }

    #[test]
    fn arena_round_trip_for_typed_exprs() {
        let mut ast = TypedAst::new();
        let id = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Number(42.0),
                span: Span::new(crate::FileId(0), 0, 2).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        assert_eq!(id.0, 0);
        let e = ast.try_expr(id).unwrap();
        assert_eq!(e.kind, TypedExprKind::Number(42.0));
        assert_eq!(e.span, Span::new(crate::FileId(0), 0, 2).unwrap());
        assert_eq!(e.ty, Type::Number);
    }

    #[test]
    fn arena_round_trip_for_typed_stmts() {
        let mut ast = TypedAst::new();
        let expr_id = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Boolean(true),
                span: Span::new(crate::FileId(0), 0, 4).unwrap(),
                ty: Type::Boolean,
            })
            .unwrap();
        let stmt_id = ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Expr(expr_id),
                span: Span::new(crate::FileId(0), 0, 5).unwrap(),
            })
            .unwrap();
        assert_eq!(stmt_id.0, 0);
        let s = ast.try_stmt(stmt_id).unwrap();
        assert_eq!(s.span, Span::new(crate::FileId(0), 0, 5).unwrap());
        assert!(matches!(s.kind, TypedStmtKind::Expr(_)));
    }

    #[test]
    fn build_typed_binary_tree() {
        let mut ast = TypedAst::new();
        let lhs = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Number(1.0),
                span: Span::new(crate::FileId(0), 0, 1).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        let rhs = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Number(2.0),
                span: Span::new(crate::FileId(0), 4, 5).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        let sum = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Binary {
                    op: BinOp::Add,
                    lhs,
                    rhs,
                },
                span: Span::new(crate::FileId(0), 0, 5).unwrap(),
                ty: Type::Number,
            })
            .unwrap();

        let outer = ast.try_expr(sum).unwrap();
        assert_eq!(outer.ty, Type::Number);
        let TypedExprKind::Binary { op, lhs, rhs } = outer.kind else {
            panic!("expected Binary");
        };
        assert_eq!(op, BinOp::Add);
        assert_eq!(ast.try_expr(lhs).unwrap().ty, Type::Number);
        assert_eq!(ast.try_expr(rhs).unwrap().ty, Type::Number);
    }

    #[test]
    fn build_typed_function_with_return() {
        let mut ast = TypedAst::new();
        let one = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::Number(1.0),
                span: Span::new(crate::FileId(0), 31, 32).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        let ret = ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Return(Some(one)),
                span: Span::new(crate::FileId(0), 24, 33).unwrap(),
            })
            .unwrap();
        let body = ast
            .try_push_stmt(TypedStmt {
                kind: TypedStmtKind::Block(vec![ret]),
                span: Span::new(crate::FileId(0), 22, 35).unwrap(),
            })
            .unwrap();
        ast.functions.push(crate::TypedFunction {
            name: Ident {
                name: "f".to_string(),
                span: Span::new(crate::FileId(0), 9, 10).unwrap(),
            },
            mangled_name: crate::mangle::package_symbol("main", "f"),
            generics: Default::default(),
            params: vec![],
            return_type: Type::Number,
            type_predicate: None,
            body,
            doc: None,
            span: Span::new(crate::FileId(0), 0, 35).unwrap(),
        });

        let f = &ast.functions[0];
        assert_eq!(f.return_type, Type::Number);
        assert!(matches!(
            ast.try_stmt(f.body).unwrap().kind,
            TypedStmtKind::Block(_)
        ));
    }

    #[test]
    fn clone_and_equality() {
        let kind = TypedExprKind::Unary {
            op: UnOp::Neg,
            operand: crate::ExprId(0),
        };
        assert_eq!(kind.clone(), kind);
    }

    #[test]
    fn typed_param_construction() {
        let p = TypedParam {
            optional: false,
            name: Ident {
                name: "param".to_string(),
                span: Span::new(crate::FileId(0), 10, 15).unwrap(),
            },
            ty: Type::String,
            boxed: false,
            rest: false,
            default: None,
        };
        assert_eq!(p.name.name, "param");
        assert_eq!(p.name.span, Span::new(crate::FileId(0), 10, 15).unwrap());
        assert_eq!(p.ty, Type::String);
        assert!(!p.boxed);
    }

    #[test]
    fn local_ref_carries_name_and_boxed_flag() {
        let mut ast = TypedAst::new();
        let id = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::LocalRef {
                    ident: Ident {
                        name: "x".to_string(),
                        span: Span::new(crate::FileId(0), 0, 1).unwrap(),
                    },
                    boxed: false,
                },
                span: Span::new(crate::FileId(0), 0, 1).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        match ast.try_expr(id).unwrap().kind {
            TypedExprKind::LocalRef { ref ident, boxed } => {
                assert_eq!(ident.name, "x");
                assert_eq!(ident.span, Span::new(crate::FileId(0), 0, 1).unwrap());
                assert!(!boxed);
            }
            _ => panic!("expected LocalRef"),
        }
    }

    #[test]
    fn global_ref_carries_name_and_mangled() {
        let mut ast = TypedAst::new();
        let mangled = crate::mangle::package_symbol("main", "y");
        let id = ast
            .try_push_expr(TypedExpr {
                kind: TypedExprKind::GlobalRef {
                    mangled: mangled.clone(),
                    name: Ident {
                        name: "y".to_string(),
                        span: Span::new(crate::FileId(0), 2, 3).unwrap(),
                    },
                },
                span: Span::new(crate::FileId(0), 2, 3).unwrap(),
                ty: Type::Number,
            })
            .unwrap();
        match ast.try_expr(id).unwrap().kind {
            TypedExprKind::GlobalRef {
                ref name,
                ref mangled,
            } => {
                assert_eq!(name.name, "y");
                assert_eq!(name.span, Span::new(crate::FileId(0), 2, 3).unwrap());
                assert_eq!(mangled.as_str(), "main#y");
            }
            _ => panic!("expected GlobalRef"),
        }
    }
}
