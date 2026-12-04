//! Room event handlers, split by concern to stay under the file-size ratchet.

mod read;
mod redaction;
mod timeline;
mod translate;

pub(crate) use read::*;
pub(crate) use redaction::*;
pub(crate) use timeline::*;
pub(crate) use translate::*;

#[cfg(test)]
mod tests;
