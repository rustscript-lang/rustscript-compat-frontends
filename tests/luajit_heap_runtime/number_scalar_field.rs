//! A number is a scalar a table stores, not a class it refuses.
//!
//! `set_number_scalar` and `set_named_scalar` both wrote `EdgeValue::Scalar`, and
//! `number_value` / `named_value` return it unchanged; only their typed
//! assertions said "string", and `host_owner::set_edge` had no arm that selected
//! either writer for a number. The two narrow heap points are pinned here
//! directly, together with the two observations a source program can make:
//! the readers return the stored number, and `raw_sequence_len` counts the key
//! and not the class of value under it.

use super::{HeapLimits, LuaHeap};
use vm::Value;

fn limits() -> HeapLimits {
    HeapLimits {
        nodes: 4,
        roots: 1,
        edges: 4,
        max_generation: 4,
    }
}

#[test]
fn a_number_occupies_a_numeric_and_a_named_key() {
    let mut heap = LuaHeap::new(limits());
    let owner = heap.alloc().expect("owner");

    assert_eq!(heap.raw_sequence_len(owner).expect("empty"), 0.0);
    heap.set_number_scalar(owner, 1.0, Value::Float(2.0))
        .expect("numeric number");
    assert_eq!(
        heap.number_value(owner, 1.0).expect("read numeric"),
        Value::Float(2.0)
    );
    assert_eq!(
        heap.raw_sequence_len(owner).expect("border"),
        1.0,
        "the numeric record is a border whatever the value class is"
    );

    heap.set_named_scalar(owner, "k", Value::Float(1.5))
        .expect("named number");
    assert_eq!(
        heap.named_value(owner, "k").expect("read named"),
        Value::Float(1.5)
    );
    assert_eq!(
        heap.raw_sequence_len(owner).expect("border"),
        1.0,
        "a named key is not a sequence index"
    );

    // A later scalar of another class replaces the same record, and removal
    // still clears the entry.
    heap.set_number_scalar(owner, 1.0, Value::string("v"))
        .expect("replace with a string");
    assert_eq!(
        heap.number_value(owner, 1.0).expect("read replaced"),
        Value::string("v")
    );
    heap.clear_number_edge(owner, 1.0).expect("clear numeric");
    assert_eq!(
        heap.number_value(owner, 1.0).expect("read cleared"),
        Value::Null
    );
    assert_eq!(heap.raw_sequence_len(owner).expect("border"), 0.0);
}

/// The same two writers stay inside the edge quota and the number-key preflight
/// they had for a string: NaN is still refused and nothing is stored.
#[test]
fn a_number_write_keeps_the_numeric_key_preflight() {
    let mut heap = LuaHeap::new(limits());
    let owner = heap.alloc().expect("owner");
    assert!(
        heap.set_number_scalar(owner, f64::NAN, Value::Float(2.0))
            .is_err()
    );
    assert_eq!(
        heap.raw_sequence_len(owner).expect("empty"),
        0.0,
        "a refused key leaves no record"
    );
}
