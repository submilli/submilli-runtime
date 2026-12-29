// A constant bitwise substitution spells its value, so another literal is
// rejected.
// expect-error: Type '"0"' is not assignable to type '"1"'.
// expect-error-count: 1
function main(): void {
  const wrong: "1" = `${3 & 4}`;
}
