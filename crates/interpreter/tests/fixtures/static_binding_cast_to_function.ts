// A built-in constructor read as `unknown` casts to a function type and, called
// as a function, converts as its call signature does.
function main(): void {
  const ctor: unknown = Number;
  assert((ctor as (text: string) => number)("3") === 3, "calling a constructor value converts");
}
