// expect-error: Type parameter 'T' has a circular constraint.
function invalid<T extends T | string>(value: T): T { return value; }
function main(): void {}
