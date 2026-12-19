//! Write the codewords of a [`Plan`].
//!
//! The planner already knows the symbol and decides everything that depends on it. The
//! functions here only write, so they do not know how much space is left in the symbol.

use alloc::vec::Vec;
use arrayvec::ArrayVec;

use super::{
    DataEncodingError, EncodationType, InputChar, UNLATCH, ascii, base256, c40, edifact,
    planner::{Plan, Run},
    text, x12,
};

#[cfg(test)]
use pretty_assertions::assert_eq;

/// Append the codewords for `data` to `codewords`.
///
/// The plan must be for this `data`, and for a symbol that starts with the content of
/// `codewords`. The mode after the last codeword is ASCII, so the padding can follow.
///
/// This fails if a mode of the plan cannot encode a character, which is an error in the
/// planner.
pub(super) fn write_plan(
    codewords: &mut Vec<u8>,
    data: &[InputChar],
    plan: &Plan,
) -> Result<(), DataEncodingError> {
    let mut rest = data;
    for (i, run) in plan.runs.iter().enumerate() {
        let (chars, after) = rest.split_at(run.len);
        rest = after;
        if !run.mode.is_ascii() {
            codewords.push(run.mode.latch_from_ascii());
        }
        match run.mode {
            EncodationType::Ascii => write_ascii(codewords, chars),
            EncodationType::C40 | EncodationType::Text => {
                let is_last = i + 1 == plan.runs.len();
                let ascii_rest = if is_last { rest } else { &[] };
                write_c40(codewords, run, chars, ascii_rest)?;
            }
            EncodationType::X12 => write_x12(codewords, run, chars)?,
            EncodationType::Edifact => write_edifact(codewords, run, chars)?,
            EncodationType::Base256 => write_base256(codewords, run, chars)?,
        }
    }
    debug_assert_eq!(rest.len(), plan.ascii_rest);
    write_ascii(codewords, rest);
    Ok(())
}

fn write_ascii(codewords: &mut Vec<u8>, mut chars: &[InputChar]) {
    while let Some((&ch, mut rest)) = chars.split_first() {
        match (ch, rest) {
            (
                InputChar::Byte(a @ b'0'..=b'9'),
                &[InputChar::Byte(b @ b'0'..=b'9'), ref after @ ..],
            ) => {
                codewords.push(ascii::digits_codeword(a, b));
                rest = after;
            }
            (InputChar::Byte(ch @ 0..=127), _) => codewords.push(ch + 1),
            (InputChar::Byte(ch), _) => codewords.extend([ascii::UPPER_SHIFT, ch - 128 + 1]),
            (InputChar::Fnc1, _) => codewords.push(ascii::FNC1),
            (InputChar::Eci(n), _) => codewords.extend(ascii::eci_codewords(n)),
        }
        chars = rest;
    }
}

/// Write a C40 or Text run.
///
/// `ascii_rest` are the characters after the run that its end of data rules encode in
/// ASCII.
fn write_c40(
    codewords: &mut Vec<u8>,
    run: &Run,
    chars: &[InputChar],
    ascii_rest: &[InputChar],
) -> Result<(), DataEncodingError> {
    let low_ascii = if run.mode == EncodationType::Text {
        text::low_ascii_to_text_symbols
    } else {
        c40::low_ascii_to_c40_symbols
    };
    let mut values = ArrayVec::<u8, 6>::new();
    for &ch in chars {
        if ch.is_eci() {
            return Err(DataEncodingError::TooMuchOrIllegalData);
        }
        c40::to_vals(&mut values, ch, low_ascii);
        while let [a, b, c, ..] = values[..] {
            write_triple(codewords, [a, b, c]);
            values.drain(..3);
        }
    }
    // Fill up the triple with shift values. They have no effect, because no value follows.
    match (&values[..], ascii_rest) {
        ([], _) => (),
        (&[a, b], &[next]) => {
            // The character after the run has a shift value and one other value. The triple
            // ends between them, and the complete character follows in ASCII.
            let added = c40::to_vals(&mut values, next, low_ascii);
            debug_assert_eq!(added, 2);
            write_triple(codewords, [a, b, values[2]]);
        }
        // At the end of the symbol the standard asks for Shift 1, see 5.2.5.2 b)
        (&[a, b], _) if !run.explicit_end => write_triple(codewords, [a, b, c40::SHIFT1]),
        (&[a, b], _) => write_triple(codewords, [a, b, c40::SHIFT2]),
        // The value after Shift 2 is not a shift value, but the upper shift writes nothing
        (&[a, ..], _) => write_triple(codewords, [a, c40::SHIFT2, c40::UPPER_SHIFT]),
    }
    if run.explicit_end {
        codewords.push(UNLATCH);
    }
    Ok(())
}

/// Write an X12 run. The number of characters must be a multiple of three.
fn write_x12(
    codewords: &mut Vec<u8>,
    run: &Run,
    chars: &[InputChar],
) -> Result<(), DataEncodingError> {
    for chars in chars.chunks(3) {
        let &[a, b, c] = chars else {
            return Err(DataEncodingError::TooMuchOrIllegalData);
        };
        write_triple(codewords, [x12::enc(a)?, x12::enc(b)?, x12::enc(c)?]);
    }
    if run.explicit_end {
        codewords.push(UNLATCH);
    }
    Ok(())
}

/// Write three values of C40, Text or X12 in two codewords.
fn write_triple(codewords: &mut Vec<u8>, [a, b, c]: [u8; 3]) {
    let value = 1600 * u16::from(a) + 40 * u16::from(b) + u16::from(c) + 1;
    codewords.extend(value.to_be_bytes());
}

fn write_edifact(
    codewords: &mut Vec<u8>,
    run: &Run,
    chars: &[InputChar],
) -> Result<(), DataEncodingError> {
    let mut values = Vec::with_capacity(chars.len() + 1);
    for &ch in chars {
        if !edifact::is_encodable(ch) {
            return Err(DataEncodingError::TooMuchOrIllegalData);
        }
        values.push(ch.byte()? & 0b11_1111);
    }
    if run.explicit_end {
        values.push(edifact::UNLATCH);
    }
    // Four values with 6 bits each are three codewords
    for group in values.chunks(4) {
        let bits = (0..4).fold(0, |bits, i| {
            bits << 6 | u32::from(group.get(i).copied().unwrap_or(0))
        });
        let [_, bytes @ ..] = bits.to_be_bytes();
        codewords.extend(&bytes[..group.len().min(3)]);
    }
    Ok(())
}

fn write_base256(
    codewords: &mut Vec<u8>,
    run: &Run,
    chars: &[InputChar],
) -> Result<(), DataEncodingError> {
    // The length 0 means that the run goes to the end of the symbol
    debug_assert!(run.len > 0);
    let start = codewords.len();
    match run.len {
        _ if !run.explicit_end => codewords.push(0),
        len @ 0..=249 => codewords.push(len as u8),
        len @ 250..=1555 => codewords.extend([(len / 250 + 249) as u8, (len % 250) as u8]),
        _ => return Err(DataEncodingError::TooMuchOrIllegalData),
    }
    for ch in chars {
        codewords.push(ch.byte()?);
    }
    for (i, codeword) in codewords.iter_mut().enumerate().skip(start) {
        *codeword = base256::randomize_255_state(*codeword, i + 1);
    }
    Ok(())
}

/// Write the codewords for runs with a mode, a length and `explicit_end`. The characters
/// after them are the `ascii_rest`.
#[cfg(test)]
fn write(data: &[u8], runs: &[(EncodationType, usize, bool)]) -> Vec<u8> {
    let runs: Vec<Run> = runs
        .iter()
        .map(|&(mode, len, explicit_end)| Run {
            mode,
            len,
            explicit_end,
        })
        .collect();
    let ascii_rest = data.len() - runs.iter().map(|run| run.len).sum::<usize>();
    let mut codewords = Vec::new();
    let data = crate::data::bytes_to_input(data);
    write_plan(&mut codewords, &data, &Plan { runs, ascii_rest }).unwrap();
    codewords
}

#[test]
fn test_ascii() {
    use EncodationType::*;
    assert_eq!(write(b"", &[]), []);
    let data = b"a1234\xc1";
    assert_eq!(write(data, &[(Ascii, 6, true)]), [98, 142, 164, 235, 66]);

    let data = [InputChar::Fnc1, InputChar::Eci(26)];
    let mut codewords = Vec::new();
    write_ascii(&mut codewords, &data);
    assert_eq!(codewords, [232, 241, 27]);
}

/// The values of `A` and `B` in C40 are 14 and 15.
#[test]
fn test_c40_and_text() {
    use EncodationType::*;
    // full triples
    assert_eq!(write(b"AAA", &[(C40, 3, false)]), [230, 89, 191]);
    assert_eq!(write(b"AAA", &[(C40, 3, true)]), [230, 89, 191, 254]);
    // two open values: 14, 14 and 0, or with an UNLATCH 14, 14 and 1
    assert_eq!(write(b"AA", &[(C40, 2, false)]), [230, 89, 177]);
    assert_eq!(write(b"AA", &[(C40, 2, true)]), [230, 89, 178, 254]);
    assert_eq!(write(b"aa", &[(Text, 2, true)]), [239, 89, 178, 254]);
    // one open value: 14, 1 and 30
    assert_eq!(write(b"A", &[(C40, 1, true)]), [230, 87, 199, 254]);

    // end of data rules: the last character or two digits in ASCII
    assert_eq!(write(b"AAAA", &[(C40, 3, true)]), [230, 89, 191, 254, 66]);
    assert_eq!(write(b"AAAA", &[(C40, 3, false)]), [230, 89, 191, 66]);
    assert_eq!(write(b"AAA12", &[(C40, 3, false)]), [230, 89, 191, 142]);
    // the triple has the shift value of the last character: 14, 15 and 1 or 2
    assert_eq!(write(b"AB!", &[(C40, 2, true)]), [230, 89, 218, 254, 34]);
    assert_eq!(write(b"ABa", &[(C40, 2, false)]), [230, 89, 219, 98]);
}

#[test]
fn test_x12() {
    use EncodationType::*;
    // the values 0, 1 and 2
    assert_eq!(write(b"\r*>", &[(X12, 3, false)]), [238, 0, 43]);
    assert_eq!(write(b"\r*>", &[(X12, 3, true)]), [238, 0, 43, 254]);
    assert_eq!(write(b"\r*>A", &[(X12, 3, false)]), [238, 0, 43, 66]);
    assert_eq!(
        write(b"\r*>AB", &[(X12, 3, true)]),
        [238, 0, 43, 254, 66, 67]
    );
}

/// The value of `A` is 1 and the UNLATCH is 31, with 6 bits for each.
#[test]
fn test_edifact() {
    use EncodationType::*;
    assert_eq!(write(b"", &[(Edifact, 0, true)]), [240, 124]);
    assert_eq!(write(b"A", &[(Edifact, 1, true)]), [240, 5, 240]);
    assert_eq!(write(b"AA", &[(Edifact, 2, true)]), [240, 4, 23, 192]);
    assert_eq!(write(b"AAA", &[(Edifact, 3, true)]), [240, 4, 16, 95]);
    assert_eq!(write(b"AAAA", &[(Edifact, 4, true)]), [240, 4, 16, 65, 124]);
    // the values 0b100100, 0b110110, 0b011010 and 1
    let group = [0b1001_0011, 0b0110_0110, 0b1000_0001];
    assert_eq!(write(b"$6ZA", &[(Edifact, 4, false)])[1..], group);
    assert_eq!(
        write(b"AAAAaa", &[(Edifact, 4, false)]),
        [240, 4, 16, 65, 98, 98]
    );
}

/// The second codeword gets 44 more and the third one 193, modulo 256.
#[test]
fn test_base256() {
    use EncodationType::*;
    assert_eq!(write(b"\x80", &[(Base256, 1, false)]), [231, 44, 65]);
    assert_eq!(write(b"\x80", &[(Base256, 1, true)]), [231, 45, 65]);

    let high = [0x80; 1556];
    let start = |len, explicit_end| {
        let codewords = write(&high[..len], &[(Base256, len, explicit_end)]);
        assert_eq!(
            codewords.len(),
            2 + len + usize::from(explicit_end && len > 249)
        );
        [
            codewords[1].wrapping_sub(44),
            codewords[2].wrapping_sub(193),
        ]
    };
    assert_eq!(start(249, true), [249, 0x80]);
    assert_eq!(start(250, true), [250, 0]);
    assert_eq!(start(1555, true), [255, 55]);
    assert_eq!(start(1556, false), [0, 0x80]);
}

/// Each run starts from ASCII, also directly after another mode.
#[test]
fn test_many_runs() {
    use EncodationType::*;
    let data = b"a\r*>AAA\x80AAAA";
    let runs = [
        (Ascii, 1, true),
        (X12, 3, true),
        (C40, 3, true),
        (Base256, 1, true),
        (Edifact, 4, false),
    ];
    let codewords = write(data, &runs);
    // the length and the byte are the codewords 11 and 12
    let length = base256::randomize_255_state(1, 11);
    let byte = base256::randomize_255_state(0x80, 12);
    let expected = [
        98, 238, 0, 43, 254, 230, 89, 191, 254, 231, length, byte, 240, 4, 16, 65,
    ];
    assert_eq!(codewords, expected);
    assert_eq!(crate::data::decode_data(&codewords).unwrap(), data);
}
