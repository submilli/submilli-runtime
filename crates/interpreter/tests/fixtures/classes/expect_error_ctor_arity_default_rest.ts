// expect-error: Expected at least 1 arguments, but got 0.
// expect-help: new Rest(first: number, ...ns: number[])
// expect-error: Expected 1-2 arguments, but got 3.
// expect-help: new Defaulted(a: number, b?: number)
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-error: Type 'number' is not assignable to type 'T'.
// expect-help: parameter `v` cannot have a default value: its type `T` is chosen by the caller
class Rest {
  constructor(
    first: number,
    ...ns: number[]
  ) {}
}

class Defaulted {
  constructor(
    a: number,
    b: number = 1,
  ) {}
}

// A rejected middle default: the surviving defaults must keep their own slots
// rather than sliding left into it.
class Rejected {
  constructor(
    a: number = 1,
    b: number = "no",
    c: number = 3,
  ) {}
}

// A caller picks what `T` is, so no literal can stand in for it.
class Wild<T> {
  constructor(readonly v: T = 5) {}
}

function main(): void {
  const r = new Rest();
  const d = new Defaulted(1, 2, 3);
  const j = new Rejected(9);
  const w = new Wild<string>();
}
