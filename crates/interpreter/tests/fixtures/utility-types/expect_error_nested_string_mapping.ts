// expect-error: Type 'Uppercase<string>' is not assignable to type 'Uppercase<Lowercase<string>>'.
function narrow(loud: Uppercase<string>): Uppercase<Lowercase<string>> { return loud; }
function main(): void {}
