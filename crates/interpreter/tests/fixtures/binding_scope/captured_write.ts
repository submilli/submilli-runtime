// expect-help: closure body reassigns `x`
// expect-error: 'x' is possibly 'null'.
function main(): void { let x: string | null = "a"; const mut = (): void => { x = null; }; if(x !== null) { mut(); console.log(x.length); } }
