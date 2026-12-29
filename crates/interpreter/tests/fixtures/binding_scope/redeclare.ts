// expect-error: Cannot redeclare block-scoped variable 'a'.
function main(): void { const a = 1; const a = 2; assert(a === 2); }
