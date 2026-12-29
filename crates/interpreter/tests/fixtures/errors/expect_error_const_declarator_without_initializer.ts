// expect-error: 'const' declarations must be initialized.
function main(): void {
  const a = 1, b;
}
