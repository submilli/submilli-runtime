// expect-error: Type 'T' is not assignable to type 'Required<T>'.
function fill<T>(value: T): Required<T> { return value; }
function main(): void {}
