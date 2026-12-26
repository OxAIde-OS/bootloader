//! Build IDs of the kernel and the initfs, for the try-boot id.
//!
//! * kernel: the plain string `KBUILDID=<id>` embedded in the image (`sys/build_id.rs` in the kernel);
//! * initfs: the file `etc/build-id` (older images: `etc/build_id`) inside the initfs image (Makefile of base), found by walking the initfs
//!   index (header, inode table, directory entries) so that only a few pages of the (large) image are read.
//!
//! Everything works on a `read(offset, buf) -> bytes read` callback and never allocates more than a chunk, so it
//! can be checked on the host against real images.
use alloc::{string::String, vec::Vec};

pub type ReadFn<'a> = dyn FnMut(u64, &mut [u8]) -> usize + 'a;

const MARK: &[u8] = b"KBUILDID=";
const MAX_ID: usize = 64;
const CHUNK: usize = 64 * 1024;

fn id_char(b: u8) -> bool {
    b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-'
}

fn id_from(bytes: &[u8]) -> Option<String> {
    let id: String = bytes.iter().take(MAX_ID).take_while(|b| id_char(**b)).map(|b| *b as char).collect();
    if id.is_empty() { None } else { Some(id) }
}

/// Finds `KBUILDID=<id>` in the first `size` bytes of the file.
pub fn kernel_build_id(read: &mut ReadFn<'_>, size: u64) -> Option<String> {
    let overlap = MARK.len() + MAX_ID;
    let mut buf = alloc::vec![0u8; CHUNK + overlap];
    let mut pos = 0u64;
    while pos < size {
        let want = ((size - pos) as usize).min(buf.len());
        let got = read(pos, &mut buf[..want]);
        if got == 0 {
            return None;
        }
        // matches must start in this chunk's own part so that the next chunk does not repeat them
        let own = got.min(CHUNK);
        for j in 0..own {
            if buf[j..got].starts_with(MARK) {
                return id_from(&buf[j + MARK.len()..got]);
            }
        }
        pos += CHUNK as u64;
    }
    None
}

fn le16(b: &[u8]) -> u64 {
    u16::from_le_bytes([b[0], b[1]]) as u64
}
fn le32(b: &[u8]) -> u64 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64
}

fn read_exact(read: &mut ReadFn<'_>, off: u64, len: usize) -> Option<Vec<u8>> {
    if len > 4 * 1024 * 1024 {
        return None;
    }
    let mut v = alloc::vec![0u8; len];
    if read(off, &mut v) == len { Some(v) } else { None }
}

/// Header: magic(8) inode_table_offset(4) initfs_size(8) page_size(2) root_inode(2) inode_count(2) bootstrap_entry(8)
/// InodeHeader (12): type(4) length(4) offset(4). DirEntry (8): inode(2) name_len(2) name_offset(4).
const HEADER_LEN: usize = 34;
const INODE_LEN: usize = 12;
const DIRENT_LEN: usize = 8;
const TYPE_DIR: u64 = 2;

fn lookup(read: &mut ReadFn<'_>, table: u64, count: u64, dir: u64, name: &[u8]) -> Option<u64> {
    if dir >= count {
        return None;
    }
    let ino = read_exact(read, table + dir * INODE_LEN as u64, INODE_LEN)?;
    if le32(&ino[0..4]) != TYPE_DIR {
        return None;
    }
    let (len, off) = (le32(&ino[4..8]) as usize, le32(&ino[8..12]));
    let entries = read_exact(read, off, len)?;
    for e in entries.chunks_exact(DIRENT_LEN) {
        let (inode, nlen, noff) = (le16(&e[0..2]), le16(&e[2..4]) as usize, le32(&e[4..8]));
        if nlen == name.len() && nlen <= 255 {
            let n = read_exact(read, noff, nlen)?;
            if n == name {
                return Some(inode);
            }
        }
    }
    None
}

/// Contents of `etc/build-id`, else `etc/build_id` (first line) of an initfs image.
pub fn initfs_build_id(read: &mut ReadFn<'_>) -> Option<String> {
    let h = read_exact(read, 0, HEADER_LEN)?;
    if &h[0..8] != b"RedoxFtw" {
        return None;
    }
    let table = le32(&h[8..12]);
    let root = le16(&h[22..24]);
    let count = le16(&h[24..26]);
    let etc = lookup(read, table, count, root, b"etc")?;
    // `etc/build-id` is the common name (OxAIde-OS/base#44); `etc/build_id` is what older initfs images carry
    let file = lookup(read, table, count, etc, b"build-id").or_else(|| lookup(read, table, count, etc, b"build_id"))?;
    if file >= count {
        return None;
    }
    let ino = read_exact(read, table + file * INODE_LEN as u64, INODE_LEN)?;
    let (len, off) = (le32(&ino[4..8]) as usize, le32(&ino[8..12]));
    let data = read_exact(read, off, len.min(MAX_ID + 8))?;
    id_from(&data)
}

/// 64-bit FNV-1a, to fold an id string into the try-boot id.
pub fn fnv(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
