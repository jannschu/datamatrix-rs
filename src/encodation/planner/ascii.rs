use super::ContextInformation;
use super::{Frac, Plan, StepResult};
use crate::encodation::InputChar;

#[derive(Debug, PartialEq, Clone)]
pub(super) struct AsciiPlan<T: ContextInformation> {
    /// Number of values not yet written
    ctx: T,
    digits_ahead: usize,
    cost: Frac,
}

impl<T: ContextInformation> AsciiPlan<T> {
    pub(super) fn new(ctx: T) -> Self {
        Self {
            ctx,
            digits_ahead: 0,
            cost: 0.into(),
        }
    }

    pub(super) fn context(&self) -> &T {
        &self.ctx
    }
}

impl<T: ContextInformation> Plan for AsciiPlan<T> {
    type Context = T;

    fn mode_switch_cost(&self) -> Option<Frac> {
        Some(self.cost.ceil())
    }

    fn cost(&self) -> Frac {
        self.cost
    }

    fn group_position(&self) -> u8 {
        // in a digit pair?
        (self.digits_ahead % 2) as u8
    }

    fn write_unlatch(&self) -> T {
        assert_eq!(self.digits_ahead, 0);
        self.ctx.clone()
    }

    fn step(&mut self) -> Option<StepResult> {
        // compute optimal chars, only do this when we are at a boundary and if not
        // already done
        if self.digits_ahead == 0 {
            // count number digits coming
            let ascii_digits = self
                .ctx
                .rest()
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            self.digits_ahead = (ascii_digits / 2) * 2;
            self.ctx.write(self.digits_ahead / 2);
        }
        let unbeatable = self.digits_ahead > 0;
        let end = !self.ctx.has_more_characters();
        if !end {
            let ch = self.ctx.eat().unwrap();
            if self.digits_ahead > 0 {
                assert!(ch.is_ascii_digit());
                self.digits_ahead -= 1;
                // those were already written to ctx above
                self.cost += Frac::new(1, 2);
            } else {
                // FNC1 is a single codeword, like a low-ASCII byte
                match ch {
                    InputChar::Fnc1 | InputChar::Byte(0..=127) => {
                        self.cost += 1;
                        self.ctx.write(1);
                    }
                    InputChar::Byte(128..=255) => {
                        self.cost += 2;
                        self.ctx.write(2);
                    }
                    // ECI is the marker (241) plus 1-3 number codewords.
                    InputChar::Eci(n) => {
                        let len = crate::encodation::ascii::eci_len(n) as u32;
                        self.cost += len;
                        self.ctx.write(len as usize);
                    }
                }
            }
        }
        Some(StepResult { end, unbeatable })
    }
}
