// expect-error: Property 'a' is missing in type '{}' but required in type '{ a: string | undefined }'.
function main(): void { const value: { a: string | undefined } = {}; }
