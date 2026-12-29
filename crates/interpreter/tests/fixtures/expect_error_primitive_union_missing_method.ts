// expect-error: Property 'toFixed' does not exist on type 'number | boolean'.
function render(value: number | boolean): string {
  return value.toFixed(2);
}
function main(): void {}
