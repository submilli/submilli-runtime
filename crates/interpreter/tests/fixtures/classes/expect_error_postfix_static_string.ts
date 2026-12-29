// expect-error: An arithmetic operand must be of type 'any', 'number', 'bigint' or an enum type.
// expect-help: `++` expects
// expect-error: Type 'number' is not assignable to type 'string'.
class Counter {
  static label: string = "n";
}

function main(): void {
  Counter.label++;
}
