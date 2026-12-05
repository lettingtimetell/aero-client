//! What a loaded rule keeps in memory, for the memory budget of a load.
//!
//! The estimate is made from what the rule holds alone, each list by its capacity and each
//! string by its own, so the same pack always gets the same answer. Every heap block is charged
//! [`BLOCK`] on top of its bytes, as the allocator keeps some for itself.

use std::mem::size_of;

use crate::ResourceLocation;

/// Charged per heap block on top of its bytes: the allocator's bookkeeping and rounding.
const BLOCK: usize = 16;

/// A heap block of `bytes`; nothing when there is none.
pub(super) fn block(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes + BLOCK
    }
}

/// A list's block, by its capacity.
pub(super) fn list<T>(list: &Vec<T>) -> usize {
    block(list.capacity() * size_of::<T>())
}

/// A string's block, by its capacity.
pub(super) fn string(text: &String) -> usize {
    block(text.capacity())
}

/// A location's two strings.
pub(super) fn location(location: &ResourceLocation) -> usize {
    string(&location.namespace) + string(&location.path)
}
