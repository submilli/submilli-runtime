// expect-error: Catch clause variable type annotation must be 'any' or 'unknown' if specified.
// expect-help: must be `Error`
class Plain {
  x: number;
  constructor(x: number) {
    this.x = x;
  }
}

function main(): void {
  try {
    throw new Error("x");
  } catch (e: Plain) {
    assert(false);
  }
}
