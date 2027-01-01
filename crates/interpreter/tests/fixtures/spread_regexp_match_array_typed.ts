// A spread of a match array keeps its indices, `index` and `input`.
function main(): void {
  const match = /a/.exec("a");
  const stringMatch = "a".match(/a/);
  assert(match !== null && stringMatch !== null, "both matched");
  assert(JSON.stringify({ ...match }) === '{"0":"a","index":0,"input":"a"}', "of `exec`");
  assert(JSON.stringify({ ...stringMatch }) === '{"0":"a","index":0,"input":"a"}', "of `match`");
}
