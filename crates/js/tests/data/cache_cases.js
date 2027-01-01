// The caches of the property operations with warm entries: sites that see
// two to many shapes, computed keys, `in`, `instanceof`, and everything
// that an entry depends on and that a script can change. The expected text
// comes from Node.js 26.
var show = function (v) {
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (Array.isArray(v)) { var r = []; for (var i = 0; i < v.length; i++) r.push(i in v ? show(v[i]) : '<hole>'); return '[' + r.join() + ']'; }
  if (typeof v === 'string') return "'" + v + "'";
  if (typeof v === 'object' && v !== null) return '{' + Reflect.ownKeys(v).map(function (k) { return String(k) + ':' + show(v[k]); }).join() + '}';
  return String(v);
};
var attempt = function (f) {
  try { return show(f()); } catch (e) { return e instanceof Error ? e.name + ': ' + e.message : 'threw ' + show(e); }
};

// Each operation at one site, with a named and with a computed key.
function getter(name) { return new Function('o', 'return o.' + name); }
var K = 'x';
var ops = {
  get: function (o) { return o.x; },
  key: function (o) { return o[K]; },
  call: function (o) { return o.x(); },
  has: function (o) { return 'x' in o; },
  hasKey: function (o) { return K in o; },
  set: function (o) { o.x = 7; return Object.getOwnPropertyDescriptor(o, 'x') !== undefined && o.x; },
  setKey: function (o) { o[K] = 8; return Object.getOwnPropertyDescriptor(o, 'x') !== undefined && o.x; },
  strict: function (o) { 'use strict'; o.x = 9; return o.x; },
  strictKey: function (o) { 'use strict'; o[K] = 10; return o.x; },
  reflect: function (o) { return [Reflect.get(o, 'x'), Reflect.has(o, 'x'), Reflect.set(o, 'x', 11), o.x]; },
  destructure: function (o) { var { x, [K]: y } = o; return [x, y]; }
};

// Makes `make()` warm at the site of every operation between other shapes,
// changes the world with `change`, and does the operation on an old and on
// a new object.
function warm(name, make, change, undo) {
  var lines = [];
  for (var op in ops) {
    // A new site for each case: the entries come from this case alone.
    var f = new Function('K', 'return ' + ops[op])(K);
    var others = [{ x: function () { return 'o1'; } }, { a: 1, x: 2 }, Object.create({ x: 3 }), { b: 1 }, [1]];
    for (var i = 0; i < 4; i++) {
      attempt(function () { return f(make()); });
      for (var j = 0; j < i; j++) attempt(function () { return f(others[j]); });
    }
    var old = make();
    attempt(function () { return f(old); });
    old = make();
    var token = change(old);
    var now = attempt(function () { return f(old); });
    var fresh = attempt(function () { return f(make()); });
    var again = attempt(function () { return f(old); });
    if (undo) undo(token);
    var after = attempt(function () { return f(make()); });
    lines.push(op + ' ' + [now, fresh, again, after].join(' | '));
  }
  print(name + '\n  ' + lines.join('\n  '));
}

// --- What an entry depends on ---
(function () {
  var fn = function () { return 'fn'; };
  warm('delete', function () { return { x: fn, y: 1 }; }, function (o) { delete o.x; });
  warm('delete and add again', function () { return { x: fn, y: 1 }; }, function (o) { delete o.x; o.z = 1; o.x = 'new'; });
  warm('delete another key', function () { return { w: 0, x: fn, y: 1 }; }, function (o) { delete o.w; });
  warm('an accessor in place of the value', function () { return { x: fn }; }, function (o) {
    Object.defineProperty(o, 'x', { get: function () { return 'got ' + (this === o); }, configurable: true });
  });
  warm('an accessor with a setter', function () { return { x: 1 }; }, function (o) {
    var kept = 'kept';
    Object.defineProperty(o, 'x', { get: function () { return kept; }, set: function (v) { kept = 'set ' + v; } });
  });
  warm('read-only', function () { return { x: 1 }; }, function (o) { Object.defineProperty(o, 'x', { writable: false }); });
  warm('not enumerable', function () { return { x: 1 }; }, function (o) { Object.defineProperty(o, 'x', { enumerable: false }); });
  warm('frozen', function () { return { x: 1, y: 2 }; }, function (o) { Object.freeze(o); });
  warm('frozen without the key', function () { return { y: 2 }; }, function (o) { Object.freeze(o); });
  warm('sealed', function () { return { x: 1 }; }, function (o) { Object.seal(o); });
  warm('not extensible', function () { return { y: 1 }; }, function (o) { Object.preventExtensions(o); });
  warm('another prototype', function () { return { y: 1 }; }, function (o) { Object.setPrototypeOf(o, { x: 'from proto' }); });
  warm('null prototype', function () { return Object.create({ x: fn }); }, function (o) { Object.setPrototypeOf(o, null); });
  warm('a proxy as the prototype', function () { return { y: 1 }; }, function (o) {
    Object.setPrototypeOf(o, new Proxy({}, { get: function (t, k) { return 'trap ' + String(k); }, has: function () { return true; } }));
  });
})();
(function () {
  var P, make = function () { var o = Object.create(P); o.own = 1; return o; };
  P = {};
  warm('the prototype gets the key later', make, function () { P.x = function () { return 'late'; }; }, function () { delete P.x; });
  P = { x: function () { return 'P'; } };
  warm('the prototype loses the key', make, function () { var x = P.x; delete P.x; return x; }, function (x) { P.x = x; });
  P = { x: function () { return 'P'; } };
  warm('the value of the prototype changes', make, function () { var x = P.x; P.x = 'changed'; return x; }, function (x) { P.x = x; });
  P = Object.create({ x: 'far' });
  warm('a nearer prototype shadows', make, function () { P.x = 'near'; }, function () { delete P.x; });
  P = {};
  warm('a setter on the prototype', make, function () {
    Object.defineProperty(P, 'x', { set: function (v) { this.seen = v; }, get: function () { return 'seen ' + this.seen; }, configurable: true });
  }, function () { delete P.x; });
  P = {};
  warm('a read-only key on the prototype', make, function () {
    Object.defineProperty(P, 'x', { value: 'ro', writable: false, configurable: true });
  }, function () { delete P.x; });
  P = { x: 1 };
  warm('the prototype is frozen', make, function () { Object.freeze(P); });
  P = { a: 1, x: 'dict' }; delete P.a;
  warm('a prototype in dictionary mode gets a key', make, function () { P.y = 1; P.x = 'changed'; });
  P = { a: 1 }; delete P.a;
  warm('a prototype in dictionary mode gets this key', make, function () { P.x = 'there'; }, function () { delete P.x; });
  P = Object.create({ x: 'old chain' }); P.a = 1; delete P.a;
  warm('the prototype of a prototype in dictionary mode', make, function () {
    var old = Object.getPrototypeOf(P); Object.setPrototypeOf(P, { x: 'new chain' }); return old;
  }, function (old) { Object.setPrototypeOf(P, old); });
})();

// --- Objects in dictionary mode ---
(function () {
  var make = function () { var o = { q: 0, x: 'd', y: 1 }; delete o.q; return o; };
  warm('dictionary: nothing', make, function () {});
  warm('dictionary: delete', make, function (o) { delete o.x; });
  warm('dictionary: delete and add again', make, function (o) { delete o.x; o.w = 1; o.x = 'again'; });
  warm('dictionary: accessor', make, function (o) { Object.defineProperty(o, 'x', { get: function () { return 'g'; } }); });
  warm('dictionary: read-only', make, function (o) { Object.defineProperty(o, 'x', { writable: false }); });
  warm('dictionary: frozen', make, function (o) { Object.freeze(o); });
  warm('dictionary: compaction', make, function (o) {
    for (var i = 0; i < 40; i++) o['k' + i] = i;
    for (i = 0; i < 40; i++) delete o['k' + i];
  });
  warm('dictionary without the key: add', function () { var o = make(); delete o.x; return o; }, function (o) { o.x = 'added'; });
  warm('dictionary without the key: prototype', function () { var o = make(); delete o.x; return o; },
    function (o) { Object.setPrototypeOf(o, { x: 'from proto' }); });
  // One object whose keys come and go at warm sites.
  var d = { a: 1, b: 2, c: 3 }, log = [];
  delete d.a;
  for (var i = 0; i < 30; i++) {
    if (i % 3 === 0) d.a = i; else if (i % 3 === 1) delete d.a;
    if (i % 7 === 0) delete d.b; else d.b = -i;
    log.push(d.a, d.b, d.c, 'a' in d, d['b'], Object.keys(d).join(''));
  }
  print(show(log));
})();

// --- One site, two to many shapes ---
(function () {
  var log = [];
  for (var count = 2; count <= 5; count++) {
    var shapes = [];
    for (var s = 0; s < count; s++) { var o = {}; for (var j = 0; j < s; j++) o['p' + j] = j; o.v = 's' + s; o.m = function () { return this.v; }; shapes.push(o); }
    var text = '';
    for (var i = 0; i < count * 3; i++) { var t = shapes[i % count]; t.v += i; t.n = i; text += t.v + t.m() + t.n + ('v' in t) + t.gone + ' '; }
    log.push(text);
  }
  print(log.join('\n'));
  var many = [], sum = 0;
  for (i = 0; i < 3000; i++) { var m = { ['u' + i]: i, v: i }; if (i % 5 === 0) Object.setPrototypeOf(m, { w: 1 }); many.push(m); }
  for (var r = 0; r < 3; r++) for (i = 0; i < many.length; i++) { sum += many[i].v + (many[i].w || 0); many[i].v++; if (r === 0) many[i].t = r; else sum += many[i].t; }
  print(sum);
})();

// --- Computed keys of all kinds at one site ---
(function () {
  var sym = Symbol('s'), o = { a: 1, 1: 'one', '-1': 'minus', '01': 'zero one', null: 'n', undefined: 'u', true: 't', 1.5: 'f', [sym]: 'sym' };
  var keys = ['a', 1, '1', -1, '-1', '01', null, undefined, true, 1.5, '1.5', sym, 'missing', { toString: function () { return 'a'; } }, ['a'], 1e21, -0, NaN];
  var read = function (o, k) { return o[k]; }, write = function (o, k, v) { o[k] = v; return o[k]; }, has = function (o, k) { return k in o; };
  for (var i = 0; i < 2; i++) print(show(keys.map(function (k) { return [read(o, k), has(o, k)]; })));
  print(show(keys.map(function (k, i) { return write(o, k, i); })), show(o));
  // Keys that are made anew each time.
  var made = {};
  for (i = 0; i < 20; i++) { made['k' + (i % 7)] = (made['k' + (i % 7)] || 0) + i; }
  print(show(made));
  var order = [];
  var p = { toString: function () { order.push('key'); return 'a'; } };
  attempt(function () { null[p]; }); attempt(function () { undefined[p] = order.push('value'); }); attempt(function () { p in 5; });
  o[p] = order.push('v');
  print(show(order), attempt(function () { return 'a' in 'abc'; }), attempt(function () { return sym in 5; }), attempt(function () { undefined.foo = 1; }));
})();

// --- `length`, strings, arrays, functions and typed arrays at one site ---
(function () {
  var len = function (v) { return v.length; }, key = function (v, k) { return v[k]; }, setLen = function (v, n) { v.length = n; return v.length; };
  var things = ['abc', [1, 2], { length: 'own' }, function (a, b) {}, new Uint8Array(3), new String('xy'), Object.create([1, 2, 3]), 5, (function () { return arguments; })(1, 2)];
  for (var i = 0; i < 2; i++) print(show(things.map(len)), show(things.map(function (t) { return key(t, 'length'); })), show(things.map(function (t) { return 'x' + key(t, 1); })));
  print(show([[1, 2, 3], { length: 1 }, { set length(v) { this.l = v; }, get length() { return 'l' + this.l; } }].map(function (v) { return setLen(v, 1); })));
  print(attempt(function () { 'use strict'; 'abc'.length = 1; }), attempt(function () { 'use strict'; (function f(a) {}).length = 3; }));
})();

// --- `instanceof` ---
(function () {
  function A() {} function B() {} B.prototype = Object.create(A.prototype);
  var isA = function (o) { return o instanceof A; }, is = function (o, C) { return o instanceof C; };
  var b = new B, a = new A;
  print(isA(a), isA(b), isA({}), isA(5), isA(Object.create(null)), is([], Array), is([], Object), is(b, B), is(a, B));
  var old = A.prototype; A.prototype = {};
  print(isA(a), isA(b), isA(new A), isA(Object.create(A.prototype)));
  A.prototype = old;
  print(isA(a), isA(b));
  var bound = A.bind(null);
  print(is(a, bound), is(a, { [Symbol.hasInstance]: function (v) { return 'yes'; } }), attempt(function () { return is(a, {}); }), attempt(function () { return is(a, 5); }), attempt(function () { return is(a, function () {}.bind()); }), attempt(function () { return is(a, () => 1); }), attempt(function () { return is(5, () => 1); }));
  Object.defineProperty(A, Symbol.hasInstance, { value: function () { return true; } });
  print(isA(5), isA({}));
  Object.setPrototypeOf(b, null);
  print(is(b, B), is(b, Object));
})();

// --- Setters, getters and `super` through warm entries ---
(function () {
  var log = [];
  class Base { get x() { return 'bx' + this.v; } set x(v) { this.v = v; } m() { return 'bm'; } }
  class Derived extends Base { m() { return super.m() + super.x; } set y(v) { super.x = v; } }
  var run = function (o) { o.x = 1; o.y = 2; return o.x + o.m(); };
  var objects = [new Derived, new Base, Object.create(new Derived), new Derived];
  objects[3].extra = 1;
  for (var i = 0; i < 3; i++) for (var o of objects) log.push(attempt(function () { return run(o); }));
  Base.prototype.m = function () { return 'changed'; };
  for (o of objects) log.push(run(o));
  Object.defineProperty(Base.prototype, 'x', { value: 'plain', writable: true });
  for (o of objects) log.push(run(o), Object.keys(o).join());
  print(show(log));
  // A setter changes the object that is written.
  var target = { set s(v) { delete this.t; this.t = v; Object.defineProperty(this, 's', { value: 'gone', writable: true }); } };
  var write = function (o, v) { o.s = v; return o.s + o.t; };
  print(write(target, 1), write(target, 2), write({ s: 1 }, 3));
})();

// --- Shapes that die and come again ---
(function () {
  var f = function (o) { return o.zz; }, out = [];
  for (var round = 0; round < 6; round++) {
    var o = {}; for (var i = 0; i < 5; i++) o['r' + round + i] = i; o.zz = round;
    out.push(f(o), f({ zz: 'lit' }), f({}));
    o = null; if (typeof gc === 'function') gc();
  }
  print(show(out));
})();
