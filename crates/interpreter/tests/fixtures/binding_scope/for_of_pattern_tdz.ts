// expect-error: Block-scoped variable 'x' used before its declaration.
function main(): void { const x: number[][] = [[7]]; for (const [x] of x) { console.log(x); } }
