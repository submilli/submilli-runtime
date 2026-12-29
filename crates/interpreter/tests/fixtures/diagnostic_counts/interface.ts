// expect-error-count: 1
// expect-error: Type 'string' is not assignable to type 'number'.
interface I { a: number; }
export function main(): void { const o: I = { a: "not a number" }; }
