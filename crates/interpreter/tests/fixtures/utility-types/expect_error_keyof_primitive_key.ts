// expect-error: Argument of type '"nope"' is not assignable to parameter of type '"toExponential" | "toFixed" | "toJson" | "toPrecision" | "toString" | "valueOf"'.
function read<T, K extends keyof T>(value: T, key: K): T[K] { return value[key]; }
function main(): void { const v = read(5, "nope"); }
