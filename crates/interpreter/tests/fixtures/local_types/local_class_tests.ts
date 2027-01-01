// `instanceof` names a class: a local interface doesn't hide a class of its
// name.

function errorCode(e: unknown): string {
  interface Error { code: number; }
  const local: Error = { code: 7 };
  return e instanceof Error ? `${e.message} ${local.code}` : "no";
}

function main(): void {
  assert(errorCode(new RangeError("x")) === "x 7", "the prelude Error class wins");
  assert(errorCode({ code: 1 }) === "no", "an object of the interface's shape isn't an instance");
}
