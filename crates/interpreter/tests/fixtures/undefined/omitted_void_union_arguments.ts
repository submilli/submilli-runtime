// A trailing parameter whose type is a union with `void` may be left out, as in
// TypeScript: the call passes `undefined`.
function c(x: number | void, y: void, z: void | string | number): string {
  return `${x === undefined} ${y === undefined} ${z === undefined}`;
}

class Deferred<X> {
  settled: boolean = false;
  constructor(executor: (resolve: (value: X) => void) => void) {
    executor((_value: X) => {
      this.settled = true;
    });
  }
}

function main(): void {
  assert(c(3, undefined, "s") === "false true false", "every argument passed");
  assert(c(3) === "false true true", "trailing void arguments omitted");
  assert(c() === "true true true", "all arguments omitted");
  assert(new Deferred<void | number>(resolve => resolve()).settled, "a union with void omitted");
}
