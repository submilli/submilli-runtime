// expect-error: 'public' modifier must precede 'readonly' modifier.
// expect-help: write `public readonly <name>`
// expect-error: 'private' modifier must precede 'readonly' modifier.
// expect-error-count: 4
class Point {
  constructor(readonly public x: number, readonly private y: number) {}
}

class Label {
  readonly public text: string = "";
  readonly public static kind: string = "label";
}

function main(): void {}
