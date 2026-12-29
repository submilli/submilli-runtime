// expect-error: Type '[string]' is not assignable to type '[string, number] | [string, boolean]'.
function main(): [string, number] | [string, boolean] { return ["ok"]; }
