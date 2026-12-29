// expect-error: Type 'boolean' does not satisfy the constraint 'string | number | symbol'.
// expect-help: Record keys must satisfy
function main(): void { const value: Record<boolean, string> = {}; }
