// expect-error: Cannot assign to 'tail' because it is a constant.
function main(): void {
  const { head, ...tail } = { head: 0, value: 42 };
  tail = { value: 7 };
}
