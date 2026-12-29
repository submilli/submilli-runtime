// expect-error-count: 4
// expect-error: Property 'x' does not exist on type '{ x: number } | undefined'.
// expect-help: cannot destructure field `x` of `{ x: number } | undefined`
// expect-error: Property 'y' does not exist on type 'unknown'.
// expect-help: narrow first
// expect-error: Binding element 'a' implicitly has an 'any' type.
// expect-error: Binding element 'b' implicitly has an 'any' type.
function absent(value: { x: number } | undefined): void { const { x } = value; }
function untold(value: unknown): void { const { y } = value; }
function untyped({ a }): void {}
function main(): void { const arrow = ({ b }) => 1; }
