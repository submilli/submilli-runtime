// Abstract methods and accessors (`abstract m(): T;`, `abstract get x(): T;`)
// define nothing on the prototype. The engine front end has no `abstract`, so
// the test marks the members commented `abstract` below, whose placeholder
// bodies are then ignored, and renames each `__shadow_` field to the name it
// implements, marking it `over_prototype` as a front end does.

// A field implements an abstract method; the base calls it.
class Shape {
  area(): number { return -1; } // abstract
  describe(): string { return String(this.area()); }
}
class Sq extends Shape {
  side: number = 3;
  __shadow_area: () => number = (): number => this.side * this.side;
}
class Circle extends Shape {
  area(): number { return 7; }
}
interface HasArea {
  area(): number;
}
function areaOf(s: Shape | undefined): number | undefined {
  return s?.area();
}

// `abstract m?(): T;` is a bodyless optional method, which already defines
// nothing.
class OptBase {
  m?(): number;
  run(): number { return this.m?.() ?? 9; }
}
class OptSub extends OptBase {
  m?: () => number = (): number => 1;
}

// A base constructor reads the property before the subclass's field is
// defined: it finds the getter below the abstract one.
class A0 {
  get x(): number { return 1; }
}
class B0 extends A0 {
  get x(): number { return -1; } // abstract
  seen: number;
  constructor() {
    super();
    this.seen = this.readX();
  }
  readX(): number { return this.x; }
}
class C0 extends B0 {
  __shadow_x: number = 5;
}

// Over an inherited method, an abstract one changes nothing.
class A1 {
  m(): number { return 1; }
}
class B1 extends A1 {
  m(): number { return -1; } // abstract
  call(): number { return this.m(); }
}
class C1 extends B1 {}
class D1 extends B1 {
  m(): number { return 4; }
}

// With nothing below, the call throws until the subclass's field is defined.
class B2 {
  f(): number { return -1; } // abstract
  early: string;
  constructor() {
    let r = "";
    try {
      r = String(this.f());
    } catch (e) {
      r = e instanceof TypeError ? "TypeError: " + e.message : "other";
    }
    this.early = r;
  }
}
class C2 extends B2 {
  __shadow_f: () => number = (): number => 3;
}

// An abstract accessor pair, implemented by an accessor pair and by a field.
class B3 {
  get v(): number { return -1; } // abstract
  set v(x: number) {} // abstract
  bump(): number {
    this.v = this.v + 1;
    return this.v;
  }
}
class C3 extends B3 {
  private _v: number = 10;
  get v(): number { return this._v; }
  set v(x: number) { this._v = x; }
}
class D3 extends B3 {
  __shadow_v: number = 20;
}

// A generic abstract method.
class G {
  id<T>(x: T): T { return x; } // abstract
  twice(): string { return this.id("a") + this.id("b"); }
}
class GI extends G {
  calls: number = 0;
  id<T>(x: T): T {
    this.calls++;
    return x;
  }
}

// An abstract `toString` implemented by a field: conversions find the field.
// Before the field is defined, a call finds `Object.prototype.toString`.
class T0 {
  s: string;
  constructor() {
    this.s = this.str();
  }
  str(): string { return this.toString(); }
  toString(): string { return "placeholder"; } // abstract
}
class T1 extends T0 {
  n: number = 1;
  __shadow_toString: () => string = (): string => "own";
}

// An abstract getter with nothing below is absent in the base constructor.
class B5 {
  get y(): number { return -1; } // abstract
  seenY: string;
  typedY: string;
  inY: boolean;
  constructor() {
    this.seenY = String(this.readY());
    this.typedY = String(this.readTypedY());
    this.inY = "y" in this;
  }
  readY(): unknown { return this.y; }
  readTypedY(): number { return this.y; }
}
class C5 extends B5 {
  __shadow_y: number = 3;
}

// An abstract getter alone keeps an inherited pair.
class A4 {
  _x: number = 1;
  get x(): number { return this._x; }
  set x(v: number) { this._x = v; }
}
class B4 extends A4 {
  get x(): number { return -1; } // abstract
}
class D4 extends B4 {
  k: number = 0;
}

// Nothing implements the abstract members: a call throws, a read is
// `undefined`, and a write defines an own property.
class B6 {
  m(): number { return -1; } // abstract
  get g(): number { return -1; } // abstract
  run(): string {
    try {
      return String(this.m());
    } catch (e) {
      return e instanceof TypeError ? "TypeError" : "other";
    }
  }
}
class C6 extends B6 {}

// An abstract redeclaration that changes the calling convention: calls typed
// at it take its own, which reaches the inherited body or the override.
class A8 {
  m(x: number): number { return x; }
}
class B8 extends A8 {
  m(x: number, y?: number): number { return -1; } // abstract
  call(): number { return this.m(1, 2); }
}
class C8 extends B8 {
  m(x: number, y?: number): number { return x + (y ?? 0); }
}
class D8 extends B8 {}
interface HasM8 {
  m(x: number, y?: number): number;
}
class A9 {
  m(x: number): number { return -1; } // abstract
}
class B9 extends A9 {
  m(x: number, y?: number): number { return -1; } // abstract
}
class C9 extends B9 {
  m(x: number, y?: number): number { return x * 10 + (y ?? 0); }
}
class A10 {
  m(x: number, y: number): number { return x + y; }
}
// The test drops `y` from these two, an override the engine front end
// refuses for its fewer parameters.
class B10 extends A10 {
  m(x: number, y?: number): number { return -1; } // abstract
}
class C10 extends B10 {
  m(x: number, y?: number): number { return x * 100; }
}

// Several redeclarations: C's takes back A's convention, so its slot is A's
// again. The test drops `y` from C11, an override the engine front end refuses
// for its fewer parameters.
class A11 {
  m(x: number): number { return x; }
}
class B11 extends A11 {
  m(x: number, y?: number): number { return -1; } // abstract
  callB(): number { return this.m(1, 2); }
}
class C11 extends B11 {
  m(x: number, y?: number): number { return -1; } // abstract
  callC(): number { return this.m(3); }
}
class D11 extends C11 {
  m(x: number, y?: number, z?: number): number { return x * 100 + (y ?? 0) * 10 + (z ?? 0); }
}
class E11 extends C11 {}

// A redeclaration that adds a rest parameter.
class R0 {
  m(x: number): number { return x; }
}
class R1 extends R0 {
  m(...xs: number[]): number { return -1; } // abstract
  callR(): number { return this.m(4, 5, 6); }
}
class R2 extends R1 {
  m(...xs: number[]): number { return xs.length; }
}
class R3 extends R1 {}

// The test rewrites the calls of these to what the engine front end refuses:
// `delete o.m`, `o.m`, `o.g = v` and `o.x = v`.
function deleteM(_o: OptSub): boolean { return false; }
function readM(_o: B6): unknown { return 0; }
function writeG(_o: B6, _v: number): void {}
function writeX(_o: D4, _v: number): void {}

export function main(): string {
  const sq = new Sq();
  const s: Shape = sq;
  const ci = new Circle();
  const r1 = [
    sq.describe(),
    String(s.area()),
    ci.describe(),
    String("area" in sq),
    String(Object.hasOwn(sq, "area")),
    // Sorted: class instances list keys in name order (SUB-2168).
    Object.keys(sq).sort().join(","),
    String("area" in ci),
    String(Object.hasOwn(ci, "area")),
  ].join("|");
  const viaInterface: HasArea[] = [sq, ci];
  const r1b = [
    ...viaInterface.map((h) => String(h.area())),
    String(areaOf(sq)),
    String(areaOf(ci)),
    String(areaOf(undefined)),
  ].join("|");

  const c = new OptSub();
  deleteM(c);
  const r2 = [String(c.run()), String("m" in c), String((c as OptBase).m === undefined)].join("|");

  const c0 = new C0();
  const r3 = [String(c0.seen), String(c0.x), String((c0 as B0).x)].join("|");

  const d1 = new D1();
  const r4 = [String(d1.call()), String("m" in d1), String(Object.hasOwn(d1, "m"))].join("|");

  const c2 = new C2();
  const r5 = [c2.early, String(c2.f())].join("|");

  const c3 = new C3();
  const d3 = new D3();
  const r6 = [String(c3.bump()), String(d3.bump()), Object.keys(d3).join(","), Object.keys(c3).join(",")].join("|");

  const gi = new GI();
  const r7 = gi.twice() + String(gi.calls);

  const t1 = new T1();
  const r8 = [
    t1.s,
    String(t1),
    `${t1}`,
    t1.toString(),
    (t1 as T0).toString(),
    t1.str(),
    Object.keys(t1).sort().join(","),
  ].join("|");

  const c5 = new C5();
  const r9 = [c5.seenY, c5.typedY, String(c5.inY), String(c5.y), String(c5.readY()), String("y" in c5)].join("|");

  const c8 = new C8();
  const c9 = new C9();
  const c10 = new C10();
  const r10 = [
    (c8 as B8).m(1, 2),
    c8.call(),
    (c8 as A8).m(1),
    (c9 as B9).m(1, 2),
    (c9 as A9).m(1),
    (c10 as B10).m(1),
    (c10 as A10).m(1, 2),
    ...[c8, new D8()].map((h: HasM8) => h.m(1, 2)),
  ].join("|");

  const d11 = new D11();
  const rest2 = new R2();
  const r11 = [
    d11.callB(),
    d11.callC(),
    (d11 as B11).m(1, 2),
    (d11 as C11).m(1),
    (d11 as A11).m(1),
    rest2.callR(),
  ].join("|");

  // What JavaScript does where TypeScript refuses a concrete class that
  // leaves an abstract member unimplemented.
  const d4 = new D4();
  writeX(d4, 5);
  const c6 = new C6();
  const before = [c6.run(), String("m" in c6), String(readM(c6) === undefined), String("g" in c6)];
  writeG(c6, 4);
  const contractOnly = [
    String(d4.x),
    String(d4._x),
    String(new C1().call()),
    String((new D8() as B8).m(1, 2)),
    String(new D8().call()),
    String(new E11().callB()),
    String(new E11().callC()),
    String((new E11() as B11).m(1, 2)),
    String((new E11() as C11).m(1)),
    String(new R3().callR()),
    String((new R3() as R1).m(7, 8)),

    ...before,
    String(c6.g),
    String(Object.hasOwn(c6, "g")),
  ].join("|");

  return [r1, r1b, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11, contractOnly].join(" // ");
}
