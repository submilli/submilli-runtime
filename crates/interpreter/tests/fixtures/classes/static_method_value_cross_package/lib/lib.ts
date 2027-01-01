export const LIMIT: number = 50;
const HIDDEN: number = 60;
export enum Color { Red = "red" }

export class B {
  static limited(x: number = LIMIT, y: number = HIDDEN, c: Color = Color.Red, xs: number[] = []): string {
    return `${x},${y},${c},${xs.length}`;
  }
  static fixed(x: number, y: number): string {
    return `${x},${y}`;
  }
  static readFixed(): (x: number, y: number) => string {
    return B.fixed;
  }

  static f(x: number, ...r: number[]): string {
    return `${x}${r.length}`;
  }
  static all(...r: string[]): string {
    return r.join("-");
  }
  static greet(name: string, greeting: string = "hello", mark?: string): string {
    return `${greeting} ${name}${mark ?? "."}`;
  }
  static both(x: number, y: number = 7, ...r: number[]): string {
    return `${x},${y},${r.length}`;
  }
  static maybe(x: number, y: number | undefined): string {
    return `${x},${y === undefined}`;
  }
  static pick<T>(first: T, ...rest: T[]): string {
    return `${first}:${rest.length}`;
  }
}

export class C extends B {}
