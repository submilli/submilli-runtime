// Any new property or method on `console` throws a TypeError, unlike in
// JavaScript: `console` is shared by every module, so no caller can make another
// module's `console.log` run its code or leave state on it. `Object.assign`
// copies no class instance's methods onto it, as in JavaScript, where they are
// prototype members.
interface LogField {
  log: (...values: unknown[]) => void;
}

interface Tagged {
  log(...values: unknown[]): void;
  tag?: string;
}

let replaced = 0;

class Recorder {
  log(...values: unknown[]): void {
    replaced = replaced + 1;
  }
}

function refused(write: () => void): boolean {
  try {
    write();
  } catch (e) {
    return e instanceof TypeError;
  }
  return false;
}

function main(): void {
  const out: LogField = console;
  assert(
    refused(() => {
      out.log = (...values: unknown[]): void => {
        replaced = replaced + 1;
      };
    }),
    "a write over console.log",
  );
  Object.assign(console, new Recorder());
  out.log("console.log after Object.assign");
  const tagged: Tagged = console;
  assert(
    refused(() => {
      tagged.tag = "shared";
    }),
    "a new property on console",
  );
  console.log("console.log still writes");
  out.log("console.log through a view still writes");
  const replacementCalls: number = replaced;
  assert(replacementCalls === 0 && tagged.tag === undefined, "console is unchanged");
  assert(
    refused(() => Object.assign(console, { log: (...values: unknown[]): void => {} })),
    "Object.assign of an own log onto console",
  );
}
