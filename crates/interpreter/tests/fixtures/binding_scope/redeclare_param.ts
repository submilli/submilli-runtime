// expect-error: Duplicate identifier 'a'.
function f(a: number): number { const a = 2; return a; } function main(): void {}
