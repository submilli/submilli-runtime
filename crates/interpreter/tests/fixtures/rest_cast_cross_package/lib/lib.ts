export type Rest = (first: string, ...more: string[]) => string;

function pair(first: string, second: string = "none"): string {
  return `${first}+${second}`;
}

export function packed(): Rest {
  return pair as unknown as Rest;
}

export function isPair(value: unknown): boolean {
  return value === pair;
}

export function callWithThree(f: Rest): string {
  return f("x", "y", "z");
}
