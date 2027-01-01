// A write narrows a binding to the declared member that accepts the value, also
// when that member drops a `readonly` the value's type has, and the write keeps
// the member's declared field types.
type Pair = { readonly id: number; xs: number[] };
type Loose = { readonly id: number; tag: number; v: number | string };

class Pt {
  readonly x: number = 1;
  y: number = 2;
}
interface HasX {
  x: number;
  readonly y: number;
}

class Square {
  side: number = 2;
  get area(): number {
    return this.side * this.side;
  }
}
interface HasArea {
  area: number;
}

function main(): void {
  const frozen: { readonly id: number; readonly xs: number[] } = { id: 7, xs: [] };
  let pair: Pair | null = null;
  pair = frozen;
  assert(pair.id === 7, "a readonly the member drops still narrows away null");

  let hx: HasX | null = null;
  hx = new Pt();
  assert(hx.x + hx.y === 3, "a class instance narrows to the interface it is written to");

  const strict: { readonly id: number; readonly tag: number; v: number } = { id: 1, tag: 2, v: 3 };
  let loose: Loose | null = null;
  loose = strict;
  loose.v = "s";
  assert(loose.v === "s", "a write keeps the declared field types");

  let shape: HasArea | null = null;
  shape = new Square();
  assert(shape.area === 4, "a getter-only property narrows to the interface");

  const one: { readonly a: number } = { a: 1 };
  let either: { a: number } | readonly string[] = [];
  either = one;
  assert(!Array.isArray(either) && either.a === 1, "an object narrows away a readonly array member");
}
