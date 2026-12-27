//! A Recording on disk, as `docs/format.md` describes it.

pub mod codecs;
pub mod info;
pub mod mpd;
pub mod muxer;
pub mod repair;
#[cfg(test)]
pub(crate) mod test_contract;
pub mod writer;
