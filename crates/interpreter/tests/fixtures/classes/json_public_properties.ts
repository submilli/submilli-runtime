interface Bag { tag: string; note?: string; }
class Acc implements Bag {
  tag: string = "a";
  private held: string | undefined = "i";
  get note(): string | undefined { return this.held; }
  set note(v: string | undefined) { this.held = v; }
  private get secret(): string { return "hidden"; }
}
class Child extends Acc { extra: number = 2; }
class Ordered {
  z: number = 0;
  get a(): number { this.z = this.z + 1; return this.z; }
  set only(value: number) { this.z = value; }
}
class Throws {
  get bad(): string { throw new Error("getter failed"); }
}
function main(): void {
  const bag: Bag = new Acc();
  assert(JSON.stringify(bag) === '{"held":"i","tag":"a"}', "own data fields serialized, class getters omitted");
  bag.note = "changed";
  assert(JSON.stringify(bag) === '{"held":"changed","tag":"a"}', "setter updates backing own field");
  assert(JSON.stringify(new Child()) === '{"extra":2,"held":"i","tag":"a"}', "inherited own fields");
  const ordered = new Ordered();
  assert(JSON.stringify(ordered) === '{"z":0}', "getter is not invoked by JSON.stringify");
  const widened = (new Acc() as unknown) as { tag: string; added?: string };
  widened.added = "value";
  assert(JSON.stringify(widened) === '{"added":"value","held":"i","tag":"a"}', "dynamic fields retain property policy");
  assert(JSON.stringify(new Throws()) === '{}', "throwing prototype getter is not invoked by JSON.stringify");
}
