//! Line references, so plugins (and agentic helpers handed `@why did -3
//! fail?`) can point at lines:
//!
//! * **Relative index**: the cursor's line is 0; lines above it are -1, -2,
//!   -3, … counting upward, into scrollback.
//! * **Line id**: the line's UUIDv7, minted when the line first got content:
//!   48 bits of Unix milliseconds (the real landing time, never adjusted)
//!   plus 74 random bits of salt, so lines landing in the same millisecond
//!   still differ. zenteru also uses it to find a line again after it has
//!   scrolled.

use crate::term::Terminal;

/// Seed for the salt generator, from /dev/urandom.
pub fn seed() -> u64 {
    use std::io::Read;
    let mut b = [0u8; 8];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok() {
        return u64::from_le_bytes(b);
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    t ^ (std::process::id() as u64).rotate_left(32)
}

/// splitmix64.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A new UUIDv7 (RFC 9562) for "now".
pub fn uuid7(rng: &mut u64) -> u128 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    uuid7_at(ms, next(rng), next(rng))
}

/// UUIDv7 from a millisecond timestamp and 128 bits of randomness.
pub fn uuid7_at(ms: u64, r1: u64, r2: u64) -> u128 {
    let ms = (ms & 0xFFFF_FFFF_FFFF) as u128;
    let rand_a = (r1 & 0x0FFF) as u128; // 12 bits
    let rand_b = (r2 & 0x3FFF_FFFF_FFFF_FFFF) as u128; // 62 bits
    (ms << 80) | (0x7u128 << 76) | (rand_a << 64) | (0b10u128 << 62) | rand_b
}

/// Landing time of a line id, in Unix milliseconds.
pub fn landed_ms(id: u128) -> u64 {
    (id >> 80) as u64
}

/// Canonical UUID text, e.g. `019a3b2c-1d4e-7f00-8a1b-2c3d4e5f6a7b`.
pub fn uuid_string(id: u128) -> String {
    let h = format!("{id:032x}");
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

pub fn parse_uuid(s: &str) -> Option<u128> {
    let h: String = s.chars().filter(|c| *c != '-').collect();
    (h.len() == 32).then(|| u128::from_str_radix(&h, 16).ok()).flatten()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineRef {
    /// Relative to the cursor's line (0 = that line, negative = above).
    Rel(i64),
    /// A full line UUID.
    Id(u128),
}

impl LineRef {
    /// Accepts `0` (also `ゼロ` / `zero`), `-3`, `3` (taken as -3: only
    /// lines above the cursor are counted), `+2`, or a UUID.
    pub fn parse(s: &str) -> Option<LineRef> {
        let t = s.trim().trim_start_matches('#');
        if t.is_empty() {
            return None;
        }
        if matches!(t, "ゼロ" | "ぜろ" | "zero" | "ZERO" | "0") {
            return Some(LineRef::Rel(0));
        }
        if let Some(n) = t.strip_prefix('+').and_then(|n| n.parse::<i64>().ok()) {
            return Some(LineRef::Rel(n));
        }
        if let Some(n) = t.strip_prefix('-').and_then(|n| n.parse::<i64>().ok()) {
            return Some(LineRef::Rel(-n));
        }
        if let Ok(n) = t.parse::<i64>() {
            return Some(LineRef::Rel(-n.abs()));
        }
        parse_uuid(t).map(LineRef::Id)
    }
}

/// Absolute line of relative index 0 (the cursor's line).
pub fn anchor(t: &Terminal) -> u64 {
    t.cursor_abs().0
}

pub fn rel_of(t: &Terminal, abs: u64) -> i64 {
    abs as i64 - anchor(t) as i64
}

/// Absolute lines matching a reference.
pub fn resolve(t: &Terminal, r: &LineRef) -> Vec<u64> {
    let first = t.dropped;
    let last = anchor(t);
    match r {
        LineRef::Rel(n) => {
            let abs = last as i64 + n;
            if abs >= first as i64 && (abs as u64) < t.abs_end() {
                vec![abs as u64]
            } else {
                Vec::new()
            }
        }
        LineRef::Id(id) => (first..t.abs_end()).filter(|&l| t.line(l).is_some_and(|row| row.id == *id)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid7_layout() {
        let id = uuid7_at(1_793_448_301_985, 0xABC, u64::MAX);
        let s = uuid_string(id);
        assert_eq!(&s[14..15], "7", "version nibble");
        assert!(matches!(&s[19..20], "8" | "9" | "a" | "b"), "variant bits");
        assert_eq!(landed_ms(id), 1_793_448_301_985);
        assert_eq!(parse_uuid(&s), Some(id));
    }

    #[test]
    fn parse_refs() {
        assert_eq!(LineRef::parse("ゼロ"), Some(LineRef::Rel(0)));
        assert_eq!(LineRef::parse("-3"), Some(LineRef::Rel(-3)));
        assert_eq!(LineRef::parse("3"), Some(LineRef::Rel(-3)));
        assert_eq!(LineRef::parse("#-3"), Some(LineRef::Rel(-3)));
        assert_eq!(LineRef::parse("k7q"), None);
    }

    #[test]
    fn resolve_against_terminal() {
        let mut t = Terminal::new(20, 5);
        t.feed(b"one\r\ntwo\r\nthree\r\n$ ");
        assert_eq!(resolve(&t, &LineRef::Rel(0)), vec![3]);
        assert_eq!(t.line(resolve(&t, &LineRef::Rel(-2))[0]).unwrap().text(), "two");
        let id = t.line(1).unwrap().id;
        assert_ne!(id, 0);
        assert_eq!(resolve(&t, &LineRef::Id(id)), vec![1]);
        // Each line got its own id even within the same millisecond.
        let ids: Vec<u128> = (0..4).map(|l| t.line(l).unwrap().id).collect();
        assert!(ids.iter().all(|&i| i != 0));
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4);
    }
}
