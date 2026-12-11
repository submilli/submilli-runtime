export class Settings {
  static level: number = 1;

  static setNamed(v: string): void {
    Settings.level = v.length;
  }
}

export class Base {
  static t: string = "bt";

  static setShown(v: string): void {
    Base.t = v;
  }
}

export class Unwidened {
  static count: number = 1;
}

