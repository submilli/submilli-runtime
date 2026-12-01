//! Validate resource-bearing framing before gix allocates from remote
//! declarations. Responses are read as streams from where they were spooled to
//! disk, so a pack larger than memory can be checked holding one entry's
//! header and a small inflation buffer.
use super::meter::Meter;
use gix::odb::pack::data::entry::Header;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};

/// What a response may make gix hold in memory.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// References an advertisement may list, and objects a pack may hold:
    /// gix keeps a record of each.
    pub max_records: usize,
    /// The largest object, inflated.
    pub max_object_bytes: u64,
    /// The most a chain of deltas may inflate to, summed along the chain:
    /// gix's index-pack holds every base on the path to the object it is
    /// resolving.
    pub max_chain_bytes: u64,
}

/// Progress, acknowledgements and other records that carry no pack data and
/// are dropped as they are read.
const MAX_CONTROL_RECORDS: usize = 1_000_000;

/// Maximum status bytes buffered for a `POST /git-receive-pack` `report-status`
/// response. `Repository.push` updates a single branch, so legitimate status
/// output is tiny while bounding this protects `gix-protocol::push::send_pack`
/// from buffering an adversarial multi-megabyte status reply in memory.
const MAX_RECEIVE_PACK_STATUS_BYTES: u64 = 1024 * 1024;

/// Buffer size used for pack stream reading and zlib inflation.
const PACK_IO_BUFFER_BYTES: usize = 64 * 1024;

/// Checks a `POST /git-upload-pack` response read from `body`. `local` says
/// whether the repository already has an object: a delta in the pack may name
/// one as its base. Each entry's work is counted on `meter` as it goes: this
/// check's share before the entry is inflated, so the fuel ceiling can stop the
/// check part way; gix's once it inflates as declared; a delta's result once
/// its chain is within limits. A fetch that fails later still pays for what it
/// did.
pub(super) fn validate_upload_pack_response<R: BufRead + Seek>(
    body: &mut R,
    limits: Limits,
    local: &dyn Fn(&gix::oid) -> bool,
    meter: &Meter,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let start_pos = body.stream_position()?;
    let mut start = [0u8; 4];
    let read = read_up_to(body, &mut start)?;
    if read == 0 {
        return Ok(());
    }
    let mut inflater = Inflater::new();
    let is_raw_pack = read == 4 && &start == b"PACK";
    let unresolved_named_bases = if is_raw_pack {
        let mut pack = Counting::new(io::Cursor::new(start).chain(&mut *body));
        let unresolved = validate_pack(&mut pack, limits, local, meter, cancelled, &mut inflater)?;
        if !pack.fill_buf()?.is_empty() {
            return Err(invalid("incomplete pack checksum or trailing pack data"));
        }
        unresolved
    } else {
        let mut sideband = Sideband::new(
            io::Cursor::new(start[..read].to_vec()).chain(&mut *body),
            cancelled,
        );
        // The pack starts with the first sideband data; records before it must be
        // negotiation lines.
        let mut pack = Counting::new(io::BufReader::with_capacity(
            PACK_IO_BUFFER_BYTES,
            &mut sideband,
        ));
        if pack.fill_buf()?.is_empty() {
            return Ok(());
        }
        let unresolved = validate_pack(&mut pack, limits, local, meter, cancelled, &mut inflater)?;
        if !pack.fill_buf()?.is_empty() {
            return Err(invalid("incomplete pack checksum or trailing pack data"));
        }
        drop(pack);
        // The rest of the response may hold progress and a final flush only.
        let mut rest = [0u8; 1];
        if sideband.read(&mut rest)? != 0 {
            return Err(invalid("incomplete pack checksum or trailing pack data"));
        }
        unresolved
    };
    if !unresolved_named_bases.is_empty() {
        body.seek(io::SeekFrom::Start(start_pos))?;
        resolve_intra_pack_ref_deltas(
            body,
            is_raw_pack,
            &unresolved_named_bases,
            limits,
            meter,
            cancelled,
            &mut inflater,
        )?;
    }
    Ok(())
}

pub(super) fn validate_advertisement(
    body: &mut dyn BufRead,
    limits: Limits,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let mut records = 0;
    while let Some(payload) = packet(body)? {
        check_cancelled(cancelled)?;
        records += 1;
        if records > limits.max_records {
            return Err(invalid("protocol record limit exceeded"));
        }
        if payload.starts_with(b"version 2") {
            return Err(invalid("only Git protocol V0/V1 is supported"));
        }
    }
    Ok(())
}

/// Validates a `POST /git-receive-pack` response: V1 pkt-line framing matching
/// the negotiated sideband mode (`expect_sideband`), bounding outer record
/// counts (including empty channel-1 packets), inner `report-status` record
/// counts, and total status bytes that `gix-protocol::push::send_pack` will
/// retain in memory.
pub(super) fn validate_receive_pack_response(
    body: &mut dyn BufRead,
    expect_sideband: bool,
    limits: Limits,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let max_status_bytes = limits.max_object_bytes.min(MAX_RECEIVE_PACK_STATUS_BYTES);
    let mut data_records = 0usize;
    let mut status_bytes = 0u64;
    let mut outer_records = 0usize;
    let mut sideband_channel1 = Vec::new();
    while let Some(payload) = packet(body)? {
        check_cancelled(cancelled)?;
        outer_records += 1;
        if outer_records > MAX_CONTROL_RECORDS {
            return Err(invalid("protocol record limit exceeded"));
        }
        if payload.is_empty() {
            continue;
        }
        if expect_sideband {
            match payload.first() {
                Some(2 | 3) => {}
                Some(1) => {
                    let chunk = &payload[1..];
                    status_bytes = status_bytes.saturating_add(chunk.len() as u64);
                    if status_bytes > max_status_bytes {
                        return Err(super::storage::memory_limit_io("receive-pack response"));
                    }
                    sideband_channel1.extend_from_slice(chunk);
                }
                _ => return Err(invalid("unexpected receive-pack response record")),
            }
        } else if receive_pack_status_line(&payload) {
            data_records += 1;
            if data_records > limits.max_records {
                return Err(invalid("protocol record limit exceeded"));
            }
            status_bytes = status_bytes.saturating_add(payload.len() as u64);
            if status_bytes > max_status_bytes {
                return Err(super::storage::memory_limit_io("receive-pack response"));
            }
        } else {
            return Err(invalid("unexpected receive-pack response record"));
        }
    }
    if expect_sideband && !sideband_channel1.is_empty() {
        let mut inner = io::Cursor::new(sideband_channel1);
        let mut inner_records = 0usize;
        let mut inner_flushes = 0usize;
        while let Some(payload) = packet(&mut inner)? {
            check_cancelled(cancelled)?;
            if payload.is_empty() {
                inner_flushes += 1;
                if inner_flushes > MAX_CONTROL_RECORDS {
                    return Err(invalid("protocol record limit exceeded"));
                }
                continue;
            }
            if !receive_pack_status_line(&payload) {
                return Err(invalid("unexpected receive-pack status line"));
            }
            inner_records += 1;
            if inner_records > limits.max_records {
                return Err(invalid("protocol record limit exceeded"));
            }
        }
    }
    Ok(())
}

/// Normalizes a V1 `POST /git-upload-pack` negotiation header (before the first
/// `0000` flush) for shallow/deepen fetches:
/// 1. Orders lines into the Git V1 pack-protocol grammar: `want*`, then
///    `shallow*`, then `deepen*`, then any remaining lines (`gix-protocol`'s
///    `prepare_v1` only swaps the first `want` into slot 0, leaving `shallow` /
///    `deepen` ahead of subsequent `want` lines when fetching multiple refs).
/// 2. Removes the `deepen-relative` capability token from the first `want` line
///    (`gix-protocol`'s V1 `default_features` echoes `deepen-relative` even for
///    absolute `Shallow::DepthAtRemote`, which makes `git upload-pack` interpret
///    `deepen N` relative to existing shallow boundaries instead of remote tips).
pub(super) fn normalize_v1_upload_pack_request(body: &mut Vec<u8>) -> io::Result<()> {
    let mut rest = body.as_slice();
    let mut first_want: Option<(&[u8], &[u8])> = None;
    let mut extra_wants: Vec<&[u8]> = Vec::new();
    let mut shallows: Vec<&[u8]> = Vec::new();
    let mut deepens: Vec<&[u8]> = Vec::new();
    let mut others: Vec<&[u8]> = Vec::new();
    let mut max_section = 0u8;
    let mut already_ordered = true;
    loop {
        let Some((raw, payload, next)) = next_v1_pkt_line(rest) else {
            return Ok(());
        };
        rest = next;
        if payload.is_empty() {
            break;
        }
        let section = if payload.starts_with(b"want ") {
            if first_want.is_none() {
                first_want = Some((raw, payload));
            } else {
                extra_wants.push(raw);
            }
            0
        } else if payload.starts_with(b"shallow ") {
            shallows.push(raw);
            1
        } else if payload.starts_with(b"deepen") {
            deepens.push(raw);
            2
        } else {
            others.push(raw);
            3
        };
        if section < max_section {
            already_ordered = false;
        } else {
            max_section = section;
        }
    }
    if shallows.is_empty() && deepens.is_empty() {
        return Ok(());
    }
    let has_deepen_relative =
        first_want.is_some_and(|(_, payload)| has_v1_want_capability(payload, b"deepen-relative"));
    if already_ordered && !has_deepen_relative {
        return Ok(());
    }
    let header_end = body.len().saturating_sub(rest.len());
    let mut rebuilt = Vec::new();
    rebuilt
        .try_reserve_exact(header_end)
        .map_err(|_| super::storage::memory_limit_io("upload-pack request"))?;
    if let Some((raw, payload)) = first_want {
        if has_deepen_relative {
            let stripped = strip_v1_want_capability(payload, b"deepen-relative");
            let Some(pkt_len) = stripped.len().checked_add(4) else {
                return Ok(());
            };
            if pkt_len > 65_520 {
                return Ok(());
            }
            rebuilt.extend_from_slice(&hex_pkt_len(pkt_len));
            rebuilt.extend_from_slice(&stripped);
        } else {
            rebuilt.extend_from_slice(raw);
        }
    }
    for slice in extra_wants
        .into_iter()
        .chain(shallows)
        .chain(deepens)
        .chain(others)
    {
        rebuilt.extend_from_slice(slice);
    }
    rebuilt.extend_from_slice(b"0000");
    body.splice(..header_end, rebuilt);
    Ok(())
}

/// Steps one V1 pkt-line from `input` without allocating, returning
/// `(raw_pkt_line, payload, remaining)`. A flush packet (`0000`) returns an
/// empty payload.
fn next_v1_pkt_line(input: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let prefix = input.get(..4)?;
    let length = prefix.iter().try_fold(0usize, |acc, &byte| {
        let digit = (byte as char).to_digit(16)?;
        Some(acc * 16 + digit as usize)
    })?;
    if length == 0 {
        let (raw, rest) = input.split_at(4);
        return Some((raw, &[], rest));
    }
    if !(5..=65_520).contains(&length) || input.len() < length {
        return None;
    }
    let (raw, rest) = input.split_at(length);
    Some((raw, &raw[4..], rest))
}

fn hex_pkt_len(len: usize) -> [u8; 4] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    [
        HEX[(len >> 12) & 0xf],
        HEX[(len >> 8) & 0xf],
        HEX[(len >> 4) & 0xf],
        HEX[len & 0xf],
    ]
}

fn has_v1_want_capability(payload: &[u8], capability: &[u8]) -> bool {
    let body = payload.strip_suffix(b"\n").unwrap_or(payload);
    body.split(|&b| b == b' ')
        .skip(2)
        .any(|cap| cap == capability)
}

/// Removes a single space-delimited capability token from a V1 first `want`
/// line (`want <oid> <cap1> <cap2>...\n`), preserving trailing newline.
fn strip_v1_want_capability(payload: &[u8], capability: &[u8]) -> Vec<u8> {
    let (body, had_lf) = match payload.strip_suffix(b"\n") {
        Some(stripped) => (stripped, true),
        None => (payload, false),
    };
    let mut parts = body.split(|&b| b == b' ');
    let Some(want) = parts.next() else {
        return payload.to_vec();
    };
    let Some(oid) = parts.next() else {
        return payload.to_vec();
    };
    let mut out = Vec::with_capacity(payload.len());
    out.extend_from_slice(want);
    out.push(b' ');
    out.extend_from_slice(oid);
    for cap in parts {
        if cap != capability {
            out.push(b' ');
            out.extend_from_slice(cap);
        }
    }
    if had_lf {
        out.push(b'\n');
    }
    out
}

/// Inspects the first pkt-line of a `POST /git-receive-pack` request body to
/// determine whether the client requested `side-band-64k` or `side-band`.
pub(super) fn receive_pack_requested_sideband(request_body: &[u8]) -> bool {
    let Ok(Some(first_line)) = packet(&mut io::Cursor::new(request_body)) else {
        return false;
    };
    let Some(nul) = first_line.iter().position(|&b| b == 0) else {
        return false;
    };
    let caps = first_line[nul + 1..]
        .strip_suffix(b"\n")
        .unwrap_or(&first_line[nul + 1..]);
    caps.split(|&b| b == b' ')
        .any(|cap| cap == b"side-band-64k" || cap == b"side-band")
}

fn receive_pack_status_line(payload: &[u8]) -> bool {
    [b"unpack ".as_slice(), b"ok ", b"ng ", b"ERR "]
        .iter()
        .any(|prefix| payload.starts_with(prefix))
}

/// Reads one pkt-line: `Some(payload)`, an empty payload for a flush, or
/// `None` at the end of the stream.
fn packet(input: &mut dyn BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0u8; 4];
    match read_up_to(input, &mut prefix)? {
        0 => return Ok(None),
        4 => {}
        _ => return Err(invalid("incomplete packet header")),
    }
    let length = prefix.iter().try_fold(0usize, |length, byte| {
        let digit = (*byte as char)
            .to_digit(16)
            .ok_or_else(|| invalid("invalid packet header"))?;
        Ok::<_, io::Error>(length * 16 + digit as usize)
    })?;
    if length == 0 {
        return Ok(Some(Vec::new()));
    }
    // V1 only uses flush and data packets; V2 delimiters are deliberately refused.
    if !(5..=65_520).contains(&length) {
        return Err(invalid("invalid V1 packet length"));
    }
    let mut payload = vec![0u8; length - 4];
    input
        .read_exact(&mut payload)
        .map_err(|_| invalid("incomplete packet"))?;
    Ok(Some(payload))
}

fn read_up_to(input: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut read = 0;
    while read < buf.len() {
        match input.read(&mut buf[read..])? {
            0 => break,
            n => read += n,
        }
    }
    Ok(read)
}

fn control_line(payload: &[u8]) -> bool {
    payload == b"NAK\n"
        || [b"ACK ".as_slice(), b"shallow ", b"unshallow ", b"ERR "]
            .iter()
            .any(|prefix| payload.starts_with(prefix))
}

/// The pack data of a sideband response: the payloads of channel 1, in order,
/// with every other record checked and dropped.
struct Sideband<'a, R> {
    inner: R,
    pending: Vec<u8>,
    position: usize,
    started: bool,
    ended: bool,
    records: usize,
    cancelled: &'a AtomicBool,
}

impl<'a, R> Sideband<'a, R> {
    fn new(inner: R, cancelled: &'a AtomicBool) -> Self {
        Self {
            inner,
            pending: Vec::new(),
            position: 0,
            started: false,
            ended: false,
            records: 0,
            cancelled,
        }
    }
}

impl<R: BufRead> Read for Sideband<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.position == self.pending.len() {
            if self.ended {
                return Ok(0);
            }
            check_cancelled(self.cancelled)?;
            let Some(payload) = packet(&mut self.inner)? else {
                self.ended = true;
                return Ok(0);
            };
            match payload.first() {
                None => {}
                Some(1) => {
                    self.started = true;
                    self.pending = payload;
                    self.position = 1;
                    continue;
                }
                Some(2 | 3) => {}
                _ if control_line(&payload) && !self.started => {}
                _ => return Err(invalid("unexpected upload-pack response record")),
            }
            self.records += 1;
            if self.records > MAX_CONTROL_RECORDS {
                return Err(invalid("protocol record limit exceeded"));
            }
        }
        let available = &self.pending[self.position..];
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.position += n;
        Ok(n)
    }
}

/// A reader that knows how many bytes have been consumed from it.
struct Counting<R> {
    inner: R,
    consumed: u64,
}

impl<R> Counting<R> {
    fn new(inner: R) -> Self {
        Self { inner, consumed: 0 }
    }
}

impl<R: BufRead> Read for Counting<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        self.consumed += n as u64;
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Counting<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }
    fn consume(&mut self, amount: usize) {
        self.consumed += amount as u64;
        self.inner.consume(amount);
    }
}

/// Checks a pack read from `pack`: its header and object count, each entry's
/// declared size against what it inflates to, and the memory each delta chain
/// needs once gix resolves it.
///
/// A chain's memory is followed through offset deltas, which name an earlier
/// entry. A reference delta names its base by id. Git sends offset deltas
/// within a pack to a client that asks, as gix does, so a reference delta's
/// base is almost always already in the local repository (`local(base)`). Whole
/// objects are therefore not SHA-1 hashed on the primary pass; any reference
/// delta whose base is not in `local` is returned so the caller can hash whole
/// objects in a fallback pass.
fn validate_pack<R: BufRead>(
    pack: &mut Counting<R>,
    limits: Limits,
    local: &dyn Fn(&gix::oid) -> bool,
    meter: &Meter,
    cancelled: &AtomicBool,
    inflater: &mut Inflater,
) -> io::Result<Vec<(gix::ObjectId, u64)>> {
    let mut signature = [0u8; 4];
    let mut version = [0u8; 4];
    let mut count = [0u8; 4];
    for field in [&mut signature, &mut version, &mut count] {
        pack.read_exact(field)
            .map_err(|_| invalid("incomplete pack header"))?;
    }
    if &signature != b"PACK" {
        return Err(invalid("invalid pack signature"));
    }
    let version = u32::from_be_bytes(version);
    let count = u32::from_be_bytes(count);
    if version != 2 {
        return Err(invalid("unsupported pack version"));
    }
    if count as u64 > limits.max_records as u64 {
        return Err(super::storage::memory_limit_io("pack object count"));
    }
    // What each entry needs in memory once resolved, by its offset: itself,
    // plus every base on its chain.
    let mut chains: HashMap<u64, u64> = HashMap::with_capacity(count as usize);
    // Reference deltas whose base is not already in the local repository.
    let mut unresolved_named_bases = Vec::new();
    for _ in 0..count {
        check_cancelled(cancelled)?;
        let offset = pack.consumed;
        let entry = gix::odb::pack::data::Entry::from_read(pack, offset, 20)
            .map_err(|_| invalid("invalid pack object header"))?;
        if entry.decompressed_size > limits.max_object_bytes {
            return Err(super::storage::memory_limit_io("pack object size"));
        }
        let is_whole = matches!(
            entry.header,
            Header::Commit | Header::Tree | Header::Blob | Header::Tag
        );
        // Inflated here and again by gix, and hashed once by gix: this check's
        // inflate share is charged before the work so the ceiling can stop it;
        // gix's inflate and hash share once the entry inflates as declared.
        let raw = entry.decompressed_size;
        let hashed = if is_whole { raw } else { 0 };
        meter.parse(raw);
        let inflated = inflater.inflate_entry(pack, raw, None, cancelled)?;
        meter.parse(raw);
        meter.hash(hashed);
        let prefix = inflated.prefix;
        // What the entry needs once resolved, with its bases, and the size of
        // the object a delta describes, which gix builds and hashes.
        let (chain, result, local_ref_base) = match entry.header {
            Header::OfsDelta { base_distance } => {
                let base = offset
                    .checked_sub(base_distance)
                    .filter(|_| base_distance > 0)
                    .and_then(|base| chains.get(&base))
                    .copied()
                    .ok_or_else(|| invalid("pack delta base is not an earlier object"))?;
                let mut prefix = prefix.as_slice();
                delta_size(&mut prefix)?;
                let result = delta_size(&mut prefix)?;
                (
                    base.saturating_add(raw).saturating_add(result),
                    result,
                    None,
                )
            }
            Header::RefDelta { base_id } => {
                // A whole object, here or in the repository. Its size as the
                // delta declares it for now; a base in the pack is checked
                // again below at its own size.
                let mut prefix = prefix.as_slice();
                let base = delta_size(&mut prefix)?;
                let result = delta_size(&mut prefix)?;
                let added = raw.saturating_add(result);
                let local_base = if local(&base_id) {
                    Some(base)
                } else {
                    unresolved_named_bases.push((base_id, added));
                    None
                };
                (base.saturating_add(added), result, local_base)
            }
            _ => (raw, 0, None),
        };
        if chain > limits.max_chain_bytes {
            return Err(super::storage::memory_limit_io("pack delta chain"));
        }
        // Charged once the chain's check has bounded what the delta declares.
        meter.parse(result);
        meter.hash(result);
        if let Some(declared) = local_ref_base {
            // gix reads the base from the repository to resolve the delta,
            // and writes and hashes it to complete the thin pack: at the
            // size the delta declares, within its chain's limit.
            meter.parse(declared);
            meter.hash(declared);
        }
        chains.insert(offset, chain);
    }
    let mut checksum = [0u8; 20];
    pack.read_exact(&mut checksum)
        .map_err(|_| invalid("incomplete pack checksum or trailing pack data"))?;
    Ok(unresolved_named_bases)
}

/// Fallback pass run only when a pack contains `RefDelta` entries whose base
/// is not in the local repository (rare when `ofs-delta` is negotiated).
/// Re-reads the pack to hash whole objects and verify each unresolved base.
fn resolve_intra_pack_ref_deltas<R: BufRead>(
    body: &mut R,
    is_raw_pack: bool,
    unresolved: &[(gix::ObjectId, u64)],
    limits: Limits,
    meter: &Meter,
    cancelled: &AtomicBool,
    inflater: &mut Inflater,
) -> io::Result<()> {
    let wanted: HashSet<gix::ObjectId> = unresolved.iter().map(|(id, _)| *id).collect();
    let whole = if is_raw_pack {
        let mut pack = Counting::new(body);
        hash_wanted_whole_objects(&mut pack, &wanted, meter, cancelled, inflater)?
    } else {
        let mut sideband = Sideband::new(body, cancelled);
        let mut pack = Counting::new(io::BufReader::with_capacity(
            PACK_IO_BUFFER_BYTES,
            &mut sideband,
        ));
        hash_wanted_whole_objects(&mut pack, &wanted, meter, cancelled, inflater)?
    };
    for &(base, added) in unresolved {
        check_cancelled(cancelled)?;
        match whole.get(&base) {
            Some(size) if size.saturating_add(added) > limits.max_chain_bytes => {
                return Err(super::storage::memory_limit_io("pack delta chain"));
            }
            Some(_) => {}
            None => {
                return Err(invalid(
                    "a pack delta's base is neither a whole object in the pack nor in the \
                     repository",
                ));
            }
        }
    }
    Ok(())
}

fn hash_wanted_whole_objects<R: BufRead>(
    pack: &mut Counting<R>,
    wanted: &HashSet<gix::ObjectId>,
    meter: &Meter,
    cancelled: &AtomicBool,
    inflater: &mut Inflater,
) -> io::Result<HashMap<gix::ObjectId, u64>> {
    let mut header = [0u8; 12];
    pack.read_exact(&mut header)
        .map_err(|_| invalid("incomplete pack header"))?;
    let count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let mut whole = HashMap::new();
    for _ in 0..count {
        check_cancelled(cancelled)?;
        let offset = pack.consumed;
        let entry = gix::odb::pack::data::Entry::from_read(pack, offset, 20)
            .map_err(|_| invalid("invalid pack object header"))?;
        let kind = match entry.header {
            Header::Commit => Some(gix::objs::Kind::Commit),
            Header::Tree => Some(gix::objs::Kind::Tree),
            Header::Blob => Some(gix::objs::Kind::Blob),
            Header::Tag => Some(gix::objs::Kind::Tag),
            Header::OfsDelta { .. } | Header::RefDelta { .. } => None,
        };
        let raw = entry.decompressed_size;
        meter.parse(raw);
        if kind.is_some() {
            meter.hash(raw);
        }
        let inflated = inflater.inflate_entry(pack, raw, kind, cancelled)?;
        if let Some(id) = inflated.id
            && wanted.contains(&id)
        {
            whole.insert(id, raw);
        }
    }
    Ok(whole)
}

/// Reusable zlib decompressor and scratch buffer shared across all entries in a pack.
struct Inflater {
    decoder: flate2::Decompress,
    output: Vec<u8>,
}

impl Inflater {
    fn new() -> Self {
        Self {
            decoder: flate2::Decompress::new(true),
            output: vec![0u8; PACK_IO_BUFFER_BYTES],
        }
    }

    /// Inflates one entry from `input`, consuming exactly its compressed bytes;
    /// a whole object of `kind` is hashed as it inflates.
    fn inflate_entry(
        &mut self,
        input: &mut dyn BufRead,
        expected: u64,
        kind: Option<gix::objs::Kind>,
        cancelled: &AtomicBool,
    ) -> io::Result<Inflated> {
        self.decoder.reset(true);
        let mut prefix = Vec::with_capacity(20);
        let mut hasher = kind.map(|kind| {
            let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
            hasher.update(&gix::objs::encode::loose_header(kind, expected));
            hasher
        });
        loop {
            check_cancelled(cancelled)?;
            let available = input.fill_buf()?;
            if available.is_empty() {
                return Err(invalid("incomplete compressed pack object"));
            }
            let previous_in = self.decoder.total_in();
            let previous_out = self.decoder.total_out();
            let status = self
                .decoder
                .decompress(available, &mut self.output, flate2::FlushDecompress::None)
                .map_err(|_| invalid("invalid compressed pack object"))?;
            let consumed = usize::try_from(
                self.decoder
                    .total_in()
                    .checked_sub(previous_in)
                    .ok_or_else(|| invalid("invalid compressed offset"))?,
            )
            .map_err(|_| invalid("compressed size overflow"))?;
            if consumed > available.len() {
                return Err(invalid("invalid compressed input size"));
            }
            input.consume(consumed);
            if self.decoder.total_out() > expected {
                return Err(invalid("pack object exceeds declared inflated size"));
            }
            let written = usize::try_from(
                self.decoder
                    .total_out()
                    .checked_sub(previous_out)
                    .ok_or_else(|| invalid("invalid inflated offset"))?,
            )
            .map_err(|_| invalid("inflated size overflow"))?;
            let inflated = self
                .output
                .get(..written)
                .ok_or_else(|| invalid("invalid inflated output size"))?;
            let room = 20usize
                .checked_sub(prefix.len())
                .ok_or_else(|| invalid("invalid delta prefix length"))?;
            prefix.extend_from_slice(&inflated[..inflated.len().min(room)]);
            if let Some(hasher) = &mut hasher {
                hasher.update(inflated);
            }
            if status == flate2::Status::StreamEnd {
                if self.decoder.total_out() != expected {
                    return Err(invalid("pack object inflated size mismatch"));
                }
                let id = hasher
                    .map(gix::hash::Hasher::try_finalize)
                    .transpose()
                    .map_err(|_| invalid("pack object hash failed"))?;
                return Ok(Inflated { prefix, id });
            }
            if consumed == 0 && written == 0 {
                return Err(invalid("incomplete compressed pack object"));
            }
        }
    }
}

/// What inflating an entry learned.
struct Inflated {
    /// The first bytes it inflates to: a delta's size header.
    prefix: Vec<u8>,
    /// A whole object's id.
    id: Option<gix::ObjectId>,
}

fn delta_size(bytes: &mut &[u8]) -> io::Result<u64> {
    let mut size = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes
            .split_first()
            .ok_or_else(|| invalid("incomplete delta size"))?;
        *bytes = rest;
        let value = u64::from(byte & 0x7f);
        if value > u64::MAX >> shift {
            return Err(invalid("delta size overflow"));
        }
        size |= value << shift;
        if byte & 0x80 == 0 {
            return Ok(size);
        }
    }
    Err(invalid("delta size overflow"))
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(invalid("operation cancelled"));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("git: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(body: &[u8], advertisement: bool, budget: u64) -> io::Result<()> {
        let limits = Limits {
            max_records: (budget / 512).clamp(1, 10_000) as usize,
            max_object_bytes: budget,
            max_chain_bytes: budget,
        };
        let cancelled = AtomicBool::new(false);
        if advertisement {
            super::validate_advertisement(&mut io::Cursor::new(body), limits, &cancelled)
        } else {
            super::validate_upload_pack_response(
                &mut io::Cursor::new(body),
                limits,
                &|_| true,
                &Meter::default(),
                &cancelled,
            )
        }
    }

    const BUDGET: u64 = 1024 * 1024;

    fn pack(count: u32) -> Vec<u8> {
        [
            b"PACK".as_slice(),
            &2u32.to_be_bytes(),
            &count.to_be_bytes(),
        ]
        .concat()
    }

    fn packet_line(bytes: &[u8]) -> Vec<u8> {
        [format!("{:04x}", bytes.len() + 4).as_bytes(), bytes].concat()
    }

    fn sideband(bytes: &[u8]) -> Vec<u8> {
        packet_line(&[&[1], bytes].concat())
    }

    fn compressed_entry(header: gix::odb::pack::data::entry::Header, bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut entry = Vec::new();
        header.write_to(bytes.len() as u64, &mut entry).unwrap();
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        compressor.write_all(bytes).unwrap();
        entry.extend(compressor.finish().unwrap());
        entry
    }

    fn complete_pack(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = pack(entries.len() as u32);
        for entry in entries {
            bytes.extend(entry);
        }
        bytes.extend([0; 20]);
        bytes
    }

    #[test]
    fn bounds_the_memory_of_delta_chains() {
        use gix::odb::pack::data::entry::Header;
        // Each delta copies its whole 32 KiB base: a tiny instruction stream
        // whose chain inflates by 64 KiB more per link.
        let mut entries = vec![compressed_entry(Header::Blob, &vec![b'a'; 32_768])];
        let mut offsets = vec![12u64];
        for _ in 0..40 {
            let base = *offsets.last().unwrap();
            let offset = base + entries.last().unwrap().len() as u64;
            entries.push(compressed_entry(
                Header::OfsDelta {
                    base_distance: offset - base,
                },
                &[0x80, 0x80, 2, 0x80, 0x80, 2, 0xa0, 0x80],
            ));
            offsets.push(offset);
        }
        let body = complete_pack(&entries);
        assert!(body.len() < BUDGET as usize / 100);
        let error = validate(&body, false, BUDGET).unwrap_err();
        assert!(error.to_string().contains("delta chain"), "{error}");
        validate(&complete_pack(&entries[..3]), false, BUDGET).unwrap();
        assert!(validate(&sideband(&body), false, BUDGET).is_err());
    }

    #[test]
    fn a_reference_delta_names_a_whole_object_of_the_pack_or_of_the_repository() {
        use gix::odb::pack::data::entry::Header;
        let base = b"base contents".as_slice();
        let base_id =
            gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, base).unwrap();
        // Copies the whole 13-byte base.
        let delta = [13, 13, 0x90, 13];
        let limits = Limits {
            max_records: 16,
            max_object_bytes: BUDGET,
            max_chain_bytes: BUDGET,
        };
        let check = |body: &[u8], local: bool| {
            super::validate_upload_pack_response(
                &mut io::Cursor::new(body),
                limits,
                &|_| local,
                &Meter::default(),
                &AtomicBool::new(false),
            )
        };
        let in_pack = complete_pack(&[
            compressed_entry(Header::Blob, base),
            compressed_entry(Header::RefDelta { base_id }, &delta),
        ]);
        check(&in_pack, false).unwrap();
        // Sideband-wrapped intra-pack RefDelta also resolves through the fallback pass.
        check(&sideband(&in_pack), false).unwrap();
        // An intra-pack RefDelta whose actual whole-object base overflows max_chain_bytes is refused.
        let tight = Limits {
            max_records: 16,
            max_object_bytes: BUDGET,
            max_chain_bytes: 20,
        };
        let err = super::validate_upload_pack_response(
            &mut io::Cursor::new(&in_pack),
            tight,
            &|_| false,
            &Meter::default(),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.to_string().contains("delta chain"), "{err}");
        let thin = complete_pack(&[compressed_entry(Header::RefDelta { base_id }, &delta)]);
        check(&thin, true).unwrap();
        let error = check(&thin, false).unwrap_err();
        assert!(error.to_string().contains("neither"), "{error}");
    }

    #[test]
    fn counts_what_the_pack_inflates_to_not_what_it_takes() {
        use gix::odb::pack::data::entry::Header;
        let contents = [b'a'; 500_000];
        let pack = complete_pack(&[compressed_entry(Header::Blob, &contents)]);
        assert!(pack.len() < 2_000, "{}", pack.len());
        let meter = Meter::default();
        super::validate_upload_pack_response(
            &mut io::Cursor::new(&pack),
            Limits {
                max_records: 16,
                max_object_bytes: BUDGET,
                max_chain_bytes: BUDGET,
            },
            &|_| true,
            &meter,
            &AtomicBool::new(false),
        )
        .unwrap();
        let inflated = contents.len() as u64;
        assert_eq!(
            meter.fuel(),
            crate::runtime::fuel::PARSE.cost(2 * inflated)
                + crate::runtime::fuel::HASH.cost(inflated)
        );
    }

    #[test]
    fn a_delta_pays_for_the_object_it_describes() {
        use gix::odb::pack::data::entry::Header;
        // One 100 KB base, and fifty deltas that each copy all of it: a few
        // bytes each on the wire, 100 KB each for gix to build and hash.
        let base = 100_000u64;
        // Base size, result size (both 100,000 as varints), then one copy of
        // 100,000 bytes (three size bytes) from offset 0.
        let copy = [0xa0, 0x8d, 0x06, 0xa0, 0x8d, 0x06, 0xf0, 0xa0, 0x86, 0x01];
        let mut entries = vec![compressed_entry(Header::Blob, &[b'a'; 100_000])];
        let mut offsets = vec![12u64];
        for _ in 0..50 {
            let offset = offsets.last().unwrap() + entries.last().unwrap().len() as u64;
            entries.push(compressed_entry(
                Header::OfsDelta {
                    base_distance: offset - 12,
                },
                &copy,
            ));
            offsets.push(offset);
        }
        let pack = complete_pack(&entries);
        let meter = Meter::default();
        super::validate_upload_pack_response(
            &mut io::Cursor::new(&pack),
            Limits {
                max_records: 64,
                max_object_bytes: BUDGET,
                max_chain_bytes: BUDGET,
            },
            &|_| true,
            &meter,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(pack.len() < 2_000, "{}", pack.len());
        // The base is inflated twice and hashed once by gix; each delta's
        // instructions are inflated twice, and the object it describes is
        // built and hashed once.
        let delta = copy.len() as u64;
        assert_eq!(
            meter.fuel(),
            crate::runtime::fuel::PARSE.cost(2 * base + 50 * (2 * delta + base))
                + crate::runtime::fuel::HASH.cost(base + 50 * base)
        );
    }

    #[test]
    fn a_delta_declaring_too_much_is_refused_before_it_is_charged() {
        use gix::odb::pack::data::entry::Header;
        // A delta declaring a result of about 2 MiB, past the chain's limit.
        let declared = [0x01, 0x80, 0x80, 0x80, 0x01];
        // The delta's base is the blob just before it.
        let blob = compressed_entry(Header::Blob, b"x");
        let delta = compressed_entry(
            Header::OfsDelta {
                base_distance: blob.len() as u64,
            },
            &declared,
        );
        let pack = complete_pack(&[blob, delta]);
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let meter = Meter::new(
            crate::runtime::fuel::PARSE.cost(1_000) + crate::runtime::fuel::HASH.cost(1_000),
            Some(std::sync::Arc::clone(&cancelled)),
        );
        let error = super::validate_upload_pack_response(
            &mut io::Cursor::new(&pack),
            Limits {
                max_records: 16,
                max_object_bytes: BUDGET,
                max_chain_bytes: BUDGET,
            },
            &|_| true,
            &meter,
            &cancelled,
        )
        .unwrap_err();
        assert!(error.to_string().contains("delta chain"), "{error}");
        assert!(!meter.is_exhausted(), "{}", meter.fuel());
    }

    #[test]
    fn the_fuel_ceiling_stops_the_check_part_way() {
        use gix::odb::pack::data::entry::Header;
        let entry = compressed_entry(Header::Blob, &[b'a'; 100_000]);
        let pack = complete_pack(&vec![entry; 10]);
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        // Enough for about two entries of ten.
        let meter = Meter::new(
            crate::runtime::fuel::PARSE.cost(400_000) + crate::runtime::fuel::HASH.cost(400_000),
            Some(std::sync::Arc::clone(&cancelled)),
        );
        let error = super::validate_upload_pack_response(
            &mut io::Cursor::new(&pack),
            Limits {
                max_records: 16,
                max_object_bytes: BUDGET,
                max_chain_bytes: BUDGET,
            },
            &|_| true,
            &meter,
            &cancelled,
        )
        .unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
        assert!(meter.is_exhausted());
        // Stopped after about three entries' work, not all ten.
        assert!(
            meter.fuel()
                <= crate::runtime::fuel::PARSE.cost(600_000)
                    + crate::runtime::fuel::HASH.cost(600_000),
            "{}",
            meter.fuel()
        );
    }

    #[test]
    fn a_pack_larger_than_the_budget_passes_when_each_chain_fits() {
        use gix::odb::pack::data::entry::Header;
        let entry = compressed_entry(Header::Blob, &vec![0; 700_000]);
        validate(&complete_pack(&[entry.clone(), entry]), false, BUDGET).unwrap();
    }

    #[test]
    fn rejects_bad_streams() {
        use gix::odb::pack::data::entry::Header;
        let entry = compressed_entry(Header::Blob, &vec![0; 2_000_000]);
        assert!(validate(&complete_pack(&[entry]), false, BUDGET).is_err());
        let mut incorrect_size = compressed_entry(Header::Blob, b"12345");
        incorrect_size[0] = 0x31;
        assert!(validate(&complete_pack(&[incorrect_size]), false, BUDGET).is_err());
        let mut truncated = compressed_entry(Header::Blob, b"12345");
        truncated.truncate(truncated.len() - 2);
        assert!(validate(&complete_pack(&[truncated]), false, BUDGET).is_err());
        for bad in [vec![0x80; 20], vec![0xff; 20], vec![0x80], vec![]] {
            let entry = compressed_entry(Header::OfsDelta { base_distance: 1 }, &bad);
            assert!(validate(&complete_pack(&[entry]), false, BUDGET).is_err());
        }
        assert!(
            super::validate_upload_pack_response(
                &mut io::Cursor::new(complete_pack(&[])),
                Limits {
                    max_records: 1,
                    max_object_bytes: BUDGET,
                    max_chain_bytes: BUDGET,
                },
                &|_| true,
                &Meter::default(),
                &AtomicBool::new(true),
            )
            .is_err()
        );
    }

    #[test]
    fn validates_receive_pack_response_framing_and_bounds() {
        let limits = Limits {
            max_records: 4,
            max_object_bytes: 512,
            max_chain_bytes: 512,
        };
        let cancelled = AtomicBool::new(false);
        // Sideband channel 1 carrying report-status split across two packets, plus channel 2 progress and flush.
        let inner = [
            packet_line(b"unpack ok\n"),
            packet_line(b"ok refs/heads/main\n"),
            b"0000".to_vec(),
        ]
        .concat();
        let (part1, part2) = inner.split_at(10);
        let valid_sideband = [
            packet_line(&[&[2], b"remote: done\n".as_slice()].concat()),
            sideband(part1),
            sideband(part2),
            b"0000".to_vec(),
        ]
        .concat();
        validate_receive_pack_response(
            &mut io::Cursor::new(&valid_sideband),
            true,
            limits,
            &cancelled,
        )
        .unwrap();

        // Plain report-status without sideband.
        validate_receive_pack_response(&mut io::Cursor::new(&inner), false, limits, &cancelled)
            .unwrap();

        // Sideband mode rejects plain lines outside channel 1.
        assert!(
            validate_receive_pack_response(&mut io::Cursor::new(&inner), true, limits, &cancelled)
                .is_err()
        );

        // Non-sideband mode rejects sideband channels (preventing raw_lines bypass via 0x02/0x03).
        let spoofed_channel2 = packet_line(&[&[2u8][..], &vec![b'x'; 600][..]].concat());
        assert!(
            validate_receive_pack_response(
                &mut io::Cursor::new(&spoofed_channel2),
                false,
                limits,
                &cancelled,
            )
            .is_err()
        );
        assert!(
            validate_receive_pack_response(
                &mut io::Cursor::new(&valid_sideband),
                false,
                limits,
                &cancelled,
            )
            .is_err()
        );

        // Unexpected line is rejected.
        let unexpected = packet_line(b"PACK\x00\x00\x00\x02");
        assert!(
            validate_receive_pack_response(
                &mut io::Cursor::new(&unexpected),
                false,
                limits,
                &cancelled,
            )
            .is_err()
        );

        // Plain lines exceeding max_records are rejected.
        let too_many_plain: Vec<u8> = (0..5)
            .flat_map(|_| packet_line(b"ok refs/heads/main\n"))
            .collect();
        assert!(
            validate_receive_pack_response(
                &mut io::Cursor::new(&too_many_plain),
                false,
                limits,
                &cancelled,
            )
            .is_err()
        );

        // Inner channel-1 pkt-lines smuggled inside a single packet exceeding max_records are rejected.
        let smuggled_inner: Vec<u8> = (0..5).flat_map(|_| packet_line(b"ok a\n")).collect();
        let smuggled = [sideband(&smuggled_inner), b"0000".to_vec()].concat();
        assert!(
            validate_receive_pack_response(
                &mut io::Cursor::new(&smuggled),
                true,
                limits,
                &cancelled,
            )
            .is_err()
        );

        // Oversized status payload is rejected with a memory limit error.
        let huge_line = [b"ok ".as_slice(), &vec![b'a'; 600], b"\n".as_slice()].concat();
        let huge_sideband = [sideband(&packet_line(&huge_line)), b"0000".to_vec()].concat();
        let err = validate_receive_pack_response(
            &mut io::Cursor::new(&huge_sideband),
            true,
            limits,
            &cancelled,
        )
        .unwrap_err();
        assert!(err.to_string().contains("receive-pack response"), "{err}");

        // Request-header sideband detection.
        let with_sb = packet_line(
            b"0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 refs/heads/main\0report-status side-band-64k\n",
        );
        let without_sb = packet_line(
            b"0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 refs/heads/main\0report-status\n",
        );
        assert!(receive_pack_requested_sideband(&with_sb));
        assert!(!receive_pack_requested_sideband(&without_sb));
    }

    #[test]
    fn accepts_native_git_compressed_pack() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let temp = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .args(["init", "--quiet"])
            .arg(temp.path())
            .output()
            .unwrap();
        assert!(init.status.success());
        let mut ids = Vec::new();
        for suffix in *b"abc" {
            let mut child = Command::new("git")
                .arg("-C")
                .arg(temp.path())
                .args(["hash-object", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut bytes = vec![b'x'; 16_384];
            bytes.push(suffix);
            child.stdin.take().unwrap().write_all(&bytes).unwrap();
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success());
            ids.extend(result.stdout);
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args([
                "pack-objects",
                "--stdout",
                "--delta-base-offset",
                "--window=10",
                "--depth=5",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&ids).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        validate(&result.stdout, false, BUDGET).unwrap();
        validate(&sideband(&result.stdout), false, BUDGET).unwrap();
    }

    #[test]
    fn validates_headers_split_across_sideband_packets() {
        let header = [pack(0), vec![0; 20]].concat();
        for split in 1..header.len() {
            let body = [
                packet_line(b"NAK\n"),
                sideband(&header[..split]),
                packet_line(b"\x02progress"),
                sideband(&header[split..]),
                b"0000".to_vec(),
            ]
            .concat();
            validate(&body, false, BUDGET).unwrap();
        }
    }

    #[test]
    fn rejects_forged_counts_in_raw_and_split_packs() {
        let header = pack(u32::MAX);
        assert!(validate(&header, false, BUDGET).is_err());
        for split in 1..header.len() {
            let body = [sideband(&header[..split]), sideband(&header[split..])].concat();
            assert!(validate(&body, false, BUDGET).is_err());
        }
        validate(&[pack(0), vec![0; 20]].concat(), false, BUDGET).unwrap();
    }

    #[test]
    fn validates_pack_bytes_and_ignores_progress_payload() {
        let bytes = [pack(0), vec![0; 20]].concat();
        validate(&sideband(&bytes), false, BUDGET).unwrap();
        validate(&bytes, false, BUDGET).unwrap();
        let progress = packet_line(&[&[2], pack(u32::MAX).as_slice()].concat());
        validate(&[progress, sideband(&bytes)].concat(), false, BUDGET).unwrap();
        assert!(validate(&[pack(0), vec![0; 21]].concat(), false, BUDGET).is_err());
        let mut unsupported = bytes;
        unsupported[7] = 3;
        assert!(validate(&unsupported, false, BUDGET).is_err());
    }

    #[test]
    fn rejects_v2_and_malformed_framing() {
        assert!(validate(&packet_line(b"version 2\n"), true, BUDGET).is_err());
        for body in [
            b"0001".as_slice(),
            b"0002",
            b"0003",
            b"0004",
            b"ffff",
            b"0009shorter",
            b"000",
            b"zzzz",
        ] {
            assert!(validate(body, false, BUDGET).is_err(), "{body:?}");
        }
        assert!(validate(&sideband(b"PACK"), false, BUDGET).is_err());
        assert!(validate(&packet_line(b"packfile\n"), false, BUDGET).is_err());
    }

    #[test]
    fn bounds_advertisement_records() {
        let body = packet_line(b"NAK\n").repeat(3);
        assert!(validate(&body, true, 1024).is_err());
        validate(&packet_line(b"version 1\n"), true, BUDGET).unwrap();
    }

    #[test]
    fn normalizes_v1_upload_pack_shallow_header_order_and_capabilities() {
        let oid_a = "1111111111111111111111111111111111111111";
        let oid_b = "2222222222222222222222222222222222222222";
        let boundary = "3333333333333333333333333333333333333333";
        let mut body = [
            packet_line(
                format!("want {oid_a} thin-pack shallow deepen-relative no-done\n").as_bytes(),
            ),
            packet_line(b"deepen 50\n"),
            packet_line(format!("shallow {boundary}\n").as_bytes()),
            packet_line(format!("want {oid_b}\n").as_bytes()),
            b"0000".to_vec(),
            packet_line(b"done\n"),
        ]
        .concat();
        normalize_v1_upload_pack_request(&mut body).unwrap();
        let expected = [
            packet_line(format!("want {oid_a} thin-pack shallow no-done\n").as_bytes()),
            packet_line(format!("want {oid_b}\n").as_bytes()),
            packet_line(format!("shallow {boundary}\n").as_bytes()),
            packet_line(b"deepen 50\n"),
            b"0000".to_vec(),
            packet_line(b"done\n"),
        ]
        .concat();
        assert_eq!(body, expected);

        // Requests without shallow/deepen lines are left untouched.
        let non_shallow = [
            packet_line(format!("want {oid_a} thin-pack deepen-relative\n").as_bytes()),
            b"0000".to_vec(),
            packet_line(b"done\n"),
        ]
        .concat();
        let mut untouched = non_shallow.clone();
        normalize_v1_upload_pack_request(&mut untouched).unwrap();
        assert_eq!(untouched, non_shallow);

        // `deepen-relative` as the only, first, or last capability, plus bare `want <oid>\n`
        // and trailing `have` lines after the `0000` flush packet.
        for (input_caps, expected_caps) in [
            (" deepen-relative", ""),
            (" deepen-relative shallow", " shallow"),
            (" shallow deepen-relative", " shallow"),
            ("", ""),
        ] {
            let mut body = [
                packet_line(format!("want {oid_a}{input_caps}\n").as_bytes()),
                packet_line(b"deepen 10\n"),
                packet_line(format!("want {oid_b}\n").as_bytes()),
                b"0000".to_vec(),
                packet_line(format!("have {boundary}\n").as_bytes()),
                packet_line(b"done\n"),
            ]
            .concat();
            normalize_v1_upload_pack_request(&mut body).unwrap();
            let expected = [
                packet_line(format!("want {oid_a}{expected_caps}\n").as_bytes()),
                packet_line(format!("want {oid_b}\n").as_bytes()),
                packet_line(b"deepen 10\n"),
                b"0000".to_vec(),
                packet_line(format!("have {boundary}\n").as_bytes()),
                packet_line(b"done\n"),
            ]
            .concat();
            assert_eq!(body, expected, "caps={input_caps:?}");
        }

        // Malformed or truncated pkt-lines are left untouched.
        for malformed in [
            b"000".to_vec(),
            b"zzzz".to_vec(),
            b"0020short".to_vec(),
            packet_line(b"deepen 5\n"),
        ] {
            let mut body = malformed.clone();
            normalize_v1_upload_pack_request(&mut body).unwrap();
            assert_eq!(body, malformed);
        }
    }
}
