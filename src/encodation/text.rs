use super::{InputChar, c40};
use arrayvec::ArrayVec;

pub(super) fn low_ascii_to_text_symbols(ctx: &mut ArrayVec<u8, 6>, ch: u8) {
    let new_ch = match ch {
        // switch case
        ch @ b'A'..=b'Z' => ch - b'A' + b'a',
        ch @ b'a'..=b'z' => ch - b'a' + b'A',
        ch => ch,
    };
    c40::low_ascii_to_c40_symbols(ctx, new_ch);
}

pub fn val_size(ch: InputChar) -> u8 {
    match ch {
        // FNC1 is encoded as Shift 2 + value, like a two-value punctuation char
        InputChar::Fnc1 => 2,
        InputChar::Byte(b) => VAL_SIZES[usize::from(b)],
        // ECI is not encodable in C40/Text; the planner refuses it before this
        // is reached (see `step_c40` there). The arm keeps the match exhaustive.
        InputChar::Eci(_) => 0,
    }
}

/// The result of [`val_size_byte`] for each byte. A lookup has no branches that the
/// processor can predict wrong.
static VAL_SIZES: [u8; 256] = {
    let mut sizes = [0; 256];
    let mut ch = 0;
    while ch < sizes.len() {
        sizes[ch] = val_size_byte(ch as u8);
        ch += 1;
    }
    sizes
};

const fn val_size_byte(ch: u8) -> u8 {
    match ch {
        b' ' | b'0'..=b'9' | b'a'..=b'z' => 1,
        0..=31 | 33..=47 | 58..=96 | 123..=127 => 2,
        ch @ 128..=255 => 2 + val_size_byte(ch - 128),
    }
}
