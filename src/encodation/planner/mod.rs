//! This modules finds an optimal encodation mode.
//!
//! It is almost decoupled from the rest of the crate. You can use this
//! to decide at any point in the input to which encodation mode to switch.
pub(super) mod boundary;

pub(crate) use boundary::optimize;
#[cfg(test)]
pub(crate) use boundary::optimize_cost;

// The search that was used before. Only tests use it.
#[cfg(test)]
mod ascii;
#[cfg(test)]
mod base256;
#[cfg(test)]
mod c40;
#[cfg(test)]
mod edifact;
#[cfg(test)]
mod frac;
#[cfg(test)]
mod generic;
#[cfg(test)]
pub(super) mod shortest_path;
#[cfg(test)]
mod text;
#[cfg(test)]
mod x12;
#[cfg(test)]
use frac::Frac;

#[cfg(test)]
use super::InputChar;

/// Wrap plain bytes as [`InputChar`]s for tests.
#[cfg(test)]
pub(super) fn input(bytes: &[u8]) -> alloc::vec::Vec<InputChar> {
    crate::data::bytes_to_input(bytes)
}

#[cfg(test)]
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

#[cfg(test)]
#[derive(Debug, PartialEq)]
struct StepResult {
    /// Signals that nothing was done, planer is at the end of input.
    end: bool,
    /// Signals that this step can not be beaten by a prior mode switch
    unbeatable: bool,
}

#[cfg(test)]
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
