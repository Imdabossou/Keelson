//! Signs an AS2 message: S/MIME multipart/signed around a detached CMS signature (RSA with SHA-256).
//! Written directly, because the CMS crates are still release candidates. Tests check every signature with OpenSSL.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::{rand::SystemRandom, signature};
use sha2::{Digest, Sha256};

const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x01];
const SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x03];
const MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x04];
const SIGNING_TIME: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x05];

fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|b| *b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(body);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    der(0x30, &parts.concat())
}

fn oid(o: &[u8]) -> Vec<u8> {
    der(0x06, o)
}

fn algorithm(o: &[u8]) -> Vec<u8> {
    seq(&[&oid(o), &der(0x05, &[])])
}

/// Reads one element, returning its whole encoding, its contents, and what follows.
fn tlv(b: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let first = *b.get(1)?;
    let (len, head) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let k = (first & 0x7f) as usize;
        let mut v = 0usize;
        for x in b.get(2..2 + k)? {
            v = v.checked_mul(256)?.checked_add(*x as usize)?;
        }
        (v, 2 + k)
    };
    let end = head.checked_add(len)?;
    Some((b.get(..end)?, b.get(head..end)?, b.get(end..)?))
}

/// The issuer and serial number that identify a certificate.
fn issuer_and_serial(cert: &[u8]) -> Option<Vec<u8>> {
    let (_, outer, _) = tlv(cert)?;
    let (_, tbs, _) = tlv(outer)?;
    let mut rest = tbs;
    if *rest.first()? == 0xA0 {
        rest = tlv(rest)?.2;
    }
    let (serial, _, after) = tlv(rest)?;
    let (_, _, after) = tlv(after)?;
    let (issuer, _, _) = tlv(after)?;
    Some(seq(&[issuer, serial]))
}

fn pem_body(pem: &str, label: &str) -> Option<Vec<u8>> {
    let start = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let inner = pem.split(&start).nth(1)?.split(&end).next()?;
    STANDARD.decode(inner.chars().filter(|c| !c.is_whitespace()).collect::<String>()).ok()
}

/// The MIME entity that gets signed. Mail-style tools rewrite line endings to CRLF before hashing, and EDI ignores
/// the difference between segments, so the content is put in that form first and every receiver hashes the same bytes.
fn entity(media: &str, content: &str) -> Vec<u8> {
    let canonical = content.replace("\r\n", "\n").replace('\n', "\r\n");
    format!("Content-Type: {media}\r\nContent-Transfer-Encoding: binary\r\n\r\n{canonical}").into_bytes()
}

/// A multipart/signed body and its content type.
pub fn sign(media: &str, content: &str, cert_pem: &str, key_pem: &str, now: chrono::DateTime<chrono::Utc>) -> Result<(String, Vec<u8>), String> {
    let cert = pem_body(cert_pem, "CERTIFICATE").ok_or("The saved certificate cannot be read.")?;
    let key = pem_body(key_pem, "PRIVATE KEY").ok_or("The saved key must be a PKCS#8 private key.")?;
    let pair = signature::RsaKeyPair::from_pkcs8(&key).map_err(|_| "The saved key cannot be used. It must be an RSA key.")?;
    let signer = issuer_and_serial(&cert).ok_or("The saved certificate cannot be read.")?;
    let body = entity(media, content);
    let digest = Sha256::digest(&body);
    let attribute = |o: &[u8], value: Vec<u8>| seq(&[&oid(o), &der(0x31, &value)]);
    // A DER SET is in order of its encodings, or the signature will not verify.
    let mut attrs = [
        attribute(CONTENT_TYPE, oid(DATA)),
        attribute(SIGNING_TIME, der(0x17, now.format("%y%m%d%H%M%SZ").to_string().as_bytes())),
        attribute(MESSAGE_DIGEST, der(0x04, &digest)),
    ];
    attrs.sort();
    let joined = attrs.concat();
    let mut sig = vec![0; pair.public().modulus_len()];
    pair.sign(&signature::RSA_PKCS1_SHA256, &SystemRandom::new(), &der(0x31, &joined), &mut sig).map_err(|_| "Signing failed.")?;
    let signer_info = seq(&[&der(0x02, &[1]), &signer, &algorithm(SHA256), &der(0xA0, &joined), &algorithm(RSA), &der(0x04, &sig)]);
    let signed = seq(&[
        &der(0x02, &[1]),
        &der(0x31, &algorithm(SHA256)),
        &seq(&[&oid(DATA)]),
        &der(0xA0, &cert),
        &der(0x31, &signer_info),
    ]);
    let cms = seq(&[&oid(SIGNED_DATA), &der(0xA0, &signed)]);
    let encoded = STANDARD.encode(&cms);
    let wrapped: Vec<&str> = encoded.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).expect("base64 is ascii")).collect();
    let boundary = format!("----=_keelson_{}", hex::encode(&digest[..12]));
    let mut out = format!("--{boundary}\r\n").into_bytes();
    out.extend_from_slice(&body);
    out.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Type: application/pkcs7-signature; name=smime.p7s\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=smime.p7s\r\n\r\n{}\r\n--{boundary}--\r\n", wrapped.join("\r\n")).as_bytes());
    Ok((format!("multipart/signed; protocol=\"application/pkcs7-signature\"; micalg=sha-256; boundary=\"{boundary}\""), out))
}
