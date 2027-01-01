// Recursion to the limit by each way of a call; after it the calls work again.
// The expected text comes from Node.js 26.
(function () {
  var ways = {
    'function': function f() { f(); }, method: (o => () => o.m())({ m() { this.m(); } }), getter: (o => () => o.g)({ get g() { return this.g; } }),
    setter: (o => () => { o.s = 1; })({ set s(v) { this.s = v; } }), constructor: (function () { function R() { new R(); } return () => new R(); })(),
    derived: (function () { class A { constructor() { new B(); } } class B extends A { constructor() { super(); } } return () => new B(); })(),
    call: function f() { f.call(null); }, 'call with arguments': function f(a) { f.call(null, a, 1); }, apply: function f() { f.apply(null, [1]); }, bound: (function () { var b = function () { b(); }.bind(null, 1); return b; })(),
    forEach: function f() { [1].forEach(f); }, map: function f() { [1, 2].map(f); }, reduce: function f() { [1, 2].reduce(f); }, sort: function f() { return [2, 1].sort(f); }, typed: function f() { new Uint8Array(2).forEach(f); },
    rest: function f(...r) { f(...r); }, 'arguments': function f() { f(arguments); }, replace: function f() { 'a'.replace('a', f); }, generator: function f() { for (var x of (function* () { f(); })()); },
  };
  for (var name in ways) {
    for (var i = 0; i < 2; i++) { var text; try { ways[name](); text = 'returned'; } catch (e) { text = e.name + ': ' + e.message; } print(name, text); }
  }
  print([1, 2, 3].map(x => x * 2).join(), (function () { return arguments.length; })(1, 2));
})();
