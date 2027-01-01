// The ways of a call: script functions, methods, accessors, constructors,
// `call`, `apply`, bound functions, leaf natives and the callbacks of
// natives. The expected text comes from Node.js 26.
var show = function (v) {
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  if (Array.isArray(v)) { var r = []; for (var i = 0; i < v.length; i++) r.push(i in v ? show(v[i]) : '<hole>'); return '[' + r.join() + ']'; }
  if (typeof v === 'string') return "'" + v + "'";
  if (typeof v === 'object' && v !== null) return '{' + Object.keys(v).map(function (k) { return k + ':' + show(v[k]); }).join() + '}';
  return String(v);
};
var attempt = function (name, f) {
  var text;
  try { text = show(f()); } catch (e) { text = e instanceof Error ? e.name + ': ' + e.message : 'threw ' + show(e); }
  print(name + ' -> ' + text);
};
// The frames of a stack text that are functions of this file.
var frames = function (e) {
  return e.stack.split('\n').slice(1).map(function (l) { var m = /at (?:new |async )?([\w.]+) \(/.exec(l); return m ? m[1] : null; })
    .filter(function (n) { return n && /F\d+$/.test(n); }).join(' < ');
};

// --- A site whose callee changes ---
(function () {
  function one(a) { return 'one ' + a; }
  function two(a, b, c) { return 'two ' + a + b + c; }
  function rest() { 'use strict'; return 'args ' + arguments.length + (this === undefined); }
  class K { constructor(a) { this.a = a; } }
  var callees = [one, one, two, one, rest, Math.floor, one, Math.max, two.bind(null, 7), one.bind(1, 2, 3),
    function* () { yield 1; }, async function () {}, K, 5, undefined, { }, String, one];
  for (var i = 0; i < callees.length; i++) {
    attempt('site ' + i, function () {
      var f = callees[i], r = f(i, 1);
      return typeof r === 'object' ? Object.prototype.toString.call(r) : r;
    });
  }
  var p = { m: one };
  var texts = [];
  for (i = 0; i < 6; i++) { if (i === 3) p.m = function () { return this === p; }; if (i === 4) p = { m: two, other: 1 }; if (i === 5) p.m = Math.abs; texts.push(p.m(-i)); }
  print(show(texts));
  // The arguments replace the function while they are evaluated.
  var g = one, log = [];
  for (i = 0; i < 3; i++) log.push(g((g = two, i)));
  print(show(log));
})();

// --- Arguments, parameters and `this` ---
(function () {
  function four(a, b, c, d) { var e; return [a, b, c, d, e]; }
  function none() { var x; return x; }
  function keep(a) { return [a, arguments.length, arguments[0], arguments[1], arguments[2]]; }
  function mapped(a, b) { arguments[0] = 'x'; b = 'y'; return [a, b, arguments[0], arguments[1], arguments.length]; }
  function strict(a) { 'use strict'; arguments[0] = 1; return [a, arguments.length, typeof this]; }
  function rest0() { return 0; }
  function rest1(a) { var r = Array.prototype.slice.call(arguments, 1); return r; }
  var rest2 = function (a, ...r) { r.push(a); return r; };
  var rest3 = (...r) => r;
  var dflt = function (a = 1, b = a + 1, c) { return [a, b, c, arguments.length]; };
  var deep = function (n) { return n === 0 ? [arguments.length] : (deep(n - 1, n, n), [n, arguments.length, arguments[1], arguments[2]]); };
  for (var i = 0; i < 2; i++) {
    print(show([four(), four(1), four(1, 2, 3, 4, 5, 6), none(1, 2, 3), keep(), keep(1), keep(1, 2, 3)]));
    print(show([mapped(), mapped(1), mapped(1, 2), mapped(1, 2, 3), strict(), strict(5), strict(5, 6)]));
    print(show([rest0(1), rest1(), rest1(1), rest1(1, 2, 3), rest2(), rest2(1), rest2(1, 2), rest2(1, 2, 3)]));
    print(show([rest3(), rest3(1), rest3(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11), rest3(undefined, null)]));
    print(show([dflt(), dflt(5), dflt(undefined, 3), dflt(1, undefined, 2, 4), deep(3, 1), deep(2)]));
  }
  // The registers of a call hold nothing of the call before.
  function dirty(a, b, c) { var x = 'dirty', y = x + a, z = [y]; return z; }
  function clean(a, b, c) { var x, y, z; return [a, b, c, x, y, z]; }
  dirty(1, 2, 3); print(show(clean())); dirty(1, 2, 3); print(show(clean(4)));
  function sloppy() { return this === globalThis ? 'global' : typeof this + ' ' + String(this); }
  function strictThis() { 'use strict'; return typeof this + ' ' + String(this); }
  var o = { toString: function () { return 'o'; }, sloppy: sloppy, strictThis: strictThis };
  Number.prototype.sloppyN = sloppy; Number.prototype.strictN = strictThis;
  String.prototype.sloppyN = sloppy;
  for (i = 0; i < 2; i++) {
    print(show([sloppy(), strictThis(), o.sloppy(), o.strictThis(), (5).sloppyN(), (5).strictN(), 'abc'.sloppyN()]));
    print(show([null, undefined, 1, 'a', true, o].map(function (t) { return sloppy.call(t) + '/' + strictThis.call(t) + '/' + sloppy.apply(t) + '/' + sloppy.bind(t)(); })));
  }
  delete Number.prototype.sloppyN; delete Number.prototype.strictN; delete String.prototype.sloppyN;
})();

// --- `call`, `apply` and bound functions ---
(function () {
  function f(a, b) { 'use strict'; return [this, a, b, arguments.length]; }
  var call = Function.prototype.call;
  for (var i = 0; i < 2; i++) {
    print(show([f.call(), f.call(1), f.call(1, 2), f.call(1, 2, 3, 4)]));
    print(show([call.call(f, 1, 2), call.call(call, f, 1, 2, 3), call.call(call, call, f, 1, 2), call.apply(f, [1, 2, 3])]));
    print(show([f.apply(1), f.apply(1, null), f.apply(1, [2, 3]), f.apply(1, [2, , 3, 4]), f.apply(1, { length: 2, 1: 'x' })]));
    print(show((function () { return [f.apply(this, arguments), f.apply(1, [].slice.call(arguments, 1))]; }).call(9, 7, 8)));
    print(show((function (a) { a = 'mapped'; return f.apply(1, arguments); })(7, 8)));
    print(show([f.bind()(), f.bind(1)(2), f.bind(1, 2)(3), f.bind(1, 2, 3)(4), f.bind(1).bind(5, 6)(7), call.bind(f)(1, 2), call.bind(f, 1)(2, 3)]));
    print(show([Math.max.call(null, 1, 3, 2), [].slice.call([1, 2, 3], 1), ({}).hasOwnProperty.call({ a: 1 }, 'a'), Math.max.apply(null, [4, 9, 2]), Math.floor.bind(null, 2.5)()]));
    print(show([1, 2, 3].map(Function.prototype.call, function (x) { return this * 2; })));
  }
  attempt('call of undefined', function () { try { call.call(undefined, 1); } catch (e) { return e instanceof TypeError; } });
  attempt('call of an object', function () { return call.call({}, 1); });
  attempt('call of a class', function () { class Q {} return Q.call({}, 1); });
  attempt('call of a class without this', function () { class Q {} return Q.call(); });
  attempt('bound class', function () { class Q { constructor(a, b) { this.s = a + b; } } var B = Q.bind(null, 1); return [new B(2), new B(5) instanceof Q]; });
  attempt('bound class without new', function () { class Q {} return Q.bind()(); });
  attempt('apply with a number', function () { return f.apply(1, 5); });
  var getter = { get length() { return 2; }, get 0() { return 'g0'; }, get 1() { throw new Error('g1'); } };
  attempt('apply with getters', function () { return f.apply(1, getter); });
  var args = [1, 2, 3]; args.length = 5;
  Array.prototype[3] = 'proto'; attempt('apply with a hole', function () { return f.apply(0, args).concat(rest.apply(0, args)); }); delete Array.prototype[3];
  function rest() { return [].join.call(arguments, '|'); }
})();

// --- Accessors ---
(function () {
  var log = [];
  class A {
    constructor() { this.v = 1; }
    get plain() { return this.v; } set plain(v) { this.v = v * 2; return 99; }
    get args() { return arguments.length; }
    set args(r) { log.push(arguments.length, r); }
    get thrower() { throw new TypeError('get ' + this.v); } set thrower(v) { throw new TypeError('set ' + v); }
    static get s() { return this === A; }
  }
  var a = new A(), sum = 0, i;
  for (i = 0; i < 5; i++) { a.plain = i; sum += a.plain; a.args = i; sum += a.args; }
  print(sum, show(log), (a.plain = 7), a.v, A.s);
  attempt('getter that throws', function () { for (var i = 0; i < 3; i++) { try { a.thrower; } catch (e) { if (i === 2) throw e; } } });
  attempt('setter that throws', function () { for (var i = 0; i < 3; i++) { try { a.thrower = i; } catch (e) { if (i === 2) throw e; } } });
  var o = {};
  Object.defineProperty(o, 'x', { get: Math.random.bind(), set: function (v) { 'use strict'; this.y = v; }, configurable: true });
  for (i = 0; i < 3; i++) { o.x = i; if (!(o.x < 1)) print('no'); }
  print(show(o.y));
  Object.defineProperty(o, 'x', { get: function () { return 'changed'; } });
  for (i = 0; i < 2; i++) print(o.x);
  Object.defineProperty(Number.prototype, 'me', { get: function () { 'use strict'; return typeof this; }, configurable: true });
  Object.defineProperty(Number.prototype, 'sloppy', { get: function () { return typeof this; }, configurable: true });
  for (i = 0; i < 2; i++) print((5).me, (5).sloppy);
  delete Number.prototype.me; delete Number.prototype.sloppy;
  var gen = { get g() { return (function* () { yield 1; yield 2; })(); } };
  for (i = 0; i < 2; i++) print(show([...gen.g]));
})();

// --- Constructors ---
(function () {
  function P(a) { this.a = a; } P.prototype.p = 1;
  function ReturnsObject() { this.a = 1; return { other: 1 }; }
  function ReturnsNumber() { this.a = 1; return 5; }
  function NoProto() {} NoProto.prototype = 5;
  function Args() { this.n = arguments.length; this.t = new.target === Args; }
  function Rest(...r) { this.r = r; }
  class B { constructor(a, b) { this.a = a; this.b = b; } who() { return 'B'; } }
  class D extends B { constructor(a) { super(a, 2); this.c = 3; } who() { return 'D' + super.who(); } }
  class E extends D {}
  class F extends B { constructor(...r) { super(...r); } }
  class NoSuper extends B { constructor() { } }
  class Late extends B { constructor() { this.x = 1; super(); } }
  class Twice extends B { constructor() { super(); super(); } }
  class Obj extends B { constructor() { return { o: 1 }; } }
  class Num extends B { constructor() { super(1); return 5; } }
  class Fields extends B { z = 9; #q = 1; q() { return this.#q; } }
  class Arr extends Array { sum() { return this.reduce(function (a, b) { return a + b; }, 0); } }
  for (var i = 0; i < 3; i++) {
    print(show([new P(1), new P, new P(1).p, new ReturnsObject, new ReturnsNumber, Object.getPrototypeOf(new NoProto) === Object.prototype, new Args(1, 2, 3), new Rest(1, 2)]));
    print(show([new B(1), new D(1), new D(1).who(), new E(4), new F(5, 6, 7), new Obj, new Fields(1, 2), new Fields().q(), new Arr(1, 2, 3).sum()]));
    if (i === 1) { P.prototype = { p: 'new' }; }
  }
  print(Object.getPrototypeOf(new P(1)) === P.prototype, new P(2).p);
  attempt('no super', function () { return new NoSuper; });
  attempt('this before super', function () { return new Late; });
  attempt('super twice', function () { return new Twice; });
  attempt('derived returns a number', function () { return new Num; });
  attempt('class without new', function () { return B(1); });
  attempt('new of an arrow', function () { return new (() => 1)(); });
  attempt('new of a method', function () { var o = { m() {} }; return new o.m(); });
  attempt('new of Math.max', function () { return new Math.max(1); });
  attempt('Reflect.construct', function () { var r = Reflect.construct(P, [3], D); return [r, r instanceof D, r instanceof P]; });
  attempt('new of a bound function', function () { var Q = P.bind(5, 6); var q = new Q(7); return [q, q instanceof P]; });
  attempt('new of a proxy', function () { var Q = new Proxy(P, {}); return [new Q(8), new Q(8) instanceof P]; });
  attempt('prototype getter', function () { var n = 0, T = function () {}.bind(); Object.defineProperty(T, 'prototype', { get: function () { n++; return Array.prototype; } }); return [Reflect.construct(P, [1], T) instanceof Array, n]; });
  attempt('constructor that throws', function () { function T(a) { this.a = a; if (a === 2) throw new Error('T' + a); } for (var i = 0; i < 4; i++) new T(i); });
})();

// --- Leaf natives: each case that they have, and those that they leave ---
(function () {
  var big = { valueOf: function () { return 2.7; } };
  var values = [0, -0, 1, -1, 2.5, -2.5, 0.49999999999999994, -0.2, NaN, Infinity, -Infinity, 2147483647, -2147483648, 4294967296.5, 1e300, '3', 'x', null, undefined, true, big];
  var unary = ['abs', 'ceil', 'floor', 'round', 'trunc', 'sign', 'sqrt', 'clz32', 'fround'];
  for (var u of unary) print(u, show(values.map(function (v) { var r = Math[u](v), s = Math[u].call(null, v); if (!Object.is(r, s)) print('differs', u, v); return r; })), show(Math[u]()));
  for (u of ['imul', 'max', 'min', 'pow']) for (var x of [0, -0, 3, -2.5, NaN, '4']) print(u, show(x), show(values.map(function (v) { return Math[u](x, v); })), show([Math[u](x), Math[u](), Math[u](1, 2, x)]));
  print(show([Math.atan2(1, 1) === Math.PI / 4, Math.cos(0), Math.sin(0), Math.exp(0), Math.log(1), Math.tan(-0), Math.log2(8), Math.log10(1000), Math.cbrt(27)]));
  attempt('Math.abs(1n)', function () { return Math.abs(1n); });
  attempt('Math.max(1, Symbol())', function () { return Math.max(1, Symbol()); });
  var text = 'aé\u4e2d\u{1F600}z', rope = text; for (var i = 0; i < 40; i++) rope += 'b' + i;
  for (var s of [text, rope, '', new String('ab'), 12, true]) for (var m of ['charAt', 'charCodeAt', 'codePointAt'])
    print(m, show([0, 1, 2, 3, 4, 5, -1, 1.9, NaN, '1', undefined, 1e9, Infinity].map(function (k) { return String.prototype[m].call(s, k); })), show(String.prototype[m].call(s)));
  attempt('charAt of null', function () { return ''.charAt.call(null, 0); });
  attempt('charCodeAt(Symbol)', function () { return 'a'.charCodeAt(Symbol()); });
  print(show([String.fromCharCode(), String.fromCharCode(65), String.fromCharCode(233), String.fromCharCode(0x4e2d), String.fromCharCode(65, 66), String.fromCharCode(65601), String.fromCharCode(-65471), String.fromCharCode('67'), String.fromCharCode(NaN) === '\0']));
  var a = [], frozen = Object.freeze([1]), ro = Object.defineProperty([1, 2], 'length', { writable: false }), holes = [1, , 3], like = { length: 2 };
  print(show([a.push(), a.push(1), a.push(2, 3), a, a.pop(), a.pop(), a.pop(), a.pop(), a]));
  print(show([holes.push(4), holes, holes.pop(), holes.pop(), holes.pop(), holes, [].push.call(like, 'x'), like, [].pop.call(like), like]));
  attempt('push to a frozen array', function () { return frozen.push(2); });
  attempt('pop of a frozen array', function () { return frozen.pop(); });
  attempt('push to a fixed length', function () { return ro.push(3); });
  attempt('pop of a fixed length', function () { return ro.pop(); });
  Object.defineProperty(Array.prototype, 2, { set: function (v) { log.push('set ' + v); }, get: function () { return 'got'; }, configurable: true });
  var log = []; var q = [1, 2]; print(show([q.push('z'), q.length, log])); q = [1, 2, , ]; print(show([q.pop(), q.length])); delete Array.prototype[2];
  print(show([[], {}, 1, 'a', undefined, new Proxy([], {}), new Proxy({}, {}), Array.prototype, new Uint8Array(1)].map(function (v) { return Array.isArray(v); })), Array.isArray());
  var map = new Map, set = new Set, long = 'k'.repeat(200), rope2 = 'r' + text + text.length, keys = [0, -0, 1, 1.5, NaN, 'a', long, rope2, 'r' + text + '6', null, undefined, true, a, map, 1n, Symbol.iterator];
  for (var k of keys) { if (map.set(k, typeof k) !== map || set.add(k) !== set) print('no'); }
  print(map.size, set.size, show(keys.map(function (k) { return [map.get(k), map.has(k), set.has(k)]; })));
  print(show([map.get('none'), map.has(2), set.has('b'), map.get(), map.delete(1), map.delete(1), set.delete(long), set.delete(long), map.has(1), set.has(long), 1 / [...map.keys()][0]]));
  for (var f of [map.get, map.set, map.has, map.delete, set.add, set.has, set.delete]) attempt(f.name + ' of a wrong receiver', function () { return f.call(f.length === 2 || f === map.get ? set : map, 1); });
  var weak = new WeakMap([[a, 1], [map, undefined]]);
  print(show([weak.get(a), weak.get(map), weak.has(map), weak.get({}), weak.has(set), weak.get(1), weak.has('a'), weak.get()]));
  attempt('weak get of a Map', function () { return weak.get.call(map, a); });
  for (f of [Number.isFinite, Number.isInteger, Number.isNaN, Number.isSafeInteger, isFinite, isNaN]) print(f.name, show(values.concat([2 ** 53, 2 ** 53 - 1]).map(function (v) { return f(v); })), f());
})();

// --- Callbacks: what a native does with the results, and changes of the array ---
(function () {
  var methods = ['forEach', 'map', 'filter', 'some', 'every', 'find', 'findIndex', 'findLast', 'findLastIndex', 'reduce', 'reduceRight', 'flatMap'];
  var truthy = [true, false, 0, 1, -0, NaN, '', 'a', null, undefined, {}, [], 0n, 1n, 0.5];
  methods.forEach(function (m) {
    var calls = 0;
    print(m, show(truthy.map(function (r) { calls = 0; return [[1, 2, 3][m](function () { calls++; return r; }), calls]; })));
  });
  var changes = {
    none: function () {},
    push: function (a, i) { a.push('new' + i); },
    pop: function (a) { a.pop(); },
    shift: function (a) { a.shift(); },
    cut: function (a) { a.length = 2; },
    'delete': function (a, i) { delete a[i + 1]; },
    later: function (a, i) { if (i + 1 < a.length) a[i + 1] = 'set' + i; },
    accessor: function (a, i) { if (i === 1) Object.defineProperty(a, 3, { get: function () { return 'getter'; }, configurable: true }); },
    sparse: function (a, i) { if (i === 1) a[5000000] = 'far'; if (i === 2) a.length = 4; },
  };
  for (var name in changes) methods.forEach(function (m) {
    var array = ['a', 'b', 'c', 'd', 'e'], seen = [];
    var result = m.startsWith('reduce')
      ? array[m](function (acc, v, i, o) { seen.push(v, i, o === array); changes[name](array, i); return acc + v; }, '#')
      : array[m](function (v, i, o) { seen.push(v, i, o === array); changes[name](array, i); return m.startsWith('find') || m === 'some' ? false : v; });
    print(name, m, show(seen), show(result === undefined ? null : result), array.length);
  });
  // The result array is the source, or changes during the loop.
  var source = [1, 2, 3], result;
  source.constructor = { [Symbol.species]: function () { return result = source; } };
  attempt('map into the source', function () { return [source.map(function (x, i) { source[2] = 'late'; return x + '!'; }), result === source]; });
  var target = []; source = [1, 2, 3, 4];
  source.constructor = { [Symbol.species]: function () { return target; } };
  attempt('filter with a changing target', function () { return [source.filter(function (x) { if (x === 3) target.length = 0; return true; }), target.length]; });
  attempt('map to a frozen target', function () { target = Object.freeze([]); return source.map(function (x) { return x; }); });
  // Kinds of callbacks.
  var K = [1, 2, 3];
  print(show([K.map(x => x * 2), K.map(Math.sqrt).map(Math.floor), K.map(String), K.map(function () { return arguments.length; }), K.map((...r) => r.length), K.map((a, b = 9, c, d, e) => [a, b, d, e]), K.map(function () { return this.v; }, { v: 'this' }), K.map(function () { return typeof this; }, 5), K.map(function () { 'use strict'; return typeof this; }, 5)]));
  print(show([K.map((function (a, b) { return [this, a, b]; }).bind('b', 'x')), K.map(Number.prototype.toFixed.call, Number.prototype.toFixed), [[1, 2], [3, 4]].map(([a, b]) => a + b), K.map(function f(x) { return x < 3 ? f(x + 1) : x; })]));
  print(show([K.map(x => () => x).map(f => f()), K.map(function (x) { var y = x; return function () { return y++ + x; }; }).map(f => f() + f())]));
  print(K.map(function* () {}).every(g => g[Symbol.toStringTag] === 'Generator'), K.map(async x => x).every(p => p instanceof Promise));
  attempt('class as a callback', function () { return K.map(class Z {}); });
  // Loops inside loops with the same callback.
  var nest = function (x, i, a) { return a.length > 1 ? a.slice(0, -1).map(nest) : x; };
  print(show(K.map(nest)));
  print(show([[3, 1, 2], [9, 8]].map(a => a.sort((a, b) => a - b).map(x => [x].reduce((s, x) => s + x, 1)))));
  // Exceptions.
  methods.concat('sort').forEach(function (m) {
    var n = 0;
    attempt(m + ' stops', function () { try { [1, 2, 3, 4].concat(m === 'sort' ? [0, 9] : [])[m](function (a, b) { if (++n === 3) throw new RangeError('third'); return m === 'sort' ? a - b : 0; }, 0); } finally { print(m, n); } });
    n = 0;
    attempt(m + ' goes on', function () { [1, 2, 3, 4][m](function (a, b) { try { if (++n === 2) throw 1; } catch (e) { n += 10; } return m === 'sort' ? a - b : 0; }, 0); return m === 'sort' || n; });
  });
})();

// --- Comparators ---
(function () {
  var base = [5, 3, 9, 1, 7, 3, 8, 2, 6, 4, 11, 10];
  var comparators = {
    numbers: (a, b) => a - b, down: (a, b) => b - a, doubles: (a, b) => (a - b) / 7, booleans: (a, b) => a > b,
    strings: (a, b) => String(a - b), objects: (a, b) => ({ valueOf: () => a - b }), nan: () => NaN, nothing: () => {}, nulls: () => null,
    zero: () => -0, always: () => -1, never: () => 1, big: (a, b) => BigInt(a - b), symbol: () => Symbol(),
  };
  for (var name in comparators) attempt('sort ' + name, function () { return base.slice().sort(comparators[name]); });
  for (name of ['numbers', 'strings', 'down']) attempt('toSorted ' + name, function () { return [base.toSorted(comparators[name]), base.length]; });
  attempt('sort with holes', function () { return [3, , undefined, 1, , 2].sort((a, b) => a - b); });
  attempt('sort changes the array', function () { var a = base.slice(), n = 0; a.sort((x, y) => { if (n++ === 3) { a.length = 0; a.push('gone'); } return x - y; }); return a; });
  attempt('sort by turns', function () { var n = 0; return base.slice().sort((a, b) => n++ % 2 ? a - b : String(a - b)); });
  attempt('typed sort', function () { return Array.from(new Int16Array(base).sort((a, b) => b - a)); });
  var long = Array.from({ length: 300 }, (_, i) => i * 7919 % 311), ok = long.slice().sort((a, b) => a - b);
  print(ok.every((x, i) => i === 0 || ok[i - 1] <= x), ok.length);
})();

// --- Typed arrays ---
(function () {
  var methods = ['forEach', 'map', 'filter', 'some', 'every', 'find', 'findIndex', 'findLast', 'findLastIndex'];
  for (var T of [Int8Array, Uint8ClampedArray, Uint32Array, Float32Array, Float64Array, BigInt64Array]) {
    var big = T === BigInt64Array, t = T.from(big ? [1n, 2n, 3n] : [1, 2, 200]), list = function (r) { return ArrayBuffer.isView(r) ? Array.from(r) : r; };
    print(T.name, show(methods.map(m => list(t[m]((x, i, o) => o === t && x > 1)))), show(list(t.map(x => big ? x * 2n : x * 1.5))), String(t.reduce((a, x) => a + x)), String(t.reduceRight((a, x) => a + String(x), '')));
    attempt(T.name + ' map to another kind', function () { return list(t.map(x => big ? 1 : 1n)); });
    attempt(T.name + ' map to objects', function () { return list(t.map(x => ({ valueOf: () => x }))); });
  }
  var buffer = new ArrayBuffer(8, { maxByteLength: 16 }), view = new Uint8Array(buffer), seen = [];
  view.forEach((x, i) => { seen.push(x); if (i === 2) buffer.resize(4); if (i === 6) buffer.resize(16); });
  print(show(seen), view.length);
  buffer.resize(8); print(show(Array.from(view.map((x, i) => { if (i === 1) buffer.resize(2); return i; }))));
  attempt('typed map throws', function () { return new Uint8Array(4).map((x, i) => { if (i === 2) throw 'two'; return i; }); });
})();

// --- Stack texts and uncaught positions through each way ---
(function () {
  var F0 = function () { throw new Error('x'); };
  function F1() { return F0(); }
  var o = { F2: function () { return F1(); }, get F3() { return F1(); }, set F4(v) { F1(); } };
  function F5() { this.a = 1; F1(); }
  class B6 { constructor() { F1(); } } class D6 extends B6 { constructor() { super(); } }
  function F7() { [1, 2].forEach(function F8(x) { if (x === 2) F1(); }); }
  function F9() { [3, 2, 1].sort(function F10(a, b) { F1(); }); }
  function F11() { return F1.call(null, 1); }
  function F12() { return F1.apply(null, [1]); }
  var F13 = F1.bind(null, 1), F14 = function () { return F13(); };
  function F15() { return [...(function* F16() { yield 1; F1(); })()]; }
  function F17() { 'ab'.replace(/b/, function F18() { F1(); }); }
  function F19(...r) { return F1(...r); }
  function F20() { return F19(1, 2); }
  var ways = [F1, function () { o.F2(); }, function () { o.F3; }, function () { o.F4 = 1; }, function () { new F5(); }, function () { new D6(); }, F7, F9, F11, F12, F14, F15, F17, F20];
  for (var round = 0; round < 2; round++) ways.forEach(function (way, i) { try { way(); print('no'); } catch (e) { print(i, frames(e)); } });
})();
