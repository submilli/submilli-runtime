// expect-error: Type 'keyof T' is not assignable to type 'string'.
function name<T>(key: keyof T): string { return key; }
function main(): void {}
