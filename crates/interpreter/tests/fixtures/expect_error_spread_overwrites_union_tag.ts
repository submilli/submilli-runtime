// A spread after the tag can overwrite it. Its field is checked against the
// variant the tag selected, as TypeScript rejects it (TS2322): the spread
// object's `kind` widened to `string`.
// expect-error: Type 'string' is not assignable to type '"circle"'.
// expect-help: the spread gives field `kind`
// expect-error: 'kind' is specified more than once, so this usage will be overwritten.

interface Circle {
  kind: "circle";
  radius: number;
}

interface Square {
  kind: "square";
  side: number;
}

function main(): void {
  const other = { kind: "square", side: 1, radius: 1 };
  const s: Circle | Square = { kind: "circle", ...other };
  console.log(s.kind);
}
