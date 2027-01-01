export class Base {
  held: number = 10;
  heldY: number = 100;

  get x(): number | undefined {
    return this.held;
  }

  set x(v: number) {
    this.held = v;
  }

  get y(): number | undefined {
    return this.heldY;
  }

  set y(v: number) {
    this.heldY = v;
  }
}
