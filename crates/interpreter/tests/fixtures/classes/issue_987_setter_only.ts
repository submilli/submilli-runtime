// expect-error: Type 'SetterOnly' is not assignable to type '{ tag: string }'.
class SetterOnly { set tag(value: string) {} }
function main(): void { const x: {tag: string} = new SetterOnly(); }
