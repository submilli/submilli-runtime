// expect-error: Block-scoped variable 'a' used before its declaration.
function main(): void { const a = [1]; for(const a of a) { console.log(a); } }
