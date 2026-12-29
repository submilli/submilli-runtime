// expect-error: Function lacks ending return statement and return type does not include 'undefined'.
// expect-help: method `Picker.pick` does not return a value on all paths
// expect-help: getter `Picker.first` does not return a value on all paths
// expect-error-count: 2
class Picker {
  private flag: boolean = true;

  pick(flag: boolean): number {
    if (flag) {
      return 1;
    }
  }

  get first(): number {
    if (this.flag) {
      return 1;
    }
  }
}
