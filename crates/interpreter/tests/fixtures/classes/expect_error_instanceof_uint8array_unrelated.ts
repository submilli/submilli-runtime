// expect-error: The left-hand side of an 'instanceof' expression must be of type 'any', an object type or a type parameter.
// expect-help: `string` can never be an instance of `Uint8Array` — widen to `unknown` first if a dynamic test is intended
// Widening the `instanceof` right-hand side to accept `Uint8Array` does not
// widen the relatedness gate: a statically-`string` operand can never be bytes,
// so `unknown` stays the way to write a dynamic test.
function main(): boolean {
  const s: string = "bytes";
  return s instanceof Uint8Array;
}
