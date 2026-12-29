// SUB-1830: as in TypeScript, there is no `toNumber` global. `Number(s)` and
// `+s` convert a string.
// expect-error: Cannot find name 'toNumber'. Did you mean 'Number'?
function main(): void {
  console.log(toNumber("3"));
}
