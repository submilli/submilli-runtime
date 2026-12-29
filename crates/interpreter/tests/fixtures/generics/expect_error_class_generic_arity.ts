// expect-error: Generic type 'Box<T>' requires 1 type argument(s).
class Box<T> {
  constructor(private value: T) {}
}

function main(): void {
  const b: Box<string, number> = new Box("x");
  assert(b !== null);
}
