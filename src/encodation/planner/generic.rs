use alloc::{vec, vec::Vec};
use core::fmt::{Debug, Error, Formatter};

use flagset::FlagSet;

use crate::{
    encodation::{InputChar, encodation_type::EncodationType},
    symbol_size::SymbolList,
};

use super::{
    ContextInformation, Plan, StepResult, ascii::AsciiPlan, base256::Base256Plan, c40::C40Plan,
    edifact::EdifactPlan, frac::Frac, text::TextPlan, x12::X12Plan,
};

#[cfg(test)]
use pretty_assertions::assert_eq;

/// Run `$body` on the inner plan, regardless of which mode it is.
///
/// The inner plan is bound to `$pl`. Use the `mut` form for a mutable borrow.
macro_rules! dispatch {
    ($self:expr, $pl:ident => $body:expr) => {
        match &$self.plan {
            PlanImpl::Ascii($pl) => $body,
            PlanImpl::C40($pl) => $body,
            PlanImpl::Text($pl) => $body,
            PlanImpl::X12($pl) => $body,
            PlanImpl::Edifact($pl) => $body,
            PlanImpl::Base256($pl) => $body,
        }
    };
    (mut $self:expr, $pl:ident => $body:expr) => {
        match &mut $self.plan {
            PlanImpl::Ascii($pl) => $body,
            PlanImpl::C40($pl) => $body,
            PlanImpl::Text($pl) => $body,
            PlanImpl::X12($pl) => $body,
            PlanImpl::Edifact($pl) => $body,
            PlanImpl::Base256($pl) => $body,
        }
    };
}

#[derive(Clone, PartialEq)]
pub(super) struct GenericPlan<'a> {
    extra: Frac,
    pub(super) switches: Vec<(usize, EncodationType)>,
    plan: PlanImpl<'a>,
}

impl<'a> Debug for GenericPlan<'a> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), Error> {
        dispatch!(self, pl => f.write_fmt(format_args!(
            "{:?}(start {:?}, {:?}, cw {:?}, rest {:?}, switches = {:?})",
            self.current(),
            self.start_mode(),
            pl.cost() + self.extra,
            pl.context().written,
            pl.context().rest().len(),
            self.switches,
        )))
    }
}

#[derive(Debug, Clone, PartialEq)]
enum PlanImpl<'a> {
    Ascii(AsciiPlan<Context<'a>>),
    C40(C40Plan<Context<'a>>),
    Text(TextPlan<Context<'a>>),
    X12(X12Plan<Context<'a>>),
    Edifact(EdifactPlan<Context<'a>>),
    Base256(Base256Plan<Context<'a>>),
}

impl<'a> GenericPlan<'a> {
    /// Create an instance which starts with the given encodation type.
    pub(super) fn for_mode(
        mode: EncodationType,
        data: &'a [InputChar],
        written: usize,
        symbol_list: &'a SymbolList,
    ) -> Self {
        let mut ctx = Context::new(data, symbol_list);
        ctx.write(written);
        let plan = match mode {
            EncodationType::Ascii => PlanImpl::Ascii(AsciiPlan::new(ctx)),
            EncodationType::C40 => PlanImpl::C40(C40Plan::new(ctx)),
            EncodationType::Text => PlanImpl::Text(TextPlan::new(ctx)),
            EncodationType::Edifact => PlanImpl::Edifact(EdifactPlan::new(ctx)),
            EncodationType::X12 => PlanImpl::X12(X12Plan::new(ctx)),
            EncodationType::Base256 => PlanImpl::Base256(Base256Plan::new(ctx)),
        };
        Self {
            extra: 0.into(),
            switches: vec![(data.len(), mode)],
            plan,
        }
    }

    /// Get the mode this plan started with.
    pub(super) fn start_mode(&self) -> EncodationType {
        self.switches[0].1
    }

    /// Are the two plans equal, apart from the way they got here?
    #[cfg(test)]
    pub(super) fn has_same_state(&self, other: &Self) -> bool {
        self.extra == other.extra && self.plan == other.plan
    }

    /// Get the current encodation type (mode).
    pub(super) fn current(&self) -> EncodationType {
        match self.plan {
            PlanImpl::Ascii(_) => EncodationType::Ascii,
            PlanImpl::C40(_) => EncodationType::C40,
            PlanImpl::Text(_) => EncodationType::Text,
            PlanImpl::X12(_) => EncodationType::X12,
            PlanImpl::Edifact(_) => EncodationType::Edifact,
            PlanImpl::Base256(_) => EncodationType::Base256,
        }
    }

    /// Get the length of the current Base256 run, or 0 in the other modes.
    pub(super) fn base256_run_len(&self) -> usize {
        match &self.plan {
            PlanImpl::Base256(pl) => pl.run_len(),
            _ => 0,
        }
    }

    pub(super) fn add_switches(
        self,
        list: &mut Vec<Self>,
        rest_len: usize,
        as_start: bool,
        enabled_modes: FlagSet<EncodationType>,
    ) {
        let ascii_cost = if let Some(cost) = self.mode_switch_cost() {
            cost
        } else {
            return;
        };
        let ctx = self.write_unlatch();

        macro_rules! add_switch {
            ($plan:ident, $enum:ident, $cost_extra:expr) => {
                let switches = if as_start {
                    assert_eq!(self.switches.len(), 1);
                    vec![(rest_len, EncodationType::$enum)]
                } else {
                    let mut switches = self.switches.clone();
                    switches.push((rest_len, EncodationType::$enum));
                    switches
                };
                let mut ctx = ctx.clone();
                ctx.write($cost_extra); // LATCH byte
                let mut new = $plan::new(ctx);
                if let Some(_) = new.step() {
                    list.push(Self {
                        extra: ascii_cost + $cost_extra,
                        switches,
                        plan: PlanImpl::$enum(new),
                    });
                }
            };
        }

        // Add switch to ASCII
        if !self.is_ascii() && enabled_modes.contains(EncodationType::Ascii) {
            add_switch!(AsciiPlan, Ascii, 0);
        }

        // Add switch to Base256
        if !matches!(self.plan, PlanImpl::Base256(_))
            && enabled_modes.contains(EncodationType::Base256)
        {
            add_switch!(Base256Plan, Base256, 1);
        }

        // Add switch to Edifact
        if !matches!(self.plan, PlanImpl::Edifact(_))
            && enabled_modes.contains(EncodationType::Edifact)
        {
            add_switch!(EdifactPlan, Edifact, 1);
        }

        // Add switch to X12
        if !self.is_x12() && enabled_modes.contains(EncodationType::X12) {
            add_switch!(X12Plan, X12, 1);
        }

        // Add switch to Text
        if !matches!(self.plan, PlanImpl::Text(_)) && enabled_modes.contains(EncodationType::Text) {
            add_switch!(TextPlan, Text, 1);
        }

        // Add switch to C40
        if !self.is_c40() && enabled_modes.contains(EncodationType::C40) {
            add_switch!(C40Plan, C40, 1);
        }
    }

    fn is_ascii(&self) -> bool {
        matches!(self.plan, PlanImpl::Ascii(_))
    }

    pub(super) fn is_c40(&self) -> bool {
        matches!(self.plan, PlanImpl::C40(_))
    }

    pub(super) fn is_x12(&self) -> bool {
        matches!(self.plan, PlanImpl::X12(_))
    }

    /// Get an upper bound for the cost to continue like the plan `other`.
    ///
    /// This is the cost to switch to the mode of `other`. If both plans have the same
    /// mode and the same group position, then no switch is necessary.
    pub(super) fn cost_for_reaching(&self, other: &Self) -> Option<Frac> {
        if self.current() == other.current() && self.group_position() == other.group_position() {
            return Some(self.cost());
        }
        let to_ascii = self.mode_switch_cost()?;
        Some(match other.current() {
            // The other plan is in a digit pair. ASCII always reads digits in pairs, so
            // our pairs would start one digit later. This can cost one more codeword.
            EncodationType::Ascii if other.group_position() != 0 => to_ascii + 1,
            EncodationType::Ascii => to_ascii,
            // The latch and the length
            EncodationType::Base256 => to_ascii + 2,
            // The latch
            _ => to_ascii + 1,
        })
    }
}

impl<'a> Plan for GenericPlan<'a> {
    type Context = Context<'a>;

    fn mode_switch_cost(&self) -> Option<Frac> {
        // only add costs from previous modes
        dispatch!(self, pl => pl.mode_switch_cost().map(|x| x + self.extra))
    }

    fn cost(&self) -> Frac {
        // only add costs from previous modes
        dispatch!(self, pl => pl.cost() + self.extra)
    }

    fn step(&mut self) -> Option<StepResult> {
        dispatch!(mut self, pl => pl.step())
    }

    fn group_position(&self) -> u8 {
        dispatch!(self, pl => pl.group_position())
    }

    fn write_unlatch(&self) -> Context<'a> {
        dispatch!(self, pl => pl.write_unlatch())
    }
}

#[derive(Debug, PartialEq, Clone)]
pub(super) struct Context<'a> {
    data: &'a [InputChar],
    symbol_list: &'a SymbolList,
    consumed: usize,
    written: usize,
}

impl<'a> Context<'a> {
    pub(super) fn new(data: &'a [InputChar], symbol_list: &'a SymbolList) -> Self {
        Self {
            data,
            symbol_list,
            consumed: 0,
            written: 0,
        }
    }
}

impl<'a> ContextInformation for Context<'a> {
    fn symbol_size_left(&self, extra_chars: usize) -> Option<usize> {
        self.symbol_list.space_left_for(self.written + extra_chars)
    }

    fn write(&mut self, size: usize) {
        self.written += size;
    }

    fn rest(&self) -> &[InputChar] {
        self.data
    }

    fn eat(&mut self) -> Option<InputChar> {
        if let Some((ch, rest)) = self.data.split_first() {
            self.data = rest;
            self.consumed += 1;
            Some(*ch)
        } else {
            None
        }
    }
}

#[test]
fn test_add_switch_ascii() {
    let symbols = crate::SymbolList::default();
    let data = super::input(b"[]ABC01");
    let mut plan = GenericPlan::for_mode(EncodationType::Ascii, &data, 0, &symbols);
    plan.step();
    plan.step();
    plan.step();
    assert_eq!(plan.cost(), 3.into());
    let mut list = vec![];
    plan.add_switches(&mut list, 20, false, EncodationType::all());
    match &list[4].plan {
        PlanImpl::C40(pl) => {
            // one char was consumed
            assert_eq!(pl.cost(), Frac::new(2, 3));
        }
        other => panic!("wrong return type, {:?}", other),
    }
    assert_eq!(list[4].cost(), Frac::new(2, 3) + 4);
}
