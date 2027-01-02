//! App Attest X.509 证书链、nonce 扩展与 ECDSA 签名校验的最小 DER 实现。

use chrono::{TimeZone as _, Utc};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey as _;

use super::{invalid, ProviderError};

/// ecdsa-with-SHA256（1.2.840.10045.4.3.2）的 OID 值部分。
const ECDSA_SHA256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
/// Apple App Attest nonce 扩展（1.2.840.113635.100.8.2）的 OID 值部分。
const APPLE_NONCE_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x63, 0x64, 0x08, 0x02];

/// 最小 DER TLV 读取器：仅接受确定长度，返回完整 TLV 与 value 切片。
struct Tlv<'a> {
    tag: u8,
    value: &'a [u8],
    full: &'a [u8],
    rest: &'a [u8],
}

fn read_tlv(input: &[u8]) -> Result<Tlv<'_>, &'static str> {
    if input.len() < 2 {
        return Err("der_truncated");
    }
    let tag = input[0];
    let first = input[1];
    let (length, header) = if first & 0x80 == 0 {
        (usize::from(first), 2usize)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return Err("der_length_unsupported");
        }
        if input.len() < 2 + count {
            return Err("der_truncated");
        }
        let mut length = 0usize;
        for byte in &input[2..2 + count] {
            length =
                length.checked_mul(256).and_then(|v| v.checked_add(usize::from(*byte))).ok_or("der_length_overflow")?;
        }
        if length < 0x80 {
            return Err("der_length_non_minimal");
        }
        (length, 2 + count)
    };
    let end = header.checked_add(length).ok_or("der_length_overflow")?;
    if input.len() < end {
        return Err("der_truncated");
    }
    Ok(Tlv { tag, value: &input[header..end], full: &input[..end], rest: &input[end..] })
}

fn expect_tag<'a>(input: &'a [u8], tag: u8) -> Result<Tlv<'a>, &'static str> {
    let tlv = read_tlv(input)?;
    if tlv.tag != tag {
        return Err("der_unexpected_tag");
    }
    Ok(tlv)
}

fn parse_der_time(tlv: &Tlv<'_>) -> Result<i64, &'static str> {
    let text = std::str::from_utf8(tlv.value).map_err(|_| "der_time_invalid")?;
    let (year_digits, rest) = match tlv.tag {
        0x17 => {
            if text.len() != 13 {
                return Err("der_time_invalid");
            }
            let yy: i32 = text[0..2].parse().map_err(|_| "der_time_invalid")?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (year, &text[2..])
        }
        0x18 => {
            if text.len() != 15 {
                return Err("der_time_invalid");
            }
            let year: i32 = text[0..4].parse().map_err(|_| "der_time_invalid")?;
            (year, &text[4..])
        }
        _ => return Err("der_time_invalid"),
    };
    if !rest.ends_with('Z') {
        return Err("der_time_invalid");
    }
    let digits = &rest[..10];
    let month: u32 = digits[0..2].parse().map_err(|_| "der_time_invalid")?;
    let day: u32 = digits[2..4].parse().map_err(|_| "der_time_invalid")?;
    let hour: u32 = digits[4..6].parse().map_err(|_| "der_time_invalid")?;
    let minute: u32 = digits[6..8].parse().map_err(|_| "der_time_invalid")?;
    let second: u32 = digits[8..10].parse().map_err(|_| "der_time_invalid")?;
    Utc.with_ymd_and_hms(year_digits, month, day, hour, minute, second)
        .single()
        .map(|value| value.timestamp())
        .ok_or("der_time_invalid")
}

fn parse_validity(tlv: &Tlv<'_>) -> Result<(i64, i64), &'static str> {
    let not_before = read_tlv(tlv.value)?;
    let not_after = read_tlv(not_before.rest)?;
    if !not_after.rest.is_empty() {
        return Err("der_validity_invalid");
    }
    Ok((parse_der_time(&not_before)?, parse_der_time(&not_after)?))
}

fn parse_nonce_extension(extn_value: &[u8]) -> Result<[u8; 32], &'static str> {
    // extnValue 内容：SEQUENCE { [1] EXPLICIT OCTET STRING(32) }
    let outer = expect_tag(extn_value, 0x30)?;
    if !outer.rest.is_empty() {
        return Err("der_extension_invalid");
    }
    let inner = read_tlv(outer.value)?;
    let octets = match inner.tag {
        0xa1 => {
            let wrapped = expect_tag(inner.value, 0x04)?;
            if !wrapped.rest.is_empty() {
                return Err("der_extension_invalid");
            }
            wrapped
        }
        0x04 if inner.rest.is_empty() => inner,
        _ => return Err("der_extension_invalid"),
    };
    if octets.value.len() != 32 {
        return Err("der_extension_invalid");
    }
    let mut nonce = [0u8; 32];
    nonce.copy_from_slice(octets.value);
    Ok(nonce)
}

pub(super) struct ParsedCert<'a> {
    pub(super) tbs_full: &'a [u8],
    pub(super) sig_oid: &'a [u8],
    pub(super) signature: &'a [u8],
    pub(super) issuer: &'a [u8],
    pub(super) subject: &'a [u8],
    pub(super) spki: &'a [u8],
    pub(super) validity: (i64, i64),
    pub(super) nonce: Option<[u8; 32]>,
}

pub(super) fn parse_cert(der: &[u8]) -> Result<ParsedCert<'_>, &'static str> {
    let outer = expect_tag(der, 0x30)?;
    if !outer.rest.is_empty() {
        return Err("cert_trailing_data");
    }
    let tbs = expect_tag(outer.value, 0x30)?;
    let sig_alg = expect_tag(tbs.rest, 0x30)?;
    let sig_alg_oid = expect_tag(sig_alg.value, 0x06)?;
    if !sig_alg_oid.rest.is_empty() {
        return Err("cert_sig_alg_invalid");
    }
    let sig_bits = expect_tag(sig_alg.rest, 0x03)?;
    if !sig_bits.rest.is_empty() || sig_bits.value.first() != Some(&0x00) {
        return Err("cert_signature_invalid");
    }
    let signature = &sig_bits.value[1..];

    let mut cursor = tbs.value;
    let first = read_tlv(cursor)?;
    if first.tag == 0xa0 {
        cursor = first.rest;
    }
    cursor = expect_tag(cursor, 0x02)?.rest; // serialNumber
    cursor = expect_tag(cursor, 0x30)?.rest; // signature AlgorithmIdentifier
    let issuer = expect_tag(cursor, 0x30)?.full;
    cursor = &cursor[issuer.len()..];
    let validity_tlv = expect_tag(cursor, 0x30)?;
    let validity = parse_validity(&validity_tlv)?;
    cursor = validity_tlv.rest;
    let subject = expect_tag(cursor, 0x30)?.full;
    cursor = &cursor[subject.len()..];
    let spki = expect_tag(cursor, 0x30)?.full;
    cursor = &cursor[spki.len()..];

    let mut nonce = None;
    while let Ok(option) = read_tlv(cursor) {
        cursor = option.rest;
        match option.tag {
            0xa1 | 0x82 => {}
            0xa3 => {
                let exts = expect_tag(option.value, 0x30)?;
                let mut ext_cursor = exts.value;
                while let Ok(ext) = read_tlv(ext_cursor) {
                    ext_cursor = ext.rest;
                    if ext.tag != 0x30 {
                        return Err("cert_extension_invalid");
                    }
                    let oid = expect_tag(ext.value, 0x06)?;
                    let mut ext_fields = oid.rest;
                    let next = read_tlv(ext_fields)?;
                    if next.tag == 0x01 {
                        ext_fields = next.rest;
                    }
                    let ext_value = expect_tag(ext_fields, 0x04)?;
                    if !ext_value.rest.is_empty() {
                        return Err("cert_extension_invalid");
                    }
                    if oid.value == APPLE_NONCE_OID {
                        nonce = Some(parse_nonce_extension(ext_value.value)?);
                    }
                }
                if !ext_cursor.is_empty() {
                    return Err("cert_extension_invalid");
                }
            }
            _ => {}
        }
    }

    Ok(ParsedCert { tbs_full: tbs.full, sig_oid: sig_alg_oid.value, signature, issuer, subject, spki, validity, nonce })
}

fn verify_signature(cert: &ParsedCert<'_>, issuer_spki: &[u8]) -> Result<(), ProviderError> {
    if cert.sig_oid != ECDSA_SHA256_OID {
        return Err(invalid("appattest_signature_algorithm_unsupported"));
    }
    let key = VerifyingKey::from_public_key_der(issuer_spki).map_err(|_| invalid("appattest_issuer_key_invalid"))?;
    let signature = Signature::from_der(cert.signature).map_err(|_| invalid("appattest_signature_invalid"))?;
    key.verify(cert.tbs_full, &signature).map_err(|_| invalid("appattest_signature_invalid"))
}

fn verify_validity(cert: &ParsedCert<'_>, now: i64) -> Result<(), ProviderError> {
    if now < cert.validity.0 || now > cert.validity.1 {
        return Err(invalid("appattest_certificate_expired"));
    }
    Ok(())
}

pub(super) fn verify_chain(
    leaf: &ParsedCert<'_>,
    intermediate: &ParsedCert<'_>,
    roots: &[Vec<u8>],
    now: i64,
) -> Result<(), ProviderError> {
    verify_validity(leaf, now)?;
    verify_validity(intermediate, now)?;
    if leaf.issuer != intermediate.subject {
        return Err(invalid("appattest_chain_issuer_mismatch"));
    }
    verify_signature(leaf, intermediate.spki)?;
    let mut last_error = invalid("appattest_root_untrusted");
    let mut matched_root = false;
    for root_der in roots {
        let Ok(root) = parse_cert(root_der) else { continue };
        if intermediate.issuer != root.subject {
            continue;
        }
        if verify_validity(&root, now).is_err() {
            last_error = invalid("appattest_root_expired");
            continue;
        }
        match verify_signature(intermediate, root.spki) {
            Ok(()) => {
                matched_root = true;
                break;
            }
            Err(error) => last_error = error,
        }
    }
    if matched_root {
        Ok(())
    } else {
        Err(last_error)
    }
}
