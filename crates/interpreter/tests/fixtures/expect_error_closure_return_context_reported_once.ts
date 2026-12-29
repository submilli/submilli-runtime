// A return the context rejects is reported once, in the closure, and a cast
// relates a function literal's annotated parameters as a whole, without
// reporting each one.
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-error: Conversion of type '(arg0: string) => number' to type '(arg0: number) => number' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the
// expect-error-count: 2
function main(): void {
  const n: number = (() => "s")();
  const f = ((x: string) => 1) as (x: number) => number;
}
