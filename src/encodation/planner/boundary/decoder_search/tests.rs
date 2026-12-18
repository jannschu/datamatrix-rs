use alloc::{vec, vec::Vec};
use std::{
    println,
    sync::atomic::{AtomicUsize, Ordering},
};

use flagset::FlagSet;
use proptest::prelude::*;

use super::{DecoderSearch, Rules};
use crate::{
    data::decode_data,
    encodation::{
        InputChar, ascii, c40, encodation_type::EncodationType, planner::optimize_cost, text,
    },
    symbol_size::{SymbolList, SymbolSize},
};

/// The fewest codewords that a symbol must have for the planner to find a plan.
fn planner_shortest(data: &[InputChar], modes: FlagSet<EncodationType>) -> Option<usize> {
    // There is no symbol for each number of codewords, so some are already written
    let symbol = SymbolSize::Square32;
    let size = symbol.num_data_codewords();
    let symbols = SymbolList::from(symbol);
    (0..=size).find(|&free| optimize_cost(data, size - free, &symbols, modes).is_some())
}

fn input(bytes: &[u8]) -> Vec<InputChar> {
    bytes.iter().map(|&b| InputChar::Byte(b)).collect()
}

/// What the decoder returns, or `None` if it treats the data in a special way.
fn decoded(data: &[InputChar]) -> Option<Vec<u8>> {
    if data.first() == Some(&InputChar::Fnc1) {
        return None;
    }
    data.iter()
        .map(|ch| match ch {
            InputChar::Byte(b) => Some(*b),
            InputChar::Fnc1 => Some(29),
            InputChar::Eci(_) => None,
        })
        .collect()
}

/// Is this a character that needs a shift in `mode`, but only one codeword in ASCII?
fn is_short_with_shift(ch: InputChar, val_size: fn(InputChar) -> u8) -> bool {
    val_size(ch) == 2 && ascii::encoding_size(&[ch]) == 1
}

/// Compare the planner with the search. Returns the codewords that the planner needs, and
/// those that are necessary with each rule set.
fn compare(searches: &[DecoderSearch; 3]) -> (usize, [usize; 3]) {
    let data = searches[0].data();
    let max = searches[0].max_codewords;
    let planner = planner_shortest(&data, searches[0].modes).unwrap();
    let shortest = [0, 1, 2].map(|i| {
        let shortest = searches[i].shortest().unwrap();
        // More space never hurts
        let lengths = u64::MAX >> (63 - max) >> shortest << shortest;
        assert_eq!(searches[i].possible_lengths(), lengths, "{data:?}");
        shortest
    });
    let [_, same_rules, decoder] = shortest;
    assert_eq!(planner, same_rules, "{data:?}");
    assert!(planner == decoder || planner == decoder + 1, "{data:?}");
    if planner != decoder {
        let last = *data.last().unwrap();
        assert!(
            is_short_with_shift(last, c40::val_size) || is_short_with_shift(last, text::val_size),
            "{data:?}"
        );
    }
    if let Some(expected) = decoded(&data) {
        for search in searches {
            let stream = search.stream(search.shortest().unwrap()).unwrap();
            assert_eq!(decode_data(&stream), Ok(expected.clone()), "{stream:?}");
        }
    }
    (planner, shortest)
}

fn searches(modes: FlagSet<EncodationType>, max_codewords: usize) -> [DecoderSearch; 3] {
    [Rules::Strict, Rules::Planner, Rules::Decoder]
        .map(|rules| DecoderSearch::new(rules, modes, max_codewords))
}

/// Compare for all data up to a length.
fn visit(searches: &mut [DecoderSearch; 3], alphabet: &[InputChar], max_len: usize) {
    compare(searches);
    if max_len > 0 {
        for &ch in alphabet {
            searches.iter_mut().for_each(|search| search.push_front(ch));
            visit(searches, alphabet, max_len - 1);
            searches.iter_mut().for_each(DecoderSearch::pop_front);
        }
    }
}

/// Call `work` with the numbers below `count`, in some threads.
fn in_parallel(count: usize, work: impl Fn(usize) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    work(i);
                }
            });
        }
    });
}

/// The search must know all data that the decoder can read from `length` codewords.
fn check_all_streams(length: usize) {
    let total = AtomicUsize::new(0);
    in_parallel(256, |first| {
        // A leading FNC1 and the macros are not part of the data
        if matches!(first, 232 | 236 | 237) {
            return;
        }
        let mut results = vec![];
        let mut stream = vec![0; length];
        stream[0] = first as u8;
        for rest in 0..1usize << (8 * (length - 1)) {
            for (i, codeword) in stream[1..].iter_mut().enumerate() {
                *codeword = (rest >> (8 * i)) as u8;
            }
            // FNC1 and the byte 29 look the same
            if let Ok(mut data) = decode_data(&stream)
                && !data.contains(&29)
            {
                data.reverse();
                results.push(data);
            }
        }
        // Data with the same end uses the same columns
        results.sort_unstable();
        results.dedup();
        total.fetch_add(results.len(), Ordering::Relaxed);
        let mut search = DecoderSearch::new(Rules::Decoder, FlagSet::full(), length);
        let mut previous: &[u8] = &[];
        for reversed in &results {
            let same = previous
                .iter()
                .zip(reversed)
                .take_while(|(a, b)| a == b)
                .count();
            for _ in same..previous.len() {
                search.pop_front();
            }
            for &b in &reversed[same..] {
                search.push_front(InputChar::Byte(b));
            }
            previous = reversed;
            assert!(search.possible_lengths() >> length == 1, "{reversed:?}");
        }
    });
    println!("length {length}: {total:?} results");
}

#[test]
fn test_all_streams_of_two_codewords() {
    check_all_streams(1);
    check_all_streams(2);
}

#[test]
#[ignore = "only fast with optimization"]
fn test_all_streams_of_three_codewords() {
    check_all_streams(3);
}

/// The last codeword has the `!` without an UNLATCH before it. Rule d) in 5.2.5.2 of
/// ISO/IEC 16022 only allows this for a character with one value.
#[test]
fn test_decoder_reads_shorter_stream() {
    let searches = searches(FlagSet::full(), 12).map(|s| s.with_data(&input(b"abcdefghi!")));
    assert_eq!(compare(&searches), (9, [9, 9, 8]));
    assert_eq!(
        searches[2].stream(8).unwrap(),
        [239, 89, 233, 109, 36, 128, 95, b'!' + 1]
    );
}

/// The planner writes two digits into the last codeword, which rule d) does not allow.
#[test]
fn test_strict_rules_need_more_codewords() {
    let searches = searches(FlagSet::full(), 12).map(|s| s.with_data(&input(b"abcdef12")));
    assert_eq!(compare(&searches), (6, [7, 6, 6]));
}

#[test]
fn test_planner_is_optimal_for_all_short_data() {
    let mut all_classes = input(b"1Aa *!\r\n_{\xb0\xe1\x85");
    all_classes.extend([InputChar::Fnc1, InputChar::Eci(3)]);
    for (alphabet, max_len) in [(all_classes, 2), (input(b"a!1A"), 5), (input(b"a!"), 9)] {
        let mut searches = searches(FlagSet::full(), 2 * max_len + 4);
        visit(&mut searches, &alphabet, max_len);
    }
}

fn data_strategy() -> impl Strategy<Value = Vec<InputChar>> {
    let runs = prop_oneof![
        4 => proptest::collection::vec(b'a'..=b'z', 1..10),
        4 => proptest::collection::vec(b'A'..=b'Z', 1..10),
        2 => proptest::collection::vec(b'0'..=b'9', 1..8),
        2 => proptest::collection::vec(0x20..0x5fu8, 1..8),
        1 => proptest::collection::vec(0..128u8, 1..4),
        1 => proptest::collection::vec(any::<u8>(), 1..4),
    ]
    .prop_map(|bytes| input(&bytes));
    let control = prop_oneof![Just(InputChar::Fnc1), Just(InputChar::Eci(3))];
    let part = prop_oneof![12 => runs, 1 => control.prop_map(|ch| vec![ch])];
    proptest::collection::vec(part, 0..6).prop_map(|parts| {
        let mut data = parts.concat();
        data.truncate(28);
        data
    })
}

proptest! {
    /// The planner is optimal for its own rules. If the decoder can read a shorter stream,
    /// it is one codeword shorter, and the last character needs a shift.
    #[test]
    fn planner_is_optimal(data in data_strategy(), mask in 0u8..32) {
        let modes = FlagSet::new_truncated(mask << 1) | EncodationType::Ascii;
        compare(&searches(modes, 60).map(|search| search.with_data(&data)));
    }
}

/// This visits about two million inputs.
#[test]
#[ignore = "only fast with optimization"]
fn test_planner_is_optimal_for_more_short_data() {
    let mut all_classes = input(b"1Aa *!\r\n_{\xb0\xe1\x85");
    all_classes.extend([InputChar::Fnc1, InputChar::Eci(3)]);
    let all = FlagSet::full();
    let with_ascii = |mode| EncodationType::Ascii | mode;
    let runs = [
        (all_classes, 5, all),
        (input(b"a!1A"), 9, all),
        (input(b"a!"), 15, all),
        (input(b"aA1"), 11, all),
        (input(b"A*!"), 10, all),
        (input(b"A_a"), 10, all),
        (input(b"a{\xe1\x85"), 8, all),
        (input(b"a!1A"), 8, with_ascii(EncodationType::C40)),
        (input(b"a!1A"), 8, with_ascii(EncodationType::Text)),
        (input(b"A*1\r"), 8, with_ascii(EncodationType::X12)),
        (input(b"A!1_"), 8, with_ascii(EncodationType::Edifact)),
        (input(b"a1\xe1"), 9, with_ascii(EncodationType::Base256)),
    ];
    in_parallel(runs.len(), |i| {
        let (alphabet, max_len, modes) = &runs[i];
        visit(&mut searches(*modes, 2 * max_len + 4), alphabet, *max_len);
    });
}
