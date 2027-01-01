// An assignment tested by `Array.isArray` keeps the evolving array's elements.
let globalGuard = [];
function assignmentGuards(): void {
  let values = [];
  if (Array.isArray(values = [1])) {
    const first: number = values[0];
    assert(first === 1, "local assignment guard retains elements");
  }
  values.push(2);
  if (Array.isArray(globalGuard = [3])) {
    const first: number = globalGuard[0];
    assert(first === 3, "global assignment guard retains elements");
  }
  globalGuard.push(4);
}
function main(): void {
  assignmentGuards();
}
