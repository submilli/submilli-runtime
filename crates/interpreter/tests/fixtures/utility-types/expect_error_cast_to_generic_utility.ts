// expect-error: `as` to `T` is not yet supported: generic type parameters are erased at runtime
function fill<T>(value: Partial<T>): T { return value as T; }
function main(): void {}
