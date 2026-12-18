use alloc::{vec, vec::Vec};

use flagset::FlagSet;

use super::{DataEncodingError, EncodingContext, InputChar, encodation_type::EncodationType};
use crate::data::{Segment, decode_data, encode_data};
use crate::symbol_size::SymbolList;

#[cfg(test)]
use pretty_assertions::assert_eq;

/// Encodation context that is only used in tests.
pub(super) struct TestEncodingContext {
    /// Contains bytes that were consumed by the parser.
    pub(super) removed: Vec<InputChar>,
    pub(super) data: Vec<InputChar>,
    pub(super) codewords: Vec<u8>,
    pub(super) mode: EncodationType,
    /// Available size in the symbol.
    size: usize,
    /// Number times `maybe_switch_mode` is called until it returns true.
    count: isize,
}

impl TestEncodingContext {
    pub fn new(data: Vec<InputChar>, size: usize, count: isize) -> Self {
        Self {
            data,
            codewords: Vec::new(),
            size,
            count,
            mode: EncodationType::Ascii,
            removed: Vec::new(),
        }
    }
}

impl EncodingContext for TestEncodingContext {
    fn maybe_switch_mode(&mut self) -> Result<bool, DataEncodingError> {
        self.count -= 1;
        Ok(self.count == 0)
    }

    fn symbol_size_left(&mut self, extra_codewords: usize) -> Option<usize> {
        let needed = self.codewords().len() + extra_codewords;
        if needed > self.size {
            None
        } else {
            Some(self.size - needed)
        }
    }

    fn eat(&mut self) -> Option<InputChar> {
        if self.data.is_empty() {
            None
        } else {
            let removed = self.data.remove(0);
            self.removed.push(removed);
            Some(removed)
        }
    }

    fn backup(&mut self, steps: usize) {
        for i in self.removed.iter().rev().take(steps) {
            self.data.insert(0, *i);
        }
    }

    fn rest(&self) -> &[InputChar] {
        &self.data
    }

    fn push(&mut self, ch: u8) {
        self.codewords.push(ch);
    }

    fn replace(&mut self, index: usize, ch: u8) {
        self.codewords[index] = ch;
    }

    fn insert(&mut self, index: usize, ch: u8) {
        self.codewords.insert(index, ch);
    }

    fn set_ascii_until_end(&mut self) {
        self.mode = EncodationType::Ascii;
    }

    fn codewords(&self) -> &[u8] {
        &self.codewords
    }
}

#[cfg(test)]
fn enc(data: &[u8]) -> Vec<u8> {
    enc_mode(data, EncodationType::all())
}

#[cfg(test)]
fn enc_mode(data: &[u8], enabled_modes: impl Into<FlagSet<EncodationType>>) -> Vec<u8> {
    encode_data(
        &[Segment::Data(data)],
        &SymbolList::default(),
        enabled_modes.into(),
        false,
    )
    .unwrap()
    .0
}

#[test]
fn test_ascii_encodation_two_digits() {
    assert_eq!(enc(b"123456"), vec![142, 164, 186]);
}

#[test]
fn test_ascii_encodation_two_digits_with_upper() {
    assert_eq!(enc(b"123456\xa3"), vec![142, 164, 186, 235, 36]);
}

#[test]
fn test_ascii_encodation_example1() {
    assert_eq!(
        enc(b"30Q324343430794<OQQ"),
        vec![160, 82, 162, 173, 173, 173, 137, 224, 61, 80, 82, 82]
    );
}

#[test]
fn test_c40_basic2_3() {
    assert_eq!(
        enc_mode(b"AIMAIMAIM\xcb", EncodationType::C40),
        vec![230, 91, 11, 91, 11, 91, 11, 11, 9, 254],
    );
    // Alternative solution:
    // assert_eq!(words, vec![230, 91, 11, 91, 11, 91, 11, 254, 235, 76]);
    // Expl: 230 = shift to C40, "91, 11" = "AIM",
    // "11, 9" = "\xcb" = "Shift 2, UpperShift, <char>
    // "else" case
}

#[test]
fn test_c40_spec_example() {
    assert_eq!(
        enc_mode(b"A_2_D_5_G7H_9J_1L2", EncodationType::C40),
        vec![
            230, 87, 195, 37, 195, 106, 131, 56, 131, 126, 206, 10, 94, 144, 3, 35, 47, 254
        ],
        // Alternatives:
        // vec![66, 96, 51, 96, 69, 96, 230, 56, 131, 126, 206, 10, 94, 144, 3, 35, 47, 254],
        // vec![66, 96, 51, 96, 69, 96, 54, 96, 230, 126, 206, 10, 94, 144, 3, 35, 47, 254],
        // vec![230, 88, 88, 40, 8, 107, 147, 59, 67, 126, 206, 78, 126, 144, 121, 35, 47, 254]
    );
}

#[test]
fn test_c40_special_case_a() {
    // case "a": Unlatch is not required
    assert_eq!(enc(b"lvzvlv"), vec![239, 161, 224, 222, 204]);
}

#[test]
fn test_c40_special_case_b() {
    // case "b": Add trailing shift 0 and Unlatch is not required
    assert_eq!(
        // With ASCII there is always another encoding of the same length.
        enc_mode(b"abcde", EncodationType::Text),
        vec![239, 89, 233, 109, 17]
    );
}

#[test]
fn test_c40_special_case_c() {
    // case "c": Unlatch and write last character in ASCII
    assert_eq!(
        enc_mode(b"AAAA", EncodationType::C40),
        vec![230, 89, 191, 254, 66]
    );
}

/// One value is open and two codewords are free, but the last character needs two
/// codewords in ASCII. Then there is no space for the Unlatch of case "c", so the rest
/// of the character fills up the triple.
#[test]
fn test_c40_one_value_left_of_upper_shift() {
    for (data, expected) in [
        (&b"\x8b"[..], vec![230, 10, 241, 69, 7]),
        (b"A\xa0", vec![230, 87, 199, 19, 7]),
    ] {
        let words = enc_mode(data, EncodationType::C40);
        assert_eq!(words, expected);
        assert_eq!(decode_data(&words).unwrap(), data);
    }
    // the same values in Text
    assert_eq!(
        enc_mode(b"\x8b", EncodationType::Text),
        vec![239, 10, 241, 69, 7]
    );
}

#[test]
fn test_c40_special_case_d() {
    // case "d": Skip Unlatch and write last character in ASCII
    assert_eq!(enc(b"    \x1d    "), vec![230, 19, 60, 18, 222, 19, 60, 33]);
}

#[test]
fn test_c40_special_case2_d() {
    // case "d": Skip Unlatch and write last two digits in ASCII
    assert_eq!(
        enc(b" 9 aaabbb00"),
        vec![239, 20, 204, 89, 191, 96, 40, 130]
    );
}

#[test]
fn test_c40_special_cases2() {
    // available > 2, rest = 2 --> unlatch and encode as ASCII
    assert_eq!(
        enc(b"aimaimaimaimaimaimai"),
        vec![
            239, 91, 11, 91, 11, 91, 11, 91, 11, 91, 11, 91, 11, 90, 242, 254
        ]
    );
}

#[test]
fn test_text_encoding_1() {
    // 239 shifts to Text encodation, 254 unlatches
    let words = encode_data(
        &[Segment::Data(b"aimaimaim")],
        &SymbolList::default(),
        EncodationType::all(),
        false,
    )
    .unwrap()
    .0;
    assert_eq!(words, vec![239, 91, 11, 91, 11, 91, 11, 254]);
}

#[test]
fn test_text_encoding_2() {
    assert_eq!(
        enc(b"aimaimaim'"),
        vec![239, 91, 11, 91, 11, 91, 11, 254, 40, 129]
    );
    // This is an alternative, but doesn't strictly follow the rules in the spec.
    // assertEquals("239, 91, 11, 91, 11, 91, 11, 7, 49, 254", visualized);
}

#[test]
fn test_text_encoding_3() {
    assert_eq!(enc(b"aimaimaIm"), vec![239, 91, 11, 91, 11, 87, 218, 110]);
}

#[test]
fn test_text_encoding_4() {
    assert_eq!(
        enc(b"aimaimaimB"),
        vec![239, 91, 11, 91, 11, 91, 11, 254, 67, 129]
    );
}

#[test]
fn test_text_encoding_5() {
    assert_eq!(
        enc(b"aimaimaim{txt}\x04"),
        vec![
            239, 91, 11, 91, 11, 91, 11, 16, 218, 236, 107, 181, 69, 254, 129, 237
        ]
    );
}

#[test]
fn test_x12_1() {
    // 238 shifts to X12 encodation, 254 unlatches
    assert_eq!(
        enc(b"AB\x0d>ABC123>AB"),
        vec![238, 89, 217, 14, 192, 100, 207, 44, 31, 67,]
    );
}

#[test]
fn test_x12_2a() {
    assert_eq!(
        enc(b"AB\x0d>ABC123>ABC"),
        // BC will remain as an incomplete triple in X12,
        // end rule does not apply
        vec![238, 89, 217, 14, 192, 100, 207, 44, 31, 254, 67, 68]
    );
}

#[test]
fn test_x12_2b() {
    assert_eq!(
        enc(b"AB\x0d>ABC123>A00"),
        // 00 will remain as an incomplete triple in X12,
        // end rule does apply, can be encoded as one ASCII (130)
        vec![238, 89, 217, 14, 192, 100, 207, 44, 31, 130]
    );
}

#[test]
fn test_x12_3() {
    assert_eq!(
        enc(b"AB\x0d>ABC123>ABCD"),
        vec![238, 89, 217, 14, 192, 100, 207, 44, 31, 96, 82, 254]
    );
}

#[test]
fn test_x12_4() {
    assert_eq!(
        enc(b"ABC>ABC123>ABCDE"),
        vec![
            238, // UNLATCH
            89, 233, // ABC
            14, 192, // >AB
            100, 207, // C12
            44, 31, // 3>A
            96, 82, // BCD
            70  // E (ASCII)
        ]
    );
}

#[test]
fn test_x12_5() {
    assert_eq!(
        enc_mode(b"ABC>ABC123>ABCDEF", EncodationType::X12),
        vec![
            238, 89, 233, 14, 192, 100, 207, 44, 31, 96, 82, 254, 70, 71, 129, 237
        ],
        // With all modes enabled the optimizer now picks an equally short
        // (16 codeword) EDIFACT-based encoding instead:
        // vec![240, 4, 32, 254, 4, 32, 241, 203, 63, 129, 8, 49, 5, 25, 240, 129],
    );
}

#[test]
fn test_edifact_1() {
    // 240 shifts to EDIFACT encodation
    assert_eq!(
        enc(b".A.C1.3.DATA.123DATA.123DATA"),
        vec![
            240, 184, 27, 131, 198, 236, 238, 16, 21, 1, 187, 28, 179, 16, 21, 1, 187, 28, 179, 16,
            21, 1
        ]
    );
}

#[test]
fn test_edifact_2() {
    assert_eq!(
        enc(b".A.C1.3.X.X2.."),
        vec![240, 184, 27, 131, 198, 236, 238, 98, 230, 50, 47, 47]
    );
}

#[test]
fn test_edifact_3() {
    assert_eq!(
        enc(b".A.C1.3.X.X2."),
        vec![240, 184, 27, 131, 198, 236, 238, 98, 230, 50, 47, 129]
    );
}

#[test]
fn test_edifact_4() {
    assert_eq!(
        enc(b".A.C1.3.X.X2"),
        vec![240, 184, 27, 131, 198, 236, 238, 98, 230, 50]
    );
}

#[test]
fn test_edifact_5() {
    assert_eq!(
        enc(b".A.C1.3.X.X"),
        vec![240, 184, 27, 131, 198, 236, 238, 98, 230, 31]
    );
}

#[test]
fn test_edifact_6() {
    assert_eq!(
        enc_mode(b".A.C1.3.X.", EncodationType::Edifact),
        // 240 LATCH
        // ".A.C" 184 27 131
        // "1.3." 198 236 238
        // X." 98 231 192
        vec![240, 184, 27, 131, 198, 236, 238, 98, 231, 192]
    );
}

#[test]
fn test_edifact_7() {
    assert_eq!(
        enc(b".A.C1.3.X"),
        vec![240, 184, 27, 131, 198, 236, 238, 89]
    );
}

#[test]
fn test_edifact_8() {
    //Checking temporary unlatch from EDIFACT
    assert_eq!(
        enc(b".XXX.XXX.XXX.XXX.XXX.XXX.\xFCXX.XXX.XXX.XXX.XXX.XXX.XXX"),
        vec![
            240, 185, 134, 24, 185, 134, 24, 185, 134, 24, 185, 134, 24, 185, 134, 24, 185, 134,
            31, 89, 47, 235, 125, 240, 97, 139, 152, 97, 139, 152, 97, 139, 152, 97, 139, 152, 97,
            139, 152, 97, 139, 152, 89, 89
        ]
    );
}

#[cfg(test)]
fn create_binary_test_message(len: usize) -> Vec<u8> {
    let mut vec = vec![171, 228, 246, 252, 233, 224, 225, 45];
    vec.resize(len - 1, b'\xB7');
    vec.push(b'\xBB');
    vec
}

#[test]
fn test_base256_1() {
    // 231 shifts to Base256 encodation
    assert_eq!(
        enc(b"\xab\xe4\xf6\xfc\xe9\xbb"),
        vec![231, 44, 108, 59, 226, 126, 1, 104]
    );
}

#[test]
fn test_base256_2() {
    assert_eq!(
        enc(b"\xab\xe4\xf6\xfc\xe9\xe0\xbb"),
        vec![231, 51, 108, 59, 226, 126, 1, 141, 254, 129]
    );
}

#[test]
fn test_base256_3() {
    assert_eq!(
        enc(b"\xab\xe4\xf6\xfc\xe9\xe0\xe1\xbb"),
        vec![231, 44, 108, 59, 226, 126, 1, 141, 36, 147]
    );
}

#[test]
fn test_base256_4() {
    // ASCII only (for reference)
    assert_eq!(enc(b" 23\xa3"), vec![33, 153, 235, 36, 129]);
}

#[test]
fn test_base256_5() {
    // Mixed Base256 + ASCII
    assert_eq!(
        enc(b"\xab\xe4\xf6\xfc\xe9\xbb 234"),
        vec![231, 52, 108, 59, 226, 126, 1, 104, 99, 10, 164, 129],
        // Alternative:
        // vec![231, 50, 108, 59, 226, 126, 1, 104, 33, 153, 53, 129]
    );
}

#[test]
fn test_base256_6() {
    assert_eq!(
        enc(b"\xab\xe4\xf6\xfc\xe9\xbb 23\xa3 1234567890123456789"),
        vec![
            231, 56, 108, 59, 226, 126, 1, 104, 99, 10, 161, 167, 185, 96, 153, 175, 197, 219, 131,
            153, 175, 197, 219, 129, 59, 209, 104, 254, 150, 45
        ],
        // Alternative:
        // vec![
        //     231, 51, 108, 59, 226, 126, 1, 104, 99, 153, 235, 36, 33, 142, 164,
        //     186, 208, 220, 142, 164, 186, 208, 58, 129, 59, 209, 104, 254, 150, 45,
        // ]
    );
}

#[test]
fn test_base256_7() {
    //padding necessary at the end
    assert_eq!(
        enc(&create_binary_test_message(20)),
        vec![
            231, 44, 108, 59, 226, 126, 1, 141, 36, 5, 37, 187, 80, 230, 123, 17, 166, 60, 210,
            103, 253, 150
        ]
    );
}

#[test]
fn test_base256_8() {
    assert_eq!(
        enc(&create_binary_test_message(19)),
        vec![
            231, 63, 108, 59, 226, 126, 1, 141, 36, 5, 37, 187, 80, 230, 123, 17, 166, 60, 210,
            103, 1, 129
        ],
    );
}

#[test]
fn test_base256_9() {
    let words = enc(&create_binary_test_message(276));
    let start = vec![231, 38, 219, 2, 208, 120, 20, 150, 35];
    assert_eq!(&words[..start.len()], &start);
    let end = vec![146, 40, 194, 129];
    assert_eq!(&words[words.len() - end.len()..], &end);
}

#[test]
fn test_base256_10() {
    let words = enc(&create_binary_test_message(277));
    let start = vec![231, 38, 220, 2, 208, 120, 20, 150, 35];
    assert_eq!(&words[..start.len()], &start);
    let end = vec![146, 40, 190, 87];
    assert_eq!(&words[words.len() - end.len()..], &end);
}

#[test]
fn test_c40_unlatching() {
    let codewords = enc(b"AIMAIMAIMAIMaimaimaim");
    // can be either C40 or X12 encoded
    assert!(matches!(codewords[0], 230 | 238));
    assert_eq!(
        &codewords[1..],
        &[
            91, 11, 91, 11, 91, 11, 91, 11, 254, 239, 91, 11, 91, 11, 91, 11, 254
        ]
    );
}

#[test]
fn test_unlatching_from_text() {
    assert_eq!(
        enc(b"aimaimaimaim12345678"),
        vec![
            239, 91, 11, 91, 11, 91, 11, 91, 11, 254, 142, 164, 186, 208, 129, 237
        ]
    );
}

#[test]
fn test_hello_world() {
    let out = enc(b"Hello World!");
    assert_eq!(
        out,
        // Text needs the same number of codewords, but ASCII is the simpler mode
        vec![73, 102, 109, 109, 112, 33, 88, 112, 115, 109, 101, 34]
    );
}

#[test]
fn test_edifact_four_digits_at_end() {
    // The digits fill the last two codewords of the symbol in ASCII.
    let words = enc_mode(
        b"                    0000",
        EncodationType::Ascii | EncodationType::Edifact,
    );
    assert_eq!(words.len(), 18);
    assert_eq!(words[16..], [130, 130]);
}

#[test]
fn test_edifact_short() {
    assert_eq!(enc(b"CR%X-----"), vec![240, 13, 41, 88, 182, 219, 109, 46]);
}

#[test]
fn test_ascii_short() {
    assert_eq!(
        // no need to use EDIFACT, ASCII also has 5
        enc(b"CR%X-"),
        vec![68, 83, 38, 89, 46]
    );
}

#[test]
fn test_bug_1664266_1() {
    assert_eq!(
        enc(b"CREX-TAN:h"),
        vec![68, 240, 72, 86, 45, 80, 19, 186, 105, 129],
        // Alternative (one codeword more): ASCII
        // vec![68, 83, 70, 89, 46, 85, 66, 79, 59, 105],
        // Alternative: C40
        // vec![230, 104, 235, 231, 117, 208, 140, 8, 155, 105],
        // Alternative: EDIFACT
        // vec![240, 13, 33, 88, 181, 64, 78, 124, 59, 105]
    );
}

#[test]
fn test_bug_1664266_2() {
    assert_eq!(
        enc(b"CREX-TAN:hh"),
        // EDIFACT must start at the second character, only then a smaller symbol fits
        vec![68, 240, 72, 86, 45, 80, 19, 186, 105, 105],
        // Alternative: ASCII
        // vec![68, 83, 70, 89, 46, 85, 66, 79, 59, 105, 105, 129],
        // Alternative: EDIFACT
        // vec![230, 104, 235, 231, 117, 208, 140, 8, 155, 50, 89, 254],
        // vec![240, 13, 33, 88, 181, 64, 78, 124, 59, 105, 105, 129]
    );
}

#[test]
fn test_bug_1664266_3() {
    assert_eq!(
        enc(b"CREX-TAN:hhh"),
        vec![68, 83, 70, 89, 46, 85, 66, 79, 59, 105, 105, 105],
        // Alternative
        // vec![68, 83, 70, 89, 46, 85, 66, 79, 59, 239, 134, 158],
        // vec![240, 13, 33, 88, 181, 64, 78, 124, 59, 105, 105, 105]
    );
}

#[test]
fn test_x12_unlatch_ascii() {
    assert_eq!(
        enc(b"*\x0d*******00"),
        vec![238, 6, 66, 6, 106, 6, 106, 130]
    );
}

#[test]
fn test_x12_unlatch_2() {
    assert_eq!(enc(b"*\x0dTCP0"), vec![238, 6, 98, 104, 141]);
}

#[test]
fn test_bug_3048549() {
    // There was an IllegalArgumentException for an illegal character here because
    // of an encoding problem of the character 0x0060 in Java source code.
    assert_eq!(
        enc_mode(b"fiykmj*Rh2`,e6", EncodationType::Text),
        vec![
            239, 122, 87, 154, 40, 7, 171, 115, 207, 12, 130, 71, 155, 254, 129, 237
        ]
    );
}

#[test]
fn test_only_base256() {
    assert_eq!(
        enc_mode(b"01", EncodationType::Base256),
        vec![231, 46, 241, 136, 129],
    );
}

#[test]
fn test_only_edifact() {
    assert_eq!(
        enc_mode(b"01", EncodationType::Edifact),
        vec![240, 131, 129],
    );
}

#[test]
fn test_only_edifact_ends_in_ascii() {
    // EDIFACT can encode up to four characters at the end in ASCII: directly after the
    // latch, inside of a group and after a full group
    for (data, size) in [(&b"aaa"[..], 5), (b"AAaaa", 8), (b"AAAAaaaa", 10)] {
        let words = enc_mode(data, EncodationType::Edifact);
        assert_eq!(words.len(), size, "{data:?}");
        assert_eq!(words[0], super::ascii::LATCH_EDIFACT);
        assert_eq!(decode_data(&words).as_deref(), Ok(data));
    }

    let code = encode_data(
        &[Segment::Data(b"aaaaa")],
        &SymbolList::default(),
        EncodationType::Edifact,
        false,
    );
    assert_eq!(code, Err(DataEncodingError::TooMuchOrIllegalData),);
}

/// Best lengths for inputs where the end of data rules matter: the mode that is enabled in
/// addition to ASCII, the data, and the number of codewords without padding.
///
/// The numbers do not come from the planner. The first case of each rule is counted by hand
/// with ISO/IEC 16022:2006. The numbers of the other cases are from a search that tried all
/// plans and kept the shortest one that the decoder could read.
#[cfg(test)]
const BEST_LENGTHS: &[(EncodationType, &[u8], usize)] = {
    use EncodationType::*;
    &[
        // 5.2.5.2 a) The triples fill the symbol.
        // By hand: LATCH, 2 triples = 1 + 4
        (C40, b"XYAABB", 5),
        (C40, b"2 3ZC1", 5),
        (C40, b"aYABZ 32Y2", 8),
        (C40, b"-2YY\xc10Y2", 8),
        (C40, b"03C-ZZ\xc11X  ", 10),
        (Text, b"xyaabb", 5),
        (Text, b"Ayabz 32y2", 8),
        (Text, b"-2yy\xe10y2", 8),
        // 5.2.5.2 d) One codeword is left for the last character.
        // By hand: LATCH, 3 triples, `J` in ASCII = 1 + 6 + 1
        (C40, b"ABCDEFGHIJ", 8),
        (C40, b"A1CX0XY32Z", 8),
        (Text, b"abcdefghij", 8),
        // The same with two digits, which are one codeword in ASCII.
        // By hand: LATCH, 3 triples, `12` in ASCII = 1 + 6 + 1
        (C40, b"ABCDEFGHI12", 8),
        (C40, b"-aZXAZ2Y10", 8),
        (Text, b"a1cx0x-322", 8),
        // 5.2.7.2 The X12 triples fill the symbol.
        // By hand: LATCH, 2 triples = 1 + 4
        (X12, b"*> *\rZ", 5),
        (X12, b"1\rY >0", 5),
        (X12, b" 2122\rZX0\rC", 8),
        // 5.2.7.2 One codeword is left for ASCII.
        // By hand: LATCH, 3 triples, `*` in ASCII = 1 + 6 + 1
        (X12, b"AB*CD>EF\r*", 8),
        (X12, b" *0>C0CXA02", 8),
        (X12, b"Z2\r\rZ Y Y22", 8),
        // 5.2.8.2 The EDIFACT groups fill the symbol.
        // By hand: `01` in ASCII, LATCH, 2 groups = 1 + 1 + 6
        (Edifact, b"011/.:/0.1", 8),
        (Edifact, b"a-C1B:-0C", 8),
        (Edifact, b"C(a(-/-A-1.", 10),
        // 5.2.8.2 One codeword is left for ASCII.
        // By hand: LATCH, 2 groups, `a` in ASCII = 1 + 6 + 1
        (Edifact, b").BA1C))a", 8),
        (Edifact, b"/+0)-/CAa", 8),
        (Edifact, b"A-C0:-B/00", 8),
        // 5.2.8.2 Two codewords are left for ASCII.
        // By hand: `B` in ASCII, LATCH, 2 groups, `aA` in ASCII = 1 + 1 + 6 + 2
        (Edifact, b"B:/0C0):-aA", 10),
        (Edifact, b":1C.(.)(:aA", 10),
        (Edifact, b"a/.-B+.0+aC", 10),
        // 5.2.9.2 Base256 with one length codeword.
        // By hand: LATCH, length, 3 bytes = 1 + 1 + 3
        (Base256, b"\x80\x80\x80", 5),
        (Base256, b"\xfe\x8f\xa0\xff", 6),
        (Base256, b"a\x80\xa0\xfe\xff", 7),
    ]
};

/// Like [`BEST_LENGTHS`], but only the given mode is enabled.
///
/// With ASCII, most of these inputs also have a plan of the same length that does not use the
/// rule. All numbers are counted by hand.
#[cfg(test)]
const BEST_LENGTHS_WITHOUT_ASCII: &[(EncodationType, &[u8], usize)] = {
    use EncodationType::*;
    &[
        // 5.2.5.2 b) Two values are left, Shift 1 fills up the triple.
        // LATCH, 2 triples = 1 + 4, also if the first value is a shift
        (C40, b"ABCDE", 5),
        (C40, b"ABC!", 5),
        (Text, b"abcde", 5),
        // 5.2.5.2 d) One codeword is left for the last character.
        // LATCH, 3 triples, 1 in ASCII = 1 + 6 + 1
        (C40, b"ABCDEFGHIJ", 8),
        (Text, b"abcdefghij", 8),
        // 5.2.5.2 c) One value and two codewords are left. A filled up triple has the same
        // length, so `test_c40_special_case_c` checks the codewords.
        // LATCH, 1 triple, UNLATCH, 1 in ASCII = 1 + 2 + 1 + 1
        (C40, b"ABCD", 5),
        (Text, b"abcd", 5),
        // The same, but the triple ends inside of the last character.
        (C40, b"AB!", 5),
        // The last character needs two codewords in ASCII, so the triple is filled up.
        // LATCH, 2 triples = 1 + 4
        (C40, b"\x8b", 5),
        // The padding needs the UNLATCH.
        // LATCH, 4 triples, UNLATCH = 1 + 8 + 1
        (C40, b"ABCDEFGHIJKL", 10),
        (Text, b"abcdefghijkl", 10),
        // 5.2.7.2 LATCH, 1 triple, UNLATCH, 2 in ASCII = 1 + 2 + 1 + 2
        (X12, b"ABCDE", 6),
        // 5.2.8.1 LATCH, 1 group with 3 characters and the UNLATCH = 1 + 3
        (Edifact, b"ABC", 4),
        // LATCH, UNLATCH, 3 in ASCII = 1 + 1 + 3
        (Edifact, b"abc", 5),
    ]
};

#[test]
fn test_best_lengths() {
    let check = |modes: FlagSet<EncodationType>, data: &[u8], length| {
        let symbols = SymbolList::default();
        let name = data.escape_ascii();
        let input = crate::data::bytes_to_input(data);
        let cost = super::planner::optimize_cost(&input, 0, &symbols, modes);
        assert_eq!(cost, Some(length), "{name} with {modes:?}");
        let (words, size) = encode_data(&[Segment::Data(data)], &symbols, modes, false).unwrap();
        let expected = symbols.first_symbol_big_enough_for(length);
        assert_eq!(Some(size), expected, "{name} with {modes:?}");
        assert_eq!(decode_data(&words).unwrap(), data, "{name} with {modes:?}");
    };
    for &(mode, data, length) in BEST_LENGTHS {
        check(EncodationType::Ascii | mode, data, length);
    }
    for &(mode, data, length) in BEST_LENGTHS_WITHOUT_ASCII {
        check(mode.into(), data, length);
    }
    // 5.2.9.2 From 250 bytes on, the length needs two codewords, but not if the run fills the
    // symbol. By hand: LATCH, length, bytes, and the symbol with 280 codewords is full.
    for (run, length) in [
        (249, 1 + 1 + 249),
        (250, 1 + 2 + 250),
        (277, 1 + 2 + 277),
        (278, 1 + 1 + 278),
    ] {
        check(EncodationType::all(), &vec![0x80; run], length);
    }
}
