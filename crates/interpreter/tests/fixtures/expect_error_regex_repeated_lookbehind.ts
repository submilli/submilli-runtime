// expect-error: invalid regex pattern: a lookbehind can't be repeated; remove the quantifier after it

function main(): void {
  const r = /(?<=a)*b/;
  assert(r !== null, "never reached");
}
