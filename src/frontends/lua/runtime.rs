//! Private runtime namespace. Only the exact owner uses the heap here.

#[allow(unused_imports)] // The shared heap also exports legacy fixture APIs.
#[path = "heap.rs"]
mod heap;
#[path = "host_owner.rs"]
pub(crate) mod host_owner;
