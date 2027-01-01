// A trailing parameter of type `void` may be left out, as in
// TypeScript: the call passes `undefined`.
function c(x: number, y: void, z: void): string {
  return `${x} ${y === undefined} ${z === undefined}`;
}

class Box<T> {
  put(a: number, b: T): boolean {
    return b === undefined;
  }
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
  assert(c(3, undefined, undefined) === "3 true true", "every argument passed");
  assert(c(3, undefined) === "3 true true", "the last void argument omitted");
  assert(c(3) === "3 true true", "trailing void arguments omitted");
  const late: (a: number, b: void) => boolean = (_a: number, b: void) => b === undefined;
  assert(late(1), "a function value's void parameter omitted");
  assert(new Box<void>().put(2), "a receiver's void type argument makes the parameter omittable");
  assert(new Deferred<void>(resolve => resolve()).settled, "a void callback parameter omitted");
}
