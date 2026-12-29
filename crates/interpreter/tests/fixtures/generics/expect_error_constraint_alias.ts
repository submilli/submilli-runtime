// expect-error: Type 'string' does not satisfy the constraint 'number'.
type Box<T extends number> = { value: T };
function main(): void { const value: Box<string> = { value: "bad" }; }
