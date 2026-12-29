// expect-error: Type 'Unrelated' has no properties in common with type '{ tag?: string }'.
class Unrelated { value: number = 1; }
function main(): void { const x: {tag?: string} = new Unrelated(); }
