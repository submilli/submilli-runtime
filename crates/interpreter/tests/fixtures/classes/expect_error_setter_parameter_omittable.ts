// An assignment always passes exactly one value, so a setter's parameter can't
// be optional (tsc: TS1051), have a default (TS1052), or be a rest parameter
// (TS1053).
// expect-error-count: 3
// expect-error: A 'set' accessor cannot have an optional parameter.
// expect-help: remove the `?`: an assignment always passes the setter a value
// expect-error: A 'set' accessor parameter cannot have an initializer.
// expect-help: remove the default value: an assignment always passes the setter a value
// expect-error: A 'set' accessor cannot have rest parameter.
// expect-help: remove the `...`: an assignment passes the setter one value
class C {
  private v: number = 0;
  set a(x?: number) {}
  set b(x: number = 1) {}
  set c(...x: number[]) {}
  set d(x: number) { this.v = x; }
}

function main(): void {}
