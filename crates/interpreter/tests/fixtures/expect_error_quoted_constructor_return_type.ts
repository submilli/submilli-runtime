// A quoted "constructor" is the constructor, so it can't declare a return
// type, as in TypeScript (TS1093).
// expect-error: Type annotation cannot appear on a constructor declaration.
// expect-help: drop the `: T` — a constructor always returns the class instance
// expect-error: Type 'number' is not assignable to type 'void'.
class K {
  "constructor"(): number {
    return 7;
  }
}
function main(): void {}
