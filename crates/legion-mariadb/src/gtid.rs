//! Native MariaDB GTID (`domain_id-server_id-seq_no`) parsing, state math,
//! divergence checks, and offline binary/relay log GTID scanning.
//!
//! MariaDB binary log v4 event types used for offline scanning:
//! - `GTID_EVENT = 162`: payload starts with `u64 seq_no` (LE), `u32 domain_id`
//!   (LE), with `u32 server_id` (LE) in the 19-byte event header (`bytes[5..9]`).
//! - `GTID_LIST_EVENT = 163`: payload starts with `u32 flags_and_count` (LE;
//!   low 28 bits = count), followed by `count` records of
//!   `(u32 domain_id, u32 server_id, u64 seq_no)` (all LE).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Magic header of a MariaDB / MySQL binary log file (`0xfe 'b' 'i' 'n'`).
const BINLOG_MAGIC: [u8; 4] = [0xfe, b'b', b'i', b'n'];
/// Standard v4 binlog event header length.
const EVENT_HEADER_LEN: usize = 19;
/// MariaDB `GTID_EVENT` type code.
const GTID_EVENT: u8 = 162;
/// MariaDB `GTID_LIST_EVENT` type code.
const GTID_LIST_EVENT: u8 = 163;

/// One MariaDB GTID (`domain_id-server_id-seq_no`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Gtid {
    pub domain_id: u32,
    pub server_id: u32,
    pub seq_no: u64,
}

impl fmt::Display for Gtid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}-{}", self.domain_id, self.server_id, self.seq_no)
    }
}

/// Parses a single MariaDB GTID token like `0-1-42`.
pub fn parse_gtid(token: &str) -> Result<Gtid, String> {
    let t = token.trim();
    let mut parts = t.split('-');
    let d = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| format!("bad MariaDB GTID {t:?}: invalid domain_id"))?;
    let s = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| format!("bad MariaDB GTID {t:?}: invalid server_id"))?;
    let n = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| format!("bad MariaDB GTID {t:?}: invalid seq_no"))?;
    if parts.next().is_some() {
        return Err(format!("bad MariaDB GTID {t:?}: extra fields"));
    }
    Ok(Gtid {
        domain_id: d,
        server_id: s,
        seq_no: n,
    })
}

/// MariaDB GTID state tracking the maximum `seq_no` per `(domain_id, server_id)`.
///
/// Mirrors MariaDB's `@@global.gtid_binlog_state`, and can also represent
/// `gtid_current_pos`, `gtid_slave_pos`, `Gtid_IO_Pos`, or `Gtid_list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GtidState {
    entries: BTreeMap<(u32, u32), u64>,
}

impl GtidState {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut state = Self::default();
        let trimmed = text.trim().trim_start_matches('[').trim_end_matches(']');
        if trimmed.is_empty() {
            return Ok(state);
        }
        for raw in trimmed.split(',') {
            let tok = raw.trim();
            if tok.is_empty() {
                continue;
            }
            let g = parse_gtid(tok)?;
            state.insert(g);
        }
        Ok(state)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn insert(&mut self, g: Gtid) {
        if g.seq_no == 0 {
            return;
        }
        let slot = self.entries.entry((g.domain_id, g.server_id)).or_insert(0);
        if g.seq_no > *slot {
            *slot = g.seq_no;
        }
    }

    pub fn union_with(&mut self, other: &GtidState) {
        for (&(d, s), &seq) in &other.entries {
            self.insert(Gtid {
                domain_id: d,
                server_id: s,
                seq_no: seq,
            });
        }
    }

    /// Maximum `(seq_no, server_id)` per `domain_id` — the canonical
    /// per-domain position (`gtid_current_pos` / `gtid_slave_pos`).
    pub fn per_domain(&self) -> BTreeMap<u32, Gtid> {
        let mut out: BTreeMap<u32, Gtid> = BTreeMap::new();
        for (&(d, s), &seq) in &self.entries {
            let g = Gtid {
                domain_id: d,
                server_id: s,
                seq_no: seq,
            };
            out.entry(d)
                .and_modify(|cur| {
                    if g.seq_no > cur.seq_no
                        || (g.seq_no == cur.seq_no && g.server_id > cur.server_id)
                    {
                        *cur = g;
                    }
                })
                .or_insert(g);
        }
        out
    }

    /// Canonical single-GTID-per-domain string (suitable for `gtid_slave_pos`
    /// or `MASTER_GTID_WAIT`).
    pub fn position_string(&self) -> String {
        self.per_domain()
            .into_values()
            .map(|g| g.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Monotonic transaction offset: sum of highest `seq_no` across all
    /// domains. Within a domain, MariaDB's `seq_no` increases strictly across
    /// failovers, so a replica's offset is always `<=` its primary's.
    pub fn offset(&self) -> u64 {
        self.per_domain()
            .into_values()
            .fold(0u64, |acc, g| acc.saturating_add(g.seq_no))
    }

    /// Returns any local GTIDs that are NOT contained in `primary_state`
    /// (errant transactions written locally that never reached `primary_state`).
    pub fn errant_against(&self, primary_state: &GtidState) -> Vec<Gtid> {
        let mut errant = Vec::new();
        for (&(d, s), &local_seq) in &self.entries {
            let primary_seq = primary_state.entries.get(&(d, s)).copied().unwrap_or(0);
            if local_seq > primary_seq {
                errant.push(Gtid {
                    domain_id: d,
                    server_id: s,
                    seq_no: local_seq,
                });
            }
        }
        errant
    }

    /// True if `g` is already covered by this state (a transaction with
    /// `seq_no <=` the highest recorded `seq_no` in `g.domain_id`).
    pub fn covers(&self, g: Gtid) -> bool {
        self.entries
            .iter()
            .any(|(&(d, _), &seq)| d == g.domain_id && seq >= g.seq_no)
    }

    /// Returns any domains where the primary already purged transactions
    /// (`primary_purged`) past this replica's local position.
    pub fn missing_purged(&self, primary_purged: &GtidState) -> Vec<Gtid> {
        let local_domains = self.per_domain();
        let mut missing = Vec::new();
        for (d, purged_g) in primary_purged.per_domain() {
            let local_seq = local_domains.get(&d).map_or(0, |g| g.seq_no);
            if local_seq < purged_g.seq_no {
                missing.push(purged_g);
            }
        }
        missing
    }
}

impl fmt::Display for GtidState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (&(d, s), &seq) in &self.entries {
            if !first {
                f.write_str(",")?;
            }
            first = false;
            write!(f, "{d}-{s}-{seq}")?;
        }
        Ok(())
    }
}

/// Reads a MariaDB binlog/relay-log index file and returns the referenced log
/// file paths in chronological order.
pub fn index_files(datadir: &Path, index_name: &str) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(datadir.join(index_name)) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            let p = Path::new(line);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                datadir.join(p)
            }
        })
        .collect()
}

/// Scans a single MariaDB binary or relay log file for `GTID_LIST_EVENT` (163)
/// and `GTID_EVENT` (162) records, adding every observed GTID into `state`.
/// Truncated trailing events (e.g. after a hard crash) are ignored safely.
pub fn scan_log_file(path: &Path, state: &mut GtidState) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() || magic != BINLOG_MAGIC {
        return Ok(());
    }

    let file_len = f.metadata().map_or(0, |m| m.len());
    let mut pos: u64 = 4;
    let mut hdr = [0u8; EVENT_HEADER_LEN];

    while pos + EVENT_HEADER_LEN as u64 <= file_len {
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut hdr).is_err() {
            break;
        }
        let event_type = hdr[4];
        let server_id = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]);
        let event_size = u32::from_le_bytes([hdr[9], hdr[10], hdr[11], hdr[12]]) as u64;
        if event_size < EVENT_HEADER_LEN as u64 || pos + event_size > file_len {
            break;
        }
        let payload_len = (event_size - EVENT_HEADER_LEN as u64) as usize;

        match event_type {
            GTID_EVENT if payload_len >= 12 => {
                let mut buf = [0u8; 12];
                if f.read_exact(&mut buf).is_ok() {
                    let seq_no = u64::from_le_bytes([
                        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
                    ]);
                    let domain_id = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                    state.insert(Gtid {
                        domain_id,
                        server_id,
                        seq_no,
                    });
                }
            }
            GTID_LIST_EVENT if payload_len >= 4 => {
                let mut count_buf = [0u8; 4];
                if f.read_exact(&mut count_buf).is_ok() {
                    let count = (u32::from_le_bytes(count_buf) & 0x0fff_ffff) as usize;
                    let max_entries = (payload_len - 4) / 16;
                    let n = count.min(max_entries);
                    let mut rec = [0u8; 16];
                    for _ in 0..n {
                        if f.read_exact(&mut rec).is_err() {
                            break;
                        }
                        let domain_id = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
                        let sid = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
                        let seq_no = u64::from_le_bytes([
                            rec[8], rec[9], rec[10], rec[11], rec[12], rec[13], rec[14], rec[15],
                        ]);
                        state.insert(Gtid {
                            domain_id,
                            server_id: sid,
                            seq_no,
                        });
                    }
                }
            }
            _ => {}
        }
        pos += event_size;
    }
    Ok(())
}

/// Scans all files listed in `index_name` inside `datadir` for MariaDB GTIDs.
pub fn offline_log_gtids(datadir: &Path, index_name: &str) -> GtidState {
    let mut state = GtidState::default();
    for path in index_files(datadir, index_name) {
        let _ = scan_log_file(&path, &mut state);
    }
    state
}
