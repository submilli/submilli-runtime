// A `let` copying a literal type that came from an annotation, an assertion or
// a declared field keeps it, as in TypeScript, so a different literal can't be
// assigned to it later. So does one a pattern or a loop takes from a declared
// value, and an object literal's property copying a declared field.
// expect-error: Type '"other"' is not assignable to type '"hello"'.
// expect-error: Type '2' is not assignable to type '0 | 1'.
// expect-error: Type '"off"' is not assignable to type '"on"'.
// expect-error: Type '"n"' is not assignable to type '"m"'.
// expect-error: Type '3' is not assignable to type '0 | 1'.
// expect-error: Type '"z"' is not assignable to type '"a"'.
// expect-error: Type '4' is not assignable to type '0 | 1'.
// expect-error: Type '5' is not assignable to type '0 | 1'.
// expect-error-count: 8
interface Bit {
  value: 0 | 1;
}

const moduleDeclared: "m" = "m";
let moduleCopy = moduleDeclared;

function main(): void {
  const declared: "hello" = "hello";
  let copy = declared;
  copy = "other";
  const bit: Bit = { value: 1 };
  let value = bit.value;
  value = 2;
  let asserted = "on" as "on";
  asserted = "off";
  moduleCopy = "n";

  let { value: destructured } = bit;
  destructured = 3;
  const pair: ["a", 1] = ["a", 1];
  let [first] = pair;
  first = "z";
  const bits: Bit[] = [bit];
  for (const each of bits) {
    let looped = each.value;
    looped = 4;
  }
  const plain: { value: 0 | 1 } = { value: 0 };
  const spread = { ...plain };
  spread.value = 5;
}
