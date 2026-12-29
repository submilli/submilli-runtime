// expect-error: 'o.cur' is possibly 'null'.
// expect-help: cannot read field `next`
interface Link { next: Link | null; }
function check(o: { cur: Link | null }, skip: boolean): void {
  for (; o.cur !== null; o.cur = o.cur.next) {
    if (skip) { o.cur = null; continue; }
  }
}
function main(): void { check({ cur: { next: null } }, true); }
