// expect-error: Type 'undefined' is not assignable to type 'number'.
function f(value: number = 4): void { value = undefined; }
function main(): void { f(); }
