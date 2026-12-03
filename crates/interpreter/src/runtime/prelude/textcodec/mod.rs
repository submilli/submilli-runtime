//! `TextEncoder` and `TextDecoder`, prelude classes the host implements
//! (`x instanceof TextEncoder`, `extends TextDecoder`). Neither has state.
//! `encode` bridges the `$string` UTF-16 ABI to the `$Uint8Array` byte ABI;
//! `decode` does the reverse. UTF-8 only: `decode` throws a catchable
//! `TypeError` on invalid UTF-8. All marshalling and registration live in
//! [`install`].

mod install;

pub(crate) use install::{Codec, codec_of, declare_types, install_class};
pub use install::{declare, install};
