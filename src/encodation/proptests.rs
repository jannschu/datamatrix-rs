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
//! 4. `mixed_input` — all of this for data, `FNC1` and ECI in any order, for
//!    macro envelopes, and for modes without ASCII. Also makes sure that the
//!    encoder finds a solution if plain ASCII is one.
//! 5. `boundary_search_is_exact` and `boundary_search_is_exact_for_long_runs` — the
//!    planner needs as many codewords as a search that keeps all plans.
//! 6. `boundary_search_finds_best_encoding` — the planner needs as many codewords as
//!    the best of all possible plans, which the encoder tries one after the other.
//! 7. `writer_follows_plan` — the writer can write every plan, with the number of codewords
//!    that the planner expects.
//! 8. `writer_matches_encoders` — the writer gives the same codewords as the encoders that
//!    follow the mode switches.

use alloc::vec::Vec;

use flagset::FlagSet;
use proptest::prelude::*;

use super::planner::{boundary::exact::exact_cost, optimize, optimize_cost};
use super::writer::write_plan;
use super::{EncodationType, GenericDataEncoder, InputChar};
use crate::data::{
    Segment, decode_data, encode_data, encode_data_unpadded_len, encode_input_internal,
    encode_input_unpadded_len,
};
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

/// A leading `FNC1` is a flag and not a part of the data.
fn without_leading_fnc1(input: &[InputChar]) -> &[InputChar] {
    input.strip_prefix(&[InputChar::Fnc1]).unwrap_or(input)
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

/// Short runs of characters that different modes encode well.
fn short_runs_strategy() -> impl Strategy<Value = Vec<u8>> {
    let run = prop_oneof![
        proptest::collection::vec(b'0'..=b'9', 1..8),
        proptest::collection::vec(prop::sample::select(&b"ABC01 "[..]), 1..8),
        proptest::collection::vec(prop::sample::select(&b"abc01 "[..]), 1..8),
        proptest::collection::vec(prop::sample::select(&b"AB*>\r0"[..]), 1..8),
        proptest::collection::vec(prop::sample::select(&b"AB!&/.0"[..]), 1..10),
        proptest::collection::vec(prop::sample::select(&b"aA!0\x02\x80\xc8\xf4"[..]), 1..4),
    ];
    proptest::collection::vec(run, 1..5).prop_map(|runs| {
        let mut data = runs.concat();
        data.truncate(16);
        data
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// The planner must predict exactly the number of codewords that the encoder emits
    /// (before padding). If the planner finds a plan, then the encoder must succeed.
    #[test]
    fn planner_cost_matches_encoder_length(
        data in data_strategy(),
        mask in 1u8..64,
        symbols in symbols_strategy(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let (predicted, actual) = encode_data_unpadded_len(&data, &symbols, modes);
        prop_assert_eq!(predicted, actual);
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
        mask in 1u8..64,
        symbols in symbols_strategy(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let (predicted, actual) = encode_input_unpadded_len(&input, &symbols, modes);
        prop_assert_eq!(predicted, actual);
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
        mask in 1u8..64,
        symbols in symbols_strategy(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let (predicted, actual) = encode_input_unpadded_len(&input, &symbols, modes);
        prop_assert_eq!(predicted, actual);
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

/// Runs of data and control characters in any order, also at the start and end.
fn mixed_input_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    let bytes = |range| proptest::collection::vec(range, 1..12);
    let run = prop_oneof![
        bytes(0u8..=255),
        bytes(0x20u8..=0x5e),
        bytes(b'0'..=b'9'),
        bytes(b'A'..=b'Z'),
        bytes(b'a'..=b'z'),
    ]
    .prop_map(|run| run.into_iter().map(InputChar::Byte).collect::<Vec<_>>());
    let part = prop_oneof![
        4 => run,
        1 => Just(alloc::vec![InputChar::Fnc1]),
        1 => (0u32..=999999).prop_map(|n| alloc::vec![InputChar::Eci(n)]),
    ];
    let input = proptest::collection::vec(part, 0..6).prop_map(|parts| parts.concat());
    (input, 0..4).prop_map(|(input, envelope)| {
        let head = match envelope {
            0 => super::MACRO05_HEAD,
            1 => super::MACRO06_HEAD,
            _ => return input,
        };
        let to_input = crate::data::bytes_to_input;
        [to_input(head), input, to_input(super::MACRO_TRAIL)].concat()
    })
}

/// Check that the codewords give the input again, also with ECI and macros.
fn check_decoding(input: &[InputChar], codewords: &[u8]) -> Result<(), TestCaseError> {
    let (output, mut spans) = crate::decodation::decode_data_with_eci(codewords).unwrap();
    if matches!(codewords.first(), Some(&(super::MACRO05 | super::MACRO06))) {
        // the decoder adds a span for the trailer if there are others
        spans.pop();
    }
    let data = without_leading_fnc1(input);
    prop_assert_eq!(output, expected_decoding(data));
    prop_assert_eq!(spans, expected_eci_spans(data));
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn mixed_input(
        input in mixed_input_strategy(),
        mask in 1u8..64,
        symbols in symbols_strategy(),
        use_macros in any::<bool>(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let result = encode_input_internal(&input, &symbols, modes, use_macros);

        if modes.contains(EncodationType::Ascii) {
            let ascii = encode_input_internal(&input, &symbols, EncodationType::Ascii, false);
            if let Ok((_, ascii_size)) = ascii {
                prop_assert!(result.is_ok(), "ASCII fits {:?}, but got {:?}", ascii_size, result);
                let size = result.as_ref().unwrap().1;
                prop_assert!(size.num_data_codewords() <= ascii_size.num_data_codewords());
            }
        }

        if let Ok((codewords, _)) = result {
            check_decoding(&input, &codewords)?;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    /// The writer can write every plan and needs the number of codewords that the planner
    /// expects. The result must be the input again.
    #[test]
    fn writer_follows_plan(
        input in prop_oneof![mixed_input_strategy(), tiny_input_strategy()],
        mask in 1u8..64,
        symbols in prop_oneof![symbols_strategy(), small_symbols_strategy()],
        use_macros in any::<bool>(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let mut encoder = GenericDataEncoder::with_size(&input, &symbols, modes);
        if use_macros {
            encoder.use_macro_if_possible();
        }
        let (data, written) = (encoder.data, encoder.codewords.len());
        if let Some(plan) = optimize(data, written, &symbols, modes) {
            let len = plan.runs.iter().map(|run| run.len).sum::<usize>() + plan.ascii_rest;
            prop_assert_eq!(len, data.len());

            write_plan(&mut encoder.codewords, data, &plan).unwrap();
            let cost = optimize_cost(data, written, &symbols, modes);
            prop_assert_eq!(Some(encoder.codewords.len() - written), cost);

            // The decoder needs the padding to find the end of the last run
            encoder.add_padding(encoder.symbol_for(0).unwrap());
            check_decoding(&input, &encoder.codewords)?;
        }
    }
}

/// The same as [`encode_input_internal`], but with the writer.
fn encode_with_writer(
    input: &[InputChar],
    symbols: &SymbolList,
    modes: FlagSet<EncodationType>,
    use_macros: bool,
) -> Option<(Vec<u8>, SymbolSize)> {
    let mut encoder = GenericDataEncoder::with_size(input, symbols, modes);
    if use_macros {
        encoder.use_macro_if_possible();
    }
    let data = encoder.data;
    let plan = optimize(data, encoder.codewords.len(), symbols, modes)?;
    write_plan(&mut encoder.codewords, data, &plan).unwrap();
    let size = encoder.symbol_for(0).unwrap();
    encoder.add_padding(size);
    Some((encoder.codewords, size))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16384))]

    /// The writer gives the same symbol size and the same codewords as the other encoders,
    /// also with the padding.
    #[test]
    fn writer_matches_encoders(
        input in prop_oneof![
            10 => mixed_input_strategy(),
            10 => tiny_input_strategy(),
            10 => short_runs_strategy().prop_map(|data| crate::data::bytes_to_input(&data)),
            1 => long_run_strategy(),
        ],
        mask in prop_oneof![1u8..64, Just(63)],
        symbols in prop_oneof![symbols_strategy(), small_symbols_strategy()],
        use_macros in any::<bool>(),
    ) {
        let modes: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let expected = encode_input_internal(&input, &symbols, modes, use_macros).ok();
        let result = encode_with_writer(&input, &symbols, modes, use_macros);
        prop_assert_eq!(result, expected);
    }
}

/// Compare the search in `planner::boundary` with a search that keeps all plans.
fn check_boundary_search(
    input: &[InputChar],
    written: usize,
    symbols: &SymbolList,
    modes: FlagSet<EncodationType>,
) -> Result<(), TestCaseError> {
    let cost = optimize_cost(input, written, symbols, modes);
    // If there is no plan, then the exact search must not find one of any size
    let limit = cost.unwrap_or(usize::MAX);
    let exact = exact_cost(input, written, symbols, modes, limit);
    prop_assert_eq!(cost, exact);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    /// The search only keeps the shortest plan for each position and mode. This must
    /// not change the number of codewords.
    #[test]
    fn boundary_search_is_exact(
        input in prop_oneof![
            mixed_input_strategy(),
            short_runs_strategy().prop_map(|data| crate::data::bytes_to_input(&data)),
        ],
        written in 0usize..4,
        mask in 1u8..64,
        symbols in symbols_strategy(),
    ) {
        check_boundary_search(&input, written, &symbols, FlagSet::new_truncated(mask))?;
    }
}

/// About 250 bytes that only Base256 encodes well, with a few other characters around them.
fn long_run_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    let other = || proptest::collection::vec(prop::sample::select(&b"aA0*\x80"[..]), 0..8);
    let run = proptest::collection::vec(0x80u8..=0xff, 243..=251);
    (other(), run, other()).prop_map(|(before, run, after)| {
        crate::data::bytes_to_input(&[before, run, after].concat())
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Base256 needs a second length byte from 250 bytes on.
    #[test]
    fn boundary_search_is_exact_for_long_runs(
        input in long_run_strategy(),
        mask in prop_oneof![Just(u8::MAX), any::<u8>()],
        symbols in symbols_strategy(),
    ) {
        let modes = modes_from_mask(mask) | EncodationType::Base256;
        check_boundary_search(&input, 0, &symbols, modes)?;
    }
}

/// Let the encoder follow the plan that uses `modes[i]` for the character `i`.
///
/// If ASCII is not enabled, then only EDIFACT can switch to it. So a plan that goes from
/// another mode to ASCII gets an EDIFACT part without characters in between.
///
/// Return the number of codewords before the padding, or `None` if the plan is not possible.
/// The encoder can also write wrong data for such a plan, so this decodes the result.
fn encode_with_modes(
    input: &[InputChar],
    symbols: &SymbolList,
    enabled: FlagSet<EncodationType>,
    modes: &[EncodationType],
) -> Option<usize> {
    let mut plan = Vec::new();
    let mut previous = None;
    for (i, &mode) in modes.iter().enumerate() {
        if previous != Some(mode) {
            let left = modes.len() - i;
            if !enabled.contains(mode) && previous != Some(EncodationType::Edifact) {
                plan.push((left, EncodationType::Edifact));
            }
            plan.push((left, mode));
        }
        previous = Some(mode);
    }
    plan.push((0, modes.last().copied().unwrap_or(EncodationType::Ascii)));

    // The encoder panics if it cannot switch at a position, for example between two digits
    let result = std::panic::catch_unwind(|| {
        let mut encoder = GenericDataEncoder::with_size(input, symbols, enabled);
        let size = encoder.follow_plan(plan).ok()?;
        let len = encoder.codewords.len();
        encoder.add_padding(size);
        Some((len, encoder.codewords))
    });
    let (len, codewords) = result.ok()??;
    let data = without_leading_fnc1(input);
    let expected = (expected_decoding(data), expected_eci_spans(data));
    let decoded = crate::decodation::decode_data_with_eci(&codewords);
    (decoded == Ok(expected)).then_some(len)
}

/// Call `check` with each list of `len` elements from `modes`.
fn for_each_mode_list(
    modes: &[EncodationType],
    len: usize,
    mut check: impl FnMut(&[EncodationType]),
) {
    let mut list = alloc::vec![modes[0]; len];
    for number in 0..modes.len().pow(len as u32) {
        let mut number = number;
        for mode in &mut list {
            *mode = modes[number % modes.len()];
            number /= modes.len();
        }
        check(&list);
    }
}

/// Can a plan have this ASCII part if ASCII is not enabled?
///
/// Only EDIFACT can do this, and only for the last four characters.
fn is_short_ascii_end(modes: &[EncodationType]) -> bool {
    let is_not_ascii = |mode: &EncodationType| !mode.is_ascii();
    let before = modes.iter().take_while(|mode| is_not_ascii(mode)).count();
    modes.len() - before <= 4 && !modes[before..].iter().any(is_not_ascii)
}

/// Few characters in a small symbol, so that most inputs are close to the end of data rules.
fn tiny_input_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    let control = prop_oneof![
        Just(InputChar::Fnc1),
        prop::sample::select(&[3, 200, 20_000][..]).prop_map(InputChar::Eci),
    ];
    let byte = |bytes: &'static [u8]| prop::sample::select(bytes).prop_map(InputChar::Byte);
    let before = proptest::collection::vec(control.clone(), 0..3);
    let data = prop_oneof![
        proptest::collection::vec(byte(b"aA0"), 0..=10),
        proptest::collection::vec(byte(b"aAB01* !\r\x02\x80\xb0\xe1"), 0..=10),
        proptest::collection::vec(prop_oneof![6 => byte(b"aAB01*!\x80"), 1 => control], 0..=10),
    ];
    (before, data).prop_map(|(before, data)| [before, data].concat())
}

/// Symbol lists where each number of free codewords is likely for a tiny input.
fn small_symbols_strategy() -> impl Strategy<Value = SymbolList> {
    let small: Vec<SymbolSize> = enum_iterator::all::<SymbolSize>()
        .filter(|size| size.num_data_codewords() <= 20)
        .collect();
    prop_oneof![
        Just(SymbolList::default()),
        Just(SymbolList::with_extended_rectangles()),
        prop::sample::subsequence(small, 1..4).prop_map(SymbolList::with_whitelist),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Try all plans for very short inputs. This does not need any rule of a planner, so it
    /// also checks the end of data rules.
    #[test]
    fn boundary_search_finds_best_encoding(
        input in tiny_input_strategy(),
        mask in 1u8..64,
        symbols in small_symbols_strategy(),
    ) {
        let enabled: FlagSet<EncodationType> = FlagSet::new_truncated(mask);
        let mut modes: Vec<EncodationType> = enabled.into_iter().collect();
        if enabled.contains(EncodationType::Edifact) && !enabled.contains(EncodationType::Ascii) {
            modes.push(EncodationType::Ascii);
        }
        // The encoder writes some characters at the start without a plan
        let encoder = GenericDataEncoder::with_size(&input, &symbols, enabled);
        // With more characters there are too many plans
        let max_len = [10, 10, 7, 6, 5, 5][modes.len() - 1];
        let len = encoder.data.len().min(max_len);
        let input = &input[..input.len() - (encoder.data.len() - len)];
        let encoder = GenericDataEncoder::with_size(input, &symbols, enabled);
        let (data, written) = (encoder.data, encoder.codewords.len());

        let mut best = None;
        for_each_mode_list(&modes, data.len(), |list| {
            if enabled.contains(EncodationType::Ascii) || is_short_ascii_end(list) {
                let len = encode_with_modes(input, &symbols, enabled, list);
                best = best.into_iter().chain(len).min();
            }
        });

        let cost = optimize_cost(data, written, &symbols, enabled)
            .map(|cost| written + cost);
        prop_assert_eq!(cost, best);
    }
}
