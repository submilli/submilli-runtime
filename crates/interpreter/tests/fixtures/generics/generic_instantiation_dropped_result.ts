// A generic function value held at a type that drops its result leaves its type
// parameter unconstrained, so its run-time test of it takes any value.
import session from "submilli:session";

const load = <T,>(key: string): T | undefined => session.get<T>(key);

function main(): void {
  session.set("str", "x");

  const ignore: (key: string) => void = load;
  ignore("str");
  assert(true, "a dropped result leaves the type parameter unconstrained");
}
