// expect-error: Expected 2 arguments, but got 1.
// expect-help: (arg0: string, arg1: number) => number
function main(): number { const parseInt = (s: string, n: number): number => n; return parseInt("x"); }
