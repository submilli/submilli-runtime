// A cast between unions still needs one related pair of members; like tsc,
// these have none.
// expect-error-count: 3
// expect-error: Conversion of type 'string' to type 'number | boolean' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-error: Conversion of type 'number | string' to type 'boolean | null' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
// expect-error: Conversion of type '{ a: number }' to type '{ a: string } | { b: number }' may be a mistake because neither type sufficiently overlaps with the other. If this was intentional, convert the expression to 'unknown' first.
function f(text: string, mixed: string | number, shape: { a: number }): void {
  const a = text as number | boolean;
  const b = mixed as boolean | null;
  const c = shape as { a: string } | { b: number };
}

function main(): void {}
