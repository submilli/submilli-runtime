// expect-error: Type 'string' does not satisfy the constraint 'number'.
interface Earlier { box: Box<string>; }
interface Box<T extends number> { value: T; }
function main(): void {}
