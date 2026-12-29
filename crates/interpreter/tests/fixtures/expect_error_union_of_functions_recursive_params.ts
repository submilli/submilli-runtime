// Parameter types that refer back to themselves don't merge into one
// combined parameter, so the union is reported as not callable rather than
// merged forever.
// expect-error: This expression is not callable.
// expect-help: Each member of the union type '((arg0: Dept) => string) | ((arg0: Emp) => string)' has signatures, but none of those signatures are compatible with each other.
// expect-error-count: 1
interface Emp {
  name: string;
  boss: Emp;
}

interface Dept {
  title: string;
  boss: Dept;
}

class Org {
  name: string = "pied-piper";
  title: string = "root";
  boss: Org;
  constructor() {
    this.boss = this;
  }
}

const showEmp = (e: Emp): string => e.name;
const showDept = (d: Dept): string => d.title;

function main(): void {
  const show = Math.random() < 2 ? showEmp : showDept;
  console.log(show(new Org()));
}
