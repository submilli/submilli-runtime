// expect-error: Parameter 'value' cannot reference identifier 'later' declared after it.
function read(value: number = (() => later)(), later: number = 5): number {
  return value;
}

function main(): void {
  read();
}
