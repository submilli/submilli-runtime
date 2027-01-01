// A narrowing whose path *ends* at an index is refused — no shadow local can
// be synthesized for an element, and the plain `h.elems[0].y` is rejected
// under the same guard — so the step after one needs its own `?.`.

class Inner {
  y: number = 2;
}
class Holder {
  elems: (Inner | null)[] = [new Inner()];
}

function main(): void {
  const h = new Holder();
  if (h.elems[0] !== null) {
    assert(h?.elems[0]?.y === 2, "a narrowing at an index step is not applied");
  }
}
