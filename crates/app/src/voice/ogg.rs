//! A voice message's Opus packets in an Ogg file (RFC 3533, with the Opus
//! mapping of RFC 7845): what Discord, WhatsApp and Telegram send voice
//! messages in, and what the players read back (media/audio.rs). Only what
//! a mono recording in packets of 20 ms needs is written.
//!
//! The first page holds the identification header alone, the second the
//! comments; the sound follows, a second of it per page at most, so a seek
//! lands within a second of where it was asked. A page's position is the
//! sample after its last packet, counting the encoder's delay (pre-skip);
//! the last page's says where the sound ends, inside its last packet,
//! which a player trims there.

/// The samples (at 48 kHz) of each packet: 20 ms.
pub const PACKET: u64 = 960;

/// At most this many packets on a page: a second of sound, as libopusenc
/// puts on one by default.
const PER_PAGE: usize = 50;

/// The page flags: the first page of the stream, and the last.
const FIRST: u8 = 0x02;
const LAST: u8 = 0x04;

/// A recording as an Ogg Opus file: `packets` of 20 ms each, mono, whose
/// first `pre_skip` samples are the encoder's delay and whose sound lasts
/// `samples` (at 48 kHz) after it. `serial` names the stream in the file,
/// and `vendor` the encoder, in the comments. An Opus packet is at most
/// 1275 bytes (RFC 6716), which always fits on a page.
pub fn opus_file(
    packets: &[Vec<u8>],
    pre_skip: u16,
    samples: u64,
    serial: u32,
    vendor: &str,
) -> Vec<u8> {
    let mut w = Writer {
        out: Vec::with_capacity(packets.iter().map(Vec::len).sum::<usize>() + 4096),
        serial,
        seq: 0,
    };
    w.page(FIRST, 0, &[&head(pre_skip)]);
    w.page(0, 0, &[&tags(vendor)]);
    let end = u64::from(pre_skip) + samples;
    let mut done = 0;
    let mut rest = packets;
    loop {
        let (page, after) = rest.split_at(fits(rest));
        done += page.len() as u64 * PACKET;
        let last = after.is_empty();
        let granule = if last { end } else { done.min(end) };
        let page: Vec<&[u8]> = page.iter().map(Vec::as_slice).collect();
        w.page(if last { LAST } else { 0 }, granule, &page);
        if last {
            return w.out;
        }
        rest = after;
    }
}

/// How many of `packets`, from the first, go on one page: PER_PAGE at
/// most, and no more than its 255 lacing values hold.
fn fits(packets: &[Vec<u8>]) -> usize {
    let mut values = 0;
    let mut n = 0;
    for p in packets.iter().take(PER_PAGE) {
        values += p.len() / 255 + 1;
        if values > 255 {
            break;
        }
        n += 1;
    }
    n.max(1).min(packets.len())
}

/// The identification header: version 1, one channel, the delay, the rate
/// it was recorded at, no gain and the mapping for mono or stereo.
fn head(pre_skip: u16) -> Vec<u8> {
    let mut h = b"OpusHead".to_vec();
    h.push(1);
    h.push(1);
    h.extend_from_slice(&pre_skip.to_le_bytes());
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&0i16.to_le_bytes());
    h.push(0);
    h
}

/// The comment header: who encoded it, and no comments.
fn tags(vendor: &str) -> Vec<u8> {
    let mut t = b"OpusTags".to_vec();
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor.as_bytes());
    t.extend_from_slice(&0u32.to_le_bytes());
    t
}

struct Writer {
    out: Vec<u8>,
    serial: u32,
    /// The number of the next page.
    seq: u32,
}

impl Writer {
    /// One page holding `packets` whole, ending at `granule`.
    fn page(&mut self, flags: u8, granule: u64, packets: &[&[u8]]) {
        let start = self.out.len();
        let o = &mut self.out;
        o.extend_from_slice(b"OggS");
        o.push(0);
        o.push(flags);
        o.extend_from_slice(&granule.to_le_bytes());
        o.extend_from_slice(&self.serial.to_le_bytes());
        o.extend_from_slice(&self.seq.to_le_bytes());
        // The checksum, written once the page is whole.
        o.extend_from_slice(&[0; 4]);
        let lacing: Vec<u8> = packets.iter().flat_map(|p| lacing(p.len())).collect();
        o.push(lacing.len() as u8);
        o.extend_from_slice(&lacing);
        for p in packets {
            o.extend_from_slice(p);
        }
        let sum = crc(&o[start..]);
        o[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
        self.seq += 1;
    }
}

/// A packet's lacing values: 255 for each whole 255 bytes, then what is
/// left (0 when nothing is, which says the packet ends there).
fn lacing(len: usize) -> impl Iterator<Item = u8> {
    std::iter::repeat_n(255, len / 255).chain(std::iter::once((len % 255) as u8))
}

/// Ogg's CRC-32: polynomial 0x04C11DB7, nothing reflected, starting from 0.
const CRC: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000_0000 != 0 {
                (r << 1) ^ 0x04C1_1DB7
            } else {
                r << 1
            };
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

fn crc(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |c, &b| (c << 8) ^ CRC[usize::from((c >> 24) as u8 ^ b)])
}
