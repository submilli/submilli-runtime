// A function with a rest parameter can't stand for a fixed-arity function an
// argument of which doesn't fit its rest element, as in tsc.
// expect-error: expected `(arg0: number, arg1: number, arg2: number[]) => U`, got `(...arg0: number[]) => number`
// expect-error: expected `(arg0: string) => number`, got `(...arg0: number[]) => number`
// expect-error-count: 2
function main(): void {
  const xs = [1, 2];
  console.log(xs.map((...args: number[]) => args.length).join(","));
  const f: (s: string) => number = (...ns: number[]) => ns.length;
  console.log(f("a"));
}
