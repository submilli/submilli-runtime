// expect-error-count: 3
// expect-error: Expected 1 arguments, but got 0.
// expect-help: (arg0: number | string) => boolean
// expect-help: this value is a type guard
// expect-help: rendering above is lossy
function isNum(x: number | string): x is number { return typeof x === "number"; }
function main(): void {
  const alias = isNum;
  alias();
  const arrow = (x: number | string): x is number => typeof x === "number";
  arrow();
  const maybe = Math.random() > 0.5 ? arrow : null;
  maybe?.();
}
