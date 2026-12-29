// expect-error: Argument of type 'string' is not assignable to parameter of type 'number | undefined'.
function render(value: number | boolean): string {
  return value.toString("hex");
}
function main(): void {}
