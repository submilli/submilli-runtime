// expect-error: Decimals with leading zeros are not allowed.
// expect-help: write `9`
// expect-help: write `8.5`
// expect-help: write `8e1`
// expect-help: write `789`
// expect-help: write `8n`
// expect-error-count: 6
function main(): void {
  console.log(09);
  console.log(08.5);
  console.log(08e1);
  console.log(-0789);
  console.log(08n);
  console.log(09.5.toFixed(1));
}
