// expect-error: Variable 'direct' is used before being assigned.
// expect-error: Variable 'branch' is used before being assigned.
// expect-error: Variable 'loop' is used before being assigned.
// expect-error: Variable 'self' is used before being assigned.
// expect-error: Variable 'increment' is used before being assigned.
// expect-error: Variable 'compound' is used before being assigned.
// expect-error: Variable 'caught' is used before being assigned.
// expect-error: 'increment' is possibly 'undefined'.
// expect-error: 'compound' is possibly 'undefined'.
function check(flag: boolean): void {
  let direct: number;
  console.log(direct);
  let branch: string;
  if (flag) { branch = "yes"; }
  console.log(branch);
  let loop: number;
  while (flag) { loop = 1; }
  console.log(loop);
  let self: number;
  self = self;
  let increment: number;
  increment++;
  let compound: number;
  compound += 1;
  let caught: number;
  try { caught = 1; } catch { console.log(caught); }
}
function main(): void { check(false); }
