// expect-error: Class 'Wrong' incorrectly implements interface 'HasName'.
// expect-help: does not implement
// expect-error: Type 'Wrong' is not assignable to type 'HasName'.
// A getter whose type disagrees with the interface property fails conformance.
interface HasName {
  name: string;
}

class Wrong implements HasName {
  get name(): number {
    return 1;
  }
}

function main(): void {
  const h: HasName = new Wrong();
  assert(h.name === "x");
}
