# ADR 0083: One keyed hash for all tables

- Status: accepted (M30 step 8c)
- Date: 2027-01-02
- Applies to: `crates/hash` and every crate whose tables a page fills
- Amends: ADR 0026 sections 7 and 20, ADR 0041 ("Hash maps")

## Context

swb had four keyed hashes of its own (`style/src/hash.rs`, two in `js-text/src/hash.rs`,
`text/src/cache.rs`), three hashers that passed a number through (the atom table, the text caches,
the ids of message ports), and the `SipHash` of the standard library everywhere else (about 5 %
of the instructions of the YouTube load after M30 step 4). Each of the fast hashes had a comment about the keys that
may use it, and one was used against its own rule: the numbers that a page puts into a `Map` went
through the hash for indices of the engine.

## Decision

1. The crate `swb-hash` has `HashMap` and `HashSet`: the tables of the standard library with one
   keyed hash. The crates `dom`, `css`, `style`, `text`, `layout`, `paint`, `engine`, `web`, `js` and
   `js-*` use these types for all tables. A test searches their sources for the types of the standard
   library. `net`, `canvas`, `glsl`, the GPU crates, `webidl` and the tools keep the standard hash: no
   profile shows it there.
2. **The hash.** For each word of the key (8 bytes, for texts 16): the 128-bit product of
   `state ^ word` and `secret ^ word`, its two halves combined. Two secrets, a start value and a
   factor, are random per process. One more step ends the hash. Texts end with a one bit after the
   last byte, so the length needs no step of its own.
3. **One hash, not one for texts and one for indices.** It costs two multiplications for an integer,
   as many as the hash for indices did. Measured against the base with both: the programs of `vm_bench`
   take 0.997 times as long (geometric mean; the `Map` and `Set` programs 0.97 to 1.01), and the
   instructions of `Map` programs fall by about 1 %. So nobody has to decide whether a page can
   choose a key, which is hard to see for integers (`Map` keys, timer ids, `z-index`).
4. **Each table has its own start value**, from a counter per thread and the secrets, as in the standard
   library. With one start value for all tables, a table that is filled in the order of another
   one fills one end first: a copy of 300,000 numbers took 19 ms, against 5 ms now.
5. **Fingerprints.** `swb_hash::fingerprint` and `Keyed::default()` are the same hash with the
   secrets of the process alone: for caches that keep the hash of a key, paint stamps, and the
   hash that a JavaScript string remembers (`text_hash` in `js-text`, equal for both widths of a
   string). They are equal on all threads, and differ from run to run.

The strength: both factors of a step depend on a secret, so a page cannot undo the difference of two
keys with a later word. A multiplication by a known number that keeps the low half does not have
this: bit 63 of one word and bit 4 of the next cancel for every start value. The hash has no
proof like that of `SipHash`. The tables compare keys, so a collision costs time and gives no wrong
result, and the time limit of a script bounds the time.

**Order.** The order of a table must not reach a result. It changed from run to run before too, so this
is no new rule; but the change of the types was the occasion to look at each place that iterates a
table. Nine gave an order, or a choice at a limit, to a result and are repaired: the reset of
several `output` elements (mutation records), radio buttons that move to another form in one
change, the start of lazy images that become eager in one change, the substitution of custom
properties at the end of its budget, the measure of fonts after a change of the faces, which
images stay when a budget is too small (two places), the readers of several response bodies that
get data at the same moment, and the font faces of a `loadingerror` event after `window.stop()`.

## Alternatives

- **A second hash for indices.** No program got measurably slower without the old one, and it is
  a second rule to follow.
- **No last step** for an integer: one multiplication less, but numbers with a common distance
  then share the low bits with some secrets (the test `numbers_with_any_distance_spread` fails).
- **A hash crate from crates.io**: the hash is 60 lines, and ADR 0003 asks for few dependencies.

## Consequences

- Instructions of a load: Ars Technica -1.1 %, GitHub -3.0 %, BBC -1.1 %, YouTube -1.7 %.
- `HashMap::new()` does not exist for these types (the standard library has it only for its own hash):
  `HashMap::default()`, or `map_with_capacity`.
- The lint `clippy::implicit_hasher` is off: a function does not take tables with other hashes.
