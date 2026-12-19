use super::InputChar;

pub(crate) const UNLATCH: u8 = 0b01_1111;

#[inline]
pub(crate) fn is_encodable(ch: InputChar) -> bool {
    matches!(ch, InputChar::Byte(32..=94))
}
