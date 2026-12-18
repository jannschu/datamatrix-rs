use flagset::FlagSet;

use super::Plan;
use crate::{
    encodation::{InputChar, encodation_type::EncodationType},
    symbol_size::SymbolList,
};

use super::generic::GenericPlan;

#[cfg(test)]
use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
use pretty_assertions::assert_eq;

/// Find an optimal encodation plan.
///
/// # Arguments
///
/// - The current rest of the input characters are given in `data`.
/// - In `written` the number of codewords (length of encoding) generated so far is given.
/// - `mode` is the currently active encodation mode.
/// - `symbol_list` is the set of symbol sizes the result may use.
/// - `enabled_modes` restricts which encodation modes the plan may switch to.
pub(crate) fn optimize(
    data: &[InputChar],
    written: usize,
    mode: EncodationType,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
) -> Option<Vec<(usize, EncodationType)>> {
    let mut plan = optimize_plan(
        data,
        written,
        mode,
        symbol_list,
        enabled_modes,
        remove_hopeless_cases,
    )?;
    plan.switches.push((0, plan.current()));

    // Remove a "switch" to ASCII if we are at the very beginning
    if written == 0 && plan.switches[0] == (data.len(), EncodationType::Ascii) {
        plan.switches.remove(0);
    }

    Some(plan.switches)
}

/// Number of data codewords the optimal plan would use.
///
/// This is the cost the [`optimize`] plan is built to minimise. The actual
/// encoder is expected to emit exactly this many codewords (before padding);
/// see the consistency proptests.
#[cfg(test)]
pub(crate) fn optimize_cost(
    data: &[InputChar],
    written: usize,
    mode: EncodationType,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
) -> Option<usize> {
    optimize_plan(
        data,
        written,
        mode,
        symbol_list,
        enabled_modes,
        remove_hopeless_cases,
    )
    .map(|plan| plan.cost().ceil_codewords())
}

/// Like [`optimize_cost`], but only merge plans with the same state.
///
/// This search never drops a plan that could win, so it finds the true minimum.
/// It is too slow for long inputs.
#[cfg(test)]
pub(crate) fn exhaustive_cost(
    data: &[InputChar],
    written: usize,
    mode: EncodationType,
    symbol_list: &SymbolList,
    enabled_modes: FlagSet<EncodationType>,
) -> Option<usize> {
    let merge_same_state = |list: &mut Vec<GenericPlan>| {
        // Each plan can switch to any mode for less than this, so a plan that is
        // further behind cannot win.
        let limit = list.iter().map(Plan::cost).min().unwrap_or(0.into()) + 8;
        let mut unique: Vec<GenericPlan> = Vec::new();
        for plan in list.drain(..) {
            if plan.cost() <= limit && !unique.iter().any(|other| other.has_same_state(&plan)) {
                unique.push(plan);
            }
        }
        *list = unique;
    };
    optimize_plan(
        data,
        written,
        mode,
        symbol_list,
        enabled_modes,
        merge_same_state,
    )
    .map(|plan| plan.cost().ceil_codewords())
}

/// Run the shortest-path search and return the winning plan (before its
/// `switches` are finalised for the encoder).
///
/// After each character `prune` removes plans that are not needed any more.
fn optimize_plan<'a>(
    data: &'a [InputChar],
    written: usize,
    mode: EncodationType,
    symbol_list: &'a SymbolList,
    enabled_modes: FlagSet<EncodationType>,
    prune: impl Fn(&mut Vec<GenericPlan<'a>>),
) -> Option<GenericPlan<'a>> {
    let start_plan = GenericPlan::for_mode(mode, data, written, symbol_list);

    let mut plans = Vec::with_capacity(36);
    let mut new_plan = Vec::with_capacity(36);

    let first_iteration = if enabled_modes.contains(mode) {
        plans.push(start_plan);
        0usize
    } else {
        // these plans already read the first character
        start_plan.add_switches(&mut plans, data.len(), true, enabled_modes);
        1
    };

    for iteration in first_iteration.. {
        let mut at_end = false;
        let use_as_start = iteration == 0;

        // is zero for empty data, also if we start with iteration 1
        let rest_chars = data.len().saturating_sub(iteration);
        for mut plan in plans.drain(0..) {
            let plan_copy_before_step = plan.clone();
            let result = if let Some(result) = plan.step() {
                result
            } else {
                plan_copy_before_step.add_switches(
                    &mut new_plan,
                    rest_chars, // chars left
                    use_as_start,
                    enabled_modes,
                );
                // remove plan, it can not process input
                continue;
            };
            new_plan.push(plan);

            // we then add mode switches to all other modes, unless
            // the step was optimal (unbeatable) or we are at the end.
            if !result.unbeatable && !result.end {
                // this also calls step() one time.
                plan_copy_before_step.add_switches(
                    &mut new_plan,
                    rest_chars,
                    use_as_start,
                    enabled_modes,
                );
            }
            if result.end {
                // since all modes step one character at a time,
                // we can set this for all modes
                at_end = true;
            }
            assert_eq!(result.end, at_end);
        }

        prune(&mut new_plan);

        if new_plan.is_empty() {
            return None;
        }

        if at_end {
            // all plans are at the end of data, pick the best one
            let plan = new_plan
                .into_iter()
                .min_by_key(|p| {
                    // To decide a tie we use the ordering given by ".index()"
                    let max_enc = p.switches.iter().map(|e| e.1.index()).max().unwrap();
                    (p.cost().ceil(), max_enc, p.switches.len())
                })
                .unwrap();
            return Some(plan);
        }
        core::mem::swap(&mut plans, &mut new_plan);
    }
    unreachable!()
}

// Only keep one minimizer for every start mode.
fn remove_hopeless_cases(list: &mut Vec<GenericPlan>) {
    list.sort_unstable_by_key(Plan::cost);

    // Only keep the cheapest plan for each (start mode, current mode, group position).
    // `seen` has one bit per group position.
    let mut seen = [0u8; 6 * 6];
    let mut removed = 0;
    for i in 0..list.len() {
        let pl = &list[i - removed];
        let pl_idx = pl.start_mode().index() * 6 + pl.current().index();
        let position = 1 << pl.group_position();
        if seen[pl_idx] & position != 0 {
            let pl = list.remove(i - removed);
            removed += 1;
            // If the cost is the same, then a shorter Base256 run is better, because
            // it needs the second length byte later.
            if pl.current() == EncodationType::Base256
                && let Some(kept) = list.iter_mut().find(|kept| {
                    kept.current() == pl.current() && kept.start_mode() == pl.start_mode()
                })
                && kept.cost() == pl.cost()
                && kept.base256_run_len() > pl.base256_run_len()
            {
                *kept = pl;
            }
        } else {
            seen[pl_idx] |= position;
        }
    }

    let mut start = 0;
    while start + 1 < list.len() {
        let first = list[start].clone();
        // Let's say `first` has current mode A.
        // If the cost of `first` switching to mode B is lower than the cost of
        // another plan with current mode B, then we can remove the other plan.
        let mut removed = 0;
        let mut uncomparable = false;
        for i in start + 1..list.len() {
            let second = &list[i - removed];
            if let Some(first_cost) = first.cost_for_reaching(second) {
                let second_cost = second.cost();
                if first_cost < second_cost {
                    list.remove(i - removed);
                    removed += 1;
                }
            } else {
                uncomparable = true;
                break;
            }
        }
        if uncomparable {
            start += 1;
        } else {
            break;
        }
    }
}

#[test]
fn test_hopeless_remove_duplicates() {
    let symbols = crate::SymbolList::default();
    let (d123, acd) = (super::input(&[1, 2, 3]), super::input(b"ACD"));
    let mut a = GenericPlan::for_mode(EncodationType::Ascii, &d123, 0, &symbols);
    a.step(); // cost = 1
    let mut b = GenericPlan::for_mode(EncodationType::C40, &acd, 0, &symbols);
    b.step();
    b.step(); // cost = 4/3
    let mut c = GenericPlan::for_mode(EncodationType::X12, &acd, 0, &symbols);
    c.step();
    c.step(); // cost = 4/3
    let mut list = vec![a.clone(), b.clone(), c.clone()];
    remove_hopeless_cases(&mut list);
    assert_eq!(list, vec![a, b, c]);
}

#[test]
fn test_hopeless_remove_1() {
    let symbols = crate::SymbolList::default();
    let (d123, acd) = (super::input(&[1, 2, 3]), super::input(b"ACD"));
    let a = GenericPlan::for_mode(EncodationType::Ascii, &d123, 0, &symbols);
    let mut b = GenericPlan::for_mode(EncodationType::C40, &acd, 0, &symbols);
    b.step();
    b.step();
    b.step();
    let mut list = vec![a.clone(), b];
    remove_hopeless_cases(&mut list);
    assert_eq!(list, vec![a]);
}

#[test]
fn test_hopeless_remove_2() {
    let symbols = SymbolList::default();
    let (d123, abc) = (super::input(&[1, 2, 3]), super::input(b"ABCDEFGH"));
    let mut a = GenericPlan::for_mode(EncodationType::Ascii, &d123, 0, &symbols);
    a.step();
    a.step();
    let mut c = GenericPlan::for_mode(EncodationType::C40, &abc, 0, &symbols);
    c.step(); // not a boundary, will not compare, so kept
    let mut list = vec![a.clone(), c.clone()];
    remove_hopeless_cases(&mut list);
    assert_eq!(list, vec![c, a]);
}

#[test]
fn test_ascii_case1() {
    let result = optimize(
        &super::input(b"ab*de"),
        0,
        EncodationType::Ascii,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::Ascii));
}

#[test]
fn test_x12_case1() {
    // from b"ABC>ABC123>ABCDE", which should switches to X12 until end
    let result = optimize(
        &super::input(b"BCDE"),
        0,
        EncodationType::X12,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::X12));
}

#[test]
fn test_x12_case2() {
    let result = optimize(
        &super::input(b"CP0*"),
        3,
        EncodationType::X12,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::X12));
}

#[test]
fn test_x12_case3() {
    // X12 Size: Latch + 3 * 2 + ascii(00) = 8
    // EDIFACT Size: Latch + 2 * 3 + UNLATCH + ascii(00) = 9
    let result = optimize(
        &super::input(b"*********00"),
        0,
        EncodationType::Ascii,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::X12));
}

#[test]
fn test_edifact_case1() {
    let result = optimize(
        &super::input(b"XX"),
        42,
        EncodationType::Edifact,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::Edifact));
}

#[test]
fn test_edifact_case2() {
    // Next char is not encodable for edifact
    let result = optimize(
        &super::input(&[140, 77, 37, 91, 75, 91, 89, 91]),
        971,
        EncodationType::Edifact,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert!(result.is_some());
}

#[test]
fn test_x12_case4() {
    let result = optimize(
        &super::input(b"AIMaimaimaim"),
        11,
        EncodationType::X12,
        &SymbolList::default(),
        EncodationType::all(),
    );
    assert_eq!(result.map(|v| v[0].1), Some(EncodationType::X12));
}

/// Check the cost for inputs where the best plan was once removed too early.
#[test]
fn test_keep_plans_at_other_group_positions() {
    let cases: [(&[u8], usize); 4] = [
        // EDIFACT must start at the second character to end without an UNLATCH
        (b"(3KF1/=0!eR", 10),
        // C40 must start at the second character to fill the symbol
        (b"E0BAAAB\xc8", 8),
        // EDIFACT with an ASCII end is not the same as a half full EDIFACT group
        (b"2aAAA/&.!/.01", 11),
        // the digit pairs must be 50, 34, 70 and not 03, 47, 01
        (b"fedecffd5034701B DE0", 16),
    ];
    for (data, expected) in cases {
        let cost = optimize_cost(
            &super::input(data),
            0,
            EncodationType::Ascii,
            &SymbolList::default(),
            EncodationType::all(),
        );
        assert_eq!(cost, Some(expected), "{:?}", data);
    }
}

/// A Base256 run with 250 or more bytes needs a second length byte, so it can be
/// better to start the run later.
#[test]
fn test_base256_start_run_later() {
    let symbols = SymbolList::default();
    for prefix in 0..=5 {
        for high in 244..=256 {
            // first only ASCII, then one Base256 run until the end
            let expected = (0..=prefix)
                .map(|ascii| {
                    let run = prefix - ascii + high;
                    let size = ascii + 2 + run;
                    let exact_fit = symbols.space_left_for(size) == Some(0);
                    size + usize::from(run >= 250 && !exact_fit)
                })
                .min();
            let data = [vec![b'a'; prefix], vec![0x80; high]].concat();
            let cost = optimize_cost(
                &super::input(&data),
                0,
                EncodationType::Ascii,
                &symbols,
                EncodationType::all(),
            );
            assert_eq!(cost, expected, "prefix {prefix}, high {high}");
        }
    }
}
