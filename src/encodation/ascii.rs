use arrayvec::ArrayVec;

use super::{DataEncodingError, EncodingContext, InputChar};

pub(crate) const LATCH_C40: u8 = 230;
pub(crate) const LATCH_BASE256: u8 = 231;
pub(crate) const FNC1: u8 = 232;
pub(crate) const LATCH_X12: u8 = 238;
pub(crate) const LATCH_TEXT: u8 = 239;
pub(crate) const LATCH_EDIFACT: u8 = 240;
pub(crate) const ECI: u8 = 241;
pub(crate) const PAD: u8 = 129;

pub(crate) const UPPER_SHIFT: u8 = 235;

/// Encode an ECI number into its codewords, including the leading marker (241).
///
/// The result is 2 to 4 codewords. Panics for numbers above the spec's maximum
/// of `999999`; callers exposing this to users must reject out-of-range values
/// beforehand (see [`Segment::Eci`](crate::data::Segment)).
pub(crate) fn eci_codewords(mut c: u32) -> ArrayVec<u8, 4> {
    let mut out = ArrayVec::new();
    out.push(ECI);
    match c {
        0..=126 => out.push(c as u8 + 1),
        127..=16382 => {
            c -= 127;
            out.push((c / 254 + 128) as u8);
            out.push((c % 254 + 1) as u8);
        }
        16383..=999999 => {
            c -= 16383;
            out.push((c / 64516 + 192) as u8);
            out.push(((c / 254) % 254 + 1) as u8);
            out.push((c % 254 + 1) as u8);
        }
        _ => panic!("illegal ECI code, bigger than 999999"),
    }
    out
}

/// Number of codewords [`eci_codewords`] produces for `c` (2 to 4).
pub(super) fn eci_len(c: u32) -> usize {
    match c {
        0..=126 => 2,
        127..=16382 => 3,
        16383..=999999 => 4,
        _ => panic!("illegal ECI code, bigger than 999999"),
    }
}

/// Encode the two ASCII digits `a` and `b` as one codeword.
pub(super) fn digits_codeword(a: u8, b: u8) -> u8 {
    (a - b'0') * 10 + (b - b'0') + 130
}

pub(super) fn two_digits_coming(rest: &[InputChar]) -> bool {
    match rest {
        [a, b, ..] => a.is_ascii_digit() && b.is_ascii_digit(),
        _ => false,
    }
}

pub(super) fn encode<T: EncodingContext>(ctx: &mut T) -> Result<(), DataEncodingError> {
    loop {
        // If two digits are next, encode without asking for mode switch
        if ctx.maybe_switch_mode()? {
            return Ok(());
        }
        let two_digits = two_digits_coming(ctx.rest());
        if two_digits {
            let a = ctx.eat().unwrap().byte()?;
            let b = ctx.eat().unwrap().byte()?;
            ctx.push(digits_codeword(a, b));
            continue;
        }
        match ctx.eat() {
            None => return Ok(()),
            Some(InputChar::Fnc1) => ctx.push(FNC1),
            Some(InputChar::Eci(n)) => {
                for cw in eci_codewords(n) {
                    ctx.push(cw);
                }
            }
            Some(InputChar::Byte(ch @ 0..=127)) => ctx.push(ch + 1),
            Some(InputChar::Byte(ch @ 128..=255)) => {
                ctx.push(UPPER_SHIFT);
                ctx.push(ch - 128 + 1);
            }
        }
    }
}

/// Compute the number of bytes needed to encode `rest` in Ascii mode
pub(super) fn encoding_size(mut rest: &[InputChar]) -> usize {
    let mut count = 0;
    loop {
        if two_digits_coming(rest) {
            count += 1;
            rest = &rest[2..];
            continue;
        }
        if let Some((ch, tail)) = rest.split_first() {
            rest = tail;
            match ch {
                // FNC1 is a single codeword, like a low-ASCII byte
                InputChar::Fnc1 | InputChar::Byte(0..=127) => count += 1,
                InputChar::Byte(128..=255) => count += 2,
                InputChar::Eci(n) => count += eci_len(*n),
            }
        } else {
            break;
        }
    }
    count
}
