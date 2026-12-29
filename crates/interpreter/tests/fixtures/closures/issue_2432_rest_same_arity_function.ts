// SUB-2432: a function with a rest parameter held at a fixed-arity function
// type with the same number of parameters still packs its trailing arguments.
function k(a: number, ...r: number[]): number {
  return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
}

function applyTwo(f: (a: number, b: number) => number): number {
  return f(1, 2);
}

function applyOne(f: (a: number) => number): number {
  return f(7);
}

function returnFixed(): (a: number, b: number) => number {
  return k;
}

class Runner {
  apply(f: (a: number, b: number) => number): number {
    return f(3, 4);
  }

  applyRest(f: (a: number, ...r: number[]) => number): number {
    return f(3, 4, 5);
  }

  produceFixed(): (a: number, b: number) => number {
    return k;
  }

  produceRest(): (a: number, ...r: number[]) => number {
    return k;
  }
}

class OverrideBase {
  produce(): (a: number, b: number) => number {
    return (a: number, b: number) => a + b;
  }
}

class OverrideSub extends OverrideBase {
  produce(): (a: number, ...r: number[]) => number {
    return k;
  }
}

interface RestMethodI {
  f(a: number, ...r: number[]): number;
}

interface SubRestMethodI extends RestMethodI {
  tag?: string;
}

interface GrandSubRestMethodI extends SubRestMethodI {}

interface MyConsole extends Console {}

interface GenericRestBox<T> {
  f(a: T, ...r: T[]): number;
}

interface OptionalGenericRestBox<T> {
  f?(a: T, ...r: T[]): number;
}

function callOptGenericRest(v: GenericRestBox<number> | undefined): number | undefined {
  return v?.f(1, 2, 3);
}

interface FixedMethodI {
  f(a: number, b: number): number;
}

class RestImpl implements RestMethodI {
  f(a: number, ...r: number[]): number {
    return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
  }
}

function callOptionalSubRest(v: SubRestMethodI | undefined): number | undefined {
  return v?.f(1, 2, 3);
}

class FixedImpl {
  f(a: number, b: number): number {
    return a + b;
  }
}

class BaseCtor {
  restFn: (a: number, ...r: number[]) => number;
  fixedFn: (a: number, b: number) => number;
  constructor(
    restFn: (a: number, ...r: number[]) => number,
    fixedFn: (a: number, b: number) => number,
  ) {
    this.restFn = restFn;
    this.fixedFn = fixedFn;
  }
}

class SubCtor extends BaseCtor {
  constructor(
    restFn: (a: number, ...r: number[]) => number,
    fixedFn: (a: number, ...r: number[]) => number,
  ) {
    super(restFn, fixedFn);
  }
}

function main(): void {
  // Direct call and variable coercion at equal parameter count (2 and 1).
  assert(applyTwo(k) === 103, "declared rest function at equal fixed arity");
  assert(
    applyTwo((a: number, ...r: number[]) => a + r.length * 100) === 101,
    "rest arrow at equal fixed arity",
  );
  const g: (a: number) => number = (...r: number[]) => r.length * 10 + r[0];
  assert(g(7) === 17, "1-arg rest arrow at 1-arg fixed type");
  assert(applyOne((...r: number[]) => r.length) === 1, "1-arg rest callback");

  // Identity preserved across the packing adapter.
  const fixedK: (a: number, b: number) => number = k;
  const u1: unknown = k;
  const u2: unknown = fixedK;
  assert(u1 === u2, "packing adapter preserves function identity");

  // Return coercion and class method/constructor boundaries.
  assert(returnFixed()(1, 5) === 106, "returned rest function packed at equal arity");
  const runner = new Runner();
  assert(runner.apply(k) === 107, "class method parameter packed at equal arity");
  assert(runner.applyRest(k) === 207, "class method rest parameter stays unpacked");
  assert(runner.produceFixed()(2, 6) === 108, "class method return packed at equal arity");
  assert(runner.produceRest()(2, 6, 7) === 208, "class method rest return stays unpacked");

  // Subclass method overriding a fixed-arity return with an equal-arity rest return.
  const overrideBase: OverrideBase = new OverrideSub();
  assert(overrideBase.produce()(1, 2) === 103, "base-typed call packs overridden rest return");
  const overrideSub: OverrideSub = new OverrideSub();
  assert(overrideSub.produce()(1, 2, 3) === 203, "sub-typed call unwraps overridden rest return");

  // Void-returning equal-arity rest function.
  let seen = 0;
  const voidRest = (...r: number[]): void => {
    seen += r.length * 10 + (r.length > 0 ? r[0] : 0);
  };
  const voidFixed: (a: number) => void = voidRest;
  voidFixed(4);
  const seenAfterFixedCall: number = seen;
  assert(seenAfterFixedCall === 14, "void rest function packed at equal fixed arity");
  const voidAsUnknown = voidRest as (a: number) => unknown;
  assert(voidAsUnknown(5) === undefined && seen === 29, "void rest cast to unknown return");

  const sub = new SubCtor(k, k);
  assert(sub.restFn(1, 2, 3) === 203, "super() keeps rest param unpacked");
  assert(sub.fixedFn(1, 2) === 103, "super() packs rest arg for fixed param");

  // Erased casts: unknown -> fixed at same arity, and round-trip back to rest.
  const erased: unknown = k;
  const asFixed = erased as (a: number, b: number) => number;
  assert(asFixed(1, 2) === 103, "cast from unknown to equal-arity fixed packs");
  const erasedAdapted: unknown = asFixed;
  const asFixedAgain = erasedAdapted as (a: number, b: number) => number;
  assert(asFixedAgain(1, 2) === 103, "re-casting adapter stays packed");
  const asRest = erasedAdapted as (a: number, ...r: number[]) => number;
  assert(asRest(1, 2, 3) === 203, "round-trip cast back to rest unwraps adapter");

  // VTable interface dispatch with rest method (must not double-pack pre-packed
  // rest args) and fixed-arity interface implemented by a rest method (must pack).
  const restViaClass: RestMethodI = new RestImpl();
  assert(restViaClass.f(1, 2, 3) === 203, "interface rest method on class does not double-pack");
  assert(restViaClass.f(7) === 7, "interface rest method on class with empty rest");
  const restViaObj: RestMethodI = {
    f(a: number, ...r: number[]): number {
      return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
    },
  };
  assert(restViaObj.f(1, 2, 3) === 203, "interface rest method on object does not double-pack");
  assert(restViaObj.f(9) === 9, "interface rest method on object with empty rest");
  const fixedViaRestClass: FixedMethodI = new RestImpl();
  assert(fixedViaRestClass.f(1, 2) === 103, "fixed interface method packs class rest method");

  // Inherited rest method on derived local interfaces (multi-level and optional chain).
  const subRestViaObj: SubRestMethodI = {
    f(a: number, ...r: number[]): number {
      return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
    },
  };
  assert(subRestViaObj.f(1, 2, 3) === 203, "derived interface rest method does not double-pack");
  assert(subRestViaObj.f(5) === 5, "derived interface rest method with empty rest");
  assert(
    callOptionalSubRest(subRestViaObj) === 203,
    "optional-chain derived interface rest method does not double-pack",
  );
  assert(callOptionalSubRest(undefined) === undefined, "optional-chain undefined returns undefined");
  const grandSubRest: GrandSubRestMethodI = new RestImpl();
  assert(
    grandSubRest.f(1, 2, 3) === 203,
    "multi-level derived interface rest method does not double-pack",
  );

  // Local interface extending a prelude interface with a rest method
  // (`Console#log(...args: unknown[])`).
  let loggedCount = 0;
  const myConsole: MyConsole = {
    log(...args: unknown[]): void {
      loggedCount = args.length;
    },
  };
  myConsole.log(1, 2, 3);
  assert(loggedCount === 3, "VTable interface extending Console does not double-pack");

  // Shadowing own data property on a class with a rest method or fixed method.
  const shadowedRest = new RestImpl();
  Object.assign(shadowedRest, {
    f: (a: number, ...r: number[]): number => a + r.length * 10 + (r.length > 0 ? r[0] : 0),
  });
  assert(shadowedRest.f(1, 2, 3) === 23, "shadowed own rest method does not double-pack");
  assert(shadowedRest.f(4) === 4, "shadowed own rest method with empty rest");
  const shadowedFixed = new FixedImpl();
  Object.assign(shadowedFixed, { f: k });
  assert(shadowedFixed.f(1, 2) === 103, "shadowed own rest property on fixed method packs");

  // Optional-chained instantiated generic VTable interface rest methods
  // (`o?.f(...)` and `o.f?.(...)`).
  const genericRestObj: GenericRestBox<number> = {
    f(a: number, ...r: number[]): number {
      return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
    },
  };
  assert(
    callOptGenericRest(genericRestObj) === 203,
    "optional-chain generic interface rest method does not double-pack",
  );
  assert(
    callOptGenericRest(undefined) === undefined,
    "optional-chain generic interface undefined returns undefined",
  );
  const optGenericMethod: OptionalGenericRestBox<number> = {
    f(a: number, ...r: number[]): number {
      return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
    },
  };
  assert(
    optGenericMethod.f?.(1, 2, 3) === 203,
    "optional generic interface rest method does not double-pack",
  );
}
