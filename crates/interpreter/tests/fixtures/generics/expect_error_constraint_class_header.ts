// expect-help: class Box<T extends number>
// expect-error: Generic type 'Box<T>' requires 1 type argument(s).
class Box<T extends number> { constructor(public value: T) {} }
function main(): void { const box: Box = new Box(1); }
