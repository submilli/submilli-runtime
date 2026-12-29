// expect-error: Type 'string' is not assignable to type 'T[K]'.
function write<T, K extends keyof T>(value: T, key: K): void { value[key] = "text"; }
function main(): void {}
