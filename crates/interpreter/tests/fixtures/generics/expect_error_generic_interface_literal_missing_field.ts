// An object literal argument missing a field of the generic interface it is
// passed as is reported once, naming the interface, as tsc reports it.
// expect-error: Argument of type '{}' is not assignable to parameter of type 'Box'.
// expect-help: Property 'v' is missing in type '{}' but required in type 'Box'.
// expect-error: Argument of type '{ a: number }' is not assignable to parameter of type 'Pair'.
// expect-error-count: 2
interface Box<T> {
  v: T;
}

interface Pair<A, B> {
  a: A;
  b: B;
}

function unbox<T>(b: Box<T>): T {
  return b.v;
}

function first<A, B>(p: Pair<A, B>): A {
  return p.a;
}

function main(): void {
  unbox({});
  first({ a: 1 });
}
