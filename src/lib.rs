//! Data Matrix (ECC 200) decoding and encoding library with an optimizing encoder.
//!
//! # Usage example
//!
//! ```rust
//! # use datamatrix::{DataMatrix, SymbolList};
//! let code = DataMatrix::encode(
//!     b"Hello, World!",
//!     SymbolList::default(),
//! )?;
//! print!("{}", code.bitmap().unicode());
//! # Ok::<(), datamatrix::data::DataEncodingError>(())
//! ```
//!
//! This toy example will print a Data Matrix using Unicode block characters.
//! For guidance on how to generate other output formats see the helper functions
//! defined for the [Bitmap struct](Bitmap), or the `examples/` directory of
//! this project.
//!
//! You can specify other symbol sizes, see [SymbolList] for details.
//!
//! # Character encoding notes for Data Matrix
//!
//! > **TL;DR** Data should be printable ASCII because many decoders lack a proper charset
//! > handling. Latin 1 is the next best choice, otherwise you rely on auto detection hacks of
//! > decoders. This does not apply if you have control over decoding or if you are not overly paranoidal.
//!
//! This full section also applies to QR codes.
//!
//! Be careful when encoding strings which contain non printable ASCII characters.
//! While indicating for example UTF-8 encoding is possible through [ECI](https://en.wikipedia.org/wiki/Extended_Channel_Interpretation),
//! we doubt that many decoders around the world implement this.
//! Also notice that some decoders are used as a keyboard source (e.g., handheld scanners)
//! which _may_ be constrained by platform/locale specific keyboard layouts with
//! limited Unicode input capabilities. We therefore recommend to stay within
//! the _printable_ ASCII characters unless you have control over the full encoding
//! and decoding process.
//!
//! The Data Matrix specification defines ISO 8859-1 (Latin-1) as the standard
//! charset. Our tests indicate that some decoders (smartphone scanner apps) are
//! reluctant to follow this and return binary output if there are characters in
//! the upper range, which is a safe choice. Unfortunately, some decoders try to guess the charset
//! or just always assume UTF-8.
//!
//! The full 8bit range can be encoded and
//! the decoder will also return this exact input. So the problems mentioned above
//! are related to the _interpretation_ of the data and possible input limitations
//! in the case of handheld scanners.
//!
//! # Decoding
//!
//! Assuming you have detected a Data Matrix you may decode the message like
//! this:
//!
//! ```rust
//! # use datamatrix::{SymbolSize, placement::MatrixMap, DataMatrix};
//! # let codewords1 = [73, 239, 116, 130, 175, 52, 19, 40, 179, 242, 106, 105, 97, 98, 35, 165, 137, 102, 203, 106, 207, 48, 186, 66];
//! # let map = MatrixMap::new_with_codewords(&codewords1, SymbolSize::Square16);
//! # let pixels: Vec<bool> = map.bitmap().bits().into();
//! // let pixels: Vec<bool> = …
//! let width = 16;
//! let data = DataMatrix::decode(&pixels, width)?;
//! assert_eq!(&data, b"Hello, World!");
//! # Ok::<(), datamatrix::DecodingError>(())
//! ```
//!
//! # Current limitations
//!
//! No visual detection is currently implemented, but the decoding backend
//! is done and exposed in the API. All that is missing is a detector to extract a matrix of true and false values
//! from an image. A general purpose detector is planned for the future, though.
//!
//! FNC1 and ECI switches can be placed anywhere in the input via
//! [segments](DataMatrixBuilder::encode_segments); FNC1 covers GS1 Data Matrix
//! (see also [encode_gs1](DataMatrix::encode_gs1)).
//!
//! Other limitations: no structured append and no reader programming. The
//! decoding output format specified in ISO/IEC 15424 is also not implemented
//! (metadata, ECI, etc.), if you have a use case for this please open an issue.

#![no_std]
extern crate alloc;
#[cfg(test)]
extern crate std;

mod decodation;
mod encodation;
pub mod errorcode;
pub mod placement;
mod symbol_size;

pub mod data;

pub use data::Segment;
pub use encodation::EncodationType;
pub use symbol_size::{SymbolList, SymbolSize};

use alloc::vec::Vec;
use flagset::FlagSet;

use encodation::{DataEncodingError, InputChar};
use placement::{Bitmap, MatrixMap};

#[cfg(test)]
use pretty_assertions::assert_eq;

/// Encoded Data Matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataMatrix {
    /// Size of the encoded Data Matrix
    pub size: SymbolSize,
    codewords: Vec<u8>,
    num_data_codewords: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Errors when decoding a Data Matrix.
#[non_exhaustive]
pub enum DecodingError {
    /// Signals that the pixels could not be mapped to a [symbol size](SymbolSize),
    /// either because no symbol with matching dimensions was found or because the
    /// alignment pattern was not correct.
    PixelConversion(placement::BitmapConversionError),
    /// Signals that the [error correction](errorcode) was either not done correctly when the
    /// Data Matrix was encoded or there are too many detection errors, i.e.,
    /// black or white squares that are wrong.
    ErrorCorrection(errorcode::ErrorDecodingError),
    DataDecoding(decodation::DataDecodingError),
}

impl core::fmt::Display for DecodingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::PixelConversion(_) => "the pixels are not a valid Data Matrix",
            Self::ErrorCorrection(_) => "the error correction failed",
            Self::DataDecoding(_) => "the data codewords can not be decoded",
        })
    }
}

impl core::error::Error for DecodingError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::PixelConversion(err) => Some(err),
            Self::ErrorCorrection(err) => Some(err),
            Self::DataDecoding(err) => Some(err),
        }
    }
}

impl DataMatrix {
    /// Decode a Data Matrix from its pixels representation.
    ///
    /// The alignment pattern must be included. The argument `width` denotes the number of
    /// pixels in one row.
    ///
    /// The pixels are expected to be given in row-major order, i.e., the top
    /// row of pixels comes first, then the second row and so on.
    ///
    /// The Data Matrix may start with a `FNC1` codeword marking it as a GS1 Data Matrix. The ISO standard
    /// demands from a scanner to prepend the symbology identifier `]d2` in this case. This is _not_ implemented
    /// here, the decoder currently only ignores the `FNC1` codeword at the beginning. There are some ideas to
    /// implement more detailed decoder output if there is demand.
    pub fn decode(pixels: &[bool], width: usize) -> Result<Vec<u8>, DecodingError> {
        let (matrix_map, size) =
            MatrixMap::try_from_bits(pixels, width).map_err(DecodingError::PixelConversion)?;
        let mut codewords = matrix_map.codewords();
        errorcode::decode_error(&mut codewords, size).map_err(DecodingError::ErrorCorrection)?;
        decodation::decode_data(&codewords[..size.num_data_codewords()])
            .map_err(DecodingError::DataDecoding)
    }

    /// Get the data in encoded form.
    ///
    /// Error correction is included.
    /// See [data_codewords()](Self::data_codewords) if you only need the data.
    pub fn codewords(&self) -> &[u8] {
        &self.codewords
    }

    /// Get the codewords that encode the data.
    ///
    /// This is a prefix of the codewords returned by [codewords()](Self::codewords).
    pub fn data_codewords(&self) -> &[u8] {
        &self.codewords[..self.num_data_codewords]
    }

    /// Create an abstract bitmap representing the Data Matrix.
    pub fn bitmap(&self) -> Bitmap<bool> {
        MatrixMap::new_with_codewords(&self.codewords, self.size).bitmap()
    }

    /// Encode data as a Data Matrix (ECC200).
    ///
    /// This is wrapper for [DataMatrixBuilder::encode].
    pub fn encode<I: Into<SymbolList>>(
        data: &[u8],
        symbol_list: I,
    ) -> Result<DataMatrix, DataEncodingError> {
        DataMatrixBuilder::for_symbols(symbol_list.into()).encode(data)
    }

    /// Encode a string as a Data Matrix (ECC200).
    ///
    /// This is wrapper for [DataMatrixBuilder::encode_str].
    pub fn encode_str<I: Into<SymbolList>>(
        text: &str,
        symbol_list: I,
    ) -> Result<DataMatrix, DataEncodingError> {
        DataMatrixBuilder::for_symbols(symbol_list.into()).encode_str(text)
    }

    /// Encode data as a GS1 Data Matrix.
    ///
    /// The only difference to [encode()](Self::encode) is that
    /// the `FNC1` codeword is added in the first
    /// position.
    ///
    /// To place `FNC1` in later positions (the usual GS1 separator between
    /// variable-length element strings), use [encode_segments()](Self::encode_segments)
    /// with [`Segment::Fnc1`].
    ///
    /// ```rust
    /// # use datamatrix::{DataMatrix, SymbolList, data::DataEncodingError};
    /// // use "\x1D" (ASCII GS control sequence) to concatenate element strings
    /// let data = b"01034531200000111719112510ABCD1234\x1D2110";
    /// let data_matrix = DataMatrix::encode_gs1(data, SymbolList::default())?;
    /// let bitmap = data_matrix.bitmap();
    /// # Ok::<(), DataEncodingError>(())
    /// ```
    pub fn encode_gs1<I: Into<SymbolList>>(
        data: &[u8],
        symbol_list: I,
    ) -> Result<DataMatrix, DataEncodingError> {
        DataMatrix::encode_segments(
            &[data::Segment::Fnc1, data::Segment::Data(data)],
            symbol_list,
        )
    }

    /// Encode mixed data and control-character [segments](data::Segment).
    ///
    /// This is a wrapper for [DataMatrixBuilder::encode_segments]. It allows
    /// `FNC1` and ECI anywhere in the input, e.g. `FNC1` at the start and as a
    /// separator in a GS1 Data Matrix.
    ///
    /// ```rust
    /// # use datamatrix::{DataMatrix, SymbolList, Segment};
    /// let data_matrix = DataMatrix::encode_segments(
    ///     &[
    ///         Segment::Fnc1,
    ///         Segment::Data(b"0103453120000011"),
    ///         Segment::Fnc1,
    ///         Segment::Data(b"2110"),
    ///     ],
    ///     SymbolList::default(),
    /// )?;
    /// # Ok::<(), datamatrix::data::DataEncodingError>(())
    /// ```
    pub fn encode_segments<I: Into<SymbolList>>(
        segments: &[data::Segment],
        symbol_list: I,
    ) -> Result<DataMatrix, DataEncodingError> {
        DataMatrixBuilder::for_symbols(symbol_list.into()).encode_segments(segments)
    }

    /// Append error correction to data codewords and build the symbol.
    fn with_error_correction(mut codewords: Vec<u8>, size: SymbolSize) -> DataMatrix {
        let ecc = errorcode::encode_error(&codewords, size);
        let num_data_codewords = codewords.len();
        codewords.extend_from_slice(&ecc);
        DataMatrix {
            size,
            codewords,
            num_data_codewords,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Builder for encoding a Data Matrix with more control.
pub struct DataMatrixBuilder {
    encodation_types: FlagSet<EncodationType>,
    symbol_list: SymbolList,
    use_macros: bool,
    fnc1_start: bool,
}

impl DataMatrixBuilder {
    pub fn new() -> Self {
        Self::for_symbols(SymbolList::default())
    }

    /// Like `new()` and `with_symbol_list()`, but without creating the default list.
    fn for_symbols(symbol_list: SymbolList) -> Self {
        Self {
            encodation_types: EncodationType::all(),
            symbol_list,
            use_macros: true,
            fnc1_start: false,
        }
    }

    /// Specify which encodation can be used.
    ///
    /// By default all encodation types are enabled.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use datamatrix::{DataMatrixBuilder, data::EncodationType};
    /// let datamatrix = DataMatrixBuilder::new()
    ///     .with_encodation_types(EncodationType::Base256 | EncodationType::Edifact)
    ///     .encode(b"\xFAaaa")?;
    /// Ok::<(), datamatrix::data::DataEncodingError>(())
    /// ```
    pub fn with_encodation_types(self, types: impl Into<FlagSet<EncodationType>>) -> Self {
        Self {
            encodation_types: types.into(),
            ..self
        }
    }

    /// Specify whether the Data Matrix shall start with a `FNC1` codeword marking
    /// it as a GS1 Data Matrix.
    #[deprecated(
        since = "0.4.0",
        note = "place a leading `Segment::Fnc1` and use `encode_segments` instead"
    )]
    pub fn with_fnc1_start(self, fnc1_start: bool) -> Self {
        Self { fnc1_start, ..self }
    }

    /// Whether to use macros or not.
    ///
    /// This is enabled by default.
    pub fn with_macros(self, use_macros: bool) -> Self {
        Self { use_macros, ..self }
    }

    /// Specify the list of allowed symbols sizes.
    ///
    /// Uses [SymbolList::default()] by default.
    pub fn with_symbol_list<I: Into<SymbolList>>(self, symbol_list: I) -> Self {
        Self {
            symbol_list: symbol_list.into(),
            ..self
        }
    }

    /// Encode data as a Data Matrix (ECC200).
    ///
    /// Please read the [module documentation](crate) for some charset notes. If you
    /// did that and your input can be represented with the Latin 1 charset you may
    /// use the conversion function in the [data module](crate::data). If you only
    /// use printable ASCII you can just pass the data as is.
    ///
    /// If the data does not fit into the given size encoding will fail. The encoder
    /// can automatically pick the smallest size which fits the data (see [SymbolList])
    /// but there is an upper limit.
    pub fn encode(self, data: &[u8]) -> Result<DataMatrix, DataEncodingError> {
        self.encode_segments(&[data::Segment::Data(data)])
    }

    /// Encodes a string as a Data Matrix (ECC200).
    ///
    /// If the string can be converted to Latin-1, no ECI is used, otherwise
    /// an initial UTF8 ECI is inserted. Please check if your decoder has support
    /// for that. See the notes on the [module documentation](crate) for more details.
    pub fn encode_str(self, text: &str) -> Result<DataMatrix, DataEncodingError> {
        if let Some(data) = data::utf8_to_latin1(text) {
            // string is latin1
            self.encode_segments(&[data::Segment::Data(&data)])
        } else {
            // encode with UTF8 ECI
            self.encode_segments(&[
                data::Segment::Eci(decodation::ECI_UTF8),
                data::Segment::Data(text.as_bytes()),
            ])
        }
    }

    /// Encode mixed data and control-character [segments](data::Segment).
    ///
    /// Unlike [encode()](Self::encode), which takes plain bytes, this accepts
    /// `FNC1` and ECI anywhere in the input. This is the general way to produce
    /// GS1 Data Matrix codes, which start with `FNC1` and can also use it to
    /// separate variable-length element strings.
    ///
    /// The meaning of `FNC1` depends on its position, see [`Segment::Fnc1`].
    ///
    /// If [macros](Self::with_macros) are enabled, a complete ISO/IEC 15434
    /// envelope is abbreviated. This is not done if `FNC1` or an ECI is in front
    /// of the envelope, or if `FNC1` follows its header.
    ///
    /// # Errors
    ///
    /// Encoding fails if the data does not fit, if an ECI number is above 999999,
    /// or if the [enabled encodation types](Self::with_encodation_types) can not
    /// encode the input. An `FNC1` in the middle of the data needs ASCII, C40 or
    /// Text. An ECI in the middle of the data needs ASCII.
    ///
    /// ```rust
    /// # use datamatrix::{DataMatrixBuilder, Segment};
    /// let code = DataMatrixBuilder::new().encode_segments(&[
    ///     Segment::Fnc1,
    ///     Segment::Data(b"0103453120000011"),
    ///     Segment::Fnc1,
    ///     Segment::Data(b"2110"),
    /// ])?;
    /// # Ok::<(), datamatrix::data::DataEncodingError>(())
    /// ```
    pub fn encode_segments(
        self,
        segments: &[data::Segment],
    ) -> Result<DataMatrix, DataEncodingError> {
        let input = self.with_leading_fnc1(data::segments_to_input(segments)?);
        let (codewords, size) = data::encode_input_internal(
            &input,
            &self.symbol_list,
            self.encodation_types,
            self.use_macros,
        )?;
        Ok(DataMatrix::with_error_correction(codewords, size))
    }

    /// Prepend a leading `FNC1` if the deprecated [`with_fnc1_start`](Self::with_fnc1_start)
    /// flag was set and there is none yet. A leading [`InputChar::Fnc1`] is emitted as
    /// the first codeword.
    fn with_leading_fnc1(&self, mut input: Vec<InputChar>) -> Vec<InputChar> {
        if self.fnc1_start && input.first() != Some(&InputChar::Fnc1) {
            input.insert(0, InputChar::Fnc1);
        }
        input
    }
}

impl Default for DataMatrixBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[test]
fn utf8_eci_test() {
    let data = "🥸";
    let code = DataMatrix::encode_str(data, SymbolList::default()).unwrap();
    let decoded = data::decode_str(code.data_codewords()).unwrap();
    assert_eq!(decoded, data);
}

#[test]
fn test_leading_eci_without_ascii() {
    let text = "grüße €";
    for modes in [
        EncodationType::Base256.into(),
        EncodationType::Base256 | EncodationType::Edifact,
        EncodationType::C40 | EncodationType::Text,
    ] {
        let code = DataMatrixBuilder::new()
            .with_encodation_types(modes)
            .encode_str(text)
            .unwrap();
        assert_eq!(data::decode_str(code.data_codewords()).unwrap(), text);
    }
}

#[test]
fn test_tile_placement_forth_and_back() {
    let mut rnd_data = test::random_data();
    for size in SymbolList::all() {
        let data = rnd_data(size.num_codewords());
        let map = MatrixMap::new_with_codewords(&data, size);
        assert_eq!(map.codewords(), data);
        let bitmap = map.bitmap();
        let (matrix_map, _size) = MatrixMap::try_from_bits(bitmap.bits(), bitmap.width()).unwrap();
        assert_eq!(matrix_map.codewords(), data);
    }
}

#[test]
fn test_number_of_codewords() {
    use placement::BitmapConversionError::CodewordCount;
    for size in SymbolList::all() {
        let n = size.num_codewords();
        let data = alloc::vec![0x5A; n + 1];
        let map = MatrixMap::try_from_codewords(&data[..n], size).unwrap();
        assert_eq!(map.codewords(), data[..n]);
        for wrong in [0, n - 1, n + 1] {
            let result = MatrixMap::try_from_codewords(&data[..wrong], size);
            assert_eq!(result, Err(CodewordCount));
        }
        // additional codewords are ignored here
        assert_eq!(MatrixMap::new_with_codewords(&data, size), map);
    }
}

#[test]
#[should_panic(expected = "the symbol needs 8 codewords, but there are only 7")]
fn test_too_few_codewords() {
    MatrixMap::new_with_codewords(&[0; 7], SymbolSize::Square10);
}

#[test]
fn test_macro_str() {
    // A macro envelope whose content is non-Latin-1 needs a UTF-8 ECI. Since an
    // ECI changes the interpretation of the (default-interpretation) macro header
    // bytes, the encoder conservatively does NOT macro-compress this: it emits
    // the ECI and the literal envelope. It must still round-trip.
    let data = "[)>\x1E05\x1D🤘\x1E\x04";
    let map = DataMatrix::encode_str(data, SymbolList::default()).unwrap();
    let codewords = map.data_codewords();
    assert!(!codewords.contains(&encodation::MACRO05));
    assert!(codewords.contains(&encodation::ascii::ECI));
    let out = data::decode_str(codewords).unwrap();
    assert_eq!(data, out);
}

#[test]
fn test_macro_envelope_compresses_without_eci() {
    use data::Segment;
    // A complete macro envelope under the default interpretation (no ECI) is
    // abbreviated to the Macro 05 codeword in the first position.
    let envelope = b"[)>\x1E05\x1Dsome data\x1E\x04";
    let code =
        DataMatrix::encode_segments(&[Segment::Data(envelope)], SymbolList::default()).unwrap();
    assert_eq!(code.data_codewords()[0], encodation::MACRO05);
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, envelope);
}

#[test]
fn test_macro_str_ascii_compresses() {
    // The envelope's control bytes (RS/GS/EOT) are part of the default
    // interpretation, so a Latin-1 envelope needs no ECI and `encode_str`
    // compresses it to the Macro 05 codeword.
    let data = "[)>\x1E05\x1Dsome data\x1E\x04";
    let map = DataMatrix::encode_str(data, SymbolList::default()).unwrap();
    let codewords = map.data_codewords();
    assert_eq!(codewords[0], encodation::MACRO05);
    assert!(!codewords.contains(&encodation::ascii::ECI));
    let out = data::decode_str(codewords).unwrap();
    assert_eq!(data, out);
}

#[test]
fn test_control_characters_str() {
    for data in ["a\nb", "a\tb", "a\x1Db", "\0\x7F"] {
        let map = DataMatrix::encode_str(data, SymbolList::default()).unwrap();
        let codewords = map.data_codewords();
        assert!(!codewords.contains(&encodation::ascii::ECI));
        assert_eq!(data::decode_str(codewords).unwrap(), data);
    }
}

#[cfg(test)]
proptest::proptest! {
    #[test]
    fn str_round_trip(data in "[\\x00-\\xFF]{0,40}|\\PC{0,20}") {
        let map = DataMatrix::encode_str(&data, SymbolList::default()).unwrap();
        proptest::prop_assert_eq!(data::decode_str(map.data_codewords()).unwrap(), data);
    }
}

#[test]
fn test_too_much_data() {
    let mut rnd_data = test::random_data();
    let data = rnd_data(5000);
    let result = DataMatrix::encode(&data, SymbolList::default());
    assert_eq!(result, Err(DataEncodingError::TooMuchOrIllegalData));
}

#[test]
fn test_more_characters_than_codewords() {
    // the largest symbol has 1558 codewords, which is enough for 3116 digits
    for len in [1555, 1556, 1559, 3116] {
        let data = alloc::vec![b'7'; len];
        let code = DataMatrix::encode(&data, SymbolList::default()).unwrap();
        assert_eq!(data::decode_data(code.data_codewords()).unwrap(), data);
    }
    let result = DataMatrix::encode(&[b'7'; 3117], SymbolList::default());
    assert_eq!(result, Err(DataEncodingError::TooMuchOrIllegalData));
}

#[cfg(test)]
mod test {
    use crate::placement::MatrixMap;
    use crate::symbol_size::SymbolSize;
    use alloc::vec::Vec;

    /// Simple LCG random generator for test data generation
    pub fn random_maps() -> impl FnMut(SymbolSize) -> MatrixMap<bool> {
        let mut rnd = random_bytes();
        move |size| {
            let mut map = MatrixMap::new(size);
            map.traverse_mut(|_, bits| {
                for bit in bits {
                    *bit = rnd() > 127;
                }
            });
            map.write_padding();
            map
        }
    }

    pub fn random_bytes() -> impl FnMut() -> u8 {
        let mut seed = 0;
        move || {
            let modulus = 2u64.pow(31);
            let a = 1103515245u64;
            let c = 12345u64;
            seed = (a * seed + c) % modulus;
            (seed % 256) as u8
        }
    }

    pub fn random_data() -> impl FnMut(usize) -> Vec<u8> {
        let mut rnd = random_bytes();
        move |len| {
            let mut v = Vec::with_capacity(len);
            for _ in 0..len {
                v.push(rnd());
            }
            v
        }
    }
}

#[test]
fn test_simple_gs1() {
    let data = b"01034531200000111719112510ABCD1234\x1D2110";
    let result = DataMatrix::encode_gs1(data, SymbolList::default()).unwrap();
    let codewords = result.codewords();
    assert_eq!(codewords[0], crate::encodation::ascii::FNC1);

    let decoded = data::decode_data(result.data_codewords()).unwrap();
    assert_eq!(decoded, data);
}

#[test]
fn test_fnc1_mid_stream_ascii() {
    use data::Segment;
    let code = DataMatrix::encode_segments(
        &[Segment::Data(b"AB"), Segment::Fnc1, Segment::Data(b"C")],
        SymbolList::default(),
    )
    .unwrap();
    // FNC1 is emitted as codeword 232 in ASCII mode ...
    assert!(
        code.data_codewords()
            .contains(&crate::encodation::ascii::FNC1)
    );
    // ... and decoders return it as byte 29.
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"AB\x1DC");
}

#[test]
fn test_fnc1_in_c40() {
    use data::Segment;
    // A C40-favourable run with an FNC1 in the middle. Restricting to C40 forces
    // the encoder to represent FNC1 as Shift 2 + 27 inside the C40 stream.
    let code = DataMatrixBuilder::new()
        .with_encodation_types(EncodationType::C40)
        .encode_segments(&[
            Segment::Data(b"AAAAAA"),
            Segment::Fnc1,
            Segment::Data(b"BBBBBB"),
        ])
        .unwrap();
    assert_eq!(
        code.data_codewords()[0],
        crate::encodation::ascii::LATCH_C40
    );
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"AAAAAA\x1DBBBBBB");
}

#[test]
fn test_fnc1_forces_switch_out_of_edifact() {
    use data::Segment;
    // EDIFACT cannot represent FNC1, so the planner must leave EDIFACT for it.
    let code = DataMatrixBuilder::new()
        .with_encodation_types(EncodationType::Edifact | EncodationType::Ascii)
        .encode_segments(&[
            Segment::Data(b"XXXXXXXXXX"),
            Segment::Fnc1,
            Segment::Data(b"YYYYYYYYYY"),
        ])
        .unwrap();
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"XXXXXXXXXX\x1DYYYYYYYYYY");
}

#[test]
fn test_control_character_in_edifact_ascii_end() {
    use data::Segment;
    // The rest after EDIFACT fits into the last two codewords in ASCII.
    let code = DataMatrix::encode_segments(
        &[Segment::Data(b"AAAAAAAA"), Segment::Fnc1],
        SymbolList::default(),
    )
    .unwrap();
    assert_eq!(code.size, SymbolSize::Square14);
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"AAAAAAAA\x1D");

    let code = DataMatrix::encode_segments(
        &[Segment::Data(b"AAAAAAAAA"), Segment::Eci(26)],
        SymbolList::default(),
    )
    .unwrap();
    let (output, spans) = crate::decodation::decode_data_with_eci(code.data_codewords()).unwrap();
    assert_eq!(output, b"AAAAAAAAA");
    assert_eq!(spans, alloc::vec![(9, 26)]);
}

#[test]
fn test_leading_fnc1_is_first_codeword_even_in_tie() {
    use data::Segment;
    // A leading FNC1 must always be codeword 232 (the GS1 indicator). With a
    // following C40 run whose value count is ≡ 1 (mod 3), encoding the FNC1 in
    // ASCII vs. burying it in the C40 run cost the same; the encoder must still
    // put 232 first rather than starting with a C40 latch (230).
    for n in [7usize, 10, 13, 16] {
        assert_eq!(n % 3, 1);
        let body = alloc::vec![b'A'; n];
        let code = DataMatrixBuilder::new()
            .with_encodation_types(EncodationType::C40 | EncodationType::Ascii)
            .encode_segments(&[Segment::Fnc1, Segment::Data(&body)])
            .unwrap();
        assert_eq!(
            code.data_codewords()[0],
            crate::encodation::ascii::FNC1,
            "leading FNC1 not first codeword for n={n}",
        );
    }
}

#[test]
#[allow(deprecated)]
fn test_fnc1_start_and_leading_segment() {
    use data::Segment;
    // both ask for the same leading FNC1
    let segments = [Segment::Fnc1, Segment::Data(b"01")];
    let code = DataMatrixBuilder::new()
        .with_fnc1_start(true)
        .encode_segments(&segments)
        .unwrap();
    let expected = DataMatrix::encode_segments(&segments, SymbolList::default()).unwrap();
    assert_eq!(code, expected);
}

#[test]
fn test_fnc1_as_second_codeword() {
    use data::Segment;
    // The modes which are best for the rest must not change the meaning.
    for (first, codeword) in [(&b"a"[..], 98), (b"7", 56), (b"42", 172)] {
        for rest in [
            &b"bbbbbbbbb"[..],
            b"CCCCCCCCC",
            b"123456789",
            b"\xFF\xFF\xFF\xFF",
        ] {
            for len in 0..=rest.len() {
                let code = DataMatrix::encode_segments(
                    &[
                        Segment::Data(first),
                        Segment::Fnc1,
                        Segment::Data(&rest[..len]),
                    ],
                    SymbolList::default(),
                )
                .unwrap();
                let codewords = code.data_codewords();
                assert_eq!(codewords[..2], [codeword, encodation::ascii::FNC1]);
                let decoded = data::decode_data(codewords).unwrap();
                assert_eq!(decoded, [first, b"\x1D", &rest[..len]].concat());
            }
        }
    }
}

#[test]
fn test_fnc1_after_macro_head_suppresses_macro() {
    use data::Segment;
    // Behind a macro codeword the FNC1 would be the second codeword.
    let code = DataMatrix::encode_segments(
        &[
            Segment::Data(b"[)>\x1E05\x1D"),
            Segment::Fnc1,
            Segment::Data(b"abc\x1E\x04"),
        ],
        SymbolList::default(),
    )
    .unwrap();
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"[)>\x1E05\x1D\x1Dabc\x1E\x04");
}

#[test]
fn test_fnc1_falls_back_to_ascii_base() {
    use data::Segment;
    // X12 cannot represent FNC1, but the last codeword of a symbol after X12 can
    // always be ASCII, also if only X12 is enabled.
    let code = DataMatrixBuilder::new()
        .with_encodation_types(EncodationType::X12)
        .encode_segments(&[Segment::Data(b"123"), Segment::Fnc1])
        .unwrap();
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, b"123\x1D");
}

#[test]
fn test_eci_mid_stream() {
    use data::Segment;
    // An ECI switch in the middle of the data. It is emitted as codeword 241
    // (plus the number) in ASCII, and a decoder reports it as a span at the
    // data position it took effect, without contributing a data byte.
    let code = DataMatrix::encode_segments(
        &[Segment::Data(b"AB"), Segment::Eci(26), Segment::Data(b"CD")],
        SymbolList::default(),
    )
    .unwrap();
    assert!(
        code.data_codewords()
            .contains(&crate::encodation::ascii::ECI)
    );
    let (output, spans) = crate::decodation::decode_data_with_eci(code.data_codewords()).unwrap();
    assert_eq!(output, b"ABCD");
    assert_eq!(spans, alloc::vec![(2, 26)]);
}

#[test]
fn test_eci_forces_switch_out_of_c40() {
    use data::Segment;
    // Unlike FNC1, ECI is not representable in C40/Text, so the planner must
    // unlatch to ASCII for it even when C40 is favourable for the surrounding
    // data.
    let code = DataMatrixBuilder::new()
        .with_encodation_types(EncodationType::C40 | EncodationType::Ascii)
        .encode_segments(&[
            Segment::Data(b"AAAAAA"),
            Segment::Eci(7),
            Segment::Data(b"BBBBBB"),
        ])
        .unwrap();
    let (output, spans) = crate::decodation::decode_data_with_eci(code.data_codewords()).unwrap();
    assert_eq!(output, b"AAAAAABBBBBB");
    assert_eq!(spans, alloc::vec![(6, 7)]);
}

#[test]
fn test_leading_fnc1_suppresses_macro() {
    use data::Segment;
    // A leading FNC1 (GS1 indicator) and a Macro are mutually exclusive
    // first-codeword format flags (Macro 05 abbreviates the ISO/IEC 15434
    // Format 05 = GS1 envelope). Behind a leading FNC1 the encoder must NOT
    // macro-compress a macro-shaped payload — that would push the Macro codeword
    // into the second position. It keeps the FNC1 first and encodes the envelope
    // literally.
    let envelope = b"[)>\x1E05\x1D01034531200000111719112510ABCD1234\x1E\x04";
    let code = DataMatrixBuilder::new()
        .encode_segments(&[Segment::Fnc1, Segment::Data(envelope)])
        .unwrap();
    assert_eq!(code.data_codewords()[0], crate::encodation::ascii::FNC1);
    assert!(!code.data_codewords().contains(&crate::encodation::MACRO05));
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, envelope);
}

#[test]
fn test_macro_head_without_trail_is_not_compressed() {
    use data::Segment;
    // A payload that starts with the macro header but does not end with the
    // trailer is not a complete envelope, so it must be encoded literally rather
    // than macro-compressed (which would also chop off the final two bytes).
    let not_an_envelope = b"[)>\x1E05\x1D0103453120000011AB";
    let code =
        DataMatrix::encode_segments(&[Segment::Data(not_an_envelope)], SymbolList::default())
            .unwrap();
    assert!(!code.data_codewords().contains(&crate::encodation::MACRO05));
    let decoded = data::decode_data(code.data_codewords()).unwrap();
    assert_eq!(decoded, not_an_envelope);
}

#[test]
fn test_eci_out_of_range_is_rejected() {
    use data::Segment;
    // ECI numbers are limited to 0..=999999 (ISO/IEC 16022, 5.4).
    let err = DataMatrix::encode_segments(
        &[Segment::Data(b"A"), Segment::Eci(1_000_000)],
        SymbolList::default(),
    );
    assert_eq!(err, Err(data::DataEncodingError::TooMuchOrIllegalData));
}

#[test]
fn test_macro_payload_end() {
    // At the end of the data some modes step back to encode the last characters
    // in another way. They must not read the trailer of the envelope.
    let payload = b"ZYABZAYAZYAXC1P4711\x1DQ12\x1DSXYZ789\x1D";
    for head in [encodation::MACRO05_HEAD, encodation::MACRO06_HEAD] {
        for start in 0..payload.len() {
            for end in start..=payload.len() {
                let data = [head, &payload[start..end], encodation::MACRO_TRAIL].concat();
                let code = DataMatrix::encode(&data, SymbolList::default()).unwrap();
                assert!(code.data_codewords()[0] >= encodation::MACRO05);
                assert_eq!(data::decode_data(code.data_codewords()).unwrap(), data);
            }
        }
    }
}

#[test]
fn test_mode_switches_without_ascii() {
    let cases: [(&[u8], FlagSet<EncodationType>); 3] = [
        (b"\r>>*", EncodationType::C40 | EncodationType::Edifact),
        (
            b">\r*@[[",
            EncodationType::Text | EncodationType::X12 | EncodationType::Edifact,
        ),
        (b"", EncodationType::C40 | EncodationType::Edifact),
    ];
    for (data, modes) in cases {
        let code = DataMatrixBuilder::new()
            .with_encodation_types(modes)
            .encode(data)
            .unwrap();
        assert_eq!(data::decode_data(code.data_codewords()).unwrap(), data);
    }
}

#[test]
fn test_error_source() {
    use alloc::string::ToString;
    use core::error::Error;

    let err = DataMatrix::decode(&[true; 4], 0).unwrap_err();
    assert_eq!(err.to_string(), "the pixels are not a valid Data Matrix");
    assert_eq!(err.source().unwrap().to_string(), "the width is zero");
}
