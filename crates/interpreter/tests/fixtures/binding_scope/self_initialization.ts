// expect-error: Block-scoped variable 'a' used before its declaration.
function main(): void { const a = 1; { const a = a + 1; } }
