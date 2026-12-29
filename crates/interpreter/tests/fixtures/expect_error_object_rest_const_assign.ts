// expect-error: Cannot assign to 'rest' because it is a constant.
function main(): void {
  const source = { a: 1, b: 2 };
  const { a, ...rest } = source;
  rest = { b: 3 };
}
