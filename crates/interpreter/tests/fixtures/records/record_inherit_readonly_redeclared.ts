// An interface may redeclare an inherited property or index signature as
// `readonly`, or narrow a writable one's type. TypeScript takes these too,
// although a write through the base type goes past them.
interface Field { x: number; }
interface ReadonlyField extends Field { readonly x: number; }
interface Wide { [key: string]: number | string; x: number | string; }
interface Narrow extends Wide { [key: string]: number; x: number; }

function main(): void {
  const field: ReadonlyField = { x: 7 };
  assert(field.x === 7);
  const narrow: Narrow = { x: 1, y: 2 };
  assert(narrow.x + narrow["y"] === 3);
}
