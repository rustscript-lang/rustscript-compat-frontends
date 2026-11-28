//! Private runtime namespace. The owner and heap are siblings so the heap
//! and its descendants cannot construct the owner's capability.

#[allow(unused_imports)] // The shared heap also exports legacy fixture APIs.
#[path = "heap.rs"]
mod heap;
#[path = "host_owner.rs"]
pub(crate) mod host_owner;
