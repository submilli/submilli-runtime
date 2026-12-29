// expect-error: Type '1' is not assignable to type 'unknown[]'.
// expect-error: Type '"not an array"' is not assignable to type 'unknown[]'.
// expect-error: Type 'undefined' is not assignable to type 'unknown[]'.
// expect-error: Property 'push' does not exist on type 'number'.
let globalValues = [];
globalValues = 1;
function main(): void {
  let values = [];
  values = "not an array";
  values = undefined;
  let changing;
  changing = [];
  changing = 1;
  // Uninitialized let is allowed to change from array to scalar; only this use fails.
  changing.push(1);
}
