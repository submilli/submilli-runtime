// A spread of a type parameter narrowed to non-nullish copies the indices of a
// string or an array, and nothing of a number, as in JavaScript.
function spreadOf<T>(value: T): string {
  if (value === null || value === undefined) {
    return "nullish";
  }
  return String(JSON.stringify({ ...value }));
}

function main(): void {
  assert(spreadOf("hey") === "{\"0\":\"h\",\"1\":\"e\",\"2\":\"y\"}", "a narrowed type parameter spreads a string");
  assert(spreadOf([7]) === "{\"0\":7}", "and an array");
  assert(spreadOf(3) === "{}", "and copies nothing from a number");
}
