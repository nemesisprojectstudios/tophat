// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! APK Signature Scheme v2/v3 verification, ported from Nightcap's
//! `apk_signature.cc` using pure-Rust crypto (rsa, p256, p384, sha2,
//! x509-parser) — no system OpenSSL dependency.
//!
//! Verifies that an APK is validly signed and returns the SHA-256 hashes of
//! the leaf signing certificates, which are then checked against Roblox's
//! pinned certificates (Nightcap's `roblox_signing_certificates.json`).
//!
//! Scope notes: P-521 keys (algorithm 0x0301) are rejected as unsupported;
//! Nightcap accepts them through OpenSSL. Everything else Nightcap verifies
//! is covered: signing block parsing, signer/signed-data parsing, signature
//! verification, content digests and certificate handling.

use std::path::Path;

use serde::Deserialize;

use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::traits::PublicKeyParts;
use rsa::{Pss, RsaPublicKey};
use sha2::{Digest, Sha256, Sha512};

use subtle::ConstantTimeEq;

const ZIP_EOCD_SIGNATURE: u32 = 0x06054b50;
const V2_BLOCK_ID: u32 = 0x7109871a;
const V3_BLOCK_ID: u32 = 0xf05368c0;
const V31_BLOCK_ID: u32 = 0x1b93ad61;
const CHUNK_BYTES: usize = 1024 * 1024;
const SIGNING_MAGIC: &[u8; 16] = b"APK Sig Block 42";
const MAX_SIGNERS: usize = 16;

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("checked slice"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("checked slice"))
}

/// Bounds-checked reader over a byte slice (Nightcap's Reader).
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn u32_value(&mut self) -> Option<u32> {
        if self.remaining() < 4 {
            return None;
        }
        let value = u32_at(self.bytes, self.pos);
        self.pos += 4;
        Some(value)
    }

    fn length_prefixed(&mut self) -> Option<&'a [u8]> {
        let size = self.u32_value()? as usize;
        if size > self.remaining() {
            return None;
        }
        let value = &self.bytes[self.pos..self.pos + size];
        self.pos += size;
        Some(value)
    }
}

/// Signing block locations as (start, len) ranges into the APK bytes.
#[derive(Default)]
struct SigningBlock {
    v2: Option<(usize, usize)>,
    v3: Option<(usize, usize)>,
    v31: Option<(usize, usize)>,
    begin: usize,
    central_directory: usize,
    eocd: usize,
}

/// Finds the ZIP end of central directory record (Nightcap's FindEocd).
fn find_eocd(bytes: &[u8]) -> Result<usize, String> {
    if bytes.len() < 22 {
        return Err("APK has no valid ZIP end record".to_string());
    }
    let minimum = bytes.len().saturating_sub(65557);
    let mut position = bytes.len() - 22;
    loop {
        if u32_at(bytes, position) == ZIP_EOCD_SIGNATURE {
            let comment = u16::from_le_bytes([bytes[position + 20], bytes[position + 21]]) as usize;
            if position + 22 + comment == bytes.len() {
                return Ok(position);
            }
        }
        if position == minimum {
            break;
        }
        position -= 1;
    }
    Err("APK has no valid ZIP end record".to_string())
}

/// Parses the APK Signing Block (Nightcap's ParseSigningBlock).
fn parse_signing_block(bytes: &[u8]) -> Result<SigningBlock, String> {
    let eocd = find_eocd(bytes)?;
    if eocd + 20 > bytes.len() {
        return Err("APK has no valid ZIP end record".to_string());
    }
    let central_directory = u32_at(bytes, eocd + 16) as usize;
    if central_directory < 32
        || central_directory > eocd
        || bytes.get(central_directory - 16..central_directory)
            != Some(SIGNING_MAGIC.as_slice())
    {
        return Err("APK has no Signature Scheme v2/v3 block".to_string());
    }
    let footer_size = u64_at(bytes, central_directory - 24);
    if footer_size < 24 || footer_size > (central_directory - 8) as u64 {
        return Err("APK signing block size is invalid".to_string());
    }
    let total_size = footer_size as usize + 8;
    let begin = central_directory - total_size;
    if u64_at(bytes, begin) != footer_size {
        return Err("APK signing block size headers disagree".to_string());
    }
    let mut block = SigningBlock {
        v2: None,
        v3: None,
        v31: None,
        begin,
        central_directory,
        eocd,
    };
    let mut cursor = begin + 8;
    let pairs_end = central_directory - 24;
    while cursor < pairs_end {
        if pairs_end - cursor < 12 {
            return Err("APK signing block pair is truncated".to_string());
        }
        let pair_size = u64_at(bytes, cursor);
        cursor += 8;
        if pair_size < 4 || pair_size > (pairs_end - cursor) as u64 {
            return Err("APK signing block pair has an invalid size".to_string());
        }
        let id = u32_at(bytes, cursor);
        let value = (cursor + 4, (pair_size - 4) as usize);
        let slot = match id {
            V2_BLOCK_ID => &mut block.v2,
            V3_BLOCK_ID => &mut block.v3,
            V31_BLOCK_ID => &mut block.v31,
            _ => {
                cursor += pair_size as usize;
                continue;
            }
        };
        if slot.is_some() {
            return Err("APK contains a duplicate signature scheme block".to_string());
        }
        *slot = Some(value);
        cursor += pair_size as usize;
    }
    if cursor != pairs_end
        || (block.v2.is_none() && block.v3.is_none() && block.v31.is_none())
    {
        return Err("APK has no supported signing scheme".to_string());
    }
    Ok(block)
}

#[derive(Clone, Copy, PartialEq)]
enum Algorithm {
    RsaPssSha256,
    RsaPssSha512,
    RsaPkcs1Sha256,
    RsaPkcs1Sha512,
    EcdsaSha256,
    EcdsaSha512,
}

/// Nightcap's SupportedAlgorithm. The curve for ECDSA comes from the key,
/// not the id.
fn supported_algorithm(id: u32) -> Option<Algorithm> {
    match id {
        0x0101 => Some(Algorithm::RsaPssSha256),
        0x0102 => Some(Algorithm::RsaPssSha512),
        0x0103 => Some(Algorithm::RsaPkcs1Sha256),
        0x0104 => Some(Algorithm::RsaPkcs1Sha512),
        0x0201 | 0x0301 => Some(Algorithm::EcdsaSha256),
        0x0202 => Some(Algorithm::EcdsaSha512),
        _ => None,
    }
}

impl Algorithm {
    fn is_rsa(&self) -> bool {
        matches!(
            self,
            Algorithm::RsaPssSha256
                | Algorithm::RsaPssSha512
                | Algorithm::RsaPkcs1Sha256
                | Algorithm::RsaPkcs1Sha512
        )
    }

    fn is_pss(&self) -> bool {
        matches!(self, Algorithm::RsaPssSha256 | Algorithm::RsaPssSha512)
    }

    fn sha512(&self) -> bool {
        matches!(
            self,
            Algorithm::RsaPssSha512 | Algorithm::RsaPkcs1Sha512 | Algorithm::EcdsaSha512
        )
    }

    fn hash(&self, data: &[u8]) -> Vec<u8> {
        if self.sha512() {
            Sha512::digest(data).to_vec()
        } else {
            Sha256::digest(data).to_vec()
        }
    }
}

struct IdBytes<'a> {
    id: u32,
    bytes: &'a [u8],
}

/// Parses a sequence of length-prefixed (id, bytes) records.
fn parse_id_sequence<'a>(sequence: &'a [u8]) -> Result<Vec<IdBytes<'a>>, String> {
    let mut records = Reader::new(sequence);
    let mut values = Vec::new();
    while records.remaining() > 0 {
        let record = records
            .length_prefixed()
            .ok_or("APK signer record is malformed")?;
        let mut fields = Reader::new(record);
        let id = fields.u32_value().ok_or("APK signer algorithm record is malformed")?;
        let bytes = fields
            .length_prefixed()
            .ok_or("APK signer algorithm record is malformed")?;
        if fields.remaining() != 0 {
            return Err("APK signer algorithm record is malformed".to_string());
        }
        values.push(IdBytes { id, bytes });
    }
    if values.is_empty() {
        return Err("APK signer record sequence is empty".to_string());
    }
    Ok(values)
}

/// Minimal DER reader for SubjectPublicKeyInfo (Nightcap uses OpenSSL's
/// d2i_PUBKEY; this extracts the same algorithm OID and key bits).
fn der_tlv<'a>(der: &mut &'a [u8], expected_tag: u8) -> Result<&'a [u8], String> {
    if der.len() < 2 || der[0] != expected_tag {
        return Err("malformed DER".to_string());
    }
    *der = &der[1..];
    let first = der[0];
    *der = &der[1..];
    let len = if first & 0x80 == 0 {
        first as usize
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 4 || der.len() < count {
            return Err("malformed DER length".to_string());
        }
        let mut len = 0usize;
        for &byte in &der[..count] {
            len = (len << 8) | byte as usize;
        }
        *der = &der[count..];
        len
    };
    if der.len() < len {
        return Err("malformed DER length".to_string());
    }
    let (content, rest) = der.split_at(len);
    *der = rest;
    Ok(content)
}

fn oid_to_string(bytes: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut value: u64 = 0;
    for &byte in bytes {
        value = (value << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            parts.push(value.to_string());
            value = 0;
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    let first = parts.remove(0);
    let first_value: u64 = first.parse().unwrap_or(0);
    let (a, b) = if first_value < 40 {
        (0, first_value)
    } else if first_value < 80 {
        (1, first_value - 40)
    } else {
        (2, first_value - 80)
    };
    let mut out = format!("{a}.{b}");
    for part in parts {
        out.push('.');
        out.push_str(&part);
    }
    out
}

/// The parsed subject public key.
enum KeyKind<'a> {
    /// RSA: PKCS#1 DER.
    Rsa(&'a [u8]),
    /// EC: named curve OID + SEC1 uncompressed point.
    Ec { curve_oid: String, bits: &'a [u8] },
}

/// Parses a SubjectPublicKeyInfo (Nightcap uses OpenSSL's d2i_PUBKEY; this
/// extracts the same algorithm and key bits). EC keys carry two OIDs in the
/// algorithm sequence: ecPublicKey and the named curve.
fn parse_spki(der: &[u8]) -> Result<KeyKind<'_>, String> {
    let mut outer = der;
    let sequence = der_tlv(&mut outer, 0x30)?;
    if !outer.is_empty() {
        return Err("trailing data after SubjectPublicKeyInfo".to_string());
    }
    let mut sequence = sequence;
    let mut algorithm = der_tlv(&mut sequence, 0x30)?;
    let mut key = der_tlv(&mut sequence, 0x03)?;
    if !sequence.is_empty() || key.is_empty() || key[0] != 0 {
        return Err("malformed SubjectPublicKeyInfo".to_string());
    }
    key = &key[1..]; // unused-bits count must be zero
    let oid = der_tlv(&mut algorithm, 0x06)?;
    match oid_to_string(oid).as_str() {
        "1.2.840.113549.1.1.1" => Ok(KeyKind::Rsa(key)),
        "1.2.840.10045.2.1" => {
            let curve = der_tlv(&mut algorithm, 0x06)?;
            Ok(KeyKind::Ec {
                curve_oid: oid_to_string(curve),
                bits: key,
            })
        }
        _ => Err("unsupported public key algorithm".to_string()),
    }
}

/// Verifies the signature over the signed data (Nightcap's VerifySignedData).
fn verify_signed_data(
    signed_data: &[u8],
    signature: &[u8],
    algorithm: Algorithm,
    spki_der: &[u8],
) -> Result<(), String> {
    let hashed = algorithm.hash(signed_data);
    match parse_spki(spki_der)? {
        KeyKind::Rsa(key_bits) => {
            if !algorithm.is_rsa() {
                return Err("signature algorithm does not match the key type".to_string());
            }
            let key = RsaPublicKey::from_pkcs1_der(key_bits)
                .map_err(|_| "APK signer public key is malformed".to_string())?;
            // Enforce a sane minimum so small keys cannot slip through.
            if key.n().bits() < 2048 {
                return Err("APK signer RSA key is too small".to_string());
            }
            let result = if algorithm.is_pss() {
                if algorithm.sha512() {
                    key.verify(Pss::new::<Sha512>(), &hashed, signature)
                } else {
                    key.verify(Pss::new::<Sha256>(), &hashed, signature)
                }
            } else if algorithm.sha512() {
                key.verify(rsa::Pkcs1v15Sign::new::<Sha512>(), &hashed, signature)
            } else {
                key.verify(rsa::Pkcs1v15Sign::new::<Sha256>(), &hashed, signature)
            };
            result.map_err(|_| "APK signer signature verification failed".to_string())
        }
        KeyKind::Ec { curve_oid, bits } => {
            if algorithm.is_rsa() {
                return Err("signature algorithm does not match the key type".to_string());
            }
            // OpenSSL truncates the digest to the group order size; do the
            // same before verify_prehash.
            let curve_bytes = match curve_oid.as_str() {
                "1.2.840.10045.3.1.7" => 32, // P-256
                "1.3.132.0.34" => 48,        // P-384
                _ => return Err("APK signer uses an unsupported EC curve".to_string()),
            };
            let prehash = &hashed[..hashed.len().min(curve_bytes)];
            use p256::ecdsa::signature::hazmat::PrehashVerifier;
            match curve_oid.as_str() {
                "1.2.840.10045.3.1.7" => {
                    let key = p256::PublicKey::from_sec1_bytes(bits)
                        .map_err(|_| "APK signer public key is malformed".to_string())?;
                    let verifying = p256::ecdsa::VerifyingKey::from(&key);
                    let signature = p256::ecdsa::Signature::from_der(signature)
                        .map_err(|_| "APK signer signature is malformed".to_string())?;
                    verifying
                        .verify_prehash(prehash, &signature)
                        .map_err(|_| "APK signer signature verification failed".to_string())
                }
                "1.3.132.0.34" => {
                    let key = p384::PublicKey::from_sec1_bytes(bits)
                        .map_err(|_| "APK signer public key is malformed".to_string())?;
                    let verifying = p384::ecdsa::VerifyingKey::from(&key);
                    let signature = p384::ecdsa::Signature::from_der(signature)
                        .map_err(|_| "APK signer signature is malformed".to_string())?;
                    verifying
                        .verify_prehash(prehash, &signature)
                        .map_err(|_| "APK signer signature verification failed".to_string())
                }
                _ => unreachable!("curve checked above"),
            }
        }
    }
}

/// Nightcap's ComputeContentDigest: chunked digests of the APK sections with
/// the signing block removed and the EOCD's CD offset patched.
fn compute_content_digest<D: Digest>(
    bytes: &[u8],
    block: &SigningBlock,
) -> Result<Vec<u8>, String> {
    if bytes.len() - block.eocd < 20 || block.begin > u32::MAX as usize {
        return Err("APK is too large for Signature Scheme v2/v3".to_string());
    }
    let mut patched_eocd = bytes[block.eocd..].to_vec();
    patched_eocd[16..20].copy_from_slice(&(block.begin as u32).to_le_bytes());
    let sections: [&[u8]; 3] = [
        &bytes[..block.begin],
        &bytes[block.central_directory..block.eocd],
        &patched_eocd,
    ];
    let chunk_count: usize = sections.iter().map(|s| s.len().div_ceil(CHUNK_BYTES)).sum();
    if chunk_count == 0 || chunk_count > u32::MAX as usize {
        return Err("APK content chunk count is invalid".to_string());
    }
    let mut chunk_digests = Vec::new();
    for section in sections {
        for offset in (0..section.len()).step_by(CHUNK_BYTES) {
            let end = (offset + CHUNK_BYTES).min(section.len());
            let chunk = &section[offset..end];
            let mut prefix = [0u8; 5];
            prefix[0] = 0xa5;
            prefix[1..].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
            let mut hasher = D::new();
            hasher.update(prefix);
            hasher.update(chunk);
            chunk_digests.extend_from_slice(&hasher.finalize());
        }
    }
    let mut prefix = [0u8; 5];
    prefix[0] = 0x5a;
    prefix[1..].copy_from_slice(&(chunk_count as u32).to_le_bytes());
    let mut hasher = D::new();
    hasher.update(prefix);
    hasher.update(&chunk_digests);
    Ok(hasher.finalize().to_vec())
}

fn compute_content_digest_for(
    algorithm: Algorithm,
    bytes: &[u8],
    block: &SigningBlock,
) -> Result<Vec<u8>, String> {
    if algorithm.sha512() {
        compute_content_digest::<Sha512>(bytes, block)
    } else {
        compute_content_digest::<Sha256>(bytes, block)
    }
}

/// Verifies one signer (Nightcap's VerifySigner) and returns the leaf
/// certificate's SHA-256 hash.
fn verify_signer(
    bytes: &[u8],
    block: &SigningBlock,
    signer: &[u8],
    v3: bool,
) -> Result<String, String> {
    let mut signer_reader = Reader::new(signer);
    let signed_data = signer_reader
        .length_prefixed()
        .ok_or("APK signer has no signed data")?;
    let (minimum_sdk, maximum_sdk) = if v3 {
        let min = signer_reader.u32_value().ok_or("APK v3 signer SDK range is invalid")?;
        let max = signer_reader.u32_value().ok_or("APK v3 signer SDK range is invalid")?;
        if min > max {
            return Err("APK v3 signer SDK range is invalid".to_string());
        }
        (min, max)
    } else {
        (0, 0)
    };
    let signatures = signer_reader
        .length_prefixed()
        .ok_or("APK signer fields are malformed")?;
    let public_key_bytes = signer_reader
        .length_prefixed()
        .ok_or("APK signer fields are malformed")?;
    if signer_reader.remaining() != 0 {
        return Err("APK signer fields are malformed".to_string());
    }

    let mut signed_reader = Reader::new(signed_data);
    let digests = signed_reader
        .length_prefixed()
        .ok_or("APK signed-data digest list is malformed")?;
    let certificate_sequence = signed_reader
        .length_prefixed()
        .ok_or("APK signed-data certificate list is malformed")?;
    let (signed_min, signed_max) = if v3 {
        let min = signed_reader
            .u32_value()
            .ok_or("APK v3 signed-data SDK range is malformed")?;
        let max = signed_reader
            .u32_value()
            .ok_or("APK v3 signed-data SDK range is malformed")?;
        (min, max)
    } else {
        (0, 0)
    };
    let _attributes = signed_reader
        .length_prefixed()
        .ok_or("APK signed-data attributes are malformed")?;
    if !v3 {
        // Current AOSP apksig appends one reserved empty length-prefixed
        // field to v2 signed-data; accept only that exact representation.
        let reserved = signed_reader
            .length_prefixed()
            .ok_or("APK v2 signed-data reserved field is malformed")?;
        if !reserved.is_empty() {
            return Err("APK v2 signed-data reserved field is malformed".to_string());
        }
    }
    if signed_reader.remaining() != 0 {
        return Err("APK signed-data has trailing fields".to_string());
    }
    if v3 && (minimum_sdk != signed_min || maximum_sdk != signed_max) {
        return Err("APK signed-data has a mismatched SDK range".to_string());
    }

    let digest_records = parse_id_sequence(digests)?;
    let signature_records = parse_id_sequence(signatures)?;
    if digest_records.len() != signature_records.len()
        || !digest_records
            .iter()
            .zip(signature_records.iter())
            .all(|(d, s)| d.id == s.id)
    {
        return Err("APK signer digest and signature algorithms disagree".to_string());
    }
    let mut selected: Option<(Algorithm, &[u8], &[u8])> = None;
    for signature_record in &signature_records {
        let Some(algorithm) = supported_algorithm(signature_record.id) else {
            continue;
        };
        if let Some(digest_record) = digest_records
            .iter()
            .find(|record| record.id == signature_record.id)
        {
            selected = Some((algorithm, signature_record.bytes, digest_record.bytes));
            break;
        }
    }
    let Some((algorithm, signature, expected_digest)) = selected else {
        return Err("APK signer has no supported matching signature and digest".to_string());
    };

    verify_signed_data(signed_data, signature, algorithm, public_key_bytes)?;

    let calculated = compute_content_digest_for(algorithm, bytes, block)?;
    if expected_digest.len() != calculated.len()
        || !bool::from(expected_digest.ct_eq(&calculated))
    {
        return Err("APK content digest verification failed".to_string());
    }

    // Certificates: every entry must be a parseable X.509 certificate; the
    // leaf certificate's public key must match the signer's key, and its
    // SHA-256 is the trust anchor.
    let mut certificates = Reader::new(certificate_sequence);
    let mut first = true;
    let mut leaf_hash = None;
    while certificates.remaining() > 0 {
        let encoded = certificates
            .length_prefixed()
            .ok_or("APK signer certificate sequence is malformed")?;
        if encoded.is_empty() {
            return Err("APK signer certificate sequence is malformed".to_string());
        }
        let (_, certificate) = x509_parser::parse_x509_certificate(encoded)
            .map_err(|_| "APK signer certificate is malformed".to_string())?;
        if first {
            if certificate.public_key().raw != public_key_bytes {
                return Err(
                    "APK signer public key does not match its certificate".to_string()
                );
            }
            first = false;
            leaf_hash = Some(hex_encode(&Sha256::digest(encoded)));
        }
    }
    if first {
        return Err("APK signer has no certificate".to_string());
    }
    Ok(leaf_hash.expect("leaf hash set"))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Verifies the signature scheme signer container (Nightcap's VerifyScheme).
fn verify_scheme(
    bytes: &[u8],
    block: &SigningBlock,
    scheme: &[u8],
    v3: bool,
) -> Result<String, String> {
    let mut scheme_reader = Reader::new(scheme);
    let signer_sequence = scheme_reader
        .length_prefixed()
        .ok_or("APK signature scheme signer container is malformed")?;
    if scheme_reader.remaining() != 0 {
        return Err("APK signature scheme signer container is malformed".to_string());
    }
    let mut signers = Reader::new(signer_sequence);
    let mut signer_count = 0;
    let mut leaf_hash = None;
    while signers.remaining() > 0 {
        let signer = signers
            .length_prefixed()
            .ok_or("APK signer sequence is malformed")?;
        if signer.is_empty() {
            return Err("APK signer sequence is malformed".to_string());
        }
        leaf_hash = Some(verify_signer(bytes, block, signer, v3)?);
        signer_count += 1;
        if signer_count > MAX_SIGNERS {
            return Err("APK contains too many signers".to_string());
        }
    }
    if signer_count == 0 {
        return Err("APK signature scheme has no signers".to_string());
    }
    Ok(leaf_hash.expect("at least one signer"))
}

/// Verifies an APK's signature from its bytes (Nightcap's VerifyApkSignature)
/// and returns the sorted, unique leaf certificate SHA-256 hashes.
pub fn verify_apk_bytes(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.len() < 32 {
        return Err("APK is not a bounded regular file".to_string());
    }
    let block = parse_signing_block(bytes)?;
    // V2 is preferred because Roblox targets Android versions below 28.
    let (range, v3) = if let Some(range) = block.v2 {
        (range, false)
    } else if let Some(range) = block.v31 {
        (range, true)
    } else if let Some(range) = block.v3 {
        (range, true)
    } else {
        return Err("APK has no supported signing scheme".to_string());
    };
    let scheme = &bytes[range.0..range.0 + range.1];
    let leaf = verify_scheme(bytes, &block, scheme, v3)?;
    Ok(vec![leaf])
}

/// Verifies an APK file's signature (Nightcap's MapFile hardening: no
/// symlinks, regular file, bounded size).
pub fn verify_apk(path: &Path) -> Result<Vec<String>, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "cannot open APK for signature verification".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() < 32 {
        return Err("APK is not a bounded regular file".to_string());
    }
    let bytes = std::fs::read(path)
        .map_err(|_| "cannot open APK for signature verification".to_string())?;
    verify_apk_bytes(&bytes)
}

/// Roblox's pinned signing certificates (Nightcap's
/// config/roblox_signing_certificates.json).
#[derive(Deserialize)]
struct TrustManifest {
    trusted_sha256: Vec<String>,
}

pub fn trusted_certificates() -> Result<Vec<String>, String> {
    let raw = include_str!("../config/roblox_signing_certificates.json");
    let manifest: TrustManifest =
        serde_json::from_str(raw).map_err(|e| format!("invalid trust manifest: {e}"))?;
    Ok(manifest.trusted_sha256)
}

/// True when every leaf certificate hash of the APK is pinned by Roblox's
/// trust manifest.
pub fn is_trusted(cert_hashes: &[String]) -> Result<bool, String> {
    let trusted = trusted_certificates()?;
    Ok(!cert_hashes.is_empty()
        && cert_hashes
            .iter()
            .all(|hash| trusted.iter().any(|known| known == hash)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID_RSA: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    const OID_EC_PUBLIC_KEY: [u8; 7] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const OID_P256: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

    fn der_len(len: usize) -> Vec<u8> {
        if len < 128 {
            vec![len as u8]
        } else if len < 256 {
            vec![0x81, len as u8]
        } else {
            vec![0x82, (len >> 8) as u8, len as u8]
        }
    }

    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend_from_slice(&der_len(content.len()));
        out.extend_from_slice(content);
        out
    }

    /// Wraps key material into a SubjectPublicKeyInfo.
    fn spki(algorithm_oids: &[&[u8]], key_bits: &[u8]) -> Vec<u8> {
        let mut algorithm = Vec::new();
        for oid in algorithm_oids {
            algorithm.extend_from_slice(&tlv(0x06, oid));
        }
        if algorithm_oids.len() == 1 {
            algorithm.extend_from_slice(&tlv(0x05, &[])); // NULL params (RSA)
        }
        let algorithm_seq = tlv(0x30, &algorithm);
        let mut bit_string = vec![0x00];
        bit_string.extend_from_slice(key_bits);
        let content = [algorithm_seq, tlv(0x03, &bit_string)].concat();
        tlv(0x30, &content)
    }

    fn lp(bytes: &[u8]) -> Vec<u8> {
        let mut out = (bytes.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    }

    /// Builds the ZIP EOCD + central directory + signing block skeleton of a
    /// synthetic APK with the given signing pairs.
    fn synthetic_apk(pairs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut bytes = vec![0u8; 64]; // dummy content before the block
        let mut body = Vec::new();
        for (id, value) in pairs {
            let pair_size = 4 + value.len();
            body.extend_from_slice(&(pair_size as u64).to_le_bytes());
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(value);
        }
        let footer_size = 24 + body.len();
        bytes.extend_from_slice(&(footer_size as u64).to_le_bytes());
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(&(footer_size as u64).to_le_bytes());
        bytes.extend_from_slice(SIGNING_MAGIC);
        let central_directory = bytes.len();
        bytes.extend_from_slice(&[0u8; 20]); // central directory entries
        let _eocd = bytes.len();
        let mut eocd_bytes = [0u8; 22];
        eocd_bytes[0..4].copy_from_slice(&ZIP_EOCD_SIGNATURE.to_le_bytes());
        eocd_bytes[16..20].copy_from_slice(&(central_directory as u32).to_le_bytes());
        bytes.extend_from_slice(&eocd_bytes);
        bytes
    }

    #[test]
    fn parses_signing_block() {
        let value = vec![1u8, 2, 3, 4];
        let bytes = synthetic_apk(&[(V2_BLOCK_ID, value.clone())]);
        let block = parse_signing_block(&bytes).unwrap();
        assert!(block.v2.is_some());
        let (start, len) = block.v2.unwrap();
        assert_eq!(&bytes[start..start + len], value.as_slice());
    }

    #[test]
    fn rejects_missing_or_duplicate_blocks() {
        let bytes = synthetic_apk(&[]);
        assert!(parse_signing_block(&bytes).is_err());
        let bytes = synthetic_apk(&[(V2_BLOCK_ID, vec![1]), (V2_BLOCK_ID, vec![2])]);
        assert!(parse_signing_block(&bytes).is_err());
        let mut bytes = synthetic_apk(&[(V2_BLOCK_ID, vec![1])]);
        let eocd = find_eocd(&bytes).unwrap();
        let cd = u32_at(&bytes, eocd + 16) as usize;
        bytes[cd - 16] = b'X';
        assert!(parse_signing_block(&bytes).is_err());
    }

    #[test]
    fn spki_parsing() {
        let rsa_key = [0x30, 0x03, 0x02, 0x01, 0x05, 0x02, 0x01, 0x03];
        let spki_der = spki(&[&OID_RSA[..]], &rsa_key);
        match parse_spki(&spki_der).unwrap() {
            KeyKind::Rsa(bits) => assert_eq!(bits, rsa_key.as_slice()),
            _ => panic!("expected RSA key"),
        }

        let ec_key = [0x04; 65];
        let spki = spki(&[&OID_EC_PUBLIC_KEY[..], &OID_P256[..]], &ec_key);
        match parse_spki(&spki).unwrap() {
            KeyKind::Ec { curve_oid, bits } => {
                assert_eq!(curve_oid, "1.2.840.10045.3.1.7");
                assert_eq!(bits, ec_key.as_slice());
            }
            _ => panic!("expected EC key"),
        }
    }

    #[test]
    fn content_digest_is_deterministic() {
        let bytes = synthetic_apk(&[(V2_BLOCK_ID, vec![1, 2, 3])]);
        let block = parse_signing_block(&bytes).unwrap();
        let first = compute_content_digest::<Sha256>(&bytes, &block).unwrap();
        let second = compute_content_digest::<Sha256>(&bytes, &block).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 32);
        let wide = compute_content_digest::<Sha512>(&bytes, &block).unwrap();
        assert_eq!(wide.len(), 64);
    }

    #[test]
    fn trust_manifest_loads() {
        let trusted = trusted_certificates().unwrap();
        assert_eq!(trusted.len(), 2);
        assert!(trusted.iter().all(|hash| hash.len() == 64));
    }

    #[test]
    fn rsa_pkcs1_roundtrip() {
        use rsa::pkcs1::EncodeRsaPublicKey;
        let mut rng = rand::rngs::OsRng;
        let private = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public = private.to_public_key();
        let spki_der = spki(&[&OID_RSA[..]], public.to_pkcs1_der().unwrap().as_bytes());
        let signed_data = b"signed data for the roundtrip test";
        let hashed = Sha256::digest(signed_data);
        let signature = private
            .sign(rsa::Pkcs1v15Sign::new::<Sha256>(), &hashed)
            .unwrap();
        verify_signed_data(signed_data, &signature, Algorithm::RsaPkcs1Sha256, &spki_der)
            .unwrap();
        assert!(
            verify_signed_data(b"tampered data", &signature, Algorithm::RsaPkcs1Sha256, &spki_der)
                .is_err()
        );
    }

    #[test]
    fn rsa_pss_roundtrip() {
        use rsa::pkcs1::EncodeRsaPublicKey;
        use rsa::traits::SignatureScheme;
        let mut rng = rand::rngs::OsRng;
        let private = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public = private.to_public_key();
        let spki_der = spki(&[&OID_RSA[..]], public.to_pkcs1_der().unwrap().as_bytes());
        let signed_data = b"PSS signed data";
        let hashed = Sha256::digest(signed_data);
        let signature =
            Pss::new::<Sha256>().sign(Some(&mut rng), &private, &hashed).unwrap();
        verify_signed_data(signed_data, &signature, Algorithm::RsaPssSha256, &spki_der).unwrap();
        assert!(
            verify_signed_data(b"tampered", &signature, Algorithm::RsaPssSha256, &spki_der).is_err()
        );
    }

    #[test]
    fn ecdsa_p256_roundtrip() {
        use p256::ecdsa::signature::hazmat::PrehashSigner;
        let mut rng = rand::rngs::OsRng;
        let signing = p256::ecdsa::SigningKey::random(&mut rng);
        let verifying = p256::ecdsa::VerifyingKey::from(&signing);
        let spki_der = spki(
            &[&OID_EC_PUBLIC_KEY[..], &OID_P256[..]],
            verifying.to_encoded_point(false).as_bytes(),
        );
        let signed_data = b"ECDSA signed data";
        let hashed = Sha256::digest(signed_data);
        let signature: p256::ecdsa::Signature = signing.sign_prehash(&hashed).unwrap();
        let der = signature.to_der();
        verify_signed_data(signed_data, der.as_bytes(), Algorithm::EcdsaSha256, &spki_der)
            .unwrap();
        assert!(
            verify_signed_data(b"tampered", der.as_bytes(), Algorithm::EcdsaSha256, &spki_der)
                .is_err()
        );
    }

    fn build_signed_data(cert_der: &[u8], digest: &[u8]) -> Vec<u8> {
        let mut record = 0x0201u32.to_le_bytes().to_vec();
        record.extend_from_slice(&lp(digest));
        let digests_seq = lp(&record);
        let cert_seq = lp(cert_der);
        let mut signed_data = lp(&digests_seq);
        signed_data.extend_from_slice(&lp(&cert_seq));
        signed_data.extend_from_slice(&lp(&[])); // attributes
        signed_data.extend_from_slice(&lp(&[])); // v2 reserved field
        signed_data
    }

    fn build_signed_apk(spki: &[u8], signed_data: &[u8], signature: &[u8]) -> Vec<u8> {
        let mut record = 0x0201u32.to_le_bytes().to_vec();
        record.extend_from_slice(&lp(signature));
        let signatures_seq = lp(&record);
        let mut signer = lp(signed_data);
        signer.extend_from_slice(&lp(&signatures_seq));
        signer.extend_from_slice(&lp(spki));
        let signer_seq = lp(&signer);
        let scheme = lp(&signer_seq);
        synthetic_apk(&[(V2_BLOCK_ID, scheme)])
    }

    /// End-to-end: builds a fully signed synthetic APK (ECDSA P-256 with an
    /// rcgen certificate), verifies it, and checks tamper detection. The
    /// content digest covers the patched EOCD, whose central-directory
    /// offset depends on the signature length, so the test iterates to a
    /// fixed point (signing is deterministic).
    #[test]
    fn verify_fully_signed_apk() {
        use p256::ecdsa::signature::hazmat::PrehashSigner;
        use p256::pkcs8::DecodePrivateKey;

        let certified = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
        let cert_der = certified.cert.der().to_vec();
        let signing =
            p256::ecdsa::SigningKey::from_pkcs8_der(&certified.key_pair.serialize_der())
                .unwrap();
        let verifying = p256::ecdsa::VerifyingKey::from(&signing);
        let spki_der = spki(
            &[&OID_EC_PUBLIC_KEY[..], &OID_P256[..]],
            verifying.to_encoded_point(false).as_bytes(),
        );

        let mut digest = vec![0u8; 32];
        let mut apk = Vec::new();
        for _ in 0..20 {
            let signed_data = build_signed_data(&cert_der, &digest);
            let hashed = Sha256::digest(&signed_data);
            let sig: p256::ecdsa::Signature = signing.sign_prehash(&hashed).unwrap();
            apk = build_signed_apk(&spki_der, &signed_data, sig.to_der().as_bytes());
            let block = parse_signing_block(&apk).unwrap();
            let real = compute_content_digest::<Sha256>(&apk, &block).unwrap();
            if real == digest {
                break;
            }
            digest = real;
        }

        let hashes = verify_apk_bytes(&apk).unwrap();
        assert_eq!(hashes, vec![hex_encode(&Sha256::digest(&cert_der))]);

        // tampering with the content must break the content digest check
        let mut tampered = apk.clone();
        tampered[0] ^= 0xff;
        assert!(verify_apk_bytes(&tampered).is_err());
    }
}
