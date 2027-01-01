// New objects: functions and their lazy `prototype`, instances whose size
// the constructor has learned, literals, arrays that grow and shrink,
// copies of objects, and strings. The expected text comes from Node.js 26.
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
var desc = function (o, k) {
  var d = Object.getOwnPropertyDescriptor(o, k);
  return d && ('value' in d ? typeof d.value + (d.writable ? ' w' : ' -') : 'accessor') + (d.enumerable ? 'e' : '-') + (d.configurable ? 'c' : '-');
};

// --- The `prototype` of functions ---
(function () {
  var kinds = {
    f: () => function () {}, named: () => function n(a, b) {}, arrow: () => (a) => a, method: () => ({ m() {} }).m, get: () => Object.getOwnPropertyDescriptor({ get g() { return 1; } }, 'g').get,
    async: () => async function () {}, asyncArrow: () => async () => 1, gen: () => function* g() {}, asyncGen: () => async function* () {}, cls: () => class C { static s() {} }, der: () => class extends Array {}, made: () => new Function('a', 'return a'),
    bound: () => function () {}.bind()
  };
  for (var k in kinds) {
    var make = kinds[k];
    print(k, show(Reflect.ownKeys(make())), desc(make(), 'prototype'), 'prototype' in make(), desc(make(), 'name'), desc(make(), 'length'), make().hasOwnProperty('prototype'),
      make().prototype && show(Reflect.ownKeys(make().prototype)), (function () { var f = make(); return f.prototype && f.prototype === f.prototype && f.prototype.constructor === f; })());
  }
  // The first touch is each kind of operation.
  var f = function () {};
  var touches = {
    get: f => f.prototype.constructor === f, desc: f => Object.getOwnPropertyDescriptor(f, 'prototype').value.constructor === f,
    set: f => { f.prototype = 5; return [f.prototype, new f().constructor === Object, desc(f, 'prototype')]; },
    setObject: f => { var p = { q: 1 }; f.prototype = p; return [new f().q, f.prototype === p]; },
    del: f => attempt(() => { 'use strict'; delete f.prototype; }), freeze: f => { Object.freeze(f); return [Object.isFrozen(f), f.prototype.constructor === f, desc(f, 'prototype')]; },
    seal: f => { Object.seal(f); return [desc(f, 'prototype'), f.prototype.constructor === f]; },
    define: f => { Object.defineProperty(f, 'prototype', { writable: false }); return [desc(f, 'prototype'), f.prototype.constructor === f]; },
    defineValue: f => { Object.defineProperty(f, 'prototype', { value: 7 }); return f.prototype; },
    defineGetter: f => attempt(() => Object.defineProperty(f, 'prototype', { get() { return 1; } })),
    defineEnum: f => attempt(() => Object.defineProperty(f, 'prototype', { enumerable: true })),
    instance: f => { var a = new f, b = new f; return [Object.getPrototypeOf(a) === f.prototype, Object.getPrototypeOf(a) === Object.getPrototypeOf(b), a instanceof f, a.constructor === f]; },
    of: f => [({}) instanceof f, f.prototype.constructor === f], reflect: f => Object.getPrototypeOf(Reflect.construct(Object, [], f)) === f.prototype,
    extend: f => { class D extends f {} return Object.getPrototypeOf(D.prototype) === f.prototype; },
    inherit: f => { var o = Object.create(f); return [o.prototype === f.prototype, 'prototype' in o, attempt(() => { 'use strict'; o.prototype = 3; return o.prototype; }), f.prototype.constructor === f]; },
    spread: f => show({ ...f }), assign: f => show(Object.assign({}, f)), entries: f => Object.entries(Object.getOwnPropertyDescriptors(f)).map(([k, d]) => k + (typeof d.value)).join(),
    key: f => f['proto' + 'type'] === f.prototype, call: f => f.prototype.toString(), proxy: f => { var p = new Proxy(f, {}); return [p.prototype === f.prototype, new p() instanceof f]; },
    keys: f => { f.extra = 1; delete f.extra; return [Reflect.ownKeys(f), f.prototype.constructor === f]; },
    forIn: f => { var l = []; f.z = 1; for (var k in f) l.push(k); return [l, desc(f, 'prototype')]; }
  };
  for (k in touches) print(k, attempt(() => touches[k](function () {})), attempt(() => touches[k](function () {})));
  // Functions of a loop do not share their prototype objects.
  var fs = []; for (var i = 0; i < 3; i++) fs.push(function () {});
  fs[0].prototype.p = 1;
  print(new fs[0]().p, new fs[1]().p, fs[0].prototype === fs[1].prototype);
})();

// --- Instances ---
(function () {
  function P(n) { this.a = 1; for (var i = 0; i < n; i++) this['k' + i] = i; if (n === 2) return; if (n === 3) return { other: n }; }
  for (var i = 0; i < 9; i++) { var p = new P(i % 5); p.late = i; print(show(p)); }
  function Big() { for (var i = 0; i < 200; i++) this['b' + i] = i; }
  for (i = 0; i < 6; i++) { var b = new Big; b.last = i; print(Object.keys(b).length, b.b0, b.b199, b.last); }
  class A { f1 = 1; #p = 2; constructor(x) { this.x = x; } get p() { return this.#p; } static make(x) { return new this(x); } }
  class B extends A { f2 = this.x; constructor(x) { super(x); this.y = x; } }
  class E extends Array { constructor() { super(3); this.e = 1; } }
  for (i = 0; i < 6; i++) print(show(new A(i)), show(new B(i)), new B(i).p, show(A.make(i)), show(new E), new E().length);
  function T() { if (!new.target) return new T; this.t = new.target === T; }
  for (i = 0; i < 6; i++) print(show(T()), show(Reflect.construct(T, [], Object)));
  function Throws(i) { this.a = i; if (i % 2) throw this; }
  for (i = 0; i < 6; i++) print(attempt(function () { return new Throws(i); }));
})();

// --- Object literals, spread, rest and `Object.assign` ---
(function () {
  var sym = Symbol('s');
  var sources = {
    plain: () => ({ a: 1, b: 'x', c: null }), empty: () => ({}), index: () => ({ 2: 'two', a: 1, 1: 'one' }), symbols: () => ({ [sym]: 1, a: 2 }),
    getter: () => ({ a: 1, get b() { return this.a + 1; }, c: 3 }), hidden: () => Object.defineProperty({ a: 1, c: 2 }, 'b', { value: 3, enumerable: false }), readonly: () => Object.defineProperty({ a: 1 }, 'b', { value: 3, enumerable: true }),
    dictionary: () => { var o = { z: 1, a: 2, b: 3 }; delete o.z; return o; }, proto: () => Object.create({ inherited: 1 }, { a: { value: 1, enumerable: true } }), nul: () => Object.assign(Object.create(null), { a: 1, b: 2 }),
    array: () => [1, , 3], string: () => 'ab', number: () => 5, undef: () => undefined, func: () => Object.assign(function () {}, { a: 1 }), frozen: () => Object.freeze({ a: 1, b: 2 }),
    own: () => JSON.parse('{"__proto__": 5, "a": 1}'), cls: () => new (class { #priv = 1; a = 2; }), many: () => { var o = {}; for (var i = 0; i < 150; i++) o['m' + i] = i; return o; },
    proxy: () => new Proxy({ a: 1, b: 2 }, { get: (t, k) => 'p' + t[k] }), setterNames: () => ({ s: 1, a: 2, s2: 3 }), error: () => ({ a: 1, get b() { throw 'boom'; }, c: 3 })
  };
  for (var name in sources) {
    var make = sources[name];
    for (var i = 0; i < 2; i++) {
      var line = [attempt(() => ({ ...make() })), attempt(() => ({ z: 0, ...make(), a: 'after' })), attempt(() => ({ a: 'first', ...make(), ...make() })), attempt(() => { var { a, ...rest } = make(); return [a, rest]; }),
        attempt(() => Object.assign({}, make())), attempt(() => Object.assign({ a: 'old', q: 1 }, make(), { c: 9 })), attempt(() => Object.assign([7, 8, 9], make())),
        attempt(() => Object.assign({ set a(v) { this.seen = v; }, get a() { return 'acc'; } }, make())), attempt(() => Object.assign(Object.freeze({ b: 1 }), make())),
        attempt(() => Object.assign(Object.create({ set b(v) { this.fromSetter = v; } }), make())), attempt(() => { var o = make(); return Object.getPrototypeOf({ ...o }) === Object.prototype; })];
      if (name === 'many') line = line.map(l => l.length + l.slice(-20));
      if (i === 1 || line.join() !== last) print(name, line.join('\n    '));
      var last = line.join();
    }
  }
  // The copy is independent of the source, and grows like other objects.
  var from = { a: 1, b: 2 }, copy = { ...from }; copy.c = 3; copy.a = 5; delete copy.b; from.d = 4;
  print(show(from), show(copy), show({ ...copy, ...from }));
  // A setter of the target changes the source while it is copied.
  var src = { a: 1, b: 2, c: 3, d: 4 };
  print(show(Object.assign({ set b(v) { delete src.c; src.d = 'new'; src.e = 5; } }, src)), show(src));
  src = { a: 1, b: 2, c: 3 };
  print(show(Object.assign({ set b(v) { Object.defineProperty(src, 'c', { get() { return 'getter'; }, enumerable: true }); } }, src)));
  src = { a: 1, b: 2 };
  print(Object.assign(src, src) === src, show(Object.assign(new Proxy({}, { set(t, k, v) { t[k] = '<' + v + '>'; return true; } }), { a: 1, b: 2 })));
  var lit = { __proto__: { up: 1 }, a: 1, ['b' + 1]: 2, get c() { return 3; }, 'd e': 4, 5: 5, f() {} };
  print(show(lit.up), Object.keys(lit).join(), show({ a: 1, a: 2, get a() { return 3; } }.a), show({ a: 1, b: 2, a: 3 }));
})();

// --- Arrays ---
(function () {
  var out = [], a = [];
  for (var i = 0; i < 40; i++) { a[a.length] = i; if (i % 3 === 0) a.push(-i, i); if (i % 5 === 0) out.push(a.pop()); }
  print(show(a), show(out), a.length);
  print(show([, 1]), show([1, , 2, ,]), show([...'ab', ...[1, , 2]]), [1, , 2].indexOf(undefined), show([1, , 2].concat([, 3], 4, 'x', { length: 1 }, null)));
  var spreadable = { length: 2, 0: 'a', [Symbol.isConcatSpreadable]: true }, not = Object.assign([1, 2], { [Symbol.isConcatSpreadable]: false });
  print(show([].concat(spreadable)), [].concat(not).length, show([0].concat(1, [2, [3]], 'four', undefined, Symbol.iterator.description)), show([1].concat(Object.create([5, 6]))), [].concat(new Proxy([1, 2], {})).length, [].concat(function () {}, /x/, new Map).length);
  Number.prototype[Symbol.isConcatSpreadable] = true; print([].concat(5).length); delete Number.prototype[Symbol.isConcatSpreadable];
  Object.prototype[Symbol.isConcatSpreadable] = true; print([].concat({ length: 3 }).length, [1].concat([2, 3]).length); delete Object.prototype[Symbol.isConcatSpreadable];
  class Sub extends Array {} print([].concat(new Sub(1, 2)).constructor.name, new Sub(1, 2).concat([3]).constructor.name, new Sub(1, 2).concat([3]).length);
  // The element at `length`, with everything that stands in the way.
  var append = function (o, v) { 'use strict'; o[o.length] = v; return o.length; }, push = function (o, v) { return o.push(v); }, pop = function (o) { return o.pop(); };
  var targets = {
    plain: () => [1, 2], empty: () => [], hole: () => [1, , ,], frozen: () => Object.freeze([1]), sealed: () => Object.seal([1]), fixed: () => Object.preventExtensions([1]), ro: () => Object.defineProperty([1], 'length', { writable: false }),
    like: () => ({ length: 1, 0: 'z' }), sparse: () => { var a = [1]; a[100000] = 2; return a; }, accessor: () => Object.defineProperty([1, 2], 1, { get() { return 'got'; }, configurable: true }), fixedLast: () => Object.defineProperty([1, 2], 1, { value: 5, configurable: false }),
    sub: () => new Sub(1, 2), typed: () => new Int8Array(2), str: () => 'ab', args: () => (function () { return arguments; })(1, 2), proxy: () => new Proxy([1], {}), huge: () => { var a = []; a.length = 4294967290; return a; }
  };
  for (i = 0; i < 2; i++) for (var t in targets) {
    var o = targets[t](), tail = o => (o = Object(o), [o.length, o[o.length - 1], Object.keys(o).length]);
    print(t, attempt(() => append(o, 'n')), show(tail(o)), attempt(() => push(targets[t](), 'n')), attempt(() => pop(o)), attempt(() => pop(o)), attempt(() => pop(o)), show(tail(o)));
  }
  // An element on a prototype.
  var b = [1, 2], seen = [];
  Object.defineProperty(Array.prototype, 3, { set(v) { seen.push(v); }, get() { return 'proto'; }, configurable: true });
  for (i = 0; i < 4; i++) attempt(() => append(b, 'e' + i));
  print(show(b), show(seen), b.length, b[3], [1, 2, 3, , 5][3]); attempt(() => push(b, 'p')); print(show(seen), b.length);
  delete Array.prototype[3];
  Object.prototype[1] = 'op'; print(show([0, , 2][1]), show([9].concat([0, , 2])), [0, ,].pop(), 1 in [0, , 2]); delete Object.prototype[1];
  // `length` changes between the appends.
  var c = [1, 2, 3]; c.length = 1; append(c, 'x'); c.length = 5; append(c, 'y'); c.length = 0; append(c, 'z'); print(show(c));
  var big = []; for (i = 0; i < 1000; i++) append(big, i); while (big.length > 3) pop(big); print(show(big));
})();

// --- Strings ---
(function () {
  var s = '', w = '', out = [];
  for (var i = 0; i < 30; i++) { s += i; s = s + 'é'; w = '€' + w + i; }
  print(s, s.length, w, w.length, '' + '' === '', 'a' + '' + 'b', 'é' + 'é', '€' + 'a', 1 + '2' + 3, -5 + '', -0 + '', 1e21 + '', 1.5 + 'x', 123456789012 + '', 2147483647 + '', -2147483648 + '', null + 'n', undefined + 'u', true + 't');
  var units = 'aé€\ud83d\ude00\0'; for (i = 0; i < units.length; i++) out.push(units[i], units.charAt(i), units.charCodeAt(i), units.slice(i, i + 1) === units[i]);
  print(JSON.stringify(out), JSON.stringify(units.split('')), 'a,b,,c'.split(',').length, 'abc'.slice(-2), 'abc'.slice(2, 1) === '', 'abc'.substring(2, 0), 'abc'.charAt(5) === '');
  var pick = function (v) { switch (v) { case 'one': return 1; case 'two': return 2; case 'th' + 'ree': return 3; case 4: return 'n'; case '': return 'empty'; default: return 'd'; } };
  print(show(['one', 'two', 'three', ['t', 'w', 'o'].join(''), 'x' + 'one'.slice(0), 4, '4', '', new String('one'), undefined].map(pick)));
  var eq = (a, b) => [a === b, a == b, a !== b, a < b], long = 'x'.repeat(50);
  print(show([eq('ab', 'a' + 'b'.slice(0)), eq(long + 'y', long + 'z'), eq(long + 'y', 'x' + long.slice(1) + 'y'), eq('é', '\u00e9'), eq('€', 'a'), eq('1', 1), eq('', 0)]));
  var m = new Map, set = new Set; for (i = 0; i < 50; i++) { m.set('k' + i % 20, i); set.add('v' + i % 7); } m.set('k' + '1', 'again'); print(show([...m].flat()), [...set].join(), m.get(['k', 1].join('')), m.has('k20'));
  // A string that is a key, a value of a map and a text at the same time.
  var o = {}, word = ['wo', 'rd'].join(''); o[word] = 1; m.set(word, 2); print(o.word, m.get('word'), ('wo' + 'rd') in o, word === 'word', { word: 3 }[word]);
})();
