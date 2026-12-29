// A Response retains host-owned behavior and cannot be manufactured by a cast.
// expect-error-count: 6
// expect-error: `as` can't produce a `Response`: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
// expect-error: `as` can't produce a `Response | null`: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
// expect-error: `as` can't produce a `{ s?: Response }`: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
// expect-error: `as` can't produce a `W`: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
// expect-error: `as` can't produce a `{ [key: string]: Response }`: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
// expect-error: `session.get<Response>` cannot be verified at runtime: only the standard library builds values of a host-backed interface, and an object of the same shape can't stand in for one
import * as http from "submilli:http";
import * as session from "submilli:session";
interface W { s: http.Response }
function main(): void {
 const text = "{}";
 const parsed = JSON.parse(text) as http.Response;
 const nullable = JSON.parse(text) as http.Response | null;
 const optional = JSON.parse(text) as { s?: http.Response };
 const wrapped = JSON.parse(text) as W;
 const record = JSON.parse(text) as { [k: string]: http.Response };
 const stored = session.get<http.Response>("k");
}
