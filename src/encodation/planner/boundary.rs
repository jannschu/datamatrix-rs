//! Search for an optimal plan that steps from group boundary to group boundary.
//!
//! The modes write their codewords in groups, for example EDIFACT writes three
//! codewords for four characters. The search only compares plans at positions where
//! no group is open. There the number of codewords is an integer, and the plan with
//! fewer codewords is never worse: one codeword is enough to pay for the UNLATCH that
//! the other plan can save at the end of the data.
//!
//! This needs ASCII after the UNLATCH, also if ASCII is not enabled. The end of data
//! rules of all modes allow this, see [`Table::end_edifact_in_ascii`].
//!
//! There is one table entry for each input position and [`State`]. The entries are
//! filled from front to back, and each one has a link to the entry before it.

use alloc::{vec, vec::Vec};
use flagset::FlagSet;

use super::{Plan, Run};
use crate::{
    encodation::{InputChar, ascii, c40, edifact, encodation_type::EncodationType, text, x12},
    symbol_size::SymbolList,
};

#[cfg(test)]
pub(crate) mod exact;

#[cfg(test)]
use crate::encodation::{GenericDataEncoder, writer::write_plan};
#[cfg(test)]
use pretty_assertions::assert_eq;

/// A Base256 run with this many bytes needs a second length byte.
const BASE256_LONG_RUN: usize = 250;

/// The longest Base256 run that the length bytes can describe.
const BASE256_MAX_RUN: usize = 1555;

/// Codewords to write the last 0 to 3 characters of an EDIFACT run and the UNLATCH.
const EDIFACT_EXIT: [usize; 4] = [1, 2, 3, 3];

/// Find an optimal encodation plan.
///
/// `written` is the number of codewords that are already in the symbol. The mode before
/// `data` is ASCII, also if it is not enabled.
///
/// The result is `None` if the enabled modes cannot encode the data or if no symbol is
/// large enough.
pub(crate) fn optimize(
    data: &[InputChar],
    written: usize,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
) -> Option<Plan> {
    let (table, end) = Table::search(data, written, symbol_list, enabled_modes)?;
    Some(table.plan(&end))
}

/// Number of data codewords that the plan of [`optimize`] needs, without `written`.
#[cfg(test)]
pub(crate) fn optimize_cost(
    data: &[InputChar],
    written: usize,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
) -> Option<usize> {
    let (_, end) = Table::search(data, written, symbol_list, enabled_modes)?;
    Some(end.finish.codewords - written)
}

/// What the search must know at a position to continue from there.
///
/// This is the active mode. Base256 has two states, because a run from 250 bytes on has a
/// second length byte, and the shortest plan can be different for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ascii,
    C40,
    Text,
    X12,
    Edifact,
    Base256Short,
    Base256Long,
}

impl State {
    const COUNT: usize = 7;

    const ALL: [Self; Self::COUNT] = [
        Self::Ascii,
        Self::C40,
        Self::Text,
        Self::X12,
        Self::Edifact,
        Self::Base256Short,
        Self::Base256Long,
    ];

    fn mode(self) -> EncodationType {
        match self {
            Self::Ascii => EncodationType::Ascii,
            Self::C40 => EncodationType::C40,
            Self::Text => EncodationType::Text,
            Self::X12 => EncodationType::X12,
            Self::Edifact => EncodationType::Edifact,
            Self::Base256Short | Self::Base256Long => EncodationType::Base256,
        }
    }
}

/// The best known way to a position where `State` is active and no group is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    /// All codewords up to here, also those from before the search. The length bytes
    /// of an open Base256 run are included.
    codewords: usize,
    /// Position where the open Base256 run starts, 0 in the other modes.
    run_start: usize,
    /// The highest [`EncodationType::index`] of the modes so far.
    highest_mode: usize,
    /// Number of mode switches so far.
    switches: usize,
    /// Position and state of the entry before, `None` at the start.
    previous: Option<(usize, State)>,
}

impl Entry {
    /// Continue with `codewords` more codewords in the same mode.
    fn step(&self, from: (usize, State), codewords: usize) -> Self {
        Self {
            codewords: self.codewords + codewords,
            previous: Some(from),
            ..*self
        }
    }

    /// Go back to ASCII with `codewords` more codewords.
    fn switch_to_ascii(&self, from: (usize, State), codewords: usize) -> Self {
        Self {
            run_start: 0,
            switches: self.switches + 1,
            ..self.step(from, codewords)
        }
    }
}

/// An [`Entry`] in a form that is small and fast to compare.
///
/// There are seven of them for each character. Positions fit into 16 bits, because
/// [`Table::search`] only accepts data that can fit into a symbol.
#[derive(Debug, Clone, Copy)]
struct PackedEntry {
    /// The entry with the lowest key is the best one. From the highest to the lowest
    /// bits:
    ///
    /// - The number of codewords (24 bits).
    /// - The inverted start of the Base256 run (16 bits). Of two runs the one that
    ///   starts later is better, because it needs the second length byte later.
    /// - The highest mode (8 bits) and the number of switches (16 bits). They only
    ///   decide between plans of the same length.
    key: u64,
    previous: Option<(u16, State)>,
}

impl PackedEntry {
    /// No way to this position and state is known. Every other entry is better.
    const EMPTY: Self = Self {
        key: u64::MAX,
        previous: None,
    };

    fn pack(entry: &Entry) -> Self {
        let key = (entry.codewords as u64) << 40
            | u64::from(!(entry.run_start as u16)) << 24
            | (entry.highest_mode as u64) << 16
            | entry.switches as u64;
        let previous = entry.previous.map(|(pos, state)| (pos as u16, state));
        Self { key, previous }
    }

    fn unpack(&self) -> Option<Entry> {
        if self.key == Self::EMPTY.key {
            return None;
        }
        Some(Entry {
            codewords: (self.key >> 40) as usize,
            run_start: usize::from(!((self.key >> 24) as u16)),
            highest_mode: usize::from((self.key >> 16) as u8),
            switches: usize::from(self.key as u16),
            previous: self.previous.map(|(pos, state)| (pos.into(), state)),
        })
    }
}

/// How a mode encodes the rest of the data.
#[derive(Debug, Clone, Copy)]
struct Finish {
    /// All codewords before the padding, also those from before the search.
    codewords: usize,
    /// Number of characters at the end that are encoded in ASCII.
    ascii_rest: usize,
    /// Is there an UNLATCH or the length of the Base256 run? See [`Run::explicit_end`].
    explicit_end: bool,
}

/// The end of a complete plan.
#[derive(Debug, Clone, Copy)]
struct End {
    finish: Finish,
    highest_mode: usize,
    switches: usize,
    /// The last entry of the plan. The mode encodes the rest from there.
    last: (usize, State),
    /// Does the plan switch to ASCII for the last characters, although ASCII is not
    /// enabled? If not, the end of data rules of the last mode use ASCII for them.
    ascii_is_switch: bool,
}

impl End {
    fn key(&self) -> (usize, usize, usize) {
        (self.finish.codewords, self.highest_mode, self.switches)
    }
}

struct Table<'a> {
    data: &'a [InputChar],
    symbol_list: &'a SymbolList,
    enabled_modes: FlagSet<EncodationType>,
    /// Entries with more codewords than this cannot fit into any symbol.
    max_codewords: usize,
    /// For each position from 0 to `data.len()` one entry per [`State`].
    entries: Vec<[PackedEntry; State::COUNT]>,
    best_end: Option<End>,
}

impl<'a> Table<'a> {
    /// Fill the table and return it with the end of the best plan.
    fn search(
        data: &'a [InputChar],
        written: usize,
        symbol_list: &'a SymbolList,
        enabled_modes: FlagSet<EncodationType>,
    ) -> Option<(Self, End)> {
        // Do not allocate a table for data that cannot fit
        if data.len() > symbol_list.max_capacity() {
            return None;
        }
        let capacity = symbol_list.iter().map(|s| s.num_data_codewords()).max()?;
        let mut table = Self {
            data,
            symbol_list,
            enabled_modes,
            // A Base256 run that fills the symbol does not need its second length byte
            max_codewords: capacity + 1,
            entries: vec![[PackedEntry::EMPTY; State::COUNT]; data.len() + 1],
            best_end: None,
        };

        table.offer(
            0,
            State::Ascii,
            Entry {
                codewords: written,
                run_start: 0,
                highest_mode: EncodationType::Ascii.index(),
                switches: 0,
                previous: None,
            },
        );

        for position in 0..data.len() {
            // Each switch goes through ASCII, so the order is important here. Because of
            // this, ASCII also has entries if it is not enabled, but then it must not
            // encode characters. Other modes that are not enabled have no entries.
            table.switch_to_ascii(position);
            table.switch_from_ascii(position);
            for state in State::ALL {
                if state != State::Ascii || enabled_modes.contains(EncodationType::Ascii) {
                    table.step(position, state);
                }
            }
        }
        for state in State::ALL {
            table.finish(data.len(), state);
        }

        let end = table.best_end?;
        Some((table, end))
    }

    fn get(&self, position: usize, state: State) -> Option<Entry> {
        self.entries[position][state as usize].unpack()
    }

    /// Use `entry` if it is better than the one in the table.
    fn offer(&mut self, position: usize, state: State, entry: Entry) {
        if entry.codewords > self.max_codewords {
            return;
        }
        let entry = PackedEntry::pack(&entry);
        let best = &mut self.entries[position][state as usize];
        if entry.key < best.key {
            *best = entry;
        }
    }

    /// Use a complete plan if it is better than the best one so far.
    fn offer_end(&mut self, last: (usize, State), entry: &Entry, finish: Finish) {
        let end = End {
            finish,
            highest_mode: entry.highest_mode,
            switches: entry.switches,
            last,
            ascii_is_switch: false,
        };
        self.use_if_better(end);
    }

    fn use_if_better(&mut self, end: End) {
        if self.best_end.is_none_or(|best| end.key() < best.key()) {
            self.best_end = Some(end);
        }
    }

    /// Switch to ASCII from all other modes, with no group open.
    fn switch_to_ascii(&mut self, position: usize) {
        for state in State::ALL {
            let unlatch = match state {
                State::Ascii => continue,
                // the length tells where the run ends
                State::Base256Short | State::Base256Long => 0,
                State::C40 | State::Text | State::X12 | State::Edifact => 1,
            };
            if let Some(entry) = self.get(position, state) {
                let ascii = entry.switch_to_ascii((position, state), unlatch);
                self.offer(position, State::Ascii, ascii);
            }
        }
    }

    /// Switch from ASCII to all other modes.
    ///
    /// This is not necessary before two digits. ASCII can encode them in one codeword,
    /// and the other mode starts later. The plan does not get longer:
    ///
    /// - In C40 and Text the two digits are two values. Without them the run needs two
    ///   codewords less, or the same number. In the second case ASCII also encodes the
    ///   next characters, up to the first one that does not have three values. Each
    ///   character with three values needs two codewords in both modes. The last one
    ///   makes the run shorter by more than it needs in ASCII.
    /// - In X12 and EDIFACT, ASCII can encode the characters of a full group with the
    ///   same number of codewords or fewer.
    /// - In Base256 the two digits need two codewords.
    ///
    /// The last character for ASCII can be a digit with another digit after it. Then ASCII
    /// must encode both as a pair. This is one more character for the same number of
    /// codewords, and ASCII goes on to the next position where the mode can start. The
    /// property tests compare this rule with a search that does not have it.
    fn switch_from_ascii(&mut self, position: usize) {
        if self.enabled_modes.contains(EncodationType::Ascii)
            && ascii::two_digits_coming(&self.data[position..])
        {
            return;
        }
        let Some(entry) = self.get(position, State::Ascii) else {
            return;
        };
        // If ASCII did not write anything, then it is not a switch of its own, and
        // `left_mode` is the mode before it
        let (ascii_is_empty, left_mode) = match entry.previous {
            None => (true, None),
            Some((_, State::Ascii)) => (false, None),
            Some((_, state)) => (true, Some(state.mode())),
        };
        for state in State::ALL {
            let mode = state.mode();
            let codewords = match state {
                State::Ascii | State::Base256Long => continue,
                // also the first length byte
                State::Base256Short => 2,
                State::C40 | State::Text | State::X12 | State::Edifact => 1,
            };
            // The encoder has no way to leave a mode and go back to it at once
            if !self.enabled_modes.contains(mode) || left_mode == Some(mode) {
                continue;
            }
            let latch = Entry {
                run_start: if state == State::Base256Short {
                    position
                } else {
                    0
                },
                highest_mode: entry.highest_mode.max(mode.index()),
                switches: entry.switches + usize::from(!ascii_is_empty),
                ..entry.step((position, State::Ascii), codewords)
            };
            self.offer(position, state, latch);
        }
    }

    /// Write the next group, and all ways to end the mode inside of it.
    fn step(&mut self, position: usize, state: State) {
        let Some(entry) = self.get(position, state) else {
            return;
        };
        match state {
            State::Ascii => self.step_ascii(position, &entry),
            State::C40 => self.step_c40(position, state, &entry, c40::val_size),
            State::Text => self.step_c40(position, state, &entry, text::val_size),
            State::X12 => self.step_x12(position, &entry),
            State::Edifact => self.step_edifact(position, &entry),
            State::Base256Short | State::Base256Long => self.step_base256(position, state, &entry),
        }
    }

    fn step_ascii(&mut self, position: usize, entry: &Entry) {
        let rest = &self.data[position..];
        // The encoder always writes two digits as a pair
        let (read, codewords) = if ascii::two_digits_coming(rest) {
            (2, 1)
        } else {
            (1, ascii::encoding_size(&rest[..1]))
        };
        let next = entry.step((position, State::Ascii), codewords);
        self.offer(position + read, State::Ascii, next);
    }

    /// Read characters until the last triple of values is full.
    ///
    /// Scans that start at different positions and read the same character have
    /// different numbers of open values, or one would have ended where the other
    /// started. So a character is read at most three times.
    fn step_c40(
        &mut self,
        position: usize,
        state: State,
        entry: &Entry,
        val_size: fn(InputChar) -> u8,
    ) {
        let data = self.data;
        let from = (position, state);
        if is_digit_pair(&data[position..]) {
            // The encoder always uses ASCII for them
            self.finish(position, state);
            return;
        }
        let mut values = 0;
        for (i, &ch) in data.iter().enumerate().skip(position) {
            if ch.is_eci() {
                return;
            }
            values += usize::from(val_size(ch));
            let full_triples = values / 3 * 2;
            let open = values % 3;
            if open == 0 {
                self.offer(i + 1, state, entry.step(from, full_triples));
                return;
            }
            if i + 1 < data.len() {
                // fill up the triple, then UNLATCH
                self.offer(
                    i + 1,
                    State::Ascii,
                    entry.switch_to_ascii(from, full_triples + 3),
                );
            } else if let Some(finish) = self.finish_c40(entry.codewords + full_triples, open, ch) {
                self.offer_end(from, entry, finish);
            }
        }
    }

    fn step_x12(&mut self, position: usize, entry: &Entry) {
        let rest = &self.data[position..];
        if rest.len() <= 2 {
            self.finish(position, State::X12);
        } else if rest[..3].iter().all(|&ch| x12::is_native_x12(ch)) {
            let next = entry.step((position, State::X12), 2);
            self.offer(position + 3, State::X12, next);
        }
    }

    fn step_edifact(&mut self, position: usize, entry: &Entry) {
        let from = (position, State::Edifact);
        let rest = &self.data[position..];
        if rest.len() <= 4 {
            self.finish(position, State::Edifact);
        }
        let encodable = rest
            .iter()
            .take(4)
            .take_while(|&&ch| edifact::is_encodable(ch))
            .count();
        for (read, &codewords) in EDIFACT_EXIT.iter().enumerate().skip(1) {
            // `finish` handles a group that reads all characters
            if read <= encodable && read < rest.len() {
                self.offer(
                    position + read,
                    State::Ascii,
                    entry.switch_to_ascii(from, codewords),
                );
            }
        }
        if encodable == 4 {
            self.offer(position + 4, State::Edifact, entry.step(from, 3));
        }
        if !self.enabled_modes.contains(EncodationType::Ascii) {
            self.end_edifact_in_ascii(position, entry, encodable);
        }
    }

    /// Leave EDIFACT and encode the last one to four characters in ASCII, although ASCII
    /// is not enabled.
    ///
    /// EDIFACT can always do this without UNLATCH if at most two codewords are free. If
    /// this was the only way, then a plan could need more codewords before the end just
    /// to fill the symbol. The plan can leave EDIFACT inside a group of which `encodable`
    /// characters can be read, or directly after the latch.
    fn end_edifact_in_ascii(&mut self, position: usize, entry: &Entry, encodable: usize) {
        let rest = &self.data[position..];
        for (read, &exit) in EDIFACT_EXIT.iter().enumerate().take(encodable + 1) {
            let ascii_rest = &rest[read..];
            if !(1..=4).contains(&ascii_rest.len()) {
                continue;
            }
            let codewords = entry.codewords + exit + ascii::encoding_size(ascii_rest);
            if let Some(codewords) = self.if_it_fits(codewords) {
                self.use_if_better(End {
                    finish: Finish {
                        codewords,
                        ascii_rest: ascii_rest.len(),
                        explicit_end: true,
                    },
                    highest_mode: entry.highest_mode,
                    switches: entry.switches + 1,
                    last: (position, State::Edifact),
                    ascii_is_switch: true,
                });
            }
        }
    }

    fn step_base256(&mut self, position: usize, state: State, entry: &Entry) {
        if !matches!(self.data[position], InputChar::Byte(_)) {
            return;
        }
        let from = (position, state);
        let run = position + 1 - entry.run_start;
        if state == State::Base256Short && run >= BASE256_LONG_RUN {
            // also the second length byte
            self.offer(position + 1, State::Base256Long, entry.step(from, 2));
        } else {
            self.offer(position + 1, state, entry.step(from, 1));
        }
    }

    /// Let the mode encode all characters from `position` on, if it can do this with its
    /// end of data rules.
    ///
    /// The rules are the same as in the encoders. [`step_c40`](Self::step_c40) has the
    /// case where a C40 or Text triple is open.
    fn finish(&mut self, position: usize, state: State) {
        let Some(entry) = self.get(position, state) else {
            return;
        };
        let rest = &self.data[position..];
        let written = entry.codewords;
        let finish = match state {
            State::Ascii => self.if_it_fits(written).map(|codewords| Finish {
                codewords,
                ascii_rest: 0,
                explicit_end: true,
            }),
            // Here the rest is empty or two digits
            State::C40 | State::Text => self.finish_at_boundary(written, rest),
            State::X12 => self.finish_x12(written, rest),
            State::Edifact => self.finish_edifact(written, rest),
            State::Base256Short => self.finish_base256_short(written),
            State::Base256Long => self.finish_base256_long(written, position - entry.run_start),
        };
        if let Some(finish) = finish {
            self.offer_end((position, state), &entry, finish);
        }
    }

    /// Finish C40 or Text with one or two `open` values.
    ///
    /// The full triples are in `written`, and `last` is the last character.
    fn finish_c40(&self, written: usize, open: usize, last: InputChar) -> Option<Finish> {
        let free = self.symbol_list.space_left_for(written + open)? + open;
        let ascii_size = ascii::encoding_size(&[last]);
        match (open, free) {
            // the last character in ASCII, with UNLATCH if two codewords are free
            (1, 1 | 2) if ascii_size == 1 => Some(Finish {
                codewords: written + free,
                ascii_rest: 1,
                explicit_end: free == 2,
            }),
            // fill up the triple
            _ => self.finish_at_boundary(written + 2, &[]),
        }
    }

    /// Finish C40, Text or X12 with no group open. The rest is encoded in ASCII.
    ///
    /// The UNLATCH is missing only if there is no space for it. Without a rest, this is
    /// the UNLATCH for the padding, which needs ASCII.
    fn finish_at_boundary(&self, written: usize, rest: &[InputChar]) -> Option<Finish> {
        let codewords = written + ascii::encoding_size(rest);
        let free = self.symbol_list.space_left_for(codewords)?;
        Some(Finish {
            codewords: codewords + usize::from(free > 0),
            ascii_rest: rest.len(),
            explicit_end: free > 0,
        })
    }

    /// Finish X12 with at most two characters left. They are encoded in ASCII.
    fn finish_x12(&self, written: usize, rest: &[InputChar]) -> Option<Finish> {
        let ascii_size = ascii::encoding_size(rest);
        if ascii_size <= 1 {
            return self.finish_at_boundary(written, rest);
        }
        // More than one codeword always needs the UNLATCH
        Some(Finish {
            codewords: self.if_it_fits(written + 1 + ascii_size)?,
            ascii_rest: rest.len(),
            explicit_end: true,
        })
    }

    /// Finish EDIFACT with at most four characters left.
    fn finish_edifact(&self, written: usize, rest: &[InputChar]) -> Option<Finish> {
        // ASCII without UNLATCH, if at most two codewords are free. This also works
        // for control characters.
        let ascii_size = ascii::encoding_size(rest);
        if ascii_size <= 2 {
            let free = self.symbol_list.space_left_for(written + ascii_size)? + ascii_size;
            if free <= 2 {
                return Some(Finish {
                    codewords: written + ascii_size,
                    ascii_rest: rest.len(),
                    explicit_end: false,
                });
            }
        }
        // One last group. It always has space for the UNLATCH, because one or two
        // characters that fill the symbol are encoded in ASCII above.
        if !rest.iter().all(|&ch| edifact::is_encodable(ch)) {
            return None;
        }
        match rest.len() {
            // a full group, `step_edifact` reads it
            4 => None,
            read => Some(Finish {
                codewords: self.if_it_fits(written + EDIFACT_EXIT[read])?,
                ascii_rest: 0,
                explicit_end: true,
            }),
        }
    }

    /// Finish a Base256 run with one length byte in `written`.
    fn finish_base256_short(&self, written: usize) -> Option<Finish> {
        Some(Finish {
            codewords: written,
            ascii_rest: 0,
            // If the run fills the symbol, then the length byte is 0
            explicit_end: self.symbol_list.space_left_for(written)? > 0,
        })
    }

    /// Finish a Base256 run with two length bytes in `written`.
    fn finish_base256_long(&self, written: usize, run: usize) -> Option<Finish> {
        // If the run fills the symbol, then one length byte with a 0 is sufficient
        let fills_symbol = self.symbol_list.space_left_for(written - 1)? == 0;
        if !fills_symbol && run > BASE256_MAX_RUN {
            return None;
        }
        Some(Finish {
            codewords: written - usize::from(fills_symbol),
            ascii_rest: 0,
            explicit_end: !fills_symbol,
        })
    }

    fn if_it_fits(&self, codewords: usize) -> Option<usize> {
        self.symbol_list
            .space_left_for(codewords)
            .map(|_| codewords)
    }

    /// Follow the links back to the start and collect the runs.
    fn plan(&self, end: &End) -> Plan {
        let Finish {
            ascii_rest,
            mut explicit_end,
            ..
        } = end.finish;
        let mut runs = vec![];
        if end.ascii_is_switch {
            runs.push(Run {
                mode: EncodationType::Ascii,
                len: ascii_rest,
                explicit_end: true,
            });
        }
        // The end of the run that is active at `position`
        let mut run_end = self.data.len() - ascii_rest;
        let (mut position, mut state) = end.last;
        loop {
            let previous = self.get(position, state).and_then(|entry| entry.previous);
            let mode = state.mode();
            if previous.is_none_or(|(_, state)| state.mode() != mode) {
                let len = run_end - position;
                // ASCII without characters is only the way between two other modes
                if len > 0 || !mode.is_ascii() {
                    runs.push(Run {
                        mode,
                        len,
                        explicit_end,
                    });
                }
                // All runs before the last one have data after them
                explicit_end = true;
                run_end = position;
            }
            match previous {
                Some(previous) => (position, state) = previous,
                None => break,
            }
        }
        runs.reverse();
        Plan {
            runs,
            ascii_rest: if end.ascii_is_switch { 0 } else { ascii_rest },
        }
    }
}

/// Are there exactly two characters, and both are digits?
fn is_digit_pair(rest: &[InputChar]) -> bool {
    rest.len() == 2 && ascii::two_digits_coming(rest)
}

#[cfg(test)]
fn cost(
    data: &[InputChar],
    written: usize,
    symbols: &SymbolList,
    modes: impl Into<FlagSet<EncodationType>>,
) -> Option<usize> {
    optimize_cost(data, written, symbols, modes.into())
}

/// The mode switches of the best plan.
#[cfg(test)]
fn switches(
    data: &[u8],
    modes: impl Into<FlagSet<EncodationType>>,
) -> Option<Vec<(usize, EncodationType)>> {
    let plan = optimize(&super::input(data), 0, &SymbolList::default(), modes.into())?;
    Some(plan.switches())
}

/// One value is open at the end and one codeword is free in the symbol with 43
/// codewords. The last character needs two in ASCII, so it fills up the triple, and
/// the next symbol with 44 codewords is full.
#[test]
fn test_c40_one_value_left_at_next_symbol() {
    let data = [vec![b'A'; 58], vec![0xb0]].concat();
    let cost = cost(
        &super::input(&data),
        1,
        &SymbolList::with_extended_rectangles(),
        EncodationType::C40,
    );
    assert_eq!(cost, Some(43));
}

/// Nothing is left to encode, so no mode switch is necessary if ASCII is disabled.
#[test]
fn test_empty_without_ascii() {
    let modes = EncodationType::C40 | EncodationType::Base256;
    assert_eq!(cost(&[], 2, &SymbolList::default(), modes), Some(0));
    assert_eq!(switches(b"", modes), Some(vec![(0, EncodationType::Ascii)]));
}

/// The largest symbol has 1558 codewords. A run with 1556 bytes fills it, because it
/// needs only one length byte then.
#[test]
fn test_base256_fills_largest_symbol() {
    let symbols = SymbolList::default();
    for (len, expected) in [(1555, Some(1558)), (1556, Some(1558)), (1557, None)] {
        let data = vec![0x80; len];
        let cost = cost(&super::input(&data), 0, &symbols, EncodationType::all());
        assert_eq!(cost, expected, "{len} bytes");
        let expected =
            expected.map(|_| vec![(len, EncodationType::Base256), (0, EncodationType::Base256)]);
        assert_eq!(
            switches(&data, EncodationType::all()),
            expected,
            "{len} bytes"
        );
    }
}

#[test]
fn test_no_plan_if_nothing_fits() {
    let data = super::input(b"aaaa");
    let small = SymbolList::from(crate::SymbolSize::Square10);
    assert_eq!(cost(&data, 0, &small, EncodationType::all()), None);
    assert_eq!(cost(&data[..3], 0, &small, EncodationType::all()), Some(3));
    assert_eq!(cost(&data[..3], 1, &small, EncodationType::all()), None);
    let none = SymbolList::with_whitelist([]);
    assert_eq!(cost(&data, 0, &none, EncodationType::all()), None);
    assert_eq!(cost(&[], 0, &none, EncodationType::all()), None);
}

#[test]
fn test_control_characters_need_a_mode_that_has_them() {
    let symbols = SymbolList::default();
    let mut data = super::input(b"ABCABC");
    let all = EncodationType::all();

    // FNC1 has two values in C40: 14 values in 4 triples and 2 open ones
    data.extend([InputChar::Fnc1]);
    data.extend(super::input(b"ABCABC"));
    assert_eq!(cost(&data, 0, &symbols, EncodationType::C40), Some(12));
    for mode in [EncodationType::X12, EncodationType::Edifact] {
        assert_eq!(cost(&data, 0, &symbols, mode), None);
        assert!(cost(&data, 0, &symbols, mode | EncodationType::Ascii).is_some());
    }

    // ECI only exists in ASCII
    data[6] = InputChar::Eci(26);
    assert_eq!(cost(&data, 0, &symbols, EncodationType::C40), None);
    // latch, 2 triples, UNLATCH, 2 for the ECI, and again latch and 2 triples
    let expected = Some(6 + 2 + 5 + 1);
    let modes = EncodationType::Ascii | EncodationType::C40;
    assert_eq!(cost(&data, 0, &symbols, modes), expected);
    assert!(cost(&data, 0, &symbols, all) <= expected);
}

/// EDIFACT can encode the last four characters in ASCII, also if ASCII is not enabled.
#[test]
fn test_edifact_ends_in_ascii() {
    use EncodationType::*;
    let symbols = SymbolList::default();
    let check = |data: &[u8], control: Option<InputChar>, modes, expected| {
        let mut input = super::input(data);
        input.extend(control);
        let modes: FlagSet<EncodationType> = modes;
        assert_eq!(cost(&input, 0, &symbols, modes), expected, "{data:?}");
    };
    // latch, UNLATCH, 3 in ASCII
    check(b"aaa", None, Edifact.into(), Some(5));
    // latch, 4 characters in 3, UNLATCH, 4 in ASCII
    check(b"AAAAaaaa", None, Edifact.into(), Some(9));
    // more than four characters that EDIFACT does not have
    check(b"AAAAaaaaa", None, Edifact.into(), None);
    // latch, 3 characters and UNLATCH in 3, 2 for the ECI
    let eci = Some(InputChar::Eci(5));
    check(b"/&0", eci, Edifact | Base256, Some(6));
    // latch, 4 characters in 3, 3 characters and UNLATCH in 3, FNC1
    let fnc1 = Some(InputChar::Fnc1);
    check(b"10ABC!3", fnc1, C40 | X12 | Edifact | Base256, Some(8));
    // X12 and EDIFACT have the same length for the first three characters
    check(b" 1C 01Ac", fnc1, X12 | Edifact | Base256, Some(9));

    let ends_in_ascii = |data: &[u8], left| {
        let expected = vec![(data.len(), Edifact), (left, Ascii), (0, Ascii)];
        assert_eq!(switches(data, Edifact), Some(expected), "{data:?}");
    };
    ends_in_ascii(b"aaa", 3);
    ends_in_ascii(b"AAAAaaaa", 4);
    ends_in_ascii(b"AAAAAAAaa", 2);
}

/// A switch between two modes goes through ASCII, but the plan does not list this.
#[test]
fn test_switches() {
    use EncodationType::*;
    type Switches<'a> = &'a [(usize, EncodationType)];
    let cases: [(&[u8], Switches); 5] = [
        (b"", &[(0, Ascii)]),
        (b"ab", &[(0, Ascii)]),
        (b"AAAAAAAAA", &[(9, C40), (0, C40)]),
        (b"aaaaaaaaa", &[(9, Text), (0, Text)]),
        (
            b"AAAAAAAAAAAAaaaaaaaaaaaa",
            &[(24, C40), (12, Text), (0, Text)],
        ),
    ];
    for (data, expected) in cases {
        let modes = Ascii | C40 | Text;
        assert_eq!(switches(data, modes).as_deref(), Some(expected), "{data:?}");
    }
}

/// If the end of data rules of C40 encode the last character in ASCII, this is not a switch.
#[test]
fn test_switches_with_ascii_rest() {
    use EncodationType::*;
    assert_eq!(switches(b"AAAA", C40), Some(vec![(4, C40), (0, C40)]));
}

/// One case for each way to end a mode. The symbols have space for 3, 5, 8, 10, 12 and more
/// codewords.
#[test]
fn test_runs_at_the_end() {
    use EncodationType::*;
    type Runs<'a> = &'a [(EncodationType, usize, bool)];
    let check = |data: &[u8], modes, runs: Runs, ascii_rest| {
        let modes: FlagSet<EncodationType> = modes;
        let plan = optimize(&super::input(data), 0, &SymbolList::default(), modes);
        let runs = runs
            .iter()
            .map(|&(mode, len, explicit_end)| Run {
                mode,
                len,
                explicit_end,
            })
            .collect();
        assert_eq!(plan, Some(Plan { runs, ascii_rest }), "{data:?}");
    };
    check(b"", Ascii.into(), &[], 0);
    check(b"ab", Ascii.into(), &[(Ascii, 2, true)], 0);

    // C40 with no open value: the symbol is full, or it needs the UNLATCH for padding
    check(b"AAA", C40.into(), &[(C40, 3, false)], 0);
    check(b"AAAAAAAAA", C40.into(), &[(C40, 9, true)], 0);
    // two digits in ASCII
    check(b"AAA12", C40.into(), &[(C40, 3, true)], 2);
    check(b"AAAAAAAAA12", C40.into(), &[(C40, 9, false)], 2);
    // two open values
    check(b"AA", C40.into(), &[(C40, 2, false)], 0);
    check(b"AAAAAAAA!", Text | C40, &[(C40, 8, false)], 1);
    // one open value: the last character in ASCII, with and without UNLATCH
    check(b"AAAA", C40.into(), &[(C40, 3, true)], 1);
    check(b"AAAAAAAAAA", C40.into(), &[(C40, 9, false)], 1);
    check(b"AB!", C40.into(), &[(C40, 2, true)], 1);
    check(b"aaaa", Text.into(), &[(Text, 3, true)], 1);
    // the last character needs two codewords in ASCII
    check(b"\x8b", C40.into(), &[(C40, 1, false)], 0);

    check(b"AAA", X12.into(), &[(X12, 3, false)], 0);
    check(b"AAAAAAAAA", X12.into(), &[(X12, 9, true)], 0);
    check(b"AAAAAAAAAA", X12.into(), &[(X12, 9, false)], 1);
    check(b"AAAAA", X12.into(), &[(X12, 3, true)], 2);

    // at most two codewords are free
    check(b"AAAA", Edifact.into(), &[(Edifact, 4, false)], 0);
    check(b"AA", Edifact.into(), &[(Edifact, 0, false)], 2);
    check(b"AAA", Edifact.into(), &[(Edifact, 3, true)], 0);
    // a switch to ASCII, although it is not enabled
    check(
        b"aaa",
        Edifact.into(),
        &[(Edifact, 0, true), (Ascii, 3, true)],
        0,
    );

    // the run fills the symbol or not, with one or two length bytes
    for (len, explicit_end) in [(1, false), (2, true), (277, true), (278, false)] {
        let runs = [(Base256, len, explicit_end)];
        check(&vec![0x80; len], Base256.into(), &runs, 0);
    }

    // a run before another one always tells where it ends
    check(
        b"AAAAAAAAAAAAaaaaaaaaaaaa",
        C40 | Text,
        &[(C40, 12, true), (Text, 12, true)],
        0,
    );
}

/// The number of codewords where the group position matters.
#[test]
fn test_cost_at_group_positions() {
    let cases: [(&[u8], usize); 8] = [
        // EDIFACT must start at the second character to end without an UNLATCH
        (b"(3KF1/=0!eR", 10),
        // C40 must start at the second character to fill the symbol
        (b"E0BAAAB\xc8", 8),
        // EDIFACT ends in ASCII
        (b"2aAAA/&.!/.01", 11),
        // the digit pairs must be 50, 34, 70 and not 03, 47, 01
        (b"fedecffd5034701B DE0", 16),
        // X12 and the digits in ASCII without UNLATCH
        (b"*********00", 8),
        // six digits at the end are better in ASCII
        (b"c0c0ccaab225325", 11),
        (b"abcdefghijkl123456", 13),
        (b"Order number 123456", 14),
    ];
    for (data, expected) in cases {
        let data = super::input(data);
        let cost = cost(&data, 0, &SymbolList::default(), EncodationType::all());
        assert_eq!(cost, Some(expected), "{data:?}");
    }
}

/// A Base256 run with 250 or more bytes needs a second length byte, but not if it fills
/// the symbol. So it can be better to start the run later.
#[test]
fn test_long_base256_runs() {
    const FULL: [usize; 2] = [280, 1558];
    let symbols = SymbolList::default();
    let all = EncodationType::all();
    for before in 0..=5 {
        for high in (244..=256).chain(272..=281).chain(1548..=1557) {
            // Each byte needs one codeword: `a` in ASCII and the others in Base256. Then
            // there are the latch and one length byte. The bytes are more expensive in all
            // other modes, so nothing can save the second length byte.
            let size = before + high + 2;
            let size = size + usize::from(high >= 250 && !FULL.contains(&size));
            let expected = Some(size).filter(|&size| size <= 1558);

            let data = [vec![b'a'; before], vec![0x80; high]].concat();
            let input = super::input(&data);
            let message = alloc::format!("{before} times `a`, {high} high bytes");
            assert_eq!(cost(&input, 0, &symbols, all), expected, "{message}");

            // the encoder and the writer must be able to follow the plan
            let Some(plan) = optimize(&input, 0, &symbols, all) else {
                continue;
            };
            let mut encoder = GenericDataEncoder::with_size(&input, &symbols, all);
            let symbol = encoder.follow_plan(plan.switches()).unwrap();
            assert_eq!(Some(encoder.codewords.len()), expected, "{message}");
            let mut codewords = vec![];
            write_plan(&mut codewords, &input, &plan).unwrap();
            assert!(codewords == encoder.codewords, "{message}");
            encoder.add_padding(symbol);
            let decoded = crate::data::decode_data(&encoder.codewords);
            assert_eq!(decoded, Ok(data), "{message}");
        }
    }
}

#[test]
fn test_pack_entry() {
    let entries = [
        (1559, 3116, 5, 3116, Some((3116, State::Base256Long))),
        (0, 0, 0, 0, None),
    ];
    for (codewords, run_start, highest_mode, switches, previous) in entries {
        let entry = Entry {
            codewords,
            run_start,
            highest_mode,
            switches,
            previous,
        };
        let packed = PackedEntry::pack(&entry);
        assert!(packed.key < PackedEntry::EMPTY.key);
        assert_eq!(packed.unpack(), Some(entry));
    }
    assert_eq!(PackedEntry::EMPTY.unpack(), None);
}

/// The other modes do not start before two digits, but this must not make a plan longer.
#[test]
fn test_digits_before_other_modes() {
    let cases: [(&[u8], usize); 5] = [
        // C40 could start at the digits and fill the symbol
        (b"a12AAAAAAAAAA\xc1", 12),
        (b"A12aaaaaaaaaa\xe1", 12),
        // three values per character after the digits
        (b"12\xc1\xc1\xc1\xc1", 7),
        // all digits
        (b"12345678901234567890", 10),
        (b"123456789", 5),
    ];
    for (data, expected) in cases {
        let data = super::input(data);
        let symbols = SymbolList::default();
        let cost = |modes: FlagSet<EncodationType>| cost(&data, 0, &symbols, modes);
        assert_eq!(cost(EncodationType::all()), Some(expected), "{data:?}");
    }
    // Without ASCII the other modes must read the digits
    let digits = super::input(b"123456");
    let cost = cost(&digits, 0, &SymbolList::default(), EncodationType::C40);
    assert_eq!(cost, Some(5));
}
