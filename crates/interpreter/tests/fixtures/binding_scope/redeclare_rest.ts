// expect-error: Cannot redeclare block-scoped variable 'rest'.
function main(): void { const rest = 1; const { a, ...rest } = { a: 1, b: 2 }; }
