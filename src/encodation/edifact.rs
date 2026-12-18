use arrayvec::ArrayVec;

use super::{DataEncodingError, EncodingContext, InputChar, ascii};

pub(crate) const UNLATCH: u8 = 0b01_1111;

#[cfg(test)]
use alloc::vec;

#[cfg(test)]
use pretty_assertions::assert_eq;

#[inline]
pub(crate) fn is_encodable(ch: InputChar) -> bool {
    matches!(ch, InputChar::Byte(32..=94))
}

/// Encode 1 to 4 characters using EDIFACT and write it to the context.
fn write4<T: EncodingContext>(ctx: &mut T, s: &ArrayVec<u8, 4>) {
    let s1 = s.get(1).copied().unwrap_or(0) & 0b11_1111;
    ctx.push((s[0] << 2) | (s1 >> 4));

    if s.len() >= 2 {
        let s2 = s.get(2).copied().unwrap_or(0) & 0b11_1111;
        ctx.push((s1 << 4) | (s2 >> 2));

        if s.len() >= 3 {
            let s3 = s.get(3).copied().unwrap_or(0) & 0b11_1111;
            ctx.push((s2 << 6) | s3);
        }
    }
}

/// Encode the rest of the data with ASCII, without UNLATCH, if possible.
///
/// The standard allows this if there are <= 2 words of space left in the symbol
/// and we can encode the rest with ASCII in this space. The rest are the buffered
/// `symbols` and the characters not read yet.
fn try_ascii_end<T: EncodingContext>(ctx: &mut T, symbols: &ArrayVec<u8, 4>) -> bool {
    if symbols.len() + ctx.characters_left() > 4 {
        return false;
    }
    let rest: ArrayVec<InputChar, 4> = symbols
        .iter()
        .map(|&b| InputChar::Byte(b))
        .chain(ctx.rest().iter().copied())
        .collect();
    let ascii_size = ascii::encoding_size(&rest);
    if ascii_size > 2 {
        return false;
    }
    match ctx.symbol_size_left(ascii_size) {
        Some(space) if space + ascii_size <= 2 => {
            ctx.backup(symbols.len());
            ctx.set_ascii_until_end();
            true
        }
        _ => false,
    }
}

fn handle_end<T: EncodingContext>(
    ctx: &mut T,
    mut symbols: ArrayVec<u8, 4>,
) -> Result<(), DataEncodingError> {
    if try_ascii_end(ctx, &symbols) {
        return Ok(());
    }
    if symbols.is_empty() {
        if !ctx.has_more_characters() {
            // eod
            let space_left = ctx
                .symbol_size_left(0)
                .ok_or(DataEncodingError::TooMuchOrIllegalData)?;
            // padding case
            if space_left > 0 {
                // the other case is caught in the "special end of data rule" above
                assert!(space_left > 2);
                ctx.push(UNLATCH << 2);
                ctx.set_ascii_until_end();
            }
        } else {
            // mode switch
            ctx.push(UNLATCH << 2);
        }
    } else {
        assert!(symbols.len() <= 3);
        if !ctx.has_more_characters() {
            // eod, maybe add UNLATCH for padding if space allows
            let space_left = ctx
                .symbol_size_left(symbols.len())
                .ok_or(DataEncodingError::TooMuchOrIllegalData)?
                > 0;
            if space_left || symbols.len() == 3 {
                symbols.push(UNLATCH);
                ctx.set_ascii_until_end();
            }
        } else {
            symbols.push(UNLATCH);
        }
        write4(ctx, &symbols);
    }
    Ok(())
}

pub(super) fn encode<T: EncodingContext>(ctx: &mut T) -> Result<(), DataEncodingError> {
    let mut symbols = ArrayVec::<u8, 4>::new();
    // The plan can leave EDIFACT directly after the latch, without a character in between.
    // This happens if ASCII is not enabled, because EDIFACT can encode the end in ASCII.
    if ctx.maybe_switch_mode()? {
        return handle_end(ctx, symbols);
    }
    while ctx.has_more_characters() {
        // Like the planner, check this before we read a group. The rest can have
        // control characters, which only ASCII can encode, or four digits.
        if symbols.is_empty() && try_ascii_end(ctx, &symbols) {
            return Ok(());
        }
        symbols.push(ctx.eat().unwrap().byte()?);

        if symbols.len() == 4 {
            write4(ctx, &symbols);
            symbols.clear();
            if ctx.maybe_switch_mode()? {
                break;
            }
        } else if ctx.maybe_switch_mode()? {
            break;
        }
    }
    handle_end(ctx, symbols)
}

#[test]
fn test_write4_four() {
    use super::tests::TestEncodingContext;
    let mut enc = TestEncodingContext::new(vec![], 3, -1);
    write4(&mut enc, &[0b10_01_00, 0b11_01_10, 0b011010, 1].into());
    assert_eq!(
        enc.codewords,
        vec![0b10_01_00_11, 0b01_10_01_10, 0b10_00_00_01]
    );
}

#[test]
fn test_write4_three() {
    use super::tests::TestEncodingContext;
    let mut enc = TestEncodingContext::new(vec![], 3, -1);
    let mut s = ArrayVec::<u8, 4>::new();
    s.try_extend_from_slice(&[0b10_01_00, 0b11_01_10, 0b011010])
        .unwrap();
    write4(&mut enc, &s);
    assert_eq!(
        enc.codewords,
        vec![0b10_01_00_11, 0b01_10_01_10, 0b10_00_00_00]
    );
}

#[test]
fn test_write4_two() {
    use super::tests::TestEncodingContext;
    let mut enc = TestEncodingContext::new(vec![], 2, -1);
    let mut s = ArrayVec::<u8, 4>::new();
    s.try_extend_from_slice(&[0b10_01_00, 0b11_01_10]).unwrap();
    write4(&mut enc, &s);
    assert_eq!(enc.codewords, vec![0b10_01_00_11, 0b01_10_00_00]);
}

#[test]
fn test_write4_one() {
    use super::tests::TestEncodingContext;
    let mut enc = TestEncodingContext::new(vec![], 1, -1);
    let mut s = ArrayVec::<u8, 4>::new();
    s.try_extend_from_slice(&[0b10_01_00]).unwrap();
    write4(&mut enc, &s);
    assert_eq!(enc.codewords, vec![0b10_01_00_00]);
}
