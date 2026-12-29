// expect-error: Type 'number' is not assignable to type 'string'.
function main(): void { const key: keyof Record<string, boolean> = 1; }
