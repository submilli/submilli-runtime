// expect-error: Type '{ id: number }' does not satisfy the constraint 'string | number | symbol'.
// expect-help: Record keys must satisfy `string | number`
// expect-error: Generic type 'Record<K, T>' requires 2 type argument(s).
// expect-error: Property 'read' of type '() => number' is not assignable to 'string' index type 'number'.
// expect-error: Property 'label' of type 'string' is not assignable to 'string' index type 'number'.
// expect-error: Index signature in type '{ readonly [key: string]: number }' only permits reading.
// expect-error: Type '{ label: string }' is not assignable to type '{ label: string; [key: string]: number }'.
// expect-error: Type 'string' is not assignable to type 'number'.
// expect-help: expected
interface BadMethods {
  [key: string]: number;
  read(): number;
}
function main(): void {
  const invalid: Record<{ id: number }, string> = {};
  const arity: Record<string> = {};
  const mixed: { [key: string]: number; label: string } = { label: "wrong" };
  const fixed: { readonly [key: string]: number } = {};
  const key: string = "x";
  fixed[key] = 1;
  const record: Record<string, number> = {};
  record[key] = "wrong";
}
