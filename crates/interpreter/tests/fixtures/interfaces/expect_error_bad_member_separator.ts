// The terminator message names all three accepted forms — it replaced three
// separate `';' expected.` messages, so it has to be right for every member kind.
// expect-error: ';' expected.
// expect-help: end each member with `;` or `,`, and the last one with `}`
interface I { x: number y: string }

function main(): void {
  console.log("unreachable");
}
