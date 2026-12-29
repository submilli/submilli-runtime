// expect-error: Type 'number' is not assignable to type 'void'.
function main(): void { const f = (): void => 1; f(); }
