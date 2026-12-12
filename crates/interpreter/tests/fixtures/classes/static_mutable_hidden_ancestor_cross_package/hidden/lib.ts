/** Root class with mutable static field. */
export class Root {
  /** Shared counter. */
  static n: number = 1;
}

/** Intermediate class shadowing Root.n with its own mutable static. */
export class ShadowMid extends Root {
  /** Shadowed counter. */
  static n: number = 20;
}

/** Exported leaf inheriting from ShadowMid. */
export class PublicLeaf extends ShadowMid {}

/** Intermediate class shadowing Root.n with a readonly static. */
export class ReadonlyMid extends Root {
  /** Readonly shadow. */
  static readonly n: number = 50;
}

/** Exported leaf inheriting from ReadonlyMid. */
export class ReadonlyLeaf extends ReadonlyMid {}

/** Exported subclass inheriting directly from Root. */
export class SubOnly extends Root {}

/** Read Root.n. */
export function readRoot(): number {
  return Root.n;
}

/** Set Root.n. */
export function setRoot(value: number): void {
  Root.n = value;
}

/** Read ShadowMid.n. */
export function readMid(): number {
  return ShadowMid.n;
}
