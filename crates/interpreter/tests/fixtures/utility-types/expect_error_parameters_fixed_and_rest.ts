// expect-error: `Parameters` of `(arg0: number, ...arg1: string[]) => void` would need a tuple with a rest element, which Submilli does not support
function log(level: number, ...parts: string[]): void {}
function main(): void { const args: Parameters<typeof log> = [1]; }
