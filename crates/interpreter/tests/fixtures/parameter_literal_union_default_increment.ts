// A defaulted parameter typed as a union of number literals can be
// incremented and read back, past the union's members.
const g = (y: 1 | 2 = 1): number => {
  y++;
  return y;
};
function main(): void {
  assert(g() === 2 && g(2) === 3, "an increment");
}
