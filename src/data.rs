//! Data part de- and encoding.
//!
//! The bytes encoded into a Data Matrix symbol consist of two parts,
//! the first part is the actual information one wants to encode,
//! the second part consists of error correction bytes.
//!
//! The functions in this module can be used to de- and encode
//! the first part, the data part.
//!
//! There is no reason I can think of for an end user of the library to ever call them directly
//! but they can be useful if one needs to work on a lower level.
use alloc::{string::String, vec::Vec};
use flagset::FlagSet;

pub use crate::decodation::{DataDecodingError, decode_data, decode_str};
pub use crate::encodation::{DataEncodingError, EncodationType};
use crate::encodation::{GenericDataEncoder, InputChar, planner::optimize};

use super::{SymbolList, SymbolSize};

#[cfg(test)]
use pretty_assertions::assert_eq;

/// One piece of encoder input.
///
/// A Data Matrix can carry more than plain data bytes: control functions like
/// `FNC1` have no data-byte representation and must be requested explicitly.
/// A slice of segments describes such mixed input, e.g. for GS1 where `FNC1`
/// marks the symbol at the start and separates variable-length element strings:
///
/// ```rust
/// # use datamatrix::{DataMatrixBuilder, Segment};
/// let code = DataMatrixBuilder::new().encode_segments(&[
///     Segment::Fnc1,
///     Segment::Data(b"01034531200000111719112510ABCD1234"),
///     Segment::Fnc1,
///     Segment::Data(b"2110"),
/// ])?;
/// # Ok::<(), datamatrix::data::DataEncodingError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Segment<'a> {
    /// Raw data bytes, encoded as-is. Without an ECI, readers interpret them as Latin-1.
    Data(&'a [u8]),
    /// An `FNC1` symbol. The meaning depends on the position:
    ///
    /// - At the start of the input it marks the symbol as GS1 formatted.
    /// - After exactly one ASCII character or two digits it marks the symbol as
    ///   formatted according to another industry standard. Readers use the symbology
    ///   identifier to report this and do not transmit the `FNC1`.
    /// - Elsewhere it is a field separator that readers return as byte 29.
    ///
    /// [`decode_data`] and [`decode_str`] do not return the first kind, and return
    /// byte 29 for the other two.
    Fnc1,
    /// Switch the [Extended Channel Interpretation](https://en.wikipedia.org/wiki/Extended_Channel_Interpretation)
    /// from this point until the end of the data or the next `Eci`. The number
    /// must be in `0..=999999`; larger values are rejected with
    /// [`DataEncodingError::TooMuchOrIllegalData`].
    Eci(u32),
}

/// The largest ECI number the symbology can encode (ISO/IEC 16022, 5.4).
pub(crate) const MAX_ECI: u32 = 999999;

/// Flatten a segment slice into the encoder's internal character stream.
///
/// Fails if a [`Segment::Eci`] carries a number outside `0..=999999`.
pub(crate) fn segments_to_input(
    segments: &[Segment],
) -> Result<Vec<InputChar>, crate::encodation::DataEncodingError> {
    let mut input = Vec::new();
    for segment in segments {
        match segment {
            Segment::Data(bytes) => input.extend(bytes.iter().map(|&b| InputChar::Byte(b))),
            Segment::Fnc1 => input.push(InputChar::Fnc1),
            &Segment::Eci(n) if n <= MAX_ECI => input.push(InputChar::Eci(n)),
            Segment::Eci(_) => {
                return Err(crate::encodation::DataEncodingError::TooMuchOrIllegalData);
            }
        }
    }
    Ok(input)
}

/// Wrap plain data bytes as the encoder's internal character stream.
pub(crate) fn bytes_to_input(data: &[u8]) -> Vec<InputChar> {
    data.iter().map(|&b| InputChar::Byte(b)).collect()
}

/// Encode [segments](Segment) to data codewords for Data Matrix.
///
/// Control functions like `FNC1` and `ECI` are carried in-band as
/// [`Segment`]s, so the leading-`FNC1` GS1 indicator, mid-stream field
/// separators, and ECI switches all flow through the same path. Fails if a
/// [`Segment::Eci`] carries a number outside `0..=999999`.
pub fn encode_data(
    segments: &[Segment],
    symbol_list: &SymbolList,
    enabled_modes: impl Into<FlagSet<EncodationType>>,
    use_macros: bool,
) -> Result<(Vec<u8>, SymbolSize), DataEncodingError> {
    encode_input_internal(
        &segments_to_input(segments)?,
        symbol_list,
        enabled_modes,
        use_macros,
    )
}

/// Encode a flattened [`InputChar`] stream to data codewords.
///
/// This is the shared core of [`encode_data`] and the builder's segment based
/// entry points that can carry control characters like `FNC1` or `ECI`.
/// Leading control characters are emitted as the first codewords; see
/// [`GenericDataEncoder::with_size`] (FNC1) and
/// [`GenericDataEncoder::use_macro_if_possible`] (the macro/ECI ordering).
pub(crate) fn encode_input_internal(
    input: &[InputChar],
    symbol_list: &SymbolList,
    enabled_modes: impl Into<FlagSet<EncodationType>>,
    use_macros: bool,
) -> Result<(Vec<u8>, SymbolSize), DataEncodingError> {
    let mut encoder = GenericDataEncoder::with_size(input, symbol_list, enabled_modes.into());
    if use_macros {
        encoder.use_macro_if_possible();
    }
    encoder.codewords()
}

/// Number of data codewords before padding: the prediction of the planner and what
/// the encoder emits.
///
/// Encodes plain bytes with no macros and no control characters.
#[cfg(test)]
pub(crate) fn encode_data_unpadded_len(
    data: &[u8],
    symbol_list: &SymbolList,
    enabled_modes: impl Into<FlagSet<EncodationType>>,
) -> (Option<usize>, Option<usize>) {
    encode_input_unpadded_len(&bytes_to_input(data), symbol_list, enabled_modes)
}

/// Like [`encode_data_unpadded_len`] but for an already flattened input stream,
/// so it can carry control characters like `FNC1`.
#[cfg(test)]
pub(crate) fn encode_input_unpadded_len(
    input: &[InputChar],
    symbol_list: &SymbolList,
    enabled_modes: impl Into<FlagSet<EncodationType>>,
) -> (Option<usize>, Option<usize>) {
    let mut encoder = GenericDataEncoder::with_size(input, symbol_list, enabled_modes.into());
    encoder.unpadded_len()
}

/// Compute a plan for when to switch encodation types during data encoding.
///
/// Returns `None` if the `data` does not fit into any symbol of the `symbol_list`, or if the
/// enabled modes cannot encode it.
/// Otherwise the function returns a vector of tuples `(usize, EncodationType)`
/// which describe when to switch the mode. The first entry of the tuple
/// is the number of input characters left at the point of the planned mode switch.
/// For example, `(20, EncodationType::C40)` would mean that the mode shall be
/// switched to C40 when only 20 characters remain to encode.
///
/// The encoding starts in ASCII, so there is no entry if the first characters are encoded in
/// ASCII. The last entry always has 0 characters left and the mode at the end of the plan.
///
/// If ASCII is not enabled, the plan can still use it after EDIFACT for at most the last
/// four characters. If it switches to EDIFACT only for this, then there are two entries with
/// the same number of characters left.
///
/// The plan is chosen to obtain a minimal encoding size. If there are multiple
/// solutions, the function prefers plans with less "complex" modes, and then plans
/// with fewer mode switches. Which of them it returns is an implementation detail.
///
/// # Example
///
/// ```rust
/// # use datamatrix::{data::encodation_plan, EncodationType, SymbolList};
/// encodation_plan(b"Hello!", &SymbolList::default(), EncodationType::all());
/// encodation_plan(b"Hello!", &SymbolList::default(), EncodationType::Ascii | EncodationType::Edifact);
/// ```
pub fn encodation_plan(
    data: &[u8],
    symbol_list: &SymbolList,
    enabled_modes: impl Into<FlagSet<EncodationType>>,
) -> Option<Vec<(usize, EncodationType)>> {
    optimize(&bytes_to_input(data), 0, symbol_list, enabled_modes.into())
        .map(|plan| plan.switches())
}

/// Try to convert an UTF-8 encoded string to Latin 1.
pub fn utf8_to_latin1(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let latin1_ch = match ch {
            // 0x00–0x7F: US ISO/IEC 646 (G0 set + the C0 control set), the lower
            // half of Data Matrix's default interpretation. The control codes
            // matter e.g. for the macro envelope (RS/GS/EOT). 0x80–0x9F are left
            // out on purpose: ISO 8859-1 only assigns graphic characters to
            // 0xA0–0xFF, so those go through the ECI path instead.
            ch @ '\u{0}'..='\u{7f}' => ch as u8,
            '\u{00a0}' => 160,
            '¡' => 161,
            '¢' => 162,
            '£' => 163,
            '¤' => 164,
            '¥' => 165,
            '¦' => 166,
            '§' => 167,
            '¨' => 168,
            '©' => 169,
            'ª' => 170,
            '«' => 171,
            '¬' => 172,
            '\u{00AD}' => 173,
            '®' => 174,
            '¯' => 175,
            '°' => 176,
            '±' => 177,
            '²' => 178,
            '³' => 179,
            '´' => 180,
            'µ' => 181,
            '¶' => 182,
            '·' => 183,
            '¸' => 184,
            '¹' => 185,
            'º' => 186,
            '»' => 187,
            '¼' => 188,
            '½' => 189,
            '¾' => 190,
            '¿' => 191,
            'À' => 192,
            'Á' => 193,
            'Â' => 194,
            'Ã' => 195,
            'Ä' => 196,
            'Å' => 197,
            'Æ' => 198,
            'Ç' => 199,
            'È' => 200,
            'É' => 201,
            'Ê' => 202,
            'Ë' => 203,
            'Ì' => 204,
            'Í' => 205,
            'Î' => 206,
            'Ï' => 207,
            'Ð' => 208,
            'Ñ' => 209,
            'Ò' => 210,
            'Ó' => 211,
            'Ô' => 212,
            'Õ' => 213,
            'Ö' => 214,
            '×' => 215,
            'Ø' => 216,
            'Ù' => 217,
            'Ú' => 218,
            'Û' => 219,
            'Ü' => 220,
            'Ý' => 221,
            'Þ' => 222,
            'ß' => 223,
            'à' => 224,
            'á' => 225,
            'â' => 226,
            'ã' => 227,
            'ä' => 228,
            'å' => 229,
            'æ' => 230,
            'ç' => 231,
            'è' => 232,
            'é' => 233,
            'ê' => 234,
            'ë' => 235,
            'ì' => 236,
            'í' => 237,
            'î' => 238,
            'ï' => 239,
            'ð' => 240,
            'ñ' => 241,
            'ò' => 242,
            'ó' => 243,
            'ô' => 244,
            'õ' => 245,
            'ö' => 246,
            '÷' => 247,
            'ø' => 248,
            'ù' => 249,
            'ú' => 250,
            'û' => 251,
            'ü' => 252,
            'ý' => 253,
            'þ' => 254,
            'ÿ' => 255,
            _ => return None,
        };
        out.push(latin1_ch);
    }
    Some(out)
}

/// Try to convert a Latin 1 encoded string to an UTF-8 string.
///
/// Fails if the input is contains invalid latin 1 characters.
pub fn latin1_to_utf8(latin1: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(latin1.len());
    latin1_to_utf8_mut(latin1, &mut out)?;
    Some(out)
}

pub(crate) fn latin1_to_utf8_mut(latin1: &[u8], out: &mut String) -> Option<()> {
    for ch in latin1.iter().copied() {
        let utf_ch = match ch {
            // includes the C0 control characters, see `utf8_to_latin1`
            ch @ 0..=0x7F => ch as char,
            160 => '\u{00a0}',
            161 => '¡',
            162 => '¢',
            163 => '£',
            164 => '¤',
            165 => '¥',
            166 => '¦',
            167 => '§',
            168 => '¨',
            169 => '©',
            170 => 'ª',
            171 => '«',
            172 => '¬',
            173 => '\u{00AD}',
            174 => '®',
            175 => '¯',
            176 => '°',
            177 => '±',
            178 => '²',
            179 => '³',
            180 => '´',
            181 => 'µ',
            182 => '¶',
            183 => '·',
            184 => '¸',
            185 => '¹',
            186 => 'º',
            187 => '»',
            188 => '¼',
            189 => '½',
            190 => '¾',
            191 => '¿',
            192 => 'À',
            193 => 'Á',
            194 => 'Â',
            195 => 'Ã',
            196 => 'Ä',
            197 => 'Å',
            198 => 'Æ',
            199 => 'Ç',
            200 => 'È',
            201 => 'É',
            202 => 'Ê',
            203 => 'Ë',
            204 => 'Ì',
            205 => 'Í',
            206 => 'Î',
            207 => 'Ï',
            208 => 'Ð',
            209 => 'Ñ',
            210 => 'Ò',
            211 => 'Ó',
            212 => 'Ô',
            213 => 'Õ',
            214 => 'Ö',
            215 => '×',
            216 => 'Ø',
            217 => 'Ù',
            218 => 'Ú',
            219 => 'Û',
            220 => 'Ü',
            221 => 'Ý',
            222 => 'Þ',
            223 => 'ß',
            224 => 'à',
            225 => 'á',
            226 => 'â',
            227 => 'ã',
            228 => 'ä',
            229 => 'å',
            230 => 'æ',
            231 => 'ç',
            232 => 'è',
            233 => 'é',
            234 => 'ê',
            235 => 'ë',
            236 => 'ì',
            237 => 'í',
            238 => 'î',
            239 => 'ï',
            240 => 'ð',
            241 => 'ñ',
            242 => 'ò',
            243 => 'ó',
            244 => 'ô',
            245 => 'õ',
            246 => 'ö',
            247 => '÷',
            248 => 'ø',
            249 => 'ù',
            250 => 'ú',
            251 => 'û',
            252 => 'ü',
            253 => 'ý',
            254 => 'þ',
            255 => 'ÿ',
            _ => return None,
        };
        out.push(utf_ch);
    }
    Some(())
}

#[test]
fn test_macro() {
    use crate::encodation::{MACRO05, MACRO06, ascii::PAD};
    use alloc::vec;

    assert_eq!(
        encode_data(
            &[Segment::Data(b"[)>\x1E05\x1D01\x1E\x04")],
            &SymbolList::default(),
            EncodationType::all(),
            true,
        )
        .unwrap()
        .0,
        vec![MACRO05, 130 + 1, PAD],
    );
    assert_eq!(
        encode_data(
            &[Segment::Data(b"[)>\x1E06\x1D11\x1E\x04")],
            &SymbolList::default(),
            EncodationType::all(),
            true,
        )
        .unwrap()
        .0,
        vec![MACRO06, 130 + 11, PAD],
    );
}
