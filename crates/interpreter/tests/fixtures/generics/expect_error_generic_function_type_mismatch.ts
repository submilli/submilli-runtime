// A generic function value still has to fit the expected type: `id`
// instantiated at `number` returns a `number`, not a `string`.
// expect-error: Type 'Identity' is not assignable to type '(arg0: number) => string'.
// expect-error-count: 1
type Identity = <T>(value: T) => T;

function main(): void {
  const id: Identity = <T,>(value: T): T => value;
  const wrong: (value: number) => string = id;
}
