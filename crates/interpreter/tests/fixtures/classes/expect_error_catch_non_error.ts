// expect-error: Catch clause variable type annotation must be 'any' or 'unknown' if specified.
// expect-help: must be `Error`
function main(): void {
  try {
    throw new Error("x");
  } catch (e: string) {
    assert(false);
  }
}
