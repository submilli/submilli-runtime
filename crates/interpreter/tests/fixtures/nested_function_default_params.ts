// SUB-2400: unannotated default parameters on nested functions (and named
// function expressions) preserve their inferred parameter type in hoisted
// signatures and placeholders instead of leaving `Type::Error`.
function withOuterParam(k: number): number {
    function fromOuter(value = k): number {
        return value * 2;
    }
    return fromOuter() + fromOuter(5);
}

function applyOptional<R>(fn: (a?: number) => R): R {
    return fn();
}

function genericId<T>(u: T): T {
    return u;
}

type CapturingPair<U> = <T>(a: T) => [T, U];

function makeCapturingFn<U>(u: U): <T>(a: T) => [T, U] {
    return <T>(a: T): [T, U] => [a, u];
}

function makeCapturingPair2<U, V>(u: U, v: V): <T>(a: T) => [T, U, V] {
    return <T>(a: T): [T, U, V] => [a, u, v];
}

function outerNoCaptureCollision<T_1>(v: T_1): [string, number, T_1] {
    const f = function self<T>(x: T, y = makeCapturingPair2(x, v)): [string, T, T_1] {
        return y("hi");
    };
    return f(42);
}

function outerNoCaptureShadowed<T>(v: T): [string, number, T] {
    const f = function self<U>(x: U, y = makeCapturingPair2(x, v)): [string, U, T] {
        return y("hi");
    };
    return f(11);
}

function outerNoCaptureSameName<T>(v: T): [string, number, T] {
    const f = function self<T>(x: T, y = makeCapturingPair2(x, v)) {
        return y("hi");
    };
    return f(11);
}

function withNarrowedDefaults(x: number | null): number {
    const c = x;
    if (x !== null && c !== null) {
        const fromConst = (a = c): number => a + 1;
        const fromIife = ((a = x): number => a + 2)();
        return fromConst() + fromIife;
    }
    return 0;
}

class DefaultBase {
    value: number;
    constructor(v: number) {
        this.value = v;
    }
}

class DefaultSub extends DefaultBase {
    result: number;
    constructor(v: number) {
        super(v);
        const x = this.value;
        function readX(n = x): number {
            return n + 1;
        }
        this.result = readX();
    }
}

function main(): void {
    function defaulted(value = 2): number {
        return value;
    }
    assert(defaulted() === 2, "simple unannotated default");
    assert(defaulted(7) === 7, "explicit argument overrides default");
    assert(defaulted(undefined) === 2, "explicit undefined triggers default");

    const hoistedResult = hoisted();
    function hoisted(x = 9): number {
        return x;
    }
    assert(hoistedResult === 9, "hoisted call before declaration");

    function chain(a = 1, b = a + 2): number {
        return a + b;
    }
    assert(chain() === 4, "chained defaults");
    assert(chain(10) === 22, "chained default with first arg");
    assert(chain(10, 5) === 15, "chained default with both args");

    const base = 10;
    function addBase(x = base): number {
        return x + 1;
    }
    assert(addBase() === 11, "default referencing block const");
    assert(addBase(3) === 4, "explicit arg overrides block const default");

    function two(): number {
        return 2;
    }
    function fromSibling(x = two()): number {
        return x;
    }
    function fromForwardSibling(x = three()): number {
        return x;
    }
    function three(): number {
        return 3;
    }
    assert(fromSibling() === 2, "default calling earlier sibling function");
    assert(fromForwardSibling() === 3, "default calling later sibling function");

    function lead(a = 2, b: number): number {
        return a + b;
    }
    assert(lead(undefined, 3) === 5, "leading unannotated default before required param");
    assert(lead(4, 3) === 7, "leading unannotated default with explicit arg");

    function destructured({ a = 1 } = {}): number {
        return a;
    }
    assert(destructured() === 1, "destructured object default omitted");
    assert(destructured({ a: 8 }) === 8, "destructured object default provided");

    function destructuredChain({ a = 1 } = {}, b = a + 1): number {
        return a + b;
    }
    assert(destructuredChain() === 3, "later default sees earlier destructured binding");
    assert(destructuredChain({ a: 5 }) === 11, "later default sees explicit destructured value");

    // Sibling functions with unannotated defaults referenced by value in both orders,
    // including shadowed outer locals, chained/destructured defaults, and multi-hop chains.
    const forwardStep = "outer";
    const outerParam = "outer-param";
    {
        function applyForward(fn = incForward): number {
            return fn() + fn(10);
        }
        const forwardStep = 5;
        function incForward(a = forwardStep): number {
            return a + 1;
        }
        function incEarlier(a = 1): number {
            return a + 1;
        }
        function applyEarlier(fn = incEarlier): number {
            return fn() + fn(10);
        }
        function applyChainedForward(fn = chainForward): number {
            return fn() + fn(10) + fn(10, 2);
        }
        function chainForward(outerParam = 1, b = outerParam + 2): number {
            return outerParam + b;
        }
        function applyDestructuredForward(fn = destructuredForward): number {
            return fn() + fn({ a: 5 });
        }
        function destructuredForward({ a = 1 } = {}, b = a + 2): number {
            return a + b;
        }
        function hop1(fn = hop2): number {
            return fn();
        }
        function hop2(fn = hop3): number {
            return fn();
        }
        const hopBase = 9;
        function hop3(n = hopBase): number {
            return n + 1;
        }
        assert(applyForward() === 17, "forward sibling sees inner shadowed local");
        assert(applyEarlier() === 13, "earlier sibling with unannotated default");
        assert(applyChainedForward() === 38, "forward sibling with chained default shadowing outer var");
        assert(applyDestructuredForward() === 16, "forward sibling with destructured chained default");
        assert(hop1() === 10, "multi-hop forward sibling default chain");
    }
    assert(forwardStep === "outer" && outerParam === "outer-param", "outer bindings preserved");

    // Named function expression whose unannotated default reads `this`.
    const counter = {
        base: 4,
        sum: function self(this: { base: number }, n = this.base): number {
            return (n * (n + 1)) / 2;
        },
    };
    assert(counter.sum() === 10, "named function expression default reads object `this`");
    assert(counter.sum(3) === 6, "named function expression with explicit arg");

    // Object-rest local binding (shadowing an outer binding of a different type).
    const restObj = "outer";
    {
        const { drop, ...restObj } = { drop: 1, x: 20, y: 30 };
        function sumRest(r = restObj): number {
            return r.x + r.y + drop;
        }
        assert(sumRest() === 51, "default referencing object-rest local shadowing outer string");
    }
    assert(restObj === "outer", "outer binding preserved");

    // Inner `let` local shadowing an outer binding of a different type.
    const shadowed = "outer";
    {
        let shadowed = 10;
        function takeShadowed(v = shadowed): number {
            return v + 1;
        }
        shadowed = 20;
        assert(takeShadowed() === 21, "default reads live inner let, not outer string");
    }
    assert(shadowed === "outer", "outer shadowed binding preserved");

    // Nested function with unannotated default inside a switch clause.
    let switched = 0;
    const tag = 1;
    switch (tag) {
        case 1:
            function inSwitch(v = 41): number {
                return v + 1;
            }
            switched = inSwitch();
            break;
    }
    assert(switched === 42, "nested function with default in switch clause");

    const rec = function self(n = 3): number {
        return n <= 0 ? 0 : n + self(n - 1);
    };
    assert(rec() === 6, "named function expression recursive default");
    assert(rec(4) === 10, "named function expression with arg");

    assert(withOuterParam(3) === 16, "default referencing enclosing function param");

    // Contextually-typed optional callback default inside a nested-function default trial.
    const fromOptionalCb = applyOptional((a = 1) => a + 2);
    function takeFromCb(v = fromOptionalCb): number {
        return v * 2;
    }
    assert(takeFromCb() === 6, "contextually-typed callback default keeps non-undefined body type");

    // Overload selection on built-in methods with unannotated callback defaults
    // and nested functions inside overloaded callbacks.
    const filtered = [1, 2, 3].filter((x = 0) => {
        const threshold = 1;
        function above(v = threshold): boolean {
            return x > v;
        }
        return above();
    });
    assert(filtered.length === 2 && filtered[0] === 2, "overloaded Array.filter with nested default");
    assert(
        "abc".replace(/b/, (m = "") => m.toUpperCase()) === "aBc",
        "overloaded String.replace with unannotated callback default",
    );

    // Closure and IIFE narrowings survive into unannotated parameter defaults.
    assert(withNarrowedDefaults(10) === 23, "const and IIFE narrowings visible in unannotated defaults");

    // Forward-declared sibling type guard referenced by value in a default.
    function useForwardGuard(u: unknown, fn = isNumGuard): number {
        return fn(u) ? u + 1 : 0;
    }
    function isNumGuard(v: unknown = 1): v is number {
        return typeof v === "number";
    }
    assert(useForwardGuard(41) === 42, "forward sibling type guard keeps predicate in default");
    assert(useForwardGuard("no") === 0, "forward sibling type guard negative case");

    // Block const and ObjectRest locals initialized from narrowed outer bindings.
    const maybeNum: number | null = 10;
    if (maybeNum !== null) {
        const doubled = maybeNum * 2;
        function addDoubled(n = doubled): number {
            return n + 1;
        }
        assert(addDoubled() === 21, "block const from narrowed outer binding");

        const recNarrowed = function self(s = maybeNum.toFixed()): string {
            return s.length > 3 ? s : self(s + "!");
        };
        assert(recNarrowed() === "10!!", "named function expression default sees const narrowing");
    }
    const maybeObj: { drop: number; keep: number } | null = { drop: 1, keep: 8 };
    if (maybeObj !== null) {
        const { drop, ...kept } = maybeObj;
        function readKept(r = kept): number {
            return r.keep + drop;
        }
        assert(readKept() === 9, "block ObjectRest from narrowed outer binding");
    }

    // Nested function declaration with non-literal default returned from outer default.
    const outerBase = 10;
    function outerWithNestedDefault(
        fn = (() => {
            function inner(v = outerBase): number {
                return v + 1;
            }
            return inner;
        })(),
    ): number {
        return fn() + fn(5);
    }
    assert(outerWithNestedDefault() === 17, "nested function inside outer default keeps inferred type");

    // Block local aliasing a forward-declared sibling function with an unannotated default.
    {
        const aliasHelper = fwdHelper;
        function useAliasHelper(fn = aliasHelper): number {
            return fn() + fn(10);
        }
        function fwdHelper(a = 1): number {
            return a + 1;
        }
        assert(useAliasHelper() === 13, "block local aliasing forward sibling converges");
    }

    // Arrow with destructured default read by a later default.
    const arrowDestructured = ({ a = 1 } = {}, b = a) => a + b;
    assert(arrowDestructured() === 2, "arrow destructured default read by later default");
    assert(arrowDestructured({ a: 4 }) === 8, "arrow destructured explicit arg read by later default");

    // Forward closure default referencing a later unannotated defaulted parameter
    // (shadowing an outer `b` and outer destructured `x`).
    const b = "outer";
    const x = "outer-x";
    {
        function fwdParamNested(a = () => b, b = 1): number {
            return a();
        }
        const fwdParamArrow = (a = () => b, b = 2): number => a();
        const fwdDestrArrow = (a = () => x, { x = 3 } = {}): number => a();
        function fwdDestrNested(a = () => x, { x = 4 } = {}): number {
            return a();
        }
        const fwdOptArrow = (a = () => optB, optB?: number): number | undefined => a();
        const revChainArrow = (a = () => b(), b = () => c, c = 5): number => a();
        function useFwdSiblingClosure(fn = fwdSiblingClosure): number {
            return fn();
        }
        function fwdSiblingClosure(a = () => b, b = 6): number {
            return a();
        }
        assert(fwdParamNested() === 1, "nested function forward closure default shadows outer b");
        assert(fwdParamArrow() === 2, "arrow forward closure default shadows outer b");
        assert(fwdDestrArrow() === 3, "arrow forward closure default sees later destructured param");
        assert(fwdDestrNested() === 4, "nested forward closure default sees later destructured param");
        assert(fwdOptArrow() === undefined, "arrow forward closure default widens optional non-default param");
        assert(revChainArrow() === 5, "3-param reverse default chain converges");
        assert(useFwdSiblingClosure() === 6, "forward sibling with forward closure default converges");
    }
    assert(b === "outer" && x === "outer-x", "outer bindings preserved");

    // Unannotated default mutating an earlier defaulted parameter (including
    // isolated narrowings, repeated writes, and IIFE outer writes).
    function withMutatingDefault(
        f = (a: number | undefined = 1, b = (a = undefined)) => a,
    ): number | undefined {
        return f();
    }
    assert(withMutatingDefault() === undefined, "default write to earlier param widens read type");

    function isolatedNarrowing(
        a: number | string = "hi",
        b = (a = 1),
        c = a,
    ): number | string {
        return typeof b === "number" ? c : a;
    }
    assert(isolatedNarrowing() === 1, "earlier default write does not leak narrowing into later default");

    function repeatedWritesOuter(
        fn = (() => {
            function inner(
                a: number | undefined = 1,
                b = (a = 2),
                c = (a = undefined),
            ): number | undefined {
                return b === 2 && c === undefined ? a : 0;
            }
            return inner;
        })(),
    ): number | undefined {
        return fn();
    }
    assert(repeatedWritesOuter() === undefined, "repeated writes to earlier param stay sound");

    function iifeOuterWrite(
        v = (() => {
            let s: number | string = 1;
            const run = (a = (s = "str")) => (a === "str" ? s : 0);
            return run();
        })(),
    ): number | string {
        return v;
    }
    assert(iifeOuterWrite() === "str", "default writing outer binding widens outer read");

    // Subclass constructor with `super(...)` followed by `this` read and nested default.
    const sub = new DefaultSub(10);
    assert(sub.result === 11, "subclass constructor trial does not leak read_before_super");

    // Named function expression wrapped in `as` cast with an arrow default.
    const castNamed = (function self(y, a = () => 1): number {
        return y <= 0 ? a() : y + self(y - 1, a);
    }) as (y: number, a?: () => number) => number;
    assert(castNamed(3) === 7, "named function expression under `as` keeps cast context");

    // Named function expression default referencing `self` while shadowing an outer `self`.
    {
        const self = (_x: number): string => "outer";
        const recWithSelf = function self(n = 3, g = () => self(n - 1)): number {
            return n <= 0 ? 0 : n + self(n - 1, g);
        };
        assert(recWithSelf() === 6, "named function expression default shadows outer self");
        assert(self(1) === "outer", "outer self preserved");
    }

    // Destructured default reading a narrowed `const`, followed by (and preceded by)
    // an unannotated default reading the destructured binding.
    const narrowedDestr: number | null = 9;
    if (narrowedDestr !== null) {
        const destrFromConst = ({ a = narrowedDestr }: { a?: number } = {}, b = a): number =>
            b + 1;
        const fwdDestrFromConst = (b = () => a, { a = narrowedDestr }: { a?: number } = {}): number =>
            b() + 1;
        assert(destrFromConst() === 10, "arrow destructured default preserves ClosureDefault narrowing");
        assert(fwdDestrFromConst() === 10, "forward closure default sees ClosureDefault narrowed destructuring");
    }

    // Default inside outer trial reading an earlier `T | undefined = <definite>` parameter.
    function outerNarrowedEarlierParam(
        f = (() => {
            const inner = (a: number | undefined = 1, c = a) => c;
            return inner;
        })(),
    ): number {
        return f();
    }
    assert(outerNarrowedEarlierParam() === 1, "earlier T | undefined default narrows dependent default in trial");

    // Enclosing IIFE with arguments must not leak speculative trial memo into real inference.
    const fromEnclosingIife = ((_z) => {
        function f(a = () => ((v) => v)(b), b = 7): () => number {
            return a;
        }
        const y = ((v) => v)(g);
        function useY(a = y): number {
            return a();
        }
        function g(n = 5): number {
            return n + 1;
        }
        return f()() + useY() + y();
    })(1);
    assert(fromEnclosingIife === 19, "enclosing IIFE memo stays isolated from default trials");

    // Named function expression IIFE with narrowed default and with argument-typed param.
    let iifeNum: number | null = 4;
    if (iifeNum !== null) {
        const summed = (function self(a = iifeNum): number {
            return a <= 0 ? 0 : a + self(a - 1);
        })();
        assert(summed === 10, "0-arg named function expression IIFE default sees narrowing");
    }
    const argTypedIife = (function self(a = 1): number {
        return a <= 0 ? 0 : a + self(a - 1);
    })(3);
    assert(argTypedIife === 6, "argument-typed named function expression IIFE works");

    // Generic named function expressions with plain, constrained, and same-named-helper defaults.
    const genPlain = function self<T>(x: T, y = [x]): T[] {
        return y;
    };
    assert(genPlain(7).length === 1 && genPlain(7)[0] === 7, "generic named fn expr plain default");
    const genConstrained = function self<T extends { length: number }>(x: T, n = x.length): number {
        return n;
    };
    assert(genConstrained("abcd") === 4, "generic named fn expr constrained default");
    const genSameName = function self<T>(x: T, y = genericId(x)): T {
        return y;
    };
    assert(genSameName("ok") === "ok", "generic named fn expr same-named helper default");

    // Named function expression type guard called from its own unannotated default.
    const isNumSelf = function self(
        v: unknown,
        fn = (u: unknown) => (self(u, () => 0) ? u + 1 : 0),
    ): v is number {
        return typeof v === "number" && fn(v) >= 0;
    };
    assert(isNumSelf(5), "named function expression type guard narrows inside own default");
    assert(!isNumSelf("no"), "named function expression type guard negative case");

    // Capture-avoidance when erasing rigid generic params across inner `<T>` binders.
    const genNoCaptureAnnotated = function self<T>(
        x: T,
        y: CapturingPair<T>,
        recurse = false,
    ): T {
        return recurse ? self(x, y, false) : y("hi")[1];
    };
    assert(
        genNoCaptureAnnotated(99, makeCapturingFn(99), true) === 99,
        "generic named fn expr annotated CapturingPair avoids binder capture",
    );
    const genNoCaptureSelfDefault = function self<T>(
        x: T,
        y: CapturingPair<T>,
        callSelf = (flag: boolean): T => (flag ? self(x, y, callSelf) : y("hi")[1]),
    ): T {
        return callSelf(false);
    };
    assert(
        genNoCaptureSelfDefault(55, makeCapturingFn(55)) === 55,
        "generic named fn expr default calling self with CapturingPair avoids capture",
    );
    const genNoCaptureDefault = function self<T>(
        x: T,
        y = makeCapturingFn(x),
        recurse = false,
    ): T {
        return recurse ? self(x, y, false) : y("hi")[1];
    };
    assert(
        genNoCaptureDefault(77) === 77,
        "generic named fn expr default avoids inner generic binder capture",
    );
    assert(
        genNoCaptureDefault(77, makeCapturingFn(77), true) === 77,
        "generic named fn expr recursive and explicit CapturingPair call works",
    );
    const anonNoCapture = <T>(x: T, y = makeCapturingFn(x)): T => y("hi")[1];
    assert(anonNoCapture(88) === 88, "anonymous generic arrow capturing default avoids capture");
    const outerCollided = outerNoCaptureCollision("v1");
    assert(
        outerCollided[0] === "hi" && outerCollided[1] === 42 && outerCollided[2] === "v1",
        "outer T_1 generic param avoids invented binder collision",
    );
    const outerShadowed = outerNoCaptureShadowed("v2");
    assert(
        outerShadowed[0] === "hi" && outerShadowed[1] === 11 && outerShadowed[2] === "v2",
        "outer T generic param avoids capture in nested generic fn expr",
    );
    const outerSameName = outerNoCaptureSameName("v3");
    assert(
        outerSameName[0] === "hi" && outerSameName[1] === 11 && outerSameName[2] === "v3",
        "same-name shadowed outer/inner T generic params avoid capture",
    );

    // Non-destructured forward closure default reading a later narrowed `T | undefined` param.
    const maybeNarrowed: number | undefined = 12;
    if (maybeNarrowed !== undefined) {
        const fwdNonDestr = (
            b: () => number = () => a,
            a: number | undefined = maybeNarrowed,
        ): number => b() + 1;
        assert(fwdNonDestr() === 13, "predeclare_initialized_parameters preserves ClosureDefault narrowing");
    }
}
