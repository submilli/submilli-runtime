// expect-error: Block-scoped variable 'a' used before its declaration.
function main(): void { let a = 1; { a = 2; let a = 3; } }
