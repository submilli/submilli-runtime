// expect-error: Expected 1 arguments, but got 0.
// expect-help: function isNum(x: number | string): x is number
function isNum(x: number | string): x is number { return typeof x === "number"; }
function main(): void { isNum(); }
