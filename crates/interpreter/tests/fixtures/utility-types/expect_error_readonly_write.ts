// expect-error: Cannot assign to 'x' because it is a read-only property.
// expect-help: cannot assign to readonly property `x` on `Readonly<Point>`
type Point = { x: number };
function main(): void { const p: Readonly<Point> = { x: 1 }; p.x = 2; }
