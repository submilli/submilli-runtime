// expect-error-count: 2
// expect-error: Type 'string' is not assignable to type 'number'.
export function main(): void { const bad: number = "bad"; }
