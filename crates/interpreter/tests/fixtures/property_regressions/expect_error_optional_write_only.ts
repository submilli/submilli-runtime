// expect-error: Type 'WriteOnly' is not assignable to type 'Bag'.
interface Bag { note?: string; }
class WriteOnly { set note(value: string) {} }
function main(): void { const b: Bag = new WriteOnly(); }
