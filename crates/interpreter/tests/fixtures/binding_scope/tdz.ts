// expect-error: Block-scoped variable 'a' used before its declaration.
function main(): string { const a = "O"; { const b = a; const a = "I"; return b + a; } }
