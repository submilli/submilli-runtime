// `Object.assign` of a function with a rest parameter over a class's method: a
// call packs the trailing arguments once, whether the method has a rest
// parameter or a fixed arity.
function k(a: number, ...r: number[]): number {
  return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
}

class RestImpl {
  f(a: number, ...r: number[]): number {
    return a + r.length * 100 + (r.length > 0 ? r[0] : 0);
  }
}

class FixedImpl {
  f(a: number, b: number): number {
    return a + b;
  }
}

function main(): void {
  // Shadowing own data property on a class with a rest method or fixed method.
  const shadowedRest = new RestImpl();
  Object.assign(shadowedRest, {
    f: (a: number, ...r: number[]): number => a + r.length * 10 + (r.length > 0 ? r[0] : 0),
  });
  assert(shadowedRest.f(1, 2, 3) === 23, "shadowed own rest method does not double-pack");
  assert(shadowedRest.f(4) === 4, "shadowed own rest method with empty rest");
  Object.assign(shadowedRest, { f: (a: number, b: number = 7): number => a + b });
  assert(shadowedRest.f(1, 2, 3) === 3 && shadowedRest.f(4) === 11, "a fixed function over a rest method");
  const shadowedFixed = new FixedImpl();
  Object.assign(shadowedFixed, { f: k });
  assert(shadowedFixed.f(1, 2) === 103, "shadowed own rest property on fixed method packs");
}
