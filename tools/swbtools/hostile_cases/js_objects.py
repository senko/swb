"""Objects, property caches and strings of the JavaScript engine (M30 step 4)."""

from swbtools.hostile_cases.core import (
    JS,
    Page,
    case,
    doc,
)


@case(
    "One property site that sees 20,000 shapes in turns, for reads, writes, method calls, computed"
    " keys and `in` (M30 step 4: the shared cache entries are replaced again and again)",
    time_limit_s=40,
    rss_limit_mib=700,
    swb_args=JS,
    expect_log="js-objects shapes done",
)
def js_many_shapes() -> Page:
    script = """
const objects = [];
for (let i = 0; i < 20000; i++) {
  const o = {['k' + i]: i, ['m' + i % 100]: 1};
  o.v = i;
  o.f = function () { return this.v; };
  objects.push(o);
}
let sum = 0;
for (let round = 0; round < 60; round++) {
  for (const o of objects) {
    sum += o.v + o.f() + o['k' + o.v] + ('v' in o) + (o.missing === undefined);
    o.v = o.v;
    o['m' + o.v % 100] = round;
  }
}
console.warn('js-objects shapes done ' + sum);
"""
    return Page(doc(f"<script>{script}</script>"))


@case(
    "Objects with 20,000 keys that come and go: each deletion and each new key of an object in"
    " dictionary mode ends the cache entries for it (M30 step 4)",
    time_limit_s=40,
    rss_limit_mib=700,
    swb_args=JS,
    expect_log="js-objects keys done",
)
def js_many_keys() -> Page:
    script = """
const big = {};
for (let i = 0; i < 20000; i++) big['key' + i] = i;
const child = Object.create(big);
let sum = 0;
for (let round = 0; round < 40; round++) {
  for (let i = 0; i < 20000; i++) {
    const key = 'key' + i;
    delete big[key];
    sum += (key in child) + (child[key] === undefined) + (child.absent === undefined);
    big[key] = i;
    sum += child[key];
  }
  const copy = {...big};
  sum += Object.keys(Object.assign({}, copy)).length;
  for (const key in copy) sum += copy[key];
}
console.warn('js-objects keys done ' + sum);
"""
    return Page(doc(f"<script>{script}</script>"))


@case(
    "A string of two million joins of short pieces, read in between, and a million short strings"
    " that become property keys (M30 step 4)",
    time_limit_s=40,
    rss_limit_mib=900,
    swb_args=JS,
    expect_log="js-objects joins done",
)
def js_many_joins() -> Page:
    script = """
let text = '';
let sum = 0;
for (let i = 0; i < 2000000; i++) {
  text += i % 10;
  if (i % 100000 === 0) sum += text.charCodeAt(i >> 1);
}
const counts = {};
for (let i = 0; i < 1000000; i++) {
  const key = 'a' + i % 5000 + 'b';
  counts[key] = (counts[key] || 0) + 1;
}
const once = new Map();
for (let i = 0; i < 300000; i++) once.set('x' + i, i);
sum += text.length + Object.keys(counts).length + once.size;
console.warn('js-objects joins done ' + sum);
"""
    return Page(doc(f"<script>{script}</script>"))
