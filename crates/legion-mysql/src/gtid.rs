//! MySQL GTID sets and binary log v4 header scanning.
//!
//! A GTID set (`@@global.gtid_executed`, `@@global.gtid_purged`,
//! `RECEIVED_TRANSACTION_SET`) is a collection of inclusive transaction
//! number intervals per `(source_uuid, optional_tag)`. Comparing GTID sets
//! directly in Rust gives:
//! - Exact total transaction counts across primary and replicas (invariant
//!   to per-server binlog file numbering and rotation).
//! - Exact set union of `gtid_executed` and `received_transaction_set` so
//!   a replica reports every transaction it has received, not only applied.
//! - Exact divergence detection: errant transactions (`local \ primary`)
//!   and purged binlog gaps (`primary_purged \ local`).
//! - Fast offline GTID reading from MySQL binary log and relay log files
//!   (`PREVIOUS_GTIDS_LOG_EVENT` and `GTID_LOG_EVENT`) with `mysqld`
//!   stopped, seeking past row events without decoding them.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// MySQL binary log v4 magic header (`\xfe"bin"`).
const BINLOG_MAGIC: [u8; 4] = [0xfe, 0x62, 0x69, 0x6e];
/// Common v4 event header length in bytes.
const EVENT_HEADER_LEN: usize = 19;
/// Event type codes from MySQL's `Log_event_type`.
const GTID_LOG_EVENT: u8 = 33;
const PREVIOUS_GTIDS_LOG_EVENT: u8 = 35;

/// A normalized MySQL GTID set: disjoint, sorted, non-adjacent inclusive
/// intervals `(start, end)` (1-based) per `(uuid, tag)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GtidSet {
    /// Key is `(lowercase_uuid, lowercase_tag)` where `tag` is `""` for
    /// standard untagged GTIDs.
    entries: BTreeMap<(String, String), Vec<(u64, u64)>>,
}

impl GtidSet {
    /// Parses a MySQL GTID set string such as:
    /// `3e11fa47-71ca-11e1-9e33-c80aa9429562:1-5:10-20,\n4f22ab58-...:1`
    /// or MySQL 8.3+ tagged GTIDs `uuid:tag:1-5`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut set = GtidSet::default();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(set);
        }
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let mut segs = part.split(':').map(str::trim);
            let Some(uuid) = segs.next() else {
                continue;
            };
            if !is_uuid(uuid) {
                return Err(format!("bad GTID UUID {uuid:?}"));
            }
            let uuid = uuid.to_ascii_lowercase();
            let mut tag = String::new();
            let mut saw_interval = false;
            for seg in segs {
                if seg.is_empty() {
                    return Err(format!("empty GTID segment in {part:?}"));
                }
                if let Some((a, b)) = parse_interval(seg) {
                    set.add_range(&uuid, &tag, a, b);
                    saw_interval = true;
                } else if !saw_interval
                    && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    // Tagged GTID (MySQL 8.3+): uuid:tag:1-5[:tag2:1-3]
                    tag = seg.to_ascii_lowercase();
                } else if saw_interval
                    && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    // Subsequent tag within the same UUID entry.
                    tag = seg.to_ascii_lowercase();
                } else {
                    return Err(format!("bad GTID interval {seg:?} in {part:?}"));
                }
            }
            if !saw_interval {
                return Err(format!("GTID {part:?} has no intervals"));
            }
        }
        Ok(set)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.values().all(Vec::is_empty)
    }

    /// Adds an inclusive range `[start, end]` (ignoring invalid `start == 0`
    /// or `start > end`).
    pub fn add_range(&mut self, uuid: &str, tag: &str, start: u64, end: u64) {
        if start == 0 || start > end {
            return;
        }
        let key = (uuid.to_ascii_lowercase(), tag.to_ascii_lowercase());
        let list = self.entries.entry(key).or_default();
        list.push((start, end));
        normalize_intervals(list);
    }

    pub fn add_one(&mut self, uuid: &str, gno: u64) {
        self.add_range(uuid, "", gno, gno);
    }

    /// Total number of transactions represented in this GTID set.
    pub fn count(&self) -> u64 {
        let mut total = 0u64;
        for intervals in self.entries.values() {
            for &(a, b) in intervals {
                total = total.saturating_add(b.saturating_sub(a).saturating_add(1));
            }
        }
        total
    }

    /// Set union `self ∪ other`.
    pub fn union(&self, other: &GtidSet) -> GtidSet {
        let mut out = self.clone();
        for (k, intervals) in &other.entries {
            let list = out.entries.entry(k.clone()).or_default();
            list.extend_from_slice(intervals);
            normalize_intervals(list);
        }
        out
    }

    /// Set difference `self \ other`: transactions in `self` that are NOT in
    /// `other`.
    pub fn subtract(&self, other: &GtidSet) -> GtidSet {
        let mut out = GtidSet::default();
        for (k, mine) in &self.entries {
            let Some(theirs) = other.entries.get(k) else {
                if !mine.is_empty() {
                    out.entries.insert(k.clone(), mine.clone());
                }
                continue;
            };
            let diff = subtract_intervals(mine, theirs);
            if !diff.is_empty() {
                out.entries.insert(k.clone(), diff);
            }
        }
        out
    }
}

impl fmt::Display for GtidSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for ((uuid, tag), intervals) in &self.entries {
            if intervals.is_empty() {
                continue;
            }
            if !first {
                f.write_str(",")?;
            }
            first = false;
            f.write_str(uuid)?;
            if !tag.is_empty() {
                write!(f, ":{tag}")?;
            }
            for &(a, b) in intervals {
                if a == b {
                    write!(f, ":{a}")?;
                } else {
                    write!(f, ":{a}-{b}")?;
                }
            }
        }
        Ok(())
    }
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn parse_interval(s: &str) -> Option<(u64, u64)> {
    match s.split_once('-') {
        Some((a, b)) => {
            let start = a.parse::<u64>().ok()?;
            let end = b.parse::<u64>().ok()?;
            (start > 0 && start <= end).then_some((start, end))
        }
        None => {
            let n = s.parse::<u64>().ok()?;
            (n > 0).then_some((n, n))
        }
    }
}

fn normalize_intervals(list: &mut Vec<(u64, u64)>) {
    if list.len() <= 1 {
        return;
    }
    list.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(list.len());
    for (a, b) in list.drain(..) {
        if let Some(last) = merged.last_mut()
            && a <= last.1.saturating_add(1)
        {
            if b > last.1 {
                last.1 = b;
            }
            continue;
        }
        merged.push((a, b));
    }
    *list = merged;
}

fn subtract_intervals(mine: &[(u64, u64)], theirs: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut j = 0;
    for &(mut a, b) in mine {
        while j < theirs.len() && theirs[j].1 < a {
            j += 1;
        }
        let mut k = j;
        while k < theirs.len() && theirs[k].0 <= b {
            let (ta, tb) = theirs[k];
            if ta > a {
                out.push((a, ta - 1));
            }
            if tb >= b {
                a = b.saturating_add(1);
                break;
            }
            a = tb.saturating_add(1);
            k += 1;
        }
        if a <= b {
            out.push((a, b));
        }
    }
    out
}

/// Formats 16 binary UUID bytes as lowercase `8-4-4-4-12`.
pub fn format_uuid(bytes: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

/// Parses a `PREVIOUS_GTIDS_LOG_EVENT` payload (after the 19-byte header)
/// into a [`GtidSet`].
fn decode_previous_gtids(buf: &[u8]) -> Option<GtidSet> {
    if buf.len() < 8 {
        return None;
    }
    let n_sids = u64::from_le_bytes(buf[0..8].try_into().ok()?);
    if n_sids > 65_536 {
        return None;
    }
    let mut pos = 8usize;
    let mut set = GtidSet::default();
    for _ in 0..n_sids {
        if pos + 24 > buf.len() {
            return None;
        }
        let uuid_bytes: [u8; 16] = buf[pos..pos + 16].try_into().ok()?;
        let uuid = format_uuid(&uuid_bytes);
        pos += 16;
        let n_intervals = u64::from_le_bytes(buf[pos..pos + 8].try_into().ok()?);
        if n_intervals > 1_048_576 {
            return None;
        }
        pos += 8;
        for _ in 0..n_intervals {
            if pos + 16 > buf.len() {
                return None;
            }
            let start = u64::from_le_bytes(buf[pos..pos + 8].try_into().ok()?);
            // End in PREVIOUS_GTIDS_LOG_EVENT is exclusive: [start, end).
            let end_excl = u64::from_le_bytes(buf[pos + 8..pos + 16].try_into().ok()?);
            pos += 16;
            if end_excl > start && start > 0 {
                set.add_range(&uuid, "", start, end_excl - 1);
            }
        }
    }
    Some(set)
}

/// Scans a single MySQL binary log or relay log file for its
/// `PREVIOUS_GTIDS_LOG_EVENT` (if any) and every `GTID_LOG_EVENT`, seeking
/// directly past all other events. Returns `(saw_previous_gtids, gtids)`.
pub fn scan_binlog(path: &Path) -> Result<(bool, GtidSet), String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if file_len < 4 {
        return Ok((false, GtidSet::default()));
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if magic != BINLOG_MAGIC {
        return Err(format!("{}: not a MySQL binary log", path.display()));
    }

    let mut pos: u64 = 4;
    let mut saw_prev = false;
    let mut set = GtidSet::default();
    let mut hdr = [0u8; EVENT_HEADER_LEN];

    while pos + EVENT_HEADER_LEN as u64 <= file_len {
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let event_type = hdr[4];
        let event_len = u32::from_le_bytes([hdr[9], hdr[10], hdr[11], hdr[12]]) as u64;
        if event_len < EVENT_HEADER_LEN as u64 || pos + event_len > file_len {
            // Truncated event at tail of a crashed server's log: stop here.
            break;
        }
        let payload_len = (event_len - EVENT_HEADER_LEN as u64) as usize;
        match event_type {
            PREVIOUS_GTIDS_LOG_EVENT if payload_len <= 16 * 1024 * 1024 => {
                let mut payload = vec![0u8; payload_len];
                if file.read_exact(&mut payload).is_ok()
                    && let Some(prev) = decode_previous_gtids(&payload)
                {
                    set = set.union(&prev);
                    saw_prev = true;
                }
            }
            GTID_LOG_EVENT if payload_len >= 25 => {
                // 1 byte gtid_flags + 16 bytes SID + 8 bytes GNO.
                let mut fixed = [0u8; 25];
                if file.read_exact(&mut fixed).is_ok() {
                    let uuid_bytes: [u8; 16] = fixed[1..17].try_into().expect("16 bytes");
                    let gno = u64::from_le_bytes(fixed[17..25].try_into().expect("8 bytes"));
                    if gno > 0 {
                        set.add_one(&format_uuid(&uuid_bytes), gno);
                    }
                }
            }
            _ => {}
        }
        pos += event_len;
    }

    Ok((saw_prev, set))
}

/// Lists the binary log or relay log paths named in a MySQL `.index` file,
/// resolving relative paths against `datadir`.
pub fn index_files(datadir: &Path, index_name: &str) -> Vec<PathBuf> {
    let index = datadir.join(index_name);
    let Ok(text) = std::fs::read_to_string(&index) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let p = Path::new(l);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                datadir.join(l.strip_prefix("./").unwrap_or(l))
            }
        })
        .collect()
}

/// Reads the server's `gtid_executed` offline from its binary log index
/// (`legion-bin.index`). Walks backward from the newest file until it finds
/// one with a `PREVIOUS_GTIDS_LOG_EVENT` (usually the very last file) and
/// unions every `GTID_LOG_EVENT` from there forward.
pub fn offline_binlog_gtids(datadir: &Path, index_name: &str) -> Result<Option<GtidSet>, String> {
    let files = index_files(datadir, index_name);
    if files.is_empty() {
        return Ok(None);
    }
    let mut combined = GtidSet::default();
    let mut found_any = false;
    for path in files.iter().rev() {
        if !path.is_file() {
            continue;
        }
        let (saw_prev, set) = scan_binlog(path)?;
        combined = combined.union(&set);
        found_any = true;
        if saw_prev {
            break;
        }
    }
    Ok(found_any.then_some(combined))
}

/// Reads any received-but-not-yet-applied GTIDs from relay log files listed
/// in `index_name` (e.g. `legion-relay-bin.index`).
pub fn offline_relay_gtids(datadir: &Path, index_name: &str) -> GtidSet {
    let mut combined = GtidSet::default();
    for path in index_files(datadir, index_name) {
        if path.is_file()
            && let Ok((_, set)) = scan_binlog(&path)
        {
            combined = combined.union(&set);
        }
    }
    combined
}

/// Reads `server-uuid` from MySQL's `auto.cnf`, if present.
pub fn auto_cnf_uuid(datadir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(datadir.join("auto.cnf")).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("server-uuid")
        {
            let v = v.trim();
            if is_uuid(v) {
                return Some(v.to_ascii_lowercase());
            }
        }
    }
    None
}
