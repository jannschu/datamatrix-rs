use super::{DataEncodingError, InputChar};

pub(crate) fn is_native_x12(ch: InputChar) -> bool {
    matches!(
        ch,
        InputChar::Byte(13 | 42 | 62 | 32 | b'0'..=b'9' | b'A'..=b'Z')
    )
}

pub(super) fn enc(ch: InputChar) -> Result<u8, DataEncodingError> {
    Ok(match ch.byte()? {
        13 => 0,
        42 => 1,
        62 => 2,
        b' ' => 3,
        ch @ b'0'..=b'9' => ch - b'0' + 4,
        ch @ b'A'..=b'Z' => ch - b'A' + 14,
        _ => return Err(DataEncodingError::TooMuchOrIllegalData),
    })
}
