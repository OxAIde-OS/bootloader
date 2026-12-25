//! `redox-root.cfg` (ESP root): which partition holds the RedoxFS root, and which partitions
//! the storage drivers may write.
//!
//! ```text
//! # comment
//! partuuid=9eb29ee4-3bd4-4c55-adef-066dbb81c6b6
//! write_allow=9eb29ee4-3bd4-4c55-adef-066dbb81c6b6
//! ```
//!
//! `partuuid`: GPT partition GUID; filesystem discovery is restricted to that partition
//! (the live image, if present, is the fallback). `write_allow`: comma-separated GPT partition
//! GUIDs for `DISK_WRITE_ALLOW`; an empty value forbids all writes.
//!
//! The parser has no dependency on UEFI so it is tested on the host (`cargo test --lib`-style,
//! see the tests at the end).

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RootCfg {
    /// GPT partition GUID in the on-disk (UEFI device path) byte layout.
    pub partuuid: Option<[u8; 16]>,
    /// `write_allow=` present: the (normalised, lower-case) GUID list, possibly empty.
    pub write_allow: Option<Vec<String>>,
}

/// "9eb29ee4-3bd4-4c55-adef-066dbb81c6b6" -> the GPT/EFI byte layout (first three groups little-endian).
pub fn guid_to_bytes(text: &str) -> Option<[u8; 16]> {
    let hex: Vec<u8> = text.trim().bytes().filter(|b| *b != b'-').collect();
    if hex.len() != 32 || text.trim().len() != 36 {
        return None;
    }
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut raw = [0u8; 16];
    for i in 0..16 {
        raw[i] = nib(hex[2 * i])? << 4 | nib(hex[2 * i + 1])?;
    }
    // text order: d1(4) d2(2) d3(2) d4(8); on disk d1, d2, d3 are little-endian
    let mut out = raw;
    out[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    out[4..6].copy_from_slice(&[raw[5], raw[4]]);
    out[6..8].copy_from_slice(&[raw[7], raw[6]]);
    Some(out)
}

/// Inverse of `guid_to_bytes`, lower-case with dashes.
pub fn bytes_to_guid(b: &[u8; 16]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let t = [
        b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15],
    ];
    let mut s = String::new();
    for (i, x) in t.iter().enumerate() {
        if i == 4 || i == 6 || i == 8 || i == 10 {
            s.push('-');
        }
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub fn parse(text: &str) -> RootCfg {
    let mut cfg = RootCfg::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "partuuid" => cfg.partuuid = guid_to_bytes(value),
            "write_allow" => {
                cfg.write_allow = Some(
                    value
                        .split(',')
                        .map(|g| g.trim())
                        .filter(|g| !g.is_empty())
                        .map(|g| g.to_ascii_lowercase())
                        .collect(),
                )
            }
            _ => {}
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    const P6: &str = "9eb29ee4-3bd4-4c55-adef-066dbb81c6b6";

    #[test]
    fn guid_roundtrip_and_layout() {
        let b = guid_to_bytes(P6).unwrap();
        assert_eq!(b[..8], [0xe4, 0x9e, 0xb2, 0x9e, 0xd4, 0x3b, 0x55, 0x4c]);
        assert_eq!(b[8..], [0xad, 0xef, 0x06, 0x6d, 0xbb, 0x81, 0xc6, 0xb6]);
        assert_eq!(bytes_to_guid(&b), P6);
        assert_eq!(guid_to_bytes(&P6.to_ascii_uppercase()), Some(b));
    }

    #[test]
    fn bad_guids_are_rejected() {
        assert_eq!(guid_to_bytes(""), None);
        assert_eq!(guid_to_bytes("9eb29ee4-3bd4-4c55-adef-066dbb81c6b"), None);
        assert_eq!(guid_to_bytes("zeb29ee4-3bd4-4c55-adef-066dbb81c6b6"), None);
    }

    #[test]
    fn cfg_parsing() {
        let c = parse("# x\npartuuid=9eb29ee4-3bd4-4c55-adef-066dbb81c6b6\nwrite_allow=\n");
        assert_eq!(c.partuuid, guid_to_bytes(P6));
        assert_eq!(c.write_allow, Some(Vec::new()));
        let c = parse(&alloc::format!("write_allow= {} , \n", P6.to_ascii_uppercase()));
        assert_eq!(c.write_allow, Some(alloc::vec![P6.to_string()]));
        assert_eq!(c.partuuid, None);
        assert_eq!(parse(""), RootCfg::default());
    }
}
