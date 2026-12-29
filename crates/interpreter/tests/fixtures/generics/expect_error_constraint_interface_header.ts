// expect-help: interface Box<T extends number>
// expect-error: Generic type 'Box<T>' requires 1 type argument(s).
interface Box<T extends number> { value: T; }
function main(): void { const box: Box = { value: 1 }; }
