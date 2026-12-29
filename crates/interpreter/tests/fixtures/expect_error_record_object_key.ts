// expect-error: Type '{ id: number }' does not satisfy the constraint 'string | number | symbol'.
// expect-help: Record keys must satisfy `string | number`
function main(): void { const value: Record<{ id: number }, string> = {}; }
