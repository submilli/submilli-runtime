// expect-error-count: 1
// expect-error: An index signature parameter type must be 'string', 'number', 'symbol', or a template literal type.
// expect-help: index signature keys
function main(): void { const value: { [key: boolean]: string } = {}; }
