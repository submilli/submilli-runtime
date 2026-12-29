// expect-error: This comparison appears to be unintentional because the types '"a" | "b"' and '"c"' have no overlap.
function f(x: "a" | "b"): boolean { return x === "c"; }
function main(): void { console.log(f("a")); }
