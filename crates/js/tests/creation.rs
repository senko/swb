//! New objects, arrays and strings (M30 step 4, ADR 0026 section 20): the
//! lazy `prototype` of functions, the learned size of instances, object
//! literals, spread, rest and `Object.assign`, arrays that grow and
//! shrink at their end, `concat`, and the strings of concatenations. The
//! expected text comes from Node.js 26.

mod common;

use common::{check_script_cases, on_big_stack, run_in, runtime};

#[test]
fn objects_arrays_and_strings() {
    check_script_cases(&[(
        include_str!("data/creation_cases.js"),
        include_str!("data/creation_cases.expected"),
    )]);
}

/// A constructor that adds 32 properties to its first objects and none to
/// the later ones: the later ones do not keep the room of the first.
#[test]
fn instances_do_not_keep_room_that_they_never_use() {
    on_big_stack(|| {
        let bytes = |first: u32| {
            let mut rt = runtime(false);
            let source = format!(
                "var made = 0, keep = [];
                 function C() {{ if (made++ < {first}) for (var k = 0; k < 32; k++) this['p' + k] = k; }}
                 void 0"
            );
            assert_eq!(run_in(&mut rt, &source), "");
            rt.collect();
            let before = rt.heap().heap_size();
            let source = "for (var n = 0; n < 20000; n++) keep.push(new C()); void 0";
            assert_eq!(run_in(&mut rt, source), "");
            rt.collect();
            rt.heap().heap_size() - before
        };
        let (none, four) = (bytes(0), bytes(4));
        // 32 properties take 512 bytes in each object that has room for
        // them, 10 MB in all.
        assert!(four < none + (100 << 10), "{none} {four}");
    });
}
