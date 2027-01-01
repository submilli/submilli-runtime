import { Dog, GenHolder, Holder, LibReset, Middle } from "@test/base";

class Narrowed extends Holder {
  v: Dog | null | undefined;
  atStart: unknown;
  constructor() {
    super();
    this.atStart = this.v;
    this.v = new Dog();
  }
}

class SameTyped extends Holder {
  tag: string | undefined;
  atStart: unknown;
  constructor() {
    super();
    this.atStart = this.tag;
    this.tag = "child-tag";
  }
}

class WithInit extends Holder {
  v: Dog | null = new Dog();
}

// Three levels, with both the grandparent and the intermediate imported.
class Leaf extends Middle {
  v: Dog | null | undefined;
  atStart: unknown;
  constructor() {
    super();
    this.atStart = this.v;
    this.v = null;
  }
}

class GenLeaf extends GenHolder<string> {
  v: string | undefined;
  atStart: unknown;
  constructor() {
    super("p");
    this.atStart = this.v;
    this.v = "q";
  }
}

function main(): void {
  const n = new Narrowed();
  assert(n.atStart === undefined, "an imported parent's initializer does not leak into the child's slot");
  const asHolder: Holder = n;
  assert(asHolder.v instanceof Dog, "the parent-typed read finds the child's value");
  assert(n.tag === "parent-tag", "a field the child does not redeclare keeps its value");

  const s = new SameTyped();
  assert(s.atStart === undefined, "a same-typed redeclaration starts empty");
  assert(s.tag === "child-tag", "and takes the constructor's value");
  assert(s.v !== null && s.v !== undefined, "and leaves the sibling field alone");

  const l = new Leaf();
  assert(l.atStart === undefined, "a reset over an imported grandparent, through an imported intermediate");
  assert(l.v === null && l.extra === "mid", "the imported intermediate's own field survives");
  assert(l.tag === "parent-tag", "a field the leaf does not redeclare keeps its value");

  const r = new LibReset();
  assert(r.atStart === undefined, "a reset declared in the library survives layout reconstruction");
  const rAsHolder: Holder = r;
  assert(rAsHolder.v === null, "and the imported parent type reads the same slot");
  assert(r.tag === "parent-tag", "the library class's other field is untouched");

  const g = new GenLeaf();
  assert(g.atStart === undefined && g.v === "q", "a reset over a generic imported parent");

  const w = new WithInit().v;
  assert(w !== null && w.fetch() === "ball", "the child's own initializer survives");
}
