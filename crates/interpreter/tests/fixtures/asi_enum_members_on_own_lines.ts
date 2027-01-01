enum F {
  A
  B
}

function main(): void {
  assert(F.A === 0 && F.B === 1, "newline-separated enum members take the `;` ASI inserts");
}
