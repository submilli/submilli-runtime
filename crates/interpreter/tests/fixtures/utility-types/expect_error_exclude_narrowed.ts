// expect-error: Type 'T & ({} | null)' is not assignable to type 'Exclude<T, undefined> | undefined'.
function first<T>(items: T[]): Exclude<T, undefined> | undefined {
  for (const item of items) { if (item !== undefined) { return item; } }
  return undefined;
}
function main(): void {}
