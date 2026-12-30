// expect-error: Generic type 'Box<T>' requires 1 type argument(s).
// expect-help: interface Box<T extends number>
interface Box<T extends number> { value: T; }
function main(): void { const box: Box = { value: 1 }; }
