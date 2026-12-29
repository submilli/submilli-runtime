// expect-error: Type 'null' is not assignable to type 'string'.
function main(): void { const x: NonNullable<string | null> = null; }
