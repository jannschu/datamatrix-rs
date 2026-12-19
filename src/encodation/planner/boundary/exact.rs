//! A slow but exact search to test the search in the parent module.
//!
//! It reads one character at a time and keeps all plans, also those with more
//! codewords and those inside of a group. So it does not need the reasons why the
//! parent module can ignore plans. Only the end of data rules are the same functions.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use flagset::FlagSet;

use super::{EDIFACT_EXIT, Table, Window, is_digit_pair};
use crate::{
    encodation::{InputChar, ascii, c40, edifact, encodation_type::EncodationType, text, x12},
    symbol_size::SymbolList,
};

const LATCHES: [(EncodationType, usize); 5] = [
    (EncodationType::C40, 1),
    (EncodationType::Text, 1),
    (EncodationType::X12, 1),
    (EncodationType::Edifact, 1),
    // also the first length byte
    (EncodationType::Base256, 2),
];

/// A plan up to some position, with all that matters for its rest.
#[derive(Debug, Clone, Copy, PartialEq)]
struct UnfinishedPlan {
    mode: EncodationType,
    /// Number of values (C40, Text) or characters (X12, EDIFACT) in the open group. For
    /// Base256 the number of bytes in the run.
    open: usize,
    /// All codewords so far, without the open group and the second length byte.
    codewords: usize,
}

/// All different plans at one position. A plan with more codewords than another one is
/// different.
type UnfinishedPlans = BTreeMap<(usize, usize, usize), UnfinishedPlan>;

/// Number of data codewords of the best plan, without `written`.
///
/// The arguments are the same as for [`optimize_cost`](super::optimize_cost). The result
/// is `None` if each plan needs more than `limit` codewords. A low limit makes the search
/// faster, because it removes the plans that cannot stay below it.
pub(crate) fn exact_cost(
    data: &[InputChar],
    written: usize,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
    limit: usize,
) -> Option<usize> {
    // only for the end of data rules
    let table = Table {
        data,
        capacities: symbol_list.data_capacities(),
        enabled_modes,
        max_codewords: 0,
        window: Window::new(),
        links: Vec::new(),
        best_end: None,
    };
    let capacity = symbol_list.iter().map(|s| s.num_data_codewords()).max()?;
    let max_codewords = capacity.min(limit.saturating_add(written));
    let min_codewords = min_codewords(data);
    let add = |plans: &mut UnfinishedPlans, plan: UnfinishedPlan, position: usize| {
        if plan.codewords + min_codewords[position] <= max_codewords {
            plans.insert((plan.mode.index(), plan.open, plan.codewords), plan);
        }
    };

    let mut best: Option<usize> = None;
    let mut plans = vec![UnfinishedPlans::new(); data.len() + 1];
    let start = UnfinishedPlan {
        mode: EncodationType::Ascii,
        open: 0,
        codewords: written,
    };
    add(&mut plans[0], start, 0);

    for position in 0..=data.len() {
        let rest = &data[position..];
        let mut here = core::mem::take(&mut plans[position]);
        if !rest.is_empty() {
            // Only for plans that did not switch here, so each mode reads something
            for plan in here.clone().into_values() {
                for next in switches(plan, enabled_modes) {
                    add(&mut here, next, position);
                }
            }
        }
        for plan in here.into_values() {
            if !rest.is_empty() && !enabled_modes.contains(plan.mode) {
                continue;
            }
            let last = position.checked_sub(1).map(|i| data[i]);
            for end in ends(&table, plan, last, rest).into_iter().flatten() {
                best = Some(best.map_or(end, |best| best.min(end)));
            }
            if let Some((read, next)) = read(plan, rest) {
                add(&mut plans[position + read], next, position + read);
            }
        }
    }
    best.map(|codewords| codewords - written)
        .filter(|&codewords| codewords <= limit)
}

/// For each position, the number of codewords that each plan needs at least for the rest.
///
/// No mode has more than two characters in one codeword, and only one if the character is
/// not in the ASCII range.
fn min_codewords(data: &[InputChar]) -> Vec<usize> {
    let mut half_codewords = 0;
    let mut result = vec![0; data.len() + 1];
    for (position, ch) in data.iter().enumerate().rev() {
        half_codewords += match ch {
            InputChar::Byte(128..) => 2,
            _ => 1,
        };
        result[position] = half_codewords / 2;
    }
    result
}

/// Switch to all other modes. This goes through ASCII, also if ASCII is not enabled.
fn switches(plan: UnfinishedPlan, enabled_modes: FlagSet<EncodationType>) -> Vec<UnfinishedPlan> {
    let unlatch = match (plan.mode, plan.open) {
        (EncodationType::Ascii, _) => 0,
        (EncodationType::C40 | EncodationType::Text | EncodationType::X12, 0) => 1,
        // fill up the triple, then UNLATCH
        (EncodationType::C40 | EncodationType::Text, _) => 3,
        (EncodationType::X12, _) => return vec![],
        (EncodationType::Edifact, open) => EDIFACT_EXIT[open],
        (EncodationType::Base256, run) => second_length_byte(run),
    };
    let codewords = plan.codewords + unlatch;
    LATCHES
        .into_iter()
        .chain([(EncodationType::Ascii, 0)])
        .filter(|&(mode, _)| mode != plan.mode && enabled_modes.contains(mode))
        .map(|(mode, latch)| UnfinishedPlan {
            mode,
            open: 0,
            codewords: codewords + latch,
        })
        .collect()
}

fn second_length_byte(run: usize) -> usize {
    usize::from(run >= 250)
}

/// Read the next character, or two digits in ASCII. Also return how many were read.
fn read(plan: UnfinishedPlan, rest: &[InputChar]) -> Option<(usize, UnfinishedPlan)> {
    let UnfinishedPlan {
        mode,
        open,
        codewords,
    } = plan;
    let ch = *rest.first()?;
    let mut characters = 1;
    // the new size of the open group, and the codewords to write
    let (open, new_codewords) = match mode {
        EncodationType::Ascii if ascii::two_digits_coming(rest) => {
            characters = 2;
            (0, 1)
        }
        EncodationType::Ascii => (0, ascii::encoding_size(&[ch])),
        EncodationType::C40 | EncodationType::Text => {
            if ch.is_eci() || (open == 0 && is_digit_pair(rest)) {
                return None;
            }
            let values = if mode == EncodationType::C40 {
                c40::val_size(ch)
            } else {
                text::val_size(ch)
            };
            let values = open + usize::from(values);
            (values % 3, values / 3 * 2)
        }
        EncodationType::X12 if !x12::is_native_x12(ch) => return None,
        EncodationType::X12 if open == 2 => (0, 2),
        EncodationType::Edifact if !edifact::is_encodable(ch) => return None,
        EncodationType::Edifact if open == 3 => (0, 3),
        EncodationType::X12 | EncodationType::Edifact => (open + 1, 0),
        EncodationType::Base256 if !matches!(ch, InputChar::Byte(_)) => return None,
        EncodationType::Base256 => (open + 1, 1),
    };
    let next = UnfinishedPlan {
        mode,
        open,
        codewords: codewords + new_codewords,
    };
    Some((characters, next))
}

/// The number of codewords if the mode encodes the rest with its end of data rules.
fn ends(
    table: &Table,
    plan: UnfinishedPlan,
    last: Option<InputChar>,
    rest: &[InputChar],
) -> [Option<usize>; 2] {
    let UnfinishedPlan {
        mode,
        open,
        codewords,
    } = plan;
    let end = match mode {
        EncodationType::Ascii if rest.is_empty() => return [table.if_it_fits(codewords), None],
        EncodationType::C40 | EncodationType::Text if open == 0 => {
            if rest.is_empty() || is_digit_pair(rest) {
                table.finish_at_boundary(codewords, rest)
            } else {
                None
            }
        }
        EncodationType::C40 | EncodationType::Text if rest.is_empty() => {
            last.and_then(|last| table.finish_c40(codewords, open, last))
        }
        EncodationType::X12 if open == 0 && rest.len() <= 2 => table.finish_x12(codewords, rest),
        EncodationType::Edifact if open == 0 && rest.len() <= 4 => {
            table.finish_edifact(codewords, rest)
        }
        EncodationType::Base256 if rest.is_empty() => {
            if second_length_byte(open) == 1 {
                table.finish_base256_long(codewords + 1, open)
            } else {
                table.finish_base256_short(codewords)
            }
        }
        _ => None,
    };
    let edifact_ends_in_ascii = mode == EncodationType::Edifact
        && !table.enabled_modes.contains(EncodationType::Ascii)
        && (1..=4).contains(&rest.len());
    let end_in_ascii = edifact_ends_in_ascii
        .then(|| codewords + EDIFACT_EXIT[open] + ascii::encoding_size(rest))
        .and_then(|codewords| table.if_it_fits(codewords));
    [end.map(|finish| finish.codewords), end_in_ascii]
}
