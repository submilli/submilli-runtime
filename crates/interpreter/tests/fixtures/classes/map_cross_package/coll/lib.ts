/** A package-declared `Map` subclass. */
export class Registry extends Map<string, number> {
  register(name: string): number {
    const id = this.size + 1;
    this.set(name, id);
    return id;
  }
}

/** A plain `Map`, built inside the package. */
export function counts(words: string[]): Map<string, number> {
  const out = new Map<string, number>();
  for (const word of words) {
    out.set(word, (out.get(word) ?? 0) + 1);
  }
  return out;
}

/** Whether a value built elsewhere is a `Map`. */
export function isMap(value: unknown): boolean {
  return value instanceof Map;
}
