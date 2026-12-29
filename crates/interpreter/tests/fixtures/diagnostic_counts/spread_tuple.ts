// expect-error-count: 1
// expect-error: Type 'number' is not assignable to type 'string'.
export function main(): void { const first: [number] = [1]; const q: [number, string] = [...first, 2]; }
