// expect-error: Expected 0 type arguments, but got 1.
// expect-help: method `isArray` is not generic; got 1 type argument(s)
// SUB-2694: Array.isArray is non-generic (value: unknown): value is unknown[].
function main(): void {
  const x: unknown = [1];
  console.log(Array.isArray<number>(x));
}
