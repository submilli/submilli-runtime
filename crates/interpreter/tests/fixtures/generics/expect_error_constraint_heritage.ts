// expect-error: Type 'number' does not satisfy the constraint 'string'.
interface Parent<T extends string> { value: T; }
interface Child extends Parent<number> {}
function main(): void {}
