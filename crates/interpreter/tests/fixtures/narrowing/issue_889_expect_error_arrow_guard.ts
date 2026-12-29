// expect-error: type-guard return value does not narrow parameter `x` to `number`
const bad = (x: number | string): x is number => true;
export function main(): void {}
