// expect-error: Type 'undefined' is not assignable to type 'number'.
class InferredNumberValue {
  constructor(public value = 1) {}
}
function main(): void {
  const value = new InferredNumberValue();
  value.value = undefined;
}
