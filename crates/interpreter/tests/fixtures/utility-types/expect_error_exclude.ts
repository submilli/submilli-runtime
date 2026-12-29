// expect-error: Type '"a"' is not assignable to type '"b"'.
function main(): void { const x: Exclude<"a" | "b", "a"> = "a"; }
