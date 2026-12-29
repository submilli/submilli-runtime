// expect-error-count: 1
// expect-error: Type 'number' is not assignable to type 'string'.
export function main(): void { const q: [number, string] = [2, 2]; }
