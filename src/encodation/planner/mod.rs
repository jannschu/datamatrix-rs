//! This module finds an optimal encodation plan: which mode encodes which characters.
pub(super) mod boundary;

use alloc::{vec, vec::Vec};

use super::EncodationType;

pub(crate) use boundary::optimize;
#[cfg(test)]
pub(crate) use boundary::optimize_cost;

/// A plan to encode data.
///
/// It contains all decisions that depend on the size of the symbol, so whoever follows
/// it does not need to know the symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The modes in the order of the data. The last characters can be missing here, see
    /// [`ascii_rest`](Self::ascii_rest).
    pub runs: Vec<Run>,
    /// Number of characters after the last run. The end of data rules of its mode encode
    /// them in ASCII.
    pub ascii_rest: usize,
}

/// Characters that are encoded in one mode, without a switch in between.
///
/// A run is only empty if the end of data rules of its mode encode all characters after it
/// in ASCII, or if EDIFACT switches to ASCII at once. ASCII and Base256 runs are never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub mode: EncodationType,
    /// Number of characters in the run.
    pub len: usize,
    /// Do the codewords tell where the run ends? This is the UNLATCH, or in Base256 the
    /// length of the run. Without it, the reader knows the end from the size of the symbol.
    /// ASCII does not need it.
    pub explicit_end: bool,
}

impl Plan {
    /// List the mode switches, each with the number of characters that are left there.
    ///
    /// There is no entry for a start in ASCII. The last entry has 0 characters left and the
    /// mode of the last run, also if there is an [`ascii_rest`](Self::ascii_rest). Without
    /// runs this mode is ASCII.
    pub fn switches(&self) -> Vec<(usize, EncodationType)> {
        let mut left = self.ascii_rest + self.runs.iter().map(|run| run.len).sum::<usize>();
        let mut mode = EncodationType::Ascii;
        let mut switches = vec![];
        for run in &self.runs {
            if run.mode != mode {
                switches.push((left, run.mode));
                mode = run.mode;
            }
            left -= run.len;
        }
        switches.push((0, mode));
        switches
    }
}

/// Wrap plain bytes as [`InputChar`](super::InputChar)s for tests.
#[cfg(test)]
fn input(bytes: &[u8]) -> alloc::vec::Vec<super::InputChar> {
    crate::data::bytes_to_input(bytes)
}
