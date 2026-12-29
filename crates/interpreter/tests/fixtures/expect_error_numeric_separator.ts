// expect-error: Numeric separators are not allowed here.
// expect-help: remove the `_`: a separator goes between two digits, as in `1_000`
// expect-error: Multiple consecutive numeric separators are not permitted.
// expect-help: remove the extra `_`
// expect-help: a separator cannot follow a leading `0`: write `1`
// expect-error-count: 7
function main(): void {
  console.log(1_);
  console.log(1__000);
  console.log(1_.5);
  console.log(1e_5);
  console.log(0x_FF);
  console.log(1_n);
  console.log(0_1);
}
