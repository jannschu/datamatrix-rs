//! Encodes the inputs of `compare.py`.
//!
//! Each line of the standard input is one symbol with four fields:
//!
//! - the encodation types as letters, for example `AC` for ASCII and C40,
//! - the symbol size as an index into [`SymbolList::all`], or `-` for the default list,
//! - `1` if macros are enabled, else `0`,
//! - the segments with `,` between them: `D` and the bytes in hex, `F` for FNC1, or `E` and
//!   the ECI number.
//!
//! For each line it writes the width and the pixels as `0` and `1`, row by row, or `-` if the
//! input cannot be encoded.

use std::io::{self, BufWriter, Write};

use datamatrix::{
    DataMatrixBuilder, Segment, SymbolList,
    data::EncodationType::{self, *},
};
use flagset::FlagSet;

fn encodation_type(letter: char) -> EncodationType {
    match letter {
        'A' => Ascii,
        'C' => C40,
        'T' => Text,
        'X' => X12,
        'E' => Edifact,
        'B' => Base256,
        _ => panic!("unknown encodation type {letter}"),
    }
}

fn symbol_list(index: &str) -> SymbolList {
    if index == "-" {
        return SymbolList::default();
    }
    let index: usize = index.parse().expect("the size must be a number");
    let size = SymbolList::all().iter().nth(index);
    size.expect("no symbol size has this index").into()
}

fn hex(digits: &str) -> Vec<u8> {
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).expect("the data must be in hex"))
        .collect()
}

fn main() -> io::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    for line in io::stdin().lines() {
        let line = line?;
        let fields: Vec<&str> = line.split(' ').collect();
        let [types, size, macros, segments] = fields[..] else {
            panic!("a line must have four fields: {line}");
        };
        let segments: Vec<(char, &str)> = segments
            .split(',')
            .map(|segment| (segment.as_bytes()[0].into(), &segment[1..]))
            .collect();
        let data: Vec<Vec<u8>> = segments
            .iter()
            .map(|&(kind, value)| if kind == 'D' { hex(value) } else { vec![] })
            .collect();
        let segments: Vec<Segment> = segments
            .iter()
            .zip(&data)
            .map(|(&(kind, value), data)| match kind {
                'D' => Segment::Data(data),
                'F' => Segment::Fnc1,
                'E' => Segment::Eci(value.parse().expect("the ECI must be a number")),
                _ => panic!("unknown segment {kind}"),
            })
            .collect();

        let mut enabled = FlagSet::default();
        for letter in types.chars() {
            enabled |= encodation_type(letter);
        }
        let code = DataMatrixBuilder::new()
            .with_encodation_types(enabled)
            .with_symbol_list(symbol_list(size))
            .with_macros(macros == "1")
            .encode_segments(&segments);
        match code {
            Ok(code) => {
                let bitmap = code.bitmap();
                let bits: String = bitmap
                    .bits()
                    .iter()
                    .map(|&bit| if bit { '1' } else { '0' })
                    .collect();
                writeln!(out, "{} {bits}", bitmap.width())?;
            }
            Err(_) => writeln!(out, "-")?,
        }
    }
    out.flush()
}
