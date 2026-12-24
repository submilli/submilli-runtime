// expect-error: cannot call `push` on `readonly (number | string)[]`
// expect-error: cannot call `push` on `string[] | readonly string[]`
// expect-error-count: 2
// SUB-2694: Moving Array#filter/find/findLast/every's plain callback to an
// overload must keep callback array parameters readonly on array unions, and
// narrowing a union containing a readonly array via `every` must preserve readonly.
function isString(x: unknown): x is string {
  return typeof x === "string";
}

function corrupt(xs: string[] | number[]): void {
  xs.filter((_v, _i, arr) => {
    arr.push("bad");
    return true;
  });
}

function mutateUnion(xs: readonly (string | number)[] | (string | number)[]): void {
  if (xs.every(isString)) {
    xs.push("bad");
  }
}

function main(): void {
  corrupt([1, 2]);
  mutateUnion(["a"]);
}
