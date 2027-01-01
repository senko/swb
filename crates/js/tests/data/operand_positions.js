// Error positions, the order of evaluation, observable conversions and
// completion values where the compiler uses constants, fused jumps and direct
// destinations. The expected output comes from Node.js 22.
var log = [];
function note(x) { log.push(x); return x; }
function where(f) {
  try { var r = f(); return "value " + String(r); }
  catch (e) {
    var line = String(e.stack).split("\n").find(function (l) { return /^ +at /.test(l); });
    return String(e) + " | " + line.replace(/^ +at (\S+( \[.*\])?).*?(:\d+:\d+)\)?$/, "$1 $3");
  }
}
var s = Symbol("s"), bad = { valueOf: function () { throw new Error("bad"); } };
var conv = { valueOf: function () { log.push("conv"); return 3; } };
var tests = [
  function () { if (s < 5) return 1; },
  function () { if (5 < s) return 1; },
  function () { if (s >= "a") return 1; },
  function () { if (s == 5) return 1; return 2; },
  function () { return s < 5; },
  function () { return 5 > s; },
  function () { return s * 5; },
  function () { return 5 * s; },
  function () { return 5 - s; },
  function () { return s + 5 + 6; },
  function () { return 1 + 2 + s; },
  function () { return s | 0; },
  function () { return 1n + 1; },
  function () { return 1 * 2n; },
  function () { while (s < 5) { } },
  function () { for (var i = 0; i < s; i++) { } },
  function () { var i = 0; do { i++; } while (i > s); },
  function () { var i = 0; for (; i < 3 && (i < 2 || s > i); i++) { } return i; },
  function () { if (bad == 5) return 1; },
  function () { return bad < 5 ? 1 : 2; },
  function () { var o; return o[0]; },
  function () { var o = null; o[0] = 1; },
  function () { var o = null; o["x"] = 1; },
  function () { var o = null; return o[0](); },
  function () { var o = null; return o.foo(); },
  function () { var o = {}; return o.foo(1, 2); },
  function () { var o = {}; return o[0](1, 2); },
  function () { var o = 5; return o.foo(); },
  function () { return undefined(); },
  function () { return undefined.x; },
  function () { var u; return u(); },
  function () { var u = {}; return new u(); },
  function () { var u = {}; return new u.x(1); },
  function () { var p = new Proxy({}, {}); return p(); },
  function () { var p = new Proxy(function () { }, { get apply() { log.push("apply"); return 5; } }); return p(); },
  function () { var p = new Proxy(() => 1, {}); return new p(); },
  function () { var o = { get f() { log.push("get f"); return function () { return this === o; }; } }; return o.f(); },
  function () { return "abc".at(1); },
  function () { var t = "abc"; return t.at(1) + t[1] + t[7] + t.length; },
  function () { var a = { x: 1 }, b = 2; return (a.x = b) + (b = 5) + a.x; },
  function () { var a = [], b = 2; return (a[0] = b) * (b = 5) * a[0]; },
  function () { var a = 1; try { a = a + 1 + bad; } catch (e) { } return a; },
  function () { var a = 1; try { a = [a, a, bad + 1]; } catch (e) { } return a; },
  function () { var a = 1; try { a = { a: a, b: bad + 1 }; } catch (e) { } return a; },
  function () { var a = 1; try { a = `${a}${bad + 1}`; } catch (e) { } return a; },
  function () { var a = 1; try { a = tests.nothing(a); } catch (e) { } return a; },
  function () { var a = 1; try { a = new tests.nothing(a); } catch (e) { } return a; },
  function () { var a = 3; a = a + 1 + (a = 10) + a; return a; },
  function () { var a = 3; a = [a, a = 4, a]; return a; },
  function () { var a = 3; a = { a: a, b: a = 4, c: a }; return JSON.stringify(a); },
  function () { var a = 3; a = `${a}-${a = 4}-${a}`; return a; },
  function () { var a = 3; a = a > 2 ? a * 2 : a; return a; },
  function () { var a = 3; a = (a = 7) > 5 ? a - 1 : a; return a; },
  function () { var o = { 0: 1 }; o[0] += 2; o[0]++; --o[0]; return o[0]; },
  function () { return 5 < conv; },
  function () { return conv > 5; },
  function () { return 5 == conv; },
  function () { return 3 == conv && !(4 != conv); },
  function () { var f = 0; for (var i = 0; i < conv; i++) f++; return f; },
  function () { return (note(1), note(0)) ? note(2) : note(3); },
  function () { if ((note(1), note(0)) || note(4)) return 1; return 2; },
  function () { note(0) && note(1); note(1) || note(2); note(null) ?? note(5); !note(6); void note(7); note(0) ? note(8) : note(9); },
  function () { let x = x + 1; },
  function () { y.foo(); let y; },
  function () { return Math.nothing(1); },
  function () { switch (note(3)) { case note(1): return 1; case "3": return 2; case 3: return 3; } },
  function () { switch (NaN) { case NaN: return 1; default: return "d"; } },
  function () { switch (null) { case undefined: return 1; case null: return "n"; } },
  function () { if (typeof nothing1 == "undefined") return "u"; },
  function () { if ("undefined" != typeof nothing1) return 1; return "u2"; },
  function () { return [void 0, !0, !1, undefined, -0 === 0, 1 / -0, 1 / (0 * -1)]; },
  function () { var undefined = 5; return undefined; },
  function () { return (function (undefined) { return undefined; })(6); },
  function () { return (function () { eval("var undefined = 7"); return undefined; })(); },
  function () { with ({ undefined: 8 }) { return undefined; } },
  function () { return null instanceof 5; },
  function () { return 5 in 5; },
  function () { return "a" in { a: 1 } ? 1 : 0; },
  function () { var t = new Float64Array(3); t[0] = 1.5; t[1] = -0; t[7] = 5; t["1"] = -0; return [t[0], 1 / t[1], t[7], t[-1], t[1.5], t.length]; },
  function () { var t = new Uint8Array(2); t[0] = 300; t[1] = -1; t[0.0] += 1; return [t[0], t[1]]; },
  function () { var t = new Uint8Array(2); t[0] = bad; },
  function () { var t = new BigInt64Array(2); t[0] = 1; },
  function () { var t = new Uint32Array(1); t[0] = -1; return t[0]; },
  function () { var a = Object.freeze([1]); a[0] = 2; return a[0]; },
  function () { "use strict"; var a = Object.freeze([1]); a[0] = 2; return a[0]; },
  function () { var a = []; a[-1] = 1; a[4294967295] = 2; a[4294967294] = 3; return Object.keys(a) + a.length; },
  function () { var a = ["x"]; return a[-0] + a[0.0] + a["0"]; },
  function () { var o = { set 0(v) { log.push("set0 " + v); }, get 0() { log.push("get0"); return 4; } }; o[0] = 5; return o[0] + o[0]++; },
];
for (var i = 0; i < tests.length; i++) {
  log = [];
  var r = where(tests[i]);
  print(i + ": " + r + (log.length ? " [" + log.join(",") + "]" : ""));
}
print(eval("1 && 2"), eval("0 || 'x'"), eval("3; true ? 4 : 5"), eval("!0"), eval("void 0"), eval("var q = 1; while (q < 3) q++;"), eval("do { q-- } while (q > 0)"), eval("null ?? 9"), eval("if (q == 0) 'zero'; else 'no'"));
