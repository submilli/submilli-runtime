// expect-error: cannot assign named property `extra` onto an array with `Object.assign`
function main(): number {
  const a: number[] = [1, 2];
  Object.assign(a, { extra: 3 });
  return a.length;
}
