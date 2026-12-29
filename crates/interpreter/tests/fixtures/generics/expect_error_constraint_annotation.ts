// expect-error: Type 'string' does not satisfy the constraint 'number'.
interface Box<T extends number> { value: T; }
function main(): void { const box: Box<string> = { value: "wrong" }; }
