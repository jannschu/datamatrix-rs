//! Property tests that pin the invariants between the planner and the encoder.
//!
//! The planner (`planner::optimize`) and the real encoders are two parallel
//! implementations of the same per-mode logic: the planner predicts a cost in
//! codewords, the encoder emits the bytes. These tests guard the seams between
//! them:
//!
//! 1. `planner_cost_matches_encoder_length` — the planner's predicted cost
//!    equals the number of codewords the encoder actually emits (before
//!    padding). This is the core consistency invariant; a mismatch means the
//!    duplicated end-of-data logic has drifted out of lockstep.
//! 2. `more_modes_never_increase_size` — enabling more encodation modes can
//!    only keep the symbol the same size or shrink it. A cheap optimality
//!    guard that needs no internals.
//! 3. `round_trip` — encode followed by decode returns the input (the property
//!    the AFL fuzz target also checks).

use alloc::vec::Vec;

use flagset::FlagSet;
use proptest::prelude::*;

use super::{EncodationType, InputChar};
use crate::data::{
    Segment, decode_data, encode_data, encode_data_unpadded_len, encode_input_internal,
    encode_input_unpadded_len,
};
use crate::encodation::planner::optimize_cost;
use crate::symbol_size::{SymbolList, SymbolSize};

/// All encodation modes, in declaration order so bit `i` maps to `MODES[i]`.
const MODES: [EncodationType; 6] = [
    EncodationType::Ascii,
    EncodationType::C40,
    EncodationType::Text,
    EncodationType::X12,
    EncodationType::Edifact,
    EncodationType::Base256,
];

/// Build an enabled-mode set from a bit mask. ASCII is always included since
/// every other scheme is invoked from ASCII (ISO/IEC 16022, clause 5.2.3).
fn modes_from_mask(mask: u8) -> FlagSet<EncodationType> {
    let mut set = FlagSet::from(EncodationType::Ascii);
    for (i, mode) in MODES.iter().enumerate().skip(1) {
        if mask & (1 << i) != 0 {
            set |= *mode;
        }
    }
    set
}

/// A mix of arbitrary and structured inputs that exercise the mode switches and
/// the end-of-data edge cases of each scheme.
fn data_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..64), // arbitrary bytes
        proptest::collection::vec(0x20u8..0x7f, 0..96), // printable ASCII
        proptest::collection::vec(0x30u8..0x3a, 0..96), // digits (ASCII/C40/X12 edges)
        proptest::collection::vec(0x41u8..0x5b, 0..96), // A-Z (C40/X12 native)
        proptest::collection::vec(0x20u8..0x5f, 0..96), // EDIFACT range
    ]
}

/// Like [`data_strategy`] but with `FNC1` control characters interspersed.
///
/// The first character is always a data byte: a leading `FNC1` codeword is the
/// GS1 mode indicator and is consumed (not returned as data) by the decoder, so
/// it would not round-trip as a field separator.
fn input_with_fnc1_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    (data_strategy(), any::<u64>()).prop_map(|(bytes, mask)| {
        let mut out = Vec::new();
        for (i, &b) in bytes.iter().enumerate() {
            // insert an FNC1 before this byte, but never at the very start
            if i > 0 && mask & (1 << (i % 64)) != 0 {
                out.push(InputChar::Fnc1);
            }
            out.push(InputChar::Byte(b));
        }
        out
    })
}

/// Decoded byte each input character is expected to produce (FNC1 -> 29, ECI
/// contributes no data byte).
fn expected_decoding(input: &[InputChar]) -> Vec<u8> {
    input
        .iter()
        .filter_map(|c| match c {
            InputChar::Byte(b) => Some(*b),
            InputChar::Fnc1 => Some(29),
            InputChar::Eci(_) => None,
        })
        .collect()
}

/// Like [`data_strategy`] but with mid-stream `ECI` switches interspersed.
///
/// ECI carries a number in `0..=999999`; the decoder reports it as a
/// `(data position, number)` span rather than a data byte.
fn input_with_eci_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    (
        data_strategy(),
        any::<u64>(),
        proptest::collection::vec(0u32..=999999, 64),
    )
        .prop_map(|(bytes, mask, ecis)| {
            let mut out = Vec::new();
            for (i, &b) in bytes.iter().enumerate() {
                if mask & (1 << (i % 64)) != 0 {
                    out.push(InputChar::Eci(ecis[i % 64]));
                }
                out.push(InputChar::Byte(b));
            }
            out
        })
}

/// The `(data position, number)` ECI spans the decoder is expected to report.
fn expected_eci_spans(input: &[InputChar]) -> Vec<(usize, u32)> {
    let mut spans = Vec::new();
    let mut pos = 0;
    for c in input {
        match c {
            InputChar::Byte(_) | InputChar::Fnc1 => pos += 1,
            InputChar::Eci(n) => spans.push((pos, *n)),
        }
    }
    spans
}

/// Symbol lists with different shapes, including single fixed sizes whose tight
/// capacity means padding cannot mask a one-codeword divergence.
fn symbols_strategy() -> impl Strategy<Value = SymbolList> {
    prop_oneof![
        Just(SymbolList::default()),
        Just(SymbolList::with_extended_rectangles()),
        Just(SymbolList::default().enforce_square()),
        any::<prop::sample::Index>().prop_map(|idx| {
            let all: Vec<SymbolSize> = enum_iterator::all::<SymbolSize>().collect();
            SymbolList::from(all[idx.index(all.len())])
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Whenever the encoder succeeds, the planner must predict exactly the
    /// number of codewords it emits (before padding).
    ///
    /// The reverse is not asserted: the planner can report a cost for a plan
    /// that does not fit the symbol list (ASCII planning is not bounded by
    /// symbol capacity), while the encoder correctly rejects it. The encoder
    /// is authoritative, so we only compare on the inputs it accepts.
    #[test]
    fn planner_cost_matches_encoder_length(
        data in data_strategy(),
        mask in any::<u8>(),
        symbols in symbols_strategy(),
    ) {
        let modes = modes_from_mask(mask);
        if let Some(actual) = encode_data_unpadded_len(&data, &symbols, modes) {
            let predicted = optimize_cost(
                &crate::data::bytes_to_input(&data),
                0,
                EncodationType::Ascii,
                &symbols,
                modes,
            );
            prop_assert_eq!(
                predicted, Some(actual),
                "planner predicted {:?} codewords but encoder produced {}; data={:?} modes={:?}",
                predicted, actual, data, modes,
            );
        }
    }

    /// Enabling more modes gives the planner strictly more options, so the
    /// chosen symbol can never grow.
    #[test]
    fn more_modes_never_increase_size(data in data_strategy(), mask in any::<u8>()) {
        let symbols = SymbolList::default();
        let size = |modes| {
            encode_data(&[Segment::Data(&data)], &symbols, modes, false)
                .ok()
                .map(|(_, symbol)| symbol.num_data_codewords())
        };
        let all = size(EncodationType::all());
        let subset = size(modes_from_mask(mask));
        if let (Some(all), Some(subset)) = (all, subset) {
            prop_assert!(
                all <= subset,
                "all modes gave {} codewords, subset {:?} gave {}; data={:?}",
                all, modes_from_mask(mask), subset, data,
            );
        }
    }

    /// Encoding and then decoding returns the original input.
    #[test]
    fn round_trip(data in data_strategy(), mask in any::<u8>()) {
        let modes = modes_from_mask(mask);
        if let Ok((codewords, _)) =
            encode_data(&[Segment::Data(&data)], &SymbolList::default(), modes, false)
        {
            let decoded = decode_data(&codewords);
            prop_assert!(decoded.is_ok(), "decode failed: {:?} for data {:?}", decoded, data);
            prop_assert_eq!(decoded.unwrap(), data);
        }
    }

    /// The planner/encoder consistency invariant must also hold for input that
    /// contains mid-stream FNC1 control characters.
    #[test]
    fn planner_cost_matches_encoder_length_with_fnc1(
        input in input_with_fnc1_strategy(),
        mask in any::<u8>(),
        symbols in symbols_strategy(),
    ) {
        let modes = modes_from_mask(mask);
        if let Some(actual) = encode_input_unpadded_len(&input, &symbols, modes) {
            let predicted = optimize_cost(&input, 0, EncodationType::Ascii, &symbols, modes);
            prop_assert_eq!(
                predicted, Some(actual),
                "planner predicted {:?} codewords but encoder produced {}; input={:?} modes={:?}",
                predicted, actual, input, modes,
            );
        }
    }

    /// Encoding FNC1-bearing input and decoding returns each FNC1 as byte 29.
    #[test]
    fn round_trip_with_fnc1(input in input_with_fnc1_strategy(), mask in any::<u8>()) {
        let modes = modes_from_mask(mask);
        if let Ok((codewords, _)) =
            encode_input_internal(&input, &SymbolList::default(), modes, false)
        {
            let decoded = decode_data(&codewords);
            prop_assert!(decoded.is_ok(), "decode failed: {:?} for input {:?}", decoded, input);
            prop_assert_eq!(decoded.unwrap(), expected_decoding(&input));
        }
    }

    /// The planner/encoder consistency invariant must also hold for input that
    /// contains mid-stream ECI switches (encodable only from ASCII, so they
    /// force the planner to unlatch out of every other mode).
    #[test]
    fn planner_cost_matches_encoder_length_with_eci(
        input in input_with_eci_strategy(),
        mask in any::<u8>(),
        symbols in symbols_strategy(),
    ) {
        let modes = modes_from_mask(mask);
        if let Some(actual) = encode_input_unpadded_len(&input, &symbols, modes) {
            let predicted = optimize_cost(&input, 0, EncodationType::Ascii, &symbols, modes);
            prop_assert_eq!(
                predicted, Some(actual),
                "planner predicted {:?} codewords but encoder produced {}; input={:?} modes={:?}",
                predicted, actual, input, modes,
            );
        }
    }

    /// Encoding ECI-bearing input and decoding returns the data bytes plus the
    /// ECI switches as `(position, number)` spans.
    #[test]
    fn round_trip_with_eci(input in input_with_eci_strategy(), mask in any::<u8>()) {
        let modes = modes_from_mask(mask);
        if let Ok((codewords, _)) =
            encode_input_internal(&input, &SymbolList::default(), modes, false)
        {
            let decoded = crate::decodation::decode_data_with_eci(&codewords);
            prop_assert!(decoded.is_ok(), "decode failed: {:?} for input {:?}", decoded, input);
            let (output, spans) = decoded.unwrap();
            prop_assert_eq!(output, expected_decoding(&input));
            prop_assert_eq!(spans, expected_eci_spans(&input));
        }
    }
}
