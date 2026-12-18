//! This module finds an optimal encodation plan: which mode encodes which characters.
pub(super) mod boundary;

pub(crate) use boundary::optimize;
#[cfg(test)]
pub(crate) use boundary::optimize_cost;

/// Wrap plain bytes as [`InputChar`](super::InputChar)s for tests.
#[cfg(test)]
fn input(bytes: &[u8]) -> alloc::vec::Vec<super::InputChar> {
    crate::data::bytes_to_input(bytes)
}
