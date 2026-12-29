// expect-error: Property 'length' does not exist on type 'number | string'.
let globalValue: string | number = "a";
function setGlobal(): void { globalValue = 5; }
function main(): string {
  if (typeof globalValue === "string") {
    setGlobal();
    return String(globalValue.length);
  }
  return "no";
}
