// expect-error: Cannot redeclare block-scoped variable 'a'.
function main(): void { let a = 1; let a = 2; }
