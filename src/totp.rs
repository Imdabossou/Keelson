//! Time-based one-time passwords (RFC 6238), the codes authenticator apps show.
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

const STEP: u64 = 30;

pub fn code_at(secret: &[u8], step: u64) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("any key length works");
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let offset = (h[19] & 0x0f) as usize;
    let n = u32::from_be_bytes([h[offset] & 0x7f, h[offset + 1], h[offset + 2], h[offset + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// Accepts a code from now or one step either side, for clock drift. Returns the step it matched,
/// which must be newer than the last one used: a code that has been seen cannot be replayed.
pub fn verify(secret: &[u8], code: &str, now_secs: u64, last_used: Option<i64>) -> Option<i64> {
    let code = code.trim().replace(' ', "");
    let now = now_secs / STEP;
    for step in [now.saturating_sub(1), now, now + 1] {
        if last_used.is_some_and(|l| step as i64 <= l) {
            continue;
        }
        if constant_eq(code_at(secret, step).as_bytes(), code.as_bytes()) {
            return Some(step as i64);
        }
    }
    None
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn base32(data: &[u8]) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0);
    for b in data {
        buf = (buf << 8) | *b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHA[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHA[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_rfc_6238_test_vectors() {
        // SHA-1 vectors from the RFC, truncated to six digits.
        let key = b"12345678901234567890";
        assert_eq!(code_at(key, 59 / 30), "287082");
        assert_eq!(code_at(key, 1111111109 / 30), "081804");
        assert_eq!(code_at(key, 1234567890 / 30), "005924");
        assert_eq!(code_at(key, 2000000000 / 30), "279037");
    }

    #[test]
    fn accepts_drift_but_never_a_replay() {
        let key = b"12345678901234567890";
        let now = 1_800_000_000u64;
        let step = now / 30;
        let code = code_at(key, step);
        assert_eq!(verify(key, &code, now, None), Some(step as i64));
        assert_eq!(verify(key, &format!("{} {}", &code[..3], &code[3..]), now, None), Some(step as i64));
        assert_eq!(verify(key, &code, now, Some(step as i64)), None, "already used");
        assert!(verify(key, &code_at(key, step - 1), now, None).is_some());
        assert_eq!(verify(key, &code_at(key, step - 5), now, None), None, "too old");
        assert_eq!(verify(key, "000000x", now, None), None);
    }

    #[test]
    fn base32_matches_known_values() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"12345678901234567890"), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    }
}
