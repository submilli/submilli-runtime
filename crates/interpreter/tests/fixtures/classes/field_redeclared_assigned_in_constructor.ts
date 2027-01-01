// A redeclared field shares the parent's payload slot. Without an initializer
// of its own it starts as `undefined`, not with what the parent left there, and
// a constructor that assigns it can see that after `super()` returns.

class Animal {
  speak(): string {
    return "generic";
  }
}

class Dog extends Animal {
  fetch(): string {
    return "ball";
  }
}

class NarrowBase {
  v: Animal | null | undefined = new Animal();
  tag: string = "base";
}

class Narrowed extends NarrowBase {
  v: Dog | null | undefined;
  atStart: unknown;
  json: string;
  constructor() {
    super();
    this.atStart = this.v;
    this.json = JSON.stringify(this);
    this.v = new Dog();
  }
}

// The redeclaration may be several levels below the declaring class.
class Middle extends NarrowBase {
  extra: string = "mid";
}

class Leaf extends Middle {
  v: Dog | null | undefined;
  atStart: unknown;
  constructor() {
    super();
    this.atStart = this.v;
    this.v = null;
  }
}

// Every primitive slot type resets, at the same type as the parent's.
class PrimBase {
  pn: number | undefined = 7;
  ps: string | undefined = "p";
  pb: boolean | undefined = true;
}

class PrimChild extends PrimBase {
  pn: number | undefined;
  ps: string | undefined;
  pb: boolean | undefined;
  allReset: boolean;
  constructor() {
    super();
    this.allReset = this.pn === undefined && this.ps === undefined && this.pb === undefined;
    this.pn = 8;
    this.ps = "c";
    this.pb = false;
  }
}

// The inherited declaration is a parameter property.
class PPBase {
  constructor(public w: string | undefined) {}
}

class PPChild extends PPBase {
  w: string | undefined;
  atStart: unknown;
  constructor() {
    super("from-parent");
    this.atStart = this.w;
    this.w = "from-child";
  }
}

// The parent is generic, and writes the slot from its constructor body.
class GBase<T> {
  gv: T | undefined;
  constructor(v: T) {
    this.gv = v;
  }
}

class GChild<T> extends GBase<T> {
  gv: T | undefined;
  atStart: unknown;
  constructor(v: T) {
    super(v);
    this.atStart = this.gv;
    this.gv = v;
  }
}

// A virtual call from the parent's constructor runs before the child's field
// setup, so it still sees the parent's value.
class WinBase {
  wv: string | undefined = "parent-init";
  seen: string = "";
  constructor() {
    this.seen = this.probe();
  }
  probe(): string {
    return "base:" + (this.wv ?? "undefined");
  }
}

class WinChild extends WinBase {
  wv: string | undefined;
  after: string;
  constructor() {
    super();
    this.after = this.probe();
    this.wv = "child-assigned";
  }
  probe(): string {
    return "child:" + (this.wv ?? "undefined");
  }
}

// A child's own initializer or parameter property is not reset away.
class WithInit extends NarrowBase {
  v: Dog | null = new Dog();
}

class ParamProp extends NarrowBase {
  constructor(public v: Dog | null) {
    super();
  }
}

function main(): void {
  const n = new Narrowed();
  assert(n.atStart === undefined, "a narrowing redeclaration starts empty");
  assert(n.json === '{"tag":"base"}', "the undefined slots are omitted from JSON");
  const assigned = n.v;
  assert(assigned !== null && assigned !== undefined && assigned.fetch() === "ball", "the constructor's value stays");
  const asBase: NarrowBase = n;
  const baseRead = asBase.v;
  assert(baseRead !== null && baseRead !== undefined && baseRead.speak() === "generic", "the parent reads the same slot");

  const l = new Leaf();
  assert(l.atStart === undefined, "a redeclaration two levels down resets the same slot");
  assert(l.v === null && l.extra === "mid", "the intermediate class's own field is untouched");

  const pc = new PrimChild();
  assert(pc.allReset, "the number, string and boolean slots reset");
  assert(pc.pn === 8 && pc.ps === "c" && pc.pb === false, "and take the child's values");
  const pb = new PrimBase();
  assert(pb.pn === 7 && pb.ps === "p" && pb.pb === true, "the parent keeps all three initializers");

  const pp = new PPChild();
  assert(pp.atStart === undefined && pp.w === "from-child", "an inherited parameter property resets");

  const gs = new GChild<string>("x");
  assert(gs.atStart === undefined && gs.gv === "x", "a generic child resets");
  const gn = new GChild<number>(3);
  assert(gn.atStart === undefined && gn.gv === 3, "at a primitive type argument too");

  const win = new WinChild();
  assert(win.seen === "child:parent-init", "the parent's constructor sees the parent's value");
  assert(win.after === "child:undefined", "the reset lands once `super()` returns");
  assert(win.wv === "child-assigned", "and the constructor's assignment after it");

  const w = new WithInit().v;
  assert(w !== null && w.fetch() === "ball", "the child's own initializer survives");
  assert(new ParamProp(null).v === null, "an explicit null parameter property remains null");
  const p = new ParamProp(new Dog()).v;
  assert(p !== null && p.fetch() === "ball", "a parameter property holds what the caller passed");

  const u = new Middle().v;
  assert(u !== null && u !== undefined && u.speak() === "generic", "a field not redeclared keeps the parent's value");
}
