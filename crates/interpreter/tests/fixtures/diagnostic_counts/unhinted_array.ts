// expect-error-count: 1
// expect-error: Type 'number | string' is not assignable to type 'number'.
export function main(): void { const q = [1, "bad"]; const n: number = q[0]; }
