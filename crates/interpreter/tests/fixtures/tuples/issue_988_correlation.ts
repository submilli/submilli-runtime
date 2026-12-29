// expect-error: Type 'number' is not assignable to type 'boolean'.
// expect-error: Type '["b", number]' is not assignable to type '["b", boolean] | ["n", number]'.
function main(): ["n", number] | ["b", boolean] { return ["b", 1]; }
