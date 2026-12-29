// expect-error: Property 'length' does not exist on type 'number | string'.
let shared: string | number = "a";
function mutate(): void { shared = 5; }
function main(): number {
  shared = "abc";
  mutate();
  return shared.length;
}
