// A write the checker rejects doesn't narrow its target: it keeps its declared
// type, as in TypeScript, so the mistakes after it are still reported. (`++`
// on an array reports twice, where tsc reports once.)
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-error: Type 'number' is not assignable to type 'string'.
// expect-error: Type 'boolean' is not assignable to type 'number | string'.
// expect-error: Type 'number | string' is not assignable to type 'number'.
// expect-error: An arithmetic operand must be of type 'any', 'number', 'bigint' or an enum type.
// expect-help: postfix `++` expects `number` or `bigint`, found `number[]`
// expect-error: Type 'number' is not assignable to type 'number[]'.
// expect-error: Type 'number' is not assignable to type 'string | null'.
// expect-error: Type 'string | null' is not assignable to type 'string'.
// expect-error-count: 10
class Box {
  value: number | string = 1;
}

function writes(a: number, b: string, box: Box, items: number[]): void {
  a = b;
  b = a;
  box.value = true;
  const fromField: number = box.value;
  items++;
  const count: number = items.length;
  let rejected: string | null = 5;
  const fromInitializer: string = rejected;
}

let moduleCount: number = 0;
moduleCount = "none";
const moduleText: string = moduleCount;

function main(): void {
  writes(1, "x", new Box(), [1]);
}
