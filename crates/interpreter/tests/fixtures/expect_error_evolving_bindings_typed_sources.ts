// expect-error: Argument of type 'number' is not assignable to parameter of type 'never'.
// expect-error: Type 'number' is not assignable to type '1'.
// expect-error: Type 'string' is not assignable to type '"a"'.
const fixedGlobal: never[] = [];
let globalArray = [];
globalArray = fixedGlobal;
globalArray.push(1);
function main(): void {
  const fixed: never[] = [];
  let local = [];
  local = fixed;
  local.push(1);
  let uninitialized;
  uninitialized = fixed;
  uninitialized.push(1);
  const literal: 1 = 1;
  const values = [];
  values.push(literal);
  const exact: 1 = values[0];
  const letter: "a" = "a";
  const indexed = [];
  indexed[0] = letter;
  const exactLetter: "a" = indexed[0];
}
