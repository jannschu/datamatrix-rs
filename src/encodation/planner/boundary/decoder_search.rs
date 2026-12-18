//! A search over the states of the decoder, to find out which encodings are possible.
//!
//! [`exact`](super::exact) uses the end of data rules of the planner, so it cannot find a
//! rule that is missing there. This search knows no encoder. It only knows how a decoder
//! reads codewords, and asks for each number of codewords if a stream of exactly this
//! length decodes to the data.
//!
//! What a decoder reads next depends on the number of codewords that are left, and not on
//! those before. So the table goes from the end of the data to its start, and one table
//! has the answer for all symbol sizes.
//!
//! [`Rules`] can forbid streams that the decoder reads, but that the standard does not
//! allow. ASCII is always enabled here.

use alloc::{vec, vec::Vec};
use flagset::FlagSet;

use crate::encodation::{
    InputChar, UNLATCH, ascii, base256::randomize_255_state, c40, edifact,
    encodation_type::EncodationType, text, x12,
};

/// The largest number of codewords in the table. Base256 runs stay below 250 bytes, so
/// there is no second length byte.
const MAX_CODEWORDS: usize = 63;

/// Which streams are valid?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rules {
    /// ISO/IEC 16022, 5.2.5.2 word for word. A C40 or Text run ends after a complete
    /// character. Rule b) can fill up the last triple with one value if it fills the
    /// symbol. If one codeword is left, it has a character with one value, see rule d).
    Strict,
    /// The rules of the planner. A C40 or Text run can end after a shift, which is lost
    /// then. If one codeword is left, it has two digits, a character with one value, or a
    /// character of which the shift is already in the last triple.
    Planner,
    /// Everything that the decoder reads.
    Decoder,
}

/// What the decoder knows between two groups of codewords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ascii,
    /// C40 or Text with the shift for the next value.
    C40(Shift),
    Text(Shift),
    X12,
    Edifact,
}

/// The active shift from 0 (none) to 3, and if there was an Upper Shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shift {
    shift: u8,
    upper: bool,
}

impl Shift {
    const NONE: Self = Self {
        shift: 0,
        upper: false,
    };

    fn index(self) -> usize {
        usize::from(self.shift) * 2 + usize::from(self.upper)
    }

    fn all() -> impl Iterator<Item = Self> {
        (0..4).flat_map(|shift| [false, true].map(|upper| Self { shift, upper }))
    }
}

impl State {
    const COUNT: usize = 19;

    fn index(self) -> usize {
        match self {
            Self::Ascii => 0,
            Self::X12 => 1,
            Self::Edifact => 2,
            Self::C40(shift) => 3 + shift.index(),
            Self::Text(shift) => 11 + shift.index(),
        }
    }
}

/// The decoder reads `codewords`, writes `read` characters and goes to the state `to`.
#[derive(Debug, Clone)]
struct Move {
    codewords: Vec<u8>,
    read: usize,
    to: State,
}

/// For a suffix of the data, one set for each [`State`]. Bit `n` is set if the decoder can
/// read the suffix from there with exactly `n` codewords left.
type Column = [u64; State::COUNT];

/// The table for some data. It grows at the front of the data.
pub(super) struct DecoderSearch {
    rules: Rules,
    modes: FlagSet<EncodationType>,
    max_codewords: usize,
    /// The data from back to front.
    reversed: Vec<InputChar>,
    /// One column for each number of characters that are left.
    columns: Vec<Column>,
}

impl DecoderSearch {
    pub fn new(rules: Rules, modes: FlagSet<EncodationType>, max_codewords: usize) -> Self {
        assert!(max_codewords <= MAX_CODEWORDS);
        assert!(modes.contains(EncodationType::Ascii));
        let mut search = Self {
            rules,
            modes,
            max_codewords,
            reversed: vec![],
            columns: vec![],
        };
        search.add_column();
        search
    }

    pub fn with_data(mut self, data: &[InputChar]) -> Self {
        for &ch in data.iter().rev() {
            self.push_front(ch);
        }
        self
    }

    pub fn push_front(&mut self, ch: InputChar) {
        self.reversed.push(ch);
        self.add_column();
    }

    pub fn pop_front(&mut self) {
        self.reversed.pop();
        self.columns.pop();
    }

    pub fn data(&self) -> Vec<InputChar> {
        self.reversed.iter().rev().copied().collect()
    }

    /// Bit `n` is set if exactly `n` codewords can decode to the data.
    pub fn possible_lengths(&self) -> u64 {
        self.columns[self.reversed.len()][State::Ascii.index()]
    }

    /// The smallest symbol that can hold the data, as a number of codewords.
    pub fn shortest(&self) -> Option<usize> {
        let lengths = self.possible_lengths();
        (lengths != 0).then(|| lengths.trailing_zeros() as usize)
    }

    /// Some stream with exactly `length` codewords that decodes to the data.
    pub fn stream(&self, length: usize) -> Option<Vec<u8>> {
        let mut stream = vec![];
        let (mut state, mut left) = (State::Ascii, self.reversed.len());
        if !self.can_finish(state, left, length) {
            return None;
        }
        while stream.len() < length {
            let free = length - stream.len();
            if free < min_group(state) {
                state = State::Ascii;
            }
            if state == State::Ascii && left == 0 {
                write_padding(&mut stream, length);
                break;
            }
            let next = self
                .moves(state, left, stream.len())
                .into_iter()
                .find(|m| {
                    m.codewords.len() <= free
                        && self.can_finish(m.to, left - m.read, free - m.codewords.len())
                })
                .expect("the table has a way to the end");
            stream.extend_from_slice(&next.codewords);
            left -= next.read;
            state = next.to;
        }
        Some(stream)
    }

    fn can_finish(&self, state: State, left: usize, codewords: usize) -> bool {
        self.columns[left][state.index()] & (1 << codewords) != 0
    }

    fn add_column(&mut self) {
        let left = self.reversed.len();
        self.columns.push([0; State::COUNT]);
        let mut states = vec![State::Ascii];
        if self.modes.contains(EncodationType::X12) {
            states.push(State::X12);
        }
        if self.modes.contains(EncodationType::Edifact) {
            states.push(State::Edifact);
        }
        if self.modes.contains(EncodationType::C40) {
            states.extend(Shift::all().map(State::C40));
        }
        if self.modes.contains(EncodationType::Text) {
            states.extend(Shift::all().map(State::Text));
        }
        // The codewords of the moves do not matter here, only how many there are
        let moves: Vec<(State, Vec<Move>)> = states
            .into_iter()
            .map(|state| (state, self.moves(state, left, 0)))
            .collect();

        // All moves need codewords, so the entries for fewer codewords come first. A mode
        // that cannot read one more group goes on in ASCII, which is first in `states`.
        for free in 0..=self.max_codewords {
            for (state, moves) in &moves {
                let possible = if free == 0 {
                    left == 0 && self.can_end_symbol(*state)
                } else if free < min_group(*state) {
                    self.can_go_on_in_ascii(*state, left, free)
                        && self.can_finish(State::Ascii, left, free)
                } else {
                    // ASCII can always write the padding
                    (*state == State::Ascii && left == 0)
                        || moves.iter().any(|m| {
                            m.codewords.len() <= free
                                && self.can_finish(m.to, left - m.read, free - m.codewords.len())
                        })
                };
                if possible {
                    self.columns[left][state.index()] |= 1 << free;
                }
            }
        }
    }

    /// Can the symbol end here? The decoder never complains about a shift without a value.
    fn can_end_symbol(&self, state: State) -> bool {
        match (self.rules, state) {
            (Rules::Strict, State::C40(shift) | State::Text(shift)) => {
                // Rule b): the third value is a 0, which is Shift 1
                !shift.upper && shift.shift <= 1
            }
            _ => true,
        }
    }

    /// Can the last codewords be ASCII without an UNLATCH?
    fn can_go_on_in_ascii(&self, state: State, left: usize, free: usize) -> bool {
        let (shift, values) = match state {
            State::C40(shift) => (shift, c40::val_size as fn(InputChar) -> u8),
            State::Text(shift) => (shift, text::val_size as fn(InputChar) -> u8),
            _ => return true,
        };
        assert_eq!(free, 1);
        let one_value = left == 1 && values(self.reversed[0]) == 1;
        match self.rules {
            Rules::Decoder => true,
            Rules::Strict => shift == Shift::NONE && (left == 0 || one_value),
            Rules::Planner => shift != Shift::NONE || left != 1 || one_value,
        }
    }

    /// All moves from a state if `left` characters are left, without those that can only
    /// happen at the end of the symbol. `position` is the number of codewords before.
    fn moves(&self, state: State, left: usize, position: usize) -> Vec<Move> {
        let mut moves = vec![];
        let mut add = |codewords: &[u8], read, to| {
            moves.push(Move {
                codewords: codewords.to_vec(),
                read,
                to,
            });
        };
        let rest = |i: usize| (i < left).then(|| self.reversed[left - 1 - i]);
        match state {
            State::Ascii => {
                match rest(0) {
                    None => {}
                    Some(InputChar::Byte(ch @ 0..128)) => add(&[ch + 1], 1, state),
                    Some(InputChar::Byte(ch)) => add(&[ascii::UPPER_SHIFT, ch - 127], 1, state),
                    Some(InputChar::Fnc1) => add(&[ascii::FNC1], 1, state),
                    Some(InputChar::Eci(eci)) => add(&ascii::eci_codewords(eci), 1, state),
                }
                if let (Some(InputChar::Byte(a)), Some(InputChar::Byte(b))) = (rest(0), rest(1))
                    && a.is_ascii_digit()
                    && b.is_ascii_digit()
                {
                    add(&[130 + (a - b'0') * 10 + (b - b'0')], 2, state);
                }
                for (mode, latch, to) in [
                    (
                        EncodationType::C40,
                        ascii::LATCH_C40,
                        State::C40(Shift::NONE),
                    ),
                    (
                        EncodationType::Text,
                        ascii::LATCH_TEXT,
                        State::Text(Shift::NONE),
                    ),
                    (EncodationType::X12, ascii::LATCH_X12, State::X12),
                    (
                        EncodationType::Edifact,
                        ascii::LATCH_EDIFACT,
                        State::Edifact,
                    ),
                ] {
                    if self.modes.contains(mode) {
                        add(&[latch], 0, to);
                    }
                }
                if self.modes.contains(EncodationType::Base256) {
                    // The whole run is one move. A length of 0 (until the end of the
                    // symbol) is never better than the length itself below 250 bytes.
                    let mut run = vec![ascii::LATCH_BASE256, 0];
                    for length in 1..=left.min(self.max_codewords) {
                        let Some(InputChar::Byte(ch)) = rest(length - 1) else {
                            break;
                        };
                        run[1] = randomize_255_state(length as u8, position + 2);
                        run.push(randomize_255_state(ch, position + 2 + length));
                        add(&run, length, State::Ascii);
                    }
                }
            }
            State::X12 => {
                add(&[UNLATCH], 0, State::Ascii);
                if let (Some(a), Some(b), Some(c)) = (rest(0), rest(1), rest(2))
                    && let (Some(a), Some(b), Some(c)) = (x12_value(a), x12_value(b), x12_value(c))
                {
                    add(&triple([a, b, c]), 3, state);
                }
            }
            State::Edifact => {
                let mut values = [edifact::UNLATCH; 4];
                for read in 0..=4 {
                    let bits = values
                        .iter()
                        .enumerate()
                        // zeros after the UNLATCH
                        .map(|(i, &v)| if i <= read { u32::from(v) } else { 0 })
                        .fold(0, |bits, v| bits << 6 | v);
                    let [_, a, b, c] = bits.to_be_bytes();
                    let (codewords, to) = match read {
                        0 => (&[a][..], State::Ascii),
                        1 => (&[a, b][..], State::Ascii),
                        2 | 3 => (&[a, b, c][..], State::Ascii),
                        _ => (&[a, b, c][..], state),
                    };
                    add(codewords, read, to);
                    match rest(read) {
                        Some(InputChar::Byte(ch @ 32..=94)) if read < 4 => values[read] = ch & 63,
                        _ => break,
                    }
                }
            }
            State::C40(shift) | State::Text(shift) => {
                if self.rules != Rules::Strict || shift == Shift::NONE {
                    add(&[UNLATCH], 0, State::Ascii);
                }
                let is_text = matches!(state, State::Text(_));
                let mut partial = vec![([0; 3], 0, shift)];
                for i in 0..3 {
                    let mut longer = vec![];
                    for (values, read, shift) in partial {
                        for value in 0..40 {
                            let Some((output, shift)) = read_value(is_text, shift, value) else {
                                continue;
                            };
                            let read = match output {
                                None => read,
                                Some(ch) if rest(read) == Some(ch) => read + 1,
                                Some(_) => continue,
                            };
                            let mut values: [u8; 3] = values;
                            values[i] = value;
                            longer.push((values, read, shift));
                        }
                    }
                    partial = longer;
                }
                for (values, read, shift) in partial {
                    let to = if is_text {
                        State::Text(shift)
                    } else {
                        State::C40(shift)
                    };
                    add(&triple(values), read, to);
                }
            }
        }
        moves
    }
}

/// With fewer codewords left, the decoder reads ASCII.
fn min_group(state: State) -> usize {
    match state {
        State::Ascii => 1,
        State::C40(_) | State::Text(_) | State::X12 => 2,
        State::Edifact => 3,
    }
}

fn triple([a, b, c]: [u8; 3]) -> [u8; 2] {
    (1600 * u16::from(a) + 40 * u16::from(b) + u16::from(c) + 1).to_be_bytes()
}

/// Table 4 in ISO/IEC 16022.
fn x12_value(ch: InputChar) -> Option<u8> {
    let value = match ch {
        InputChar::Byte(13) => 0,
        InputChar::Byte(b'*') => 1,
        InputChar::Byte(b'>') => 2,
        InputChar::Byte(b' ') => 3,
        InputChar::Byte(ch @ b'0'..=b'9') => ch - b'0' + 4,
        InputChar::Byte(ch @ b'A'..=b'Z') => ch - b'A' + 14,
        _ => return None,
    };
    debug_assert!(x12::is_native_x12(ch));
    Some(value)
}

/// Read one value of C40 or Text, see tables C.1 and C.2 in ISO/IEC 16022.
///
/// Returns the character that is complete now and the next shift, or `None` for a value
/// that is not valid here.
fn read_value(is_text: bool, state: Shift, value: u8) -> Option<(Option<InputChar>, Shift)> {
    let Shift { shift, upper } = state;
    let (basic, other) = if is_text { (b'a', b'A') } else { (b'A', b'a') };
    let ch = match (shift, value) {
        (0, 0..=2) => {
            let shift = value + 1;
            return Some((None, Shift { shift, upper }));
        }
        (0, 3) => b' ',
        (0, 4..=13) => b'0' + value - 4,
        (0, 14..=39) => basic + value - 14,
        (1, 0..=31) => value,
        (2, 0..=14) => b'!' + value,
        (2, 15..=21) => b':' + value - 15,
        (2, 22..=26) => b'[' + value - 22,
        // The decoder keeps the Upper Shift here, but it has no use
        (2, 27) if !upper => return Some((Some(InputChar::Fnc1), Shift::NONE)),
        (2, 30) => {
            let upper = true;
            return Some((None, Shift { shift: 0, upper }));
        }
        (3, 0) => b'`',
        (3, 1..=26) => other + value - 1,
        (3, 27..=31) => b'{' + value - 27,
        _ => return None,
    };
    let ch = if upper { ch + 128 } else { ch };
    Some((Some(InputChar::Byte(ch)), Shift::NONE))
}

fn write_padding(stream: &mut Vec<u8>, length: usize) {
    stream.push(ascii::PAD);
    while stream.len() < length {
        let position = stream.len() + 1;
        let value = u16::from(ascii::PAD) + (149 * position as u16) % 253 + 1;
        stream.push(if value <= 254 { value } else { value - 254 } as u8);
    }
}

mod tests;
