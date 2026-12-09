// expect-error: cannot assign named property `extra` onto an array with `Object.assign`
class Box {
  extra: number = 1;
}

function main(): number {
  const a: number[] = [1, 2];
  Object.assign(a, new Box());
  return a.length;
}
