// The constructor takes JavaScript's positional components; a fields bag
// goes to `Temporal.Duration.from`.
// expect-error: expected `number | undefined`, got `{ hours: number }`
function main(): void {
  new Temporal.Duration({ hours: 1 });
}
