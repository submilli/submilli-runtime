// expect-error: Property 'tag' is missing in type 'Hidden' but required in type '{ tag: string }'.
class Hidden { private tag: string = "a"; }
function main(): void { const x: {tag: string} = new Hidden(); }
