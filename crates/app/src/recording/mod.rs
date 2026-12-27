//! A Recording on disk, as `docs/format.md` describes it.

pub mod codecs;
pub mod info;
pub mod mpd;
pub mod muxer;
#[cfg(test)]
mod test_contract;
pub mod writer;
