// `for…in` over a string lists its indices, as JavaScript does.
function main(): void {
  const keys: string[] = [];
  for (const k in "ab") keys.push(k);
  assert(keys.join(",") === "0,1");
}
