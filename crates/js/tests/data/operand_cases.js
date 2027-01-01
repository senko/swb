// Every operator with every pair of operand kinds, in every form that the
// compiler has: two registers, a literal on the right or the left, a
// condition (both jump directions), a loop test, a local target. The forms
// must agree with each other; the hash of each operator's results comes from
// Node.js 22.
var literals = ['0', '1', '-1', '2', '7', '31', '32', '2147483647', '-2147483648', '4294967295', '0.5', '-0', '1e300',
  'NaN', 'null', 'undefined', 'void 0', 'true', 'false', '!0', '!1', '""', '"0"', '"a"', '"7"', '"number"'];
var others = ['({ valueOf() { log.push("v"); return 7 } })', '({ toString() { log.push("s"); return "a" } })', '5n', '[7]', 'Infinity',
  '({ valueOf() { throw new RangeError("v") } })', 'Symbol.iterator', 'function () {}', 'new String("a")'];
var ops = ['+', '-', '*', '/', '%', '**', '&', '|', '^', '<<', '>>', '>>>', '==', '!=', '===', '!==', '<', '<=', '>', '>='];
globalThis.log = [];
function show(v) {
  if (typeof v === 'number' && v === 0 && 1 / v < 0) return '-0';
  return typeof v + ':' + String(v);
}
function run(f) {
  log = [];
  var r;
  try { r = show(f()); } catch (e) { r = e.name + ': ' + e.message; }
  return r + '|' + log.join('');
}
var lines = [];
var bad = 0;
function check(name, want, got) {
  if (want !== got) { bad++; if (bad < 40) lines.push('DIFFERENT ' + name + ': ' + want + ' and ' + got); }
}
// (The GC stress run takes a few.)
if (typeof FEW !== 'undefined') {
  literals = literals.filter((_, i) => i % 9 === 1);
  others = others.slice(0, 2);
}
var all = literals.concat(others);
for (var op of ops) {
  var sum = 0;
  for (var l of all) for (var r of all) {
    var A = l[0] === '-' || l[0] === '!' || l[0] === 'v' || l[0] === 'f' ? '(' + l + ')' : l, B = '(' + r + ')';
    var base = run(new Function('var a = ' + A + ', b = ' + B + '; return a ' + op + ' b;'));
    var id = l + ' ' + op + ' ' + r;
    check(id + ' right', base, run(new Function('var a = ' + A + '; return a ' + op + ' ' + B + ';')));
    check(id + ' left', base, run(new Function('var b = ' + B + '; return ' + A + ' ' + op + ' b;')));
    check(id + ' both', base, run(new Function('return ' + A + ' ' + op + ' ' + B + ';')));
    check(id + ' target', base, run(new Function('var a = ' + A + '; a = a ' + op + ' ' + B + '; return a;')));
    check(id + ' captured', base, run(new Function('var a = ' + A + ', b = ' + B + '; return (() => a ' + op + ' b)();')));
    if (op.indexOf('=') < 0 && op !== '<' && op !== '>') {
      check(id + ' compound', base, run(new Function('var a = ' + A + '; a ' + op + '= ' + B + '; return a;')));
      check(id + ' property', base, run(new Function('var o = { a: ' + A + ' }; o.a ' + op + '= ' + B + '; return o.a;')));
      check(id + ' element', base, run(new Function('var o = [0, ' + A + ']; o[1] ' + op + '= ' + B + '; return o[1];')));
    } else {
      check(id + ' if', base, run(new Function('var b = ' + B + '; if (' + A + ' ' + op + ' b) return true; return false;')));
      check(id + ' if not', base, run(new Function('var a = ' + A + '; if (!(a ' + op + ' ' + B + ')) return false; return true;')));
      check(id + ' or', base, run(new Function('var a = ' + A + '; if (a ' + op + ' ' + B + ' || false) return true; return false;')));
      check(id + ' and', base, run(new Function('var a = ' + A + '; return (a ' + op + ' ' + B + ' && !0) ? true : false;')));
      check(id + ' while', base, run(new Function('var a = ' + A + ', n = 0; while (a ' + op + ' ' + B + ') { if (n++) return true; log = []; } return n > 0;')).replace('boolean:true|', base.slice(0, base.indexOf('|') + 1).replace('boolean:false|', 'boolean:true|')));
      check(id + ' do', base, run(new Function('var a = ' + A + ', n = 0; do { if (n++) return true; } while (a ' + op + ' ' + B + '); return false;')));
    }
    for (var i = 0; i < base.length; i++) sum = (sum * 31 + base.charCodeAt(i)) >>> 0;
  }
  lines.push(op + ' ' + sum);
}
print(lines.join('\n'));
print('different: ' + bad);
