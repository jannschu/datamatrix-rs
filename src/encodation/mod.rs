//! Implementation of the data encodation using all specified modes.
use crate::symbol_size::{SymbolList, SymbolSize};

use alloc::{vec, vec::Vec};
use ascii::FNC1;
use flagset::FlagSet;

pub(crate) mod ascii;
mod base256;
mod c40;
pub(crate) mod edifact;
mod text;
mod x12;

mod encodation_type;
pub(crate) mod planner;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod proptests;

pub use encodation_type::EncodationType;

pub(crate) const MACRO05: u8 = 236;
pub(crate) const MACRO06: u8 = 237;
pub(crate) const MACRO05_HEAD: &[u8] = b"[)>\x1E05\x1D";
pub(crate) const MACRO06_HEAD: &[u8] = b"[)>\x1E06\x1D";
pub(crate) const MACRO_TRAIL: &[u8] = b"\x1E\x04";

// The following is not implemented
// const STRUCT_APPEND: u8 = 233;
// const READER_PROGRAMMING: u8 = 234;

pub(crate) const UNLATCH: u8 = 254;

#[cfg(test)]
use pretty_assertions::assert_eq;

#[derive(Debug, Clone, PartialEq, Eq)]
/// Error when encoding the data part.
#[non_exhaustive]
pub enum DataEncodingError {
    /// The data does not fit into any of the allowed symbols, or it contains
    /// something that can not be encoded: an ECI number above 999999, or a
    /// character that none of the enabled encodation types supports.
    TooMuchOrIllegalData,
    /// The list of allowed symbols is empty.
    SymbolListEmpty,
}

impl core::fmt::Display for DataEncodingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::TooMuchOrIllegalData => {
                "the data does not fit into an allowed symbol or can not be encoded"
            }
            Self::SymbolListEmpty => "the list of allowed symbols is empty",
        })
    }
}

impl core::error::Error for DataEncodingError {}

/// A single input character for the encoder.
///
/// Ordinary data is a [`Byte`](InputChar::Byte). Control functions like `FNC1`
/// and `ECI` have no data byte representation, hence the dedicated variants.
/// This is the internal counterpart of the public
/// [`Segment`](crate::data::Segment) input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputChar {
    /// A Latin-1 data byte.
    Byte(u8),
    /// An `FNC1` symbol (GS1 / industry identifier when leading, otherwise a
    /// field separator that decoders return as byte 29).
    Fnc1,
    /// An Extended Channel Interpretation switch (`0..=999999`). Only encodable
    /// from ASCII (codeword 241 + number); every other scheme must unlatch
    /// first.
    Eci(u32),
}

impl InputChar {
    /// The data byte of this character.
    ///
    /// The encodation schemes that cannot represent control characters (X12,
    /// EDIFACT, Base 256) call this to obtain the byte to encode. The planner is
    /// responsible for never routing a control character into those schemes, so
    /// this normally never fails; the [`Err`] is a safety net that turns a
    /// planner mismatch into a recoverable error instead of a panic.
    #[inline]
    pub(crate) fn byte(self) -> Result<u8, DataEncodingError> {
        match self {
            InputChar::Byte(b) => Ok(b),
            InputChar::Fnc1 | InputChar::Eci(_) => Err(DataEncodingError::TooMuchOrIllegalData),
        }
    }

    #[inline]
    pub(crate) fn is_eci(self) -> bool {
        matches!(self, InputChar::Eci(_))
    }

    #[inline]
    pub(crate) fn is_ascii_digit(self) -> bool {
        matches!(self, InputChar::Byte(b) if b.is_ascii_digit())
    }
}

impl PartialEq<u8> for InputChar {
    fn eq(&self, other: &u8) -> bool {
        matches!(self, InputChar::Byte(b) if b == other)
    }
}

/// Does `data` start with the byte pattern `pat`? Control characters never match.
fn input_starts_with(data: &[InputChar], pat: &[u8]) -> bool {
    data.len() >= pat.len() && pat.iter().zip(data).all(|(b, c)| c == b)
}

/// Does `data` end with the byte pattern `pat`? Control characters never match.
fn input_ends_with(data: &[InputChar], pat: &[u8]) -> bool {
    data.len() >= pat.len()
        && pat
            .iter()
            .zip(&data[data.len() - pat.len()..])
            .all(|(b, c)| c == b)
}

trait EncodingContext {
    /// Look ahead and switch the mode if necessary.
    ///
    /// Return `true` if the mode was switched.
    fn maybe_switch_mode(&mut self) -> Result<bool, DataEncodingError>;

    /// Compute how much space would be left in the symbol.
    ///
    /// `extra_codewords` is the number of additional codewords to be written.
    /// This number is not included in the left space. So if the symbol has
    /// two spaces left and `extra_codewords` is 1, then the function returns `Some(1)`.
    fn symbol_size_left(&mut self, extra_codewords: usize) -> Option<usize>;

    fn eat(&mut self) -> Option<InputChar>;

    fn backup(&mut self, steps: usize);

    fn rest(&self) -> &[InputChar];

    fn push(&mut self, ch: u8);

    fn replace(&mut self, index: usize, ch: u8);

    fn insert(&mut self, index: usize, ch: u8);

    /// Get the codewords written so far.
    fn codewords(&self) -> &[u8];

    fn set_ascii_until_end(&mut self);

    /// Number of characters yet to be encoded.
    fn characters_left(&self) -> usize {
        self.rest().len()
    }

    /// Are there more characters to process?
    fn has_more_characters(&self) -> bool {
        !self.rest().is_empty()
    }
}

pub(crate) struct GenericDataEncoder<'a> {
    data: &'a [InputChar],
    input: &'a [InputChar],
    encodation: EncodationType,
    symbol_list: &'a SymbolList,
    planned_switches: Vec<(usize, EncodationType)>,
    new_mode: Option<u8>,
    codewords: Vec<u8>,
    enabled_modes: FlagSet<EncodationType>,
}

impl<'a> EncodingContext for GenericDataEncoder<'a> {
    fn maybe_switch_mode(&mut self) -> Result<bool, DataEncodingError> {
        let chars_left = self.characters_left();
        assert!(
            chars_left >= self.planned_switches[0].0,
            "expected to call maybe_switch_mode when {} chars left, but now {}",
            self.planned_switches[0].0,
            chars_left
        );
        let new_mode = if chars_left > 0 && chars_left == self.planned_switches[0].0 {
            let switch = self.planned_switches.remove(0);
            switch.1
        } else {
            self.encodation
        };
        let switch = new_mode != self.encodation;
        if switch {
            // switch to new mode if not ASCII
            self.encodation = new_mode;
            if !new_mode.is_ascii() {
                self.new_mode = Some(new_mode.latch_from_ascii());
            }
        }
        Ok(switch)
    }

    fn symbol_size_left(&mut self, extra_codewords: usize) -> Option<usize> {
        self.symbol_list
            .space_left_for(self.codewords.len() + extra_codewords)
    }

    fn eat(&mut self) -> Option<InputChar> {
        let (ch, rest) = self.data.split_first()?;
        self.data = rest;
        Some(*ch)
    }

    fn backup(&mut self, steps: usize) {
        let offset = (self.input.len() - self.data.len()) - steps;
        self.data = &self.input[offset..];
    }

    fn rest(&self) -> &[InputChar] {
        self.data
    }

    fn push(&mut self, ch: u8) {
        self.codewords.push(ch);
    }

    fn codewords(&self) -> &[u8] {
        &self.codewords
    }

    fn replace(&mut self, index: usize, ch: u8) {
        self.codewords[index] = ch;
    }

    fn insert(&mut self, index: usize, ch: u8) {
        self.codewords.insert(index, ch);
    }

    fn set_ascii_until_end(&mut self) {
        self.encodation = EncodationType::Ascii;
        self.planned_switches = vec![(0, EncodationType::Ascii)];
    }
}

impl<'a> GenericDataEncoder<'a> {
    pub fn with_size(
        data: &'a [InputChar],
        symbol_list: &'a SymbolList,
        enabled_modes: FlagSet<EncodationType>,
    ) -> Self {
        // A leading FNC1 is the GS1/industry mode indicator: it must be the very
        // first codeword (232) for a scanner to recognise it. We emit it here and
        // keep it out of mode planning. The planner would *almost* always produce
        // 232 on its own (ASCII-leading is never costlier than burying the FNC1 in
        // a C40/Text run), but when the following C40/Text run has a value count
        // ≡ 1 (mod 3) the two encodings tie, and which one wins is then decided by
        // tie-break ordering. We do not want this spec-correctness property to
        // depend on that, so we force it.
        let (mut data, mut codewords) = match data.split_first() {
            Some((InputChar::Fnc1, rest)) => (rest, vec![FNC1]),
            _ => (data, vec![]),
        };
        // Every symbol starts in ASCII, so a leading ECI needs no mode switch. We
        // emit it here, because the planner needs ASCII to be enabled for it.
        while let Some((InputChar::Eci(n), rest)) = data.split_first() {
            codewords.extend(ascii::eci_codewords(*n));
            data = rest;
        }
        // FNC1 as the second codeword marks an industry format (5.2.4.6, 11.2). If
        // we leave this to the planner, then the meaning depends on the mode.
        if codewords.is_empty() {
            match data {
                [
                    InputChar::Byte(a @ b'0'..=b'9'),
                    InputChar::Byte(b @ b'0'..=b'9'),
                    InputChar::Fnc1,
                    rest @ ..,
                ] => {
                    codewords.extend([ascii::digits_codeword(*a, *b), FNC1]);
                    data = rest;
                }
                [InputChar::Byte(ch @ 0..=127), InputChar::Fnc1, rest @ ..] => {
                    codewords.extend([ch + 1, FNC1]);
                    data = rest;
                }
                _ => (),
            }
        }
        Self {
            data,
            input: data,
            symbol_list,
            new_mode: None,
            encodation: EncodationType::Ascii,
            codewords,
            planned_switches: vec![],
            enabled_modes,
        }
    }

    pub fn use_macro_if_possible(&mut self) {
        // The macro abbreviates ISO/IEC 15434 structural bytes (the
        // `[)>`…`<RS><EOT>` envelope) that are only meaningful in the default
        // interpretation. We therefore only compress when the envelope sits at
        // the very start of the symbol, under the default interpretation:
        //
        //  * `self.codewords` must be empty — anything already emitted (a leading
        //    FNC1) would push the macro out of the first codeword, and FNC1/macro
        //    are mutually exclusive format flags anyway.
        //  * no ECI may precede the header — an ECI changes the interpretation of
        //    the header bytes, so abbreviating them to the default-interpretation
        //    macro codeword would not be faithful. (This is underspecified in the
        //    standard, so we stay conservative and just don't compress.)
        if !self.codewords.is_empty() {
            return;
        }
        let body = self.data;
        // The macro only abbreviates a *complete* envelope. The trailer does not
        // depend on which header matches, so check it once up front.
        if !input_ends_with(body, MACRO_TRAIL) {
            return;
        }
        // All headers have the same length. A FNC1 after it is a field separator, but
        // after a macro codeword it is the second codeword, which marks a format.
        if body.get(MACRO05_HEAD.len()) == Some(&InputChar::Fnc1) {
            return;
        }
        for (head, cw) in [(MACRO05_HEAD, MACRO05), (MACRO06_HEAD, MACRO06)] {
            // The length check guarantees the slice below stays in bounds
            // regardless of the header/trailer byte values. (With the current
            // constants the header and trailer cannot overlap, so it never
            // actually rejects a match, but it keeps the slice correct by
            // construction.)
            if body.len() >= head.len() + MACRO_TRAIL.len() && input_starts_with(body, head) {
                self.codewords.push(cw);
                self.data = &body[head.len()..body.len() - MACRO_TRAIL.len()];
                // `backup()` needs `data` to be the end of `input`
                self.input = self.data;
                break;
            }
        }
    }

    pub fn codewords(&mut self) -> Result<(Vec<u8>, SymbolSize), DataEncodingError> {
        let symbol_size = self.encode_to_unpadded()?;
        self.add_padding(symbol_size);

        let mut codewords = vec![];
        core::mem::swap(&mut codewords, &mut self.codewords);

        Ok((codewords, symbol_size))
    }

    /// Run the planner and the encoders, leaving the unpadded data codewords
    /// in `self.codewords`. Returns the symbol size chosen for them.
    fn encode_to_unpadded(&mut self) -> Result<SymbolSize, DataEncodingError> {
        if self.symbol_list.is_empty() {
            return Err(DataEncodingError::SymbolListEmpty);
        }

        // bigger than theoretical limit? then fail early
        if self.data.len() > self.symbol_list.max_capacity() {
            return Err(DataEncodingError::TooMuchOrIllegalData);
        }

        self.codewords
            .reserve(self.upper_limit_for_number_of_codewords()?);

        let plan = planner::optimize(
            self.data,
            self.codewords.len(),
            EncodationType::Ascii,
            self.symbol_list,
            self.enabled_modes,
        )
        .ok_or(DataEncodingError::TooMuchOrIllegalData)?;
        self.follow_plan(plan)
    }

    /// Run the encoders with the mode switches from `plan`.
    ///
    /// See [`planner::optimize`] for the format of the plan.
    fn follow_plan(
        &mut self,
        plan: Vec<(usize, EncodationType)>,
    ) -> Result<SymbolSize, DataEncodingError> {
        self.planned_switches = plan;

        let mut no_write_run = 0;
        while self.has_more_characters() {
            if let Some(new_mode) = self.new_mode.take() {
                self.push(new_mode);
            }
            let len = self.codewords.len();

            self.encodation.clone().encode(self)?;

            let words_written = self.codewords.len() - len;
            if words_written <= 1 {
                // no mode can do something useful in 1 word (at EOD, but that is fine)
                no_write_run += 1;
                assert!(no_write_run <= 5, "no progress in encoder, this is a bug");
            } else {
                no_write_run = 0;
            }
        }

        self.symbol_for(0)
            .ok_or(DataEncodingError::TooMuchOrIllegalData)
    }

    /// Number of data codewords the encoder emits before padding.
    ///
    /// Returns the number predicted by the planner and the actual number. Used by the
    /// consistency proptests to check that both match.
    #[cfg(test)]
    pub(crate) fn unpadded_len(&mut self) -> Result<(Option<usize>, usize), DataEncodingError> {
        let written = self.codewords.len();
        let predicted = planner::optimize_cost(
            self.data,
            written,
            EncodationType::Ascii,
            self.symbol_list,
            self.enabled_modes,
        )
        .map(|cost| written + cost);
        self.encode_to_unpadded()?;
        Ok((predicted, self.codewords.len()))
    }

    fn symbol_for(&self, extra_codewords: usize) -> Option<SymbolSize> {
        self.symbol_list
            .first_symbol_big_enough_for(self.codewords.len() + extra_codewords)
    }

    fn add_padding(&mut self, size: SymbolSize) {
        let mut size_left = size.num_data_codewords() - self.codewords.len();
        if size_left == 0 {
            return;
        }
        if self.encodation != EncodationType::Ascii {
            self.encodation = EncodationType::Ascii;
            self.push(UNLATCH);
            size_left -= 1;
        }
        if size_left > 0 {
            self.push(ascii::PAD);
            size_left -= 1;
        }
        for _ in 0..size_left {
            // "randomize 253 state"
            let pos = self.codewords.len() + 1;
            let pseudo_random = (((149 * pos) % 253) + 1) as u16;
            let tmp = ascii::PAD as u16 + pseudo_random;
            if tmp <= 254 {
                self.push(tmp as u8);
            } else {
                self.push((tmp - 254) as u8);
            }
        }
    }

    /// Get the theoretical maximum data length we can encode with our list of symbols.
    fn upper_limit_for_number_of_codewords(&self) -> Result<usize, DataEncodingError> {
        self.symbol_list
            .upper_limit_for_number_of_codewords(self.data.len())
            .ok_or(DataEncodingError::SymbolListEmpty)
    }
}

#[test]
fn test_empty() {
    let symbols = crate::SymbolList::default();
    let mut enc = GenericDataEncoder::with_size(&[], &symbols, EncodationType::all());
    let (cw, _) = GenericDataEncoder::codewords(&mut enc).unwrap();
    assert_eq!(cw, vec![ascii::PAD, 175, 70]);
}
