// An array of generic functions can't become an array of plain ones: its
// elements would be called without type arguments (tsc accepts).
// expect-error: Type '(<T>(arg0: string) => T | undefined)[]' is not assignable to type '((arg0: string) => number | undefined)[]'.
// expect-error-count: 1
const load = <T,>(key: string): T | undefined => undefined;

function main(): void {
  const all = [load];
  const numbers: ((key: string) => number | undefined)[] = all;
}
