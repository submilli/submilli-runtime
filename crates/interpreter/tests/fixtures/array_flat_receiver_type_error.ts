// expect-error: The 'this' context of type 'number[][]' is not assignable to method's 'this' of type 'string'.
// expect-help: `flat` expects a receiver of type `string`
function main(): void {
  [[1]].flat<string, 1>();
}
