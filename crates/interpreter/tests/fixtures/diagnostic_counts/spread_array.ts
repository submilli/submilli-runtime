// expect-error-count: 1
// expect-error: Type 'string[]' is not assignable to type 'number[]'.
export function main(): void { const bad: string[] = ["bad"]; const q: number[] = [...bad]; }
