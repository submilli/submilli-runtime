// expect-error: Duplicate function implementation.
// expect-error-count: 1
function main(): void {
  function k(): void {}
  function k(): void {}
}
