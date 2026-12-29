// expect-error: Argument of type '(arg0: string, arg1: unknown) => unknown' is not assignable to parameter of type 'null | undefined'.
// expect-help: `JSON.stringify` only accepts `null` or `undefined` as its replacer argument
function main(): void {
  JSON.stringify({ a: 1 }, (key: string, value: unknown): unknown => value, 2);
}
