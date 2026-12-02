// `Map` and `Set` are classes, and an interface extends or a class implements
// only interfaces and object types here. TypeScript accepts both forms: spell
// the members as an interface, or extend the class.
//
// expect-error: interface base must be an interface or structural object type
// expect-error: a class can only `implements` an interface or object type, but `Map<string, number>` is neither
interface Labeled extends Map<string, number> {
  label: string;
}

class Constant implements ReadonlyMap<string, number> {
  get size(): number {
    return 0;
  }
  get(key: string): number | undefined {
    return undefined;
  }
}

function main(): void {}
