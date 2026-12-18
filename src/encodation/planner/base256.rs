use super::ContextInformation;
use super::{Frac, Plan, StepResult};

#[derive(Debug, PartialEq, Clone)]
pub(super) struct Base256Plan<T: ContextInformation> {
    ctx: T,
    written: usize,
    cost: Frac,
}

impl<T: ContextInformation> Base256Plan<T> {
    pub(super) fn new(mut ctx: T) -> Self {
        // for the length byte
        ctx.write(1);
        Self {
            ctx,
            written: 0,
            cost: 1.into(), // initial length byte
        }
    }

    pub(super) fn context(&self) -> &T {
        &self.ctx
    }

    /// Number of bytes in the current run.
    pub(super) fn run_len(&self) -> usize {
        self.written
    }
}

impl<T: ContextInformation> Plan for Base256Plan<T> {
    type Context = T;

    fn mode_switch_cost(&self) -> Option<Frac> {
        if self.written >= 250 {
            Some(self.cost + 1)
        } else {
            Some(self.cost)
        }
    }

    fn cost(&self) -> Frac {
        if !self.ctx.has_more_characters() {
            let left = self.ctx.symbol_size_left(0).unwrap_or(1);
            if left > 0 && self.written >= 250 {
                // we must use 1 extra byte for the length
                return self.cost + 1;
            }
        }
        self.cost
    }

    fn group_position(&self) -> u8 {
        0
    }

    fn write_unlatch(&self) -> T {
        let mut ctx = self.ctx.clone();
        if self.written >= 250 {
            // extra byte for big length
            ctx.write(1);
        }
        ctx
    }

    fn step(&mut self) -> Option<StepResult> {
        let end = !self.ctx.has_more_characters();
        if !end {
            // Base 256 cannot represent control characters like FNC1 or ECI;
            // force a mode switch by declaring this plan infeasible from here.
            if self.ctx.peek(0).unwrap().byte().is_err() {
                return None;
            }
            let _ = self.ctx.eat().unwrap();
            self.written += 1;
            self.cost += 1;
            self.ctx.write(1);
            if self.written == 1556 {
                return None;
            }
        }
        Some(StepResult {
            end,
            unbeatable: false,
        })
    }
}
