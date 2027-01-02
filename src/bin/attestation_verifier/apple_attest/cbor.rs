//! App Attest 载荷的最小 CBOR 解码与 base64 解码。

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;

use super::{invalid, ProviderError};

const MAX_DECODED_ATTESTATION_BYTES: usize = 16 * 1024;
const MAX_CBOR_DEPTH: usize = 8;
const MAX_CBOR_ITEMS: usize = 64;

/// 最小 CBOR 值（只覆盖 App Attest 所需子集）。
pub(super) enum Cbor<'a> {
    Uint,
    Bytes(&'a [u8]),
    Text(&'a str),
    Array(Vec<Cbor<'a>>),
    Map(Vec<(Cbor<'a>, Cbor<'a>)>),
    Bool,
    Null,
}

pub(super) struct CborDecoder<'a> {
    data: &'a [u8],
    pub(super) pos: usize,
    budget: usize,
}

impl<'a> CborDecoder<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, budget: MAX_CBOR_ITEMS }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], &'static str> {
        let end = self.pos.checked_add(len).ok_or("cbor_truncated")?;
        if end > self.data.len() {
            return Err("cbor_truncated");
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_argument(&mut self, additional: u8) -> Result<Option<u64>, &'static str> {
        match additional {
            0..=23 => Ok(Some(u64::from(additional))),
            24 => Ok(Some(u64::from(self.take(1)?[0]))),
            25 => {
                let bytes = self.take(2)?;
                Ok(Some(u64::from(u16::from_be_bytes([bytes[0], bytes[1]]))))
            }
            26 => {
                let bytes = self.take(4)?;
                let mut array = [0u8; 4];
                array.copy_from_slice(bytes);
                Ok(Some(u64::from(u32::from_be_bytes(array))))
            }
            27 => {
                let bytes = self.take(8)?;
                let mut array = [0u8; 8];
                array.copy_from_slice(bytes);
                Ok(Some(u64::from_be_bytes(array)))
            }
            31 => Ok(None),
            _ => Err("cbor_argument_invalid"),
        }
    }

    pub(super) fn decode(&mut self, depth: usize) -> Result<Cbor<'a>, &'static str> {
        if depth > MAX_CBOR_DEPTH {
            return Err("cbor_depth_exceeded");
        }
        if self.budget == 0 {
            return Err("cbor_items_exceeded");
        }
        self.budget -= 1;
        let head = self.take(1)?[0];
        let major = head >> 5;
        let additional = head & 0x1f;
        let argument = self.read_argument(additional)?;
        match major {
            0 => argument.map(|_| Cbor::Uint).ok_or("cbor_indefinite_unsupported"),
            1 => argument.map(|_| Cbor::Uint).ok_or("cbor_indefinite_unsupported"),
            2 => {
                let len = argument.ok_or("cbor_indefinite_unsupported")? as usize;
                Ok(Cbor::Bytes(self.take(len)?))
            }
            3 => {
                let len = argument.ok_or("cbor_indefinite_unsupported")? as usize;
                let text = std::str::from_utf8(self.take(len)?).map_err(|_| "cbor_text_invalid")?;
                Ok(Cbor::Text(text))
            }
            4 => {
                let len = argument.ok_or("cbor_indefinite_unsupported")? as usize;
                if len > MAX_CBOR_ITEMS {
                    return Err("cbor_items_exceeded");
                }
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.decode(depth + 1)?);
                }
                Ok(Cbor::Array(items))
            }
            5 => {
                let len = argument.ok_or("cbor_indefinite_unsupported")? as usize;
                if len > MAX_CBOR_ITEMS {
                    return Err("cbor_items_exceeded");
                }
                let mut entries = Vec::with_capacity(len);
                for _ in 0..len {
                    let key = self.decode(depth + 1)?;
                    let value = self.decode(depth + 1)?;
                    entries.push((key, value));
                }
                Ok(Cbor::Map(entries))
            }
            7 => match additional {
                20 => Ok(Cbor::Bool),
                21 => Ok(Cbor::Bool),
                22 => Ok(Cbor::Null),
                _ => Err("cbor_simple_unsupported"),
            },
            _ => Err("cbor_type_unsupported"),
        }
    }
}

pub(super) fn map_get<'a, 'b>(entries: &'b [(Cbor<'a>, Cbor<'a>)], key: &str) -> Option<&'b Cbor<'a>> {
    entries.iter().find_map(|(k, v)| match k {
        Cbor::Text(text) if *text == key => Some(v),
        _ => None,
    })
}

pub(super) fn decode_attestation_payload(attestation: &str) -> Result<Vec<u8>, ProviderError> {
    let trimmed = attestation.trim();
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(trimmed) {
            if bytes.len() <= MAX_DECODED_ATTESTATION_BYTES {
                return Ok(bytes);
            }
            return Err(invalid("appattest_payload_too_large"));
        }
    }
    Err(invalid("appattest_payload_invalid_base64"))
}
