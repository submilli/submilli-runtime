/** Root class with mutable static field. */
export class Root {
  /** Shared counter. */
  static n: number = 1;
}

/** Intermediate class shadowing Root.n with a readonly static. */
export class ReadonlyMid extends Root {
  /** Readonly shadow. */
  static readonly n: number = 50;
}

/** Exported leaf inheriting from ReadonlyMid. */
export class ReadonlyLeaf extends ReadonlyMid {}
