// A line break ends a type before `[`, so `[]` on the next line is not an
// array suffix there.
// expect-error: ',' expected.
// expect-help: a tuple type is written `[A, B]`: write `,` between two elements and `]` after the last
// expect-error: Expression expected.
// expect-help: a value belongs here: a literal, a name, a call or an operation
// expect-error-count: 2
function first<T>(items: T[]): T {
  return items[0];
}

const tuple: [number
  []] = [1];
const value = first<number
  []>([1, 2]);

function main(): void {}
