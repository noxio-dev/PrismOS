// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// ext4 journal (jbd2) support, phase 1.5: replay of a dirty journal at
// mount, plus a minimal writer that journals every metadata change of an
// operation into one transaction.
//
// The on-disk format is the stock jbd2 one -- which is entirely BIG-ENDIAN
// (jbd2 grew out of big-endian hardware, every multi-byte field is __be32),
// so e2fsck can replay what we write and vice versa (verified by
// tests/fs_test.py, which lets e2fsck replay our transactions):
//
//   journal superblock (first block of the journal inode, type 3/4):
//     [0x00] magic 0xC03B3998, [0x04] blocktype, [0x08] s_start (first
//     un-checkpointed transaction, 0 = clean), [0x0C] s_sequence (next
//     expected), then the v2 feature words.
//   descriptor (type 1): 12-byte header {magic, type, sequence} then a
//     packed list of tags; data block numbers in file-system order.
//   commit (type 2): the same header with the same sequence.
//   data block: the block image itself; a block starting with the jbd2
//     magic is stored zeroed in its first word and flagged ESCAPE.
//   revoke (type 5): blocks that no transaction up to this one may write.
//
// Linux turns checksums on (CSUM_V3: longer tags, a crc32c in every block) as
// soon as it mounts a metadata_csum volume read-write.  Such a log is read and
// verified; once it is empty the flag goes, and we write without them.
//
// Writer discipline (the "minimal jbd2" the phase 1.5 checklist asks for):
// one transaction per operation, written descriptor + data + commit with a
// device flush in between, checkpoint deferred to `sync` / the periodic
// flush / a full journal.  File data is flushed before the commit block is
// written (ordered-mode guarantee), so a crash either loses the whole
// operation or keeps it whole; the journal then protects the metadata
// until it is checkpointed.

use super::crc::crc32c;
use super::disk::*;
use super::extent::{map_block, ExtTree};
use super::Ext4;
use crate::fs::vfs::{FsError, FsResult};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;

pub const JBD2_MAGIC: u32 = 0xC03B_3998;
const SB_V1: u32 = 3;
const SB_V2: u32 = 4;
const T_DESCRIPTOR: u32 = 1;
const T_COMMIT: u32 = 2;
const T_REVOKE: u32 = 5;

const F_ESCAPE: u32 = 1;
const F_SAME_UUID: u32 = 2;
const F_LAST_TAG: u32 = 8;

// jbd2 feature_incompat bits we understand (in the v2 superblock).
const JBD2_INCOMPAT_REVOKE: u32 = 0x1;
const JBD2_INCOMPAT_64BIT: u32 = 0x2;
const JBD2_INCOMPAT_CSUM_V3: u32 = 0x10;
const JBD2_INCOMPAT_UNSUPPORTED: u32 = !(JBD2_INCOMPAT_REVOKE | JBD2_INCOMPAT_64BIT | JBD2_INCOMPAT_CSUM_V3);
const CSUM_CRC32C: u8 = 4;
/// The journal superblock proper, what its checksum covers.
const JSB_SIZE: usize = 1024;

// ---- big-endian helpers: the whole jbd2 on-disk format is __be32 ----

#[inline]
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn put_be32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}

/// The crc32c of `b` with its big-endian word at `at` taken as zero.
fn csum_but(seed: u32, b: &[u8], at: usize) -> u32 {
    crc32c(crc32c(crc32c(seed, &b[..at]), &[0; 4]), &b[at + 4..])
}

/// One block of a transaction found in the log.
struct Tag {
    block: u64,
    escape: bool,
    csum: u32,
    /// Where its image is in the log.
    at: u64,
}

/// The journal of a mounted volume.  `head` is the next free log position
/// (block index inside the journal), `start` the oldest transaction that
/// has not been checkpointed yet (0 = clean).
pub(super) struct Journal {
    pub ino: u32,
    tree: ExtTree,
    len: u64,
    head: u64,
    next_seq: u32,
    /// Sequence of the oldest un-checkpointed transaction (what the sb's
    /// s_sequence must show while s_start != 0: the log replays from
    /// s_start with sequence s_sequence).
    first_seq: u32,
    pub(super) start: u64,
    /// The file-system blocks with an image in the pending log.
    pub(super) logged: BTreeSet<u64>,
    tag_size: usize,
    /// The log carries checksums (CSUM_V3), with this seed.
    csum: Option<u32>,
    uuid: [u8; 16],
    /// The original journal superblock image: updates are read-modify-write
    /// so the uuid / features / nr_users fields survive (e2fsck checks them).
    sb_img: Vec<u8>,
}

impl Journal {
    /// Load the journal of `fs` (superblock + journal inode + jbd2
    /// superblock).  Returns None when there is none, or Some(Err) when it
    /// is unusable (unknown features, corrupt header): the caller then
    /// mounts read-only.
    pub(super) fn load(fs: &mut Ext4, sb: &[u8]) -> Option<FsResult<Journal>> {
        if le32(sb, 0x5C) & COMPAT_HAS_JOURNAL == 0 {
            return None;
        }
        let ino = le32(sb, 0xE0);
        if ino == 0 || ino > fs.g.inodes {
            return None;
        }
        let jino = match fs.read_inode(ino) {
            Ok(i) => i,
            Err(_) => return None,
        };
        if !jino.is_reg() || jino.size() == 0 {
            return None;
        }
        let tree = match fs.load_tree(&jino) {
            Ok(t) => t,
            Err(_) => return None,
        };
        let len = jino.size() / fs.bs as u64;
        if len < 16 || len > (1 << 22) {
            return None;
        }
        let Some(p0) = map_block(&tree.exts, 0) else { return None };
        let mut jsb = vec![0u8; fs.bs];
        if fs.dev.read(p0 * fs.spb, &mut jsb).is_err() {
            return None;
        }
        if be32(&jsb, 0) != JBD2_MAGIC {
            return None;
        }
        let btype = be32(&jsb, 4);
        if btype != SB_V1 && btype != SB_V2 {
            return None;
        }
        // journal_superblock_t: h_sequence 0x08, s_blocksize 0x0C, s_maxlen
        // 0x10, s_first 0x14, s_sequence 0x18, s_start 0x1C, errno 0x20,
        // compat 0x24, incompat 0x28, ro 0x2C, uuid 0x30.
        if be32(&jsb, 0xC) != fs.bs as u32 || be32(&jsb, 0x10) != len as u32 {
            return Some(Err(FsError::Unsupported));
        }
        let mut csum = None;
        let mut tag_size = 8usize; // blocknr, checksum16 (unused), flags16
        if btype == SB_V2 {
            let incompat = be32(&jsb, 0x28);
            if incompat & JBD2_INCOMPAT_UNSUPPORTED != 0 {
                return Some(Err(FsError::Unsupported));
            }
            if incompat & JBD2_INCOMPAT_64BIT != 0 {
                tag_size += 4;
            }
            if incompat & JBD2_INCOMPAT_CSUM_V3 != 0 {
                if jsb[0x50] != CSUM_CRC32C {
                    return Some(Err(FsError::Unsupported));
                }
                if be32(&jsb, 0xFC) != csum_but(!0, &jsb[..JSB_SIZE], 0xFC) {
                    return Some(Err(FsError::Corrupt));
                }
                csum = Some(crc32c(!0, &jsb[0x30..0x40]));
            }
        }
        let start = be32(&jsb, 0x1C) as u64;
        let seq = be32(&jsb, 0x18);
        if start >= len {
            return Some(Err(FsError::Corrupt));
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x68..0x78]);
        let sb_img = jsb.clone();
        // Clean journal: s_sequence is the next sequence to write; dirty:
        // the first one to replay (replay() advances next_seq itself).
        let next_seq = if start == 0 { seq.max(1) } else { seq.max(1) };
        let mut j = Journal { ino, tree, len, head: start.max(1), next_seq, first_seq: seq.max(1), start, logged: BTreeSet::new(), tag_size, csum, uuid, sb_img };
        if start == 0 {
            j.drop_csum();
        }
        Some(Ok(j))
    }

    /// The log is empty: what follows is written without checksums.  On the
    /// disk that is true from the next `write_sb`, which comes first.
    fn drop_csum(&mut self) {
        if self.csum.take().is_some() {
            let incompat = be32(&self.sb_img, 0x28) & !JBD2_INCOMPAT_CSUM_V3;
            put_be32(&mut self.sb_img, 0x28, incompat);
            self.sb_img[0x50] = 0;
            put_be32(&mut self.sb_img, 0xFC, 0);
        }
    }

    fn pblk_of(&self, _fs: &Ext4, lblk: u64) -> FsResult<u64> {
        map_block(&self.tree.exts, lblk as u32).ok_or(FsError::Corrupt)
    }

    fn read_log(&self, fs: &Ext4, lblk: u64, buf: &mut [u8]) -> FsResult<()> {
        let p = self.pblk_of(fs, lblk)?;
        fs.dev.read(p * fs.spb, buf).map_err(FsError::from)
    }

    fn write_log(&self, fs: &Ext4, lblk: u64, buf: &[u8]) -> FsResult<()> {
        let p = self.pblk_of(fs, lblk)?;
        fs.dev.write(p * fs.spb, buf).map_err(FsError::from)
    }

    /// Write consecutive log blocks starting at `lblk` (wrapping around),
    /// one device write per physically contiguous run.
    fn write_log_run(&self, fs: &Ext4, lblk: u64, buf: &[u8]) -> FsResult<()> {
        let bs = fs.bs;
        let mut pos = lblk;
        let (mut run_at, mut run_p, mut next_p) = (0usize, 0u64, 0u64);
        for i in 0..buf.len() / bs {
            let p = self.pblk_of(fs, pos)?;
            if i == 0 {
                run_p = p;
            } else if p != next_p {
                fs.dev.write(run_p * fs.spb, &buf[run_at..i * bs])?;
                (run_at, run_p) = (i * bs, p);
            }
            next_p = p + 1;
            pos = step(pos, self.len);
        }
        if run_at < buf.len() {
            fs.dev.write(run_p * fs.spb, &buf[run_at..])?;
        }
        Ok(())
    }

    /// Number of free log blocks between `head` and `start` (circular).
    fn free_blocks(&self) -> u64 {
        if self.start == 0 {
            self.len - 1 // everything but the superblock block
        } else if self.head >= self.start {
            self.len - 1 - (self.head - self.start)
        } else {
            self.start - self.head - 1
        }
    }

    /// Less than a quarter of the log is left.
    pub(super) fn nearly_full(&self) -> bool {
        self.free_blocks() < self.len / 4
    }

    /// Write the journal superblock: a read-modify-write of the original
    /// image (the uuid, features and nr_users fields must survive, e2fsck
    /// validates them).  While transactions are pending, s_sequence shows
    /// the sequence of the FIRST pending one (that is where a replay
    /// starts); when clean, the next sequence to be written.
    fn write_sb(&self, fs: &Ext4) -> FsResult<()> {
        let mut jsb = self.sb_img.clone();
        put_be32(&mut jsb, 0, JBD2_MAGIC);
        put_be32(&mut jsb, 4, SB_V2);
        let seq = if self.start != 0 { self.first_seq } else { self.next_seq };
        put_be32(&mut jsb, 0x18, seq); // s_sequence
        put_be32(&mut jsb, 0x1C, self.start as u32); // s_start
        put_be32(&mut jsb, 0x20, 0); // s_errno
        self.write_log(fs, 0, &jsb)
    }

    // ------------------------------------------------------------ replay

    /// Replay every committed transaction from `s_start`.  Returns the
    /// number of transactions applied.  Uncommitted tails are skipped.
    pub(super) fn replay(&mut self, fs: &mut Ext4) -> FsResult<u32> {
        if self.start == 0 {
            return Ok(0);
        }
        // First the whole log: a block revoked by a transaction is not to be
        // written by that one nor by those before it.
        let mut txns: Vec<(u32, Vec<Tag>)> = Vec::new();
        let mut revoked: BTreeMap<u64, u32> = BTreeMap::new(); // block -> index
        let (mut pos, mut seq, mut seen) = (self.start, self.next_seq, 0u64);
        while let Some((tags, revokes, next, blocks)) = self.read_txn(fs, pos, seq, self.len - 1 - seen)? {
            for b in revokes {
                revoked.insert(b, txns.len() as u32);
            }
            txns.push((seq, tags));
            seen += blocks;
            pos = next;
            seq = seq.wrapping_add(1);
        }
        for (i, (seq, tags)) in txns.iter().enumerate() {
            for t in tags {
                if t.block >= fs.g.blocks {
                    return Err(FsError::Corrupt);
                }
                if revoked.get(&t.block).is_some_and(|&r| i as u32 <= r) {
                    continue;
                }
                let mut b = vec![0u8; fs.bs];
                self.read_log(fs, t.at, &mut b)?;
                if let Some(seed) = self.csum {
                    if crc32c(crc32c(seed, &seq.to_be_bytes()), &b) != t.csum {
                        return Err(FsError::Corrupt);
                    }
                }
                if t.escape {
                    put_be32(&mut b, 0, JBD2_MAGIC); // restore the escaped word
                }
                fs.cache_insert(t.block, b, true, false);
            }
        }
        if !txns.is_empty() {
            self.head = pos;
            self.next_seq = seq;
        }
        Ok(txns.len() as u32)
    }

    /// The transaction `seq` at `pos`, at most `room` blocks long: its blocks,
    /// those it revokes, the position after it and its length.  None when it
    /// is not there whole, down to its commit block.
    #[allow(clippy::type_complexity)]
    fn read_txn(&self, fs: &Ext4, mut pos: u64, seq: u32, room: u64) -> FsResult<Option<(Vec<Tag>, Vec<u64>, u64, u64)>> {
        let bs = fs.bs;
        let (mut tags, mut revokes) = (Vec::new(), Vec::new());
        let mut hdr = vec![0u8; bs];
        let mut used = 0u64;
        while used < room {
            self.read_log(fs, pos, &mut hdr)?;
            if be32(&hdr, 0) != JBD2_MAGIC || be32(&hdr, 8) != seq {
                return Ok(None);
            }
            pos = step(pos, self.len);
            used += 1;
            // The checksum: the last word of a block, but of a commit block.
            let kind = be32(&hdr, 4);
            let mut end = bs;
            if let Some(seed) = self.csum {
                let at = if kind == T_COMMIT { 16 } else { bs - 4 };
                if be32(&hdr, at) != csum_but(seed, &hdr, at) {
                    return Ok(None); // cut while it was written
                }
                end = bs - 4;
            }
            match kind {
                T_COMMIT => return Ok(Some((tags, revokes, pos, used))),
                T_REVOKE => {
                    let size = if self.tag_size > 8 { 8 } else { 4 };
                    let stop = (be32(&hdr, 12) as usize).min(end);
                    for e in hdr[..stop].get(16..).unwrap_or(&[]).chunks_exact(size) {
                        let high = if size == 8 { be32(e, 0) as u64 } else { 0 };
                        revokes.push(high << 32 | be32(e, size - 4) as u64);
                    }
                }
                T_DESCRIPTOR => {
                    // Tag = blocknr BE32, reserved BE16, flags BE16 (+ high
                    // word with 64bit); with checksums blocknr, flags, high,
                    // checksum, 32 bits each.  The uuid (16 bytes) follows
                    // every tag without SAME_UUID.
                    let size = if self.csum.is_some() { 16 } else { self.tag_size };
                    let mut off = 12usize;
                    while off + size <= end {
                        let word = be32(&hdr, off + 4);
                        let flags = if self.csum.is_some() { word } else { word & 0xFFFF };
                        let high = if self.tag_size > 8 { be32(&hdr, off + 8) as u64 } else { 0 };
                        let csum = if self.csum.is_some() { be32(&hdr, off + 12) } else { 0 };
                        tags.push(Tag { block: high << 32 | be32(&hdr, off) as u64, escape: flags & F_ESCAPE != 0, csum, at: pos });
                        pos = step(pos, self.len);
                        used += 1;
                        off += size + if flags & F_SAME_UUID == 0 { 16 } else { 0 };
                        if flags & F_LAST_TAG != 0 {
                            break;
                        }
                    }
                }
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Mark everything checkpointed: s_start back to 0.
    pub(super) fn checkpoint_done(&mut self, fs: &Ext4) -> FsResult<()> {
        self.start = 0;
        self.head = 1;
        self.drop_csum();
        self.write_sb(fs)?;
        fs.dev.flush().map_err(FsError::from)?;
        self.logged.clear();
        Ok(())
    }

    // ------------------------------------------------------------ writer

    /// Append one transaction holding `blocks` (fs block -> content) and
    /// write the commit.  File data must already be on the device (ordered
    /// mode).  Checkpoints the journal first when it is too full.
    pub(super) fn commit_txn(&mut self, fs: &mut Ext4, blocks: &[(u64, Vec<u8>)]) -> FsResult<()> {
        if blocks.is_empty() {
            return Ok(());
        }
        let bs = fs.bs;
        let per_tag = self.tag_size;
        let tags_per_desc = (bs - 12 - 16).saturating_sub(per_tag) / per_tag + 1;
        let need = 1 + blocks.len().div_ceil(tags_per_desc) + blocks.len() + 1;
        if self.free_blocks() < need as u64 + 1 {
            // Journal full: flush the pending blocks to their final place
            // (the caller's cache write-back) and restart the log.
            fs.checkpoint()?;
            // `fs.jrn` is taken (we are `self`), so fs.checkpoint() could not
            // touch the on-disk journal superblock: release the log here,
            // persistently, before any new transaction overwrites it.
            self.checkpoint_done(fs)?;
        }
        let saved = (self.start, self.first_seq, self.next_seq, self.head);
        let txn_start = if self.head == 0 { 1 } else { self.head };
        let seq = self.next_seq;
        let mut pos = txn_start;

        // The log image up to the commit block, written in as few device
        // writes as the journal's layout allows.
        let mut log: Vec<u8> = Vec::with_capacity((need - 1) * bs);

        // Descriptor blocks (several when the tag list overflows).
        let mut idx = 0usize;
        while idx < blocks.len() {
            let mut desc = vec![0u8; bs];
            put_be32(&mut desc, 0, JBD2_MAGIC);
            put_be32(&mut desc, 4, T_DESCRIPTOR);
            put_be32(&mut desc, 8, seq);
            let mut off = 12usize;
            let n = (blocks.len() - idx).min(tags_per_desc);
            for k in 0..n {
                let (blocknr, data) = &blocks[idx + k];
                let escaped = be32(data, 0) == JBD2_MAGIC;
                // Exactly the kernel's scheme (jbd2/commit.c): the first
                // tag of a descriptor carries no SAME_UUID and the
                // file-system uuid follows it; later tags are SAME_UUID;
                // the final tag of each also carries LAST_TAG.
                let mut flags = 0u32;
                if escaped {
                    flags |= F_ESCAPE;
                }
                if k > 0 {
                    flags |= F_SAME_UUID;
                }
                if k + 1 == n {
                    flags |= F_LAST_TAG;
                }
                put_be32(&mut desc, off, *blocknr as u32);
                desc[off + 4] = 0; // reserved truncated csum
                desc[off + 5] = 0;
                desc[off + 6] = (flags >> 8) as u8; // flags: __be16
                desc[off + 7] = flags as u8;
                if per_tag > 8 {
                    put_be32(&mut desc, off + 8, (*blocknr >> 32) as u32);
                }
                off += per_tag;
                if k == 0 {
                    // The uuid follows the first tag.
                    desc[off..off + 16].copy_from_slice(&self.uuid);
                    off += 16;
                }
            }
            log.extend_from_slice(&desc);
            pos = step(pos, self.len);
            // The data blocks of this descriptor.
            for k in 0..n {
                let data = &blocks[idx + k].1;
                let at = log.len();
                log.extend_from_slice(data);
                if be32(data, 0) == JBD2_MAGIC {
                    // Escaped: the stored image is zeroed in its first word.
                    put32(&mut log, at, 0);
                }
                pos = step(pos, self.len);
            }
            idx += n;
        }
        self.write_log_run(fs, txn_start, &log)?;

        // Commit block, then publish: flush the device before the journal
        // superblock claims the transaction.
        let mut commit = vec![0u8; bs];
        put_be32(&mut commit, 0, JBD2_MAGIC);
        put_be32(&mut commit, 4, T_COMMIT);
        put_be32(&mut commit, 8, seq);
        for b in commit[12..].iter_mut() {
            *b = 0x5a; // jbd2 fills the commit payload with a pattern
        }
        self.write_log(fs, pos, &commit)?;
        fs.dev.flush().map_err(FsError::from)?;
        self.logged.extend(blocks.iter().map(|b| b.0));
        let was_clean = self.start == 0;
        if was_clean {
            self.start = txn_start;
            self.first_seq = seq;
        }
        self.next_seq = seq + 1;
        self.head = step(pos, self.len);
        // The superblock names the oldest pending transaction: it changes
        // only when the log goes from empty to not empty (a replay finds
        // the later transactions by their sequence numbers).
        if !was_clean {
            return Ok(());
        }
        // The in-memory state only advances when the superblock write
        // really happened; otherwise it must keep matching the disk.
        let published = self.write_sb(fs).and_then(|_| fs.dev.flush().map_err(FsError::from));
        if published.is_err() {
            (self.start, self.first_seq, self.next_seq, self.head) = saved;
        }
        published
    }
}

#[inline]
fn step(pos: u64, len: u64) -> u64 {
    let p = pos + 1;
    if p >= len {
        1
    } else {
        p
    }
}
