// expect-error: Type '[number, (string | undefined)?]' is not assignable to type '[number, string | undefined]'.
function requiredView(value: [number, string?]): [number, string | undefined] { return value; }
function main(): void {}
