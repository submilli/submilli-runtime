// expect-error: Type '"loud"' is not assignable to type 'Uppercase<string>'.
function main(): void { const x: Uppercase<string> = "loud"; }
