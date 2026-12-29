// expect-error: An index signature parameter type cannot be a literal type or generic type. Consider using a mapped object type instead.
// expect-help: index signature keys
function main(): void { const value: { [key: "a" | "b"]: string } = {}; }
