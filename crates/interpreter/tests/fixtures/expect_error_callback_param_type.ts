// A wrong callback parameter type is reported once, on the parameter.
// expect-error: Type 'number' is not assignable to type 'string'.
// expect-help: parameter `v` is declared `string`, and the expected function type passes it `number`
// expect-error-count: 1
function main(): void {
  const xs = [1, 2];
  xs.map((v: string, i) => v);
}
