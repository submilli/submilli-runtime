// A cast gives an empty `[]` its element type only when the target has one; a
// tuple target has fixed positions an empty literal can't fill. Otherwise the
// literal is `never[]`, which no such target relates to, as in tsc.
// expect-error: Conversion of type 'never[]' to type 'string' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-error: Conversion of type 'never[]' to type 'number' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-error: Conversion of type 'never[]' to type '[number] | null' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-error-count: 3
function main(): void {
  const s = [] as string;
  const n = [] as number;
  const t = [] as [number] | null;
}
