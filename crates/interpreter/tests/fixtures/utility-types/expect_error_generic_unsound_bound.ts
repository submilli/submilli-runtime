// expect-error: Type 'T[keyof T]' is not assignable to type 'number'.
function read<T extends { a: number }>(value: T, key: keyof T): number { return value[key]; }
function main(): void {}
