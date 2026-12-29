// expect-error: Type 'number' does not satisfy the constraint 'string'.
function identity<T extends string>(value: T): T { return value; }
function main(): void { identity<number>(1); }
