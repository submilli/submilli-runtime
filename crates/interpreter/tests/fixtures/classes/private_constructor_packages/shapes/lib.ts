/** A point built through `at`. */
export class Point {
  private constructor(public x: number) {}

  static at(x: number): Point {
    return new Point(x);
  }
}
