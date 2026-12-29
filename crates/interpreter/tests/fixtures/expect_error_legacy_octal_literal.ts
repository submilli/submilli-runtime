// expect-error: Octal literals are not allowed. Use the syntax '0o10'.
// expect-help: write `0o10` for octal, or `10` for decimal
// expect-error: Octal literals are not allowed. Use the syntax '0o0'.
// expect-help: write `0`
// expect-error: Octal literals are not allowed. Use the syntax '0o777'.
// expect-help: write `0o777` for octal, or `777` for decimal
// expect-help: write `0o10n` for octal, or `10n` for decimal
// expect-error-count: 6
// expect-error: Octal literals are not allowed. Use the syntax '0o7'.
function main(): void {
  console.log(010);
  console.log(00);
  console.log(-0777);
  console.log(010n);
  console.log(010.toString());
  const octal: number = 07;
  console.log(octal);
}
