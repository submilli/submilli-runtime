// expect-error: An index signature must have exactly one parameter.
// expect-help: write `[key: string]: V`
// expect-error-count: 3
type Scores = {
  total: number
  [];
};

interface Totals {
  count: number
  []: number;
}

let weights: { readonly []: number } = {};

function main(): void {}
