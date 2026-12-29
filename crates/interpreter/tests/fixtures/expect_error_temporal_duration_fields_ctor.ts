// The constructor takes JavaScript's positional components; a fields bag
// goes to `Temporal.Duration.from`.
// expect-error: Argument of type '{ hours: number }' is not assignable to parameter of type 'number | undefined'.
function main(): void {
  new Temporal.Duration({ hours: 1 });
}
