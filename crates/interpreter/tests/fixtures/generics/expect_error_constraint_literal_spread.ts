// expect-error: Argument of type 'string[]' is not assignable to parameter of type '("a" | "b")[]'.
function count<T extends "a" | "b">(...values: T[]): number { return values.length; }
function main(): void { count(...["a", "b"]); }
