import fs from "submilli:fs";
class Options {
  reads: number = 0;
  get recursive(): boolean | undefined { this.reads += 1; return true; }
  set recursive(value: boolean | undefined) {}
}
class Refuse {
  get recursive(): boolean | undefined { throw new Error("getter refused"); }
  set recursive(value: boolean | undefined) {}
}
function main(): void {
  const options = new Options();
  fs.mkdir("/nested/dir", options);
  const mkdirReads: number = options.reads;
  assert(mkdirReads === 1 && fs.exists("/nested/dir"));
  fs.writeText("/nested/dir/file", "x");
  const entries = Array.from(fs.list("/nested", options));
  const listReads: number = options.reads;
  assert(listReads === 2 && entries.length === 2);
  fs.remove("/nested", options);
  assert(options.reads === 3 && !fs.exists("/nested"));
  let thrown = false;
  try { fs.mkdir("/refused", new Refuse()); }
  catch (e) { thrown = e.message === "getter refused"; }
  assert(thrown && !fs.exists("/refused"));
  fs.mkdir("/default", {});
  fs.remove("/default");
}
