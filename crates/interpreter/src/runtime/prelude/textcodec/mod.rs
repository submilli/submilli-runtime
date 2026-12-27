//! `TextEncoder` and `TextDecoder`, prelude classes the host implements
//! (`x instanceof TextEncoder`, `extends TextDecoder`). Neither has state.
//! `encode` bridges the `$string` UTF-16 ABI to the `$Uint8Array` byte ABI;
//! `decode` does the reverse. UTF-8 only: `decode` replaces invalid bytes with
//! U+FFFD. All marshalling and registration live in [`install`].

mod install;

pub(crate) use install::{Codec, codec_of, declare_types, install_class};
pub use install::{declare, install};

const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// `bytes` as a `TextDecoder` without options decodes them (WHATWG Encoding
/// Standard, "UTF-8 decode"): one leading byte order mark is dropped, and each
/// maximal invalid subpart becomes one U+FFFD.
pub(crate) fn decode_utf8(bytes: &[u8]) -> Result<Vec<u16>, std::collections::TryReserveError> {
    let bytes = bytes.strip_prefix(BYTE_ORDER_MARK).unwrap_or(bytes);
    // Every UTF-16 unit takes at least one byte, so `extend` never grows this.
    let mut units = Vec::new();
    units.try_reserve_exact(bytes.len())?;
    for chunk in bytes.utf8_chunks() {
        units.extend(chunk.valid().encode_utf16());
        if !chunk.invalid().is_empty() {
            units.push(char::REPLACEMENT_CHARACTER as u16);
        }
    }
    Ok(units)
}
