// expect-error: Type 'string | null' is not assignable to type 'string'.

class Outer {
  get items(): (string | null)[] {
    return ["ok"];
  }
}

function read(value: Outer): string {
  if (value.items[0] !== null) {
    return value.items[0];
  }
  return "none";
}

export function main(): void {
  read(new Outer());
}
