//! This modules finds an optimal encodation mode.
//!
//! It is almost decoupled from the rest of the crate. You can use this
//! to decide at any point in the input to which encodation mode to switch.
mod ascii;
mod base256;
#[cfg(test)]
pub(super) mod boundary;
mod c40;
mod edifact;
mod text;
mod x12;

mod frac;
mod generic;
mod shortest_path;
use frac::Frac;

use super::InputChar;

pub(crate) use shortest_path::optimize;
#[cfg(test)]
pub(crate) use shortest_path::{exhaustive_cost, optimize_cost};

/// Wrap plain bytes as [`InputChar`]s for tests.
#[cfg(test)]
pub(super) fn input(bytes: &[u8]) -> alloc::vec::Vec<InputChar> {
    crate::data::bytes_to_input(bytes)
}

trait ContextInformation: Clone {
    fn symbol_size_left(&self, extra_chars: usize) -> Option<usize>;

    fn rest(&self) -> &[InputChar];

    fn eat(&mut self) -> Option<InputChar>;

    fn write(&mut self, bytes: usize);

    fn peek(&self, n: usize) -> Option<InputChar> {
        self.rest().get(n).copied()
    }

    fn characters_left(&self) -> usize {
        self.rest().len()
    }

    fn has_more_characters(&self) -> bool {
        !self.rest().is_empty()
    }
}

#[derive(Debug, PartialEq)]
struct StepResult {
    /// Signals that nothing was done, planer is at the end of input.
    end: bool,
    /// Signals that this step can not be beaten by a prior mode switch
    unbeatable: bool,
}

trait Plan: Clone {
    type Context;

    /// Get the new cost we would get after switching to the ASCII mode (if possible).
    fn mode_switch_cost(&self) -> Option<Frac>;

    /// Get the current cost.
    fn cost(&self) -> Frac;

    /// Get the position in the current group, for example how many of the four
    /// characters of an EDIFACT group are read. It is always less than 8.
    ///
    /// Plans with the same mode but different positions have their group ends after
    /// different characters. The plan with the higher cost can still win then, so a
    /// comparison of the costs is not sufficient to remove it.
    fn group_position(&self) -> u8;

    /// Read the next char (if any), return None if this failed.
    fn step(&mut self) -> Option<StepResult>;

    /// Called when the mode is switched.
    fn write_unlatch(&self) -> Self::Context;
}
