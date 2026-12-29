// expect-error: Duplicate identifier 'x'.
function outer(x: number): number {
  function x(): number {
    return 1;
  }
  return 0;
}
function main(): void {}
