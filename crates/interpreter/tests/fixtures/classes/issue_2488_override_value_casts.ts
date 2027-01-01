// An override that adds defaulted parameters keeps its defaults when its value
// passes through `unknown`: read by a key and cast to a narrower function type,
// or wrapped by `Object.assign` as a generic function with properties.
class A {
  m(x: number): number {
    return x;
  }
}

class B extends A {
  m(x: number, y: number = 10): number {
    return x + y;
  }
}

class GuardParent {
  v: unknown = null;
  setV(v: unknown): void {
    this.v = v;
  }
}

class GuardChild<T> extends GuardParent {
  v: T;
  constructor(v: T) {
    super();
    this.v = v;
  }
  readV(): T {
    return this.v;
  }
}

function verifyRuntimeT<T>(sample: T, candidate: unknown): T {
  const g = new GuardChild<T>(sample);
  g.setV(candidate);
  return g.readV();
}

class GAdaptBase {
  id<T>(sample: T, candidate: unknown, extra?: number): T {
    return verifyRuntimeT<T>(sample, candidate);
  }
}

class GAdaptSub extends GAdaptBase {
  id<T>(sample: T, candidate: unknown, extra: number = 10, tag: string = "ok"): T {
    assert(tag.length > 0 && extra === 10, "adapted generic method defaults");
    return verifyRuntimeT<T>(sample, candidate);
  }
}

function main(): void {
  const b = new B();
  const extracted = (b as unknown as { [k: string]: unknown })["m"] as (x: number) => number;
  assert(extracted(5) === 15, "extracted method value preserves default");

  const gaSub = new GAdaptSub();
  const adapted: <T>(sample: T, candidate: unknown, extra?: number) => T = (
    gaSub as { id: <T>(sample: T, candidate: unknown, extra?: number) => T }
  ).id;
  const gaBase = new GAdaptBase();
  (gaBase as { id: <T>(sample: T, candidate: unknown, extra?: number) => T }).id = adapted;
  const hybridAdapted = Object.assign(adapted as unknown as {}, {
    label: "h",
  }) as unknown as <T>(sample: T, candidate: unknown, extra?: number) => T;
  (gaBase as { id: <T>(sample: T, candidate: unknown, extra?: number) => T }).id = hybridAdapted;
  assert(gaBase.id<number>(0, 99) === 99, "hybrid-wrapped adapted generic method with omitted optional");
}
