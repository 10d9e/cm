//! Finds DEFLATE streams inside ZIP, zlib and gzip wrappers and replaces each
//! by its contents. Wrapper fields that follow from the contents (sizes, CRC-32,
//! Adler-32) are dropped and recomputed. Stream positions are not stored: both
//! directions run the same detector over the unpacked data.

use super::deflate::{analyse, get_var, put_var, rebuild, NPARAM};

#[derive(Clone, Copy)]
enum Host {
    Zip(usize), // position of the local header
    Zlib(u32),  // window bits
    Gzip,
}

struct Detector {
    zip: Option<(usize, usize)>, // (header, data position)
    name: bool,                  // inside a gzip file name
}
impl Detector {
    fn new() -> Self {
        Detector { zip: None, name: false }
    }
    /// Called with everything before a possible stream start.
    fn step(&mut self, m: &[u8]) -> Option<Host> {
        let n = m.len();
        if n >= 30 {
            let h = &m[n - 30..];
            if h[0] == b'P' && h[1] == b'K' && h[2] == 3 && h[3] == 4 && h[8] == 8 && h[9] == 0 {
                let skip = h[26] as usize + ((h[27] as usize) << 8) + h[28] as usize + ((h[29] as usize) << 8);
                self.zip = Some((n - 30, n + skip));
            }
        }
        if let Some((h, at)) = self.zip {
            if at == n {
                self.zip = None;
                return Some(Host::Zip(h));
            }
        }
        if self.name {
            if m[n - 1] == 0 {
                self.name = false;
                return Some(Host::Gzip);
            }
        } else if n >= 10 && m[n - 10] == 0x1f && m[n - 9] == 0x8b && m[n - 8] == 8 {
            match m[n - 7] {
                0 => return Some(Host::Gzip),
                8 => self.name = true,
                _ => {}
            }
        }
        if n >= 2 {
            let (a, b) = (m[n - 2] as u32, m[n - 1] as u32);
            if a & 15 == 8 && a >= 0x18 && a >> 4 <= 7 && b & 32 == 0 && (a << 8 | b) % 31 == 0 {
                return Some(Host::Zlib((a >> 4) + 8));
            }
        }
        None
    }
}

pub fn crc32(b: &[u8]) -> u32 {
    let mut t = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
        }
        t[i as usize] = c;
    }
    !b.iter().fold(!0u32, |c, &x| t[((c ^ x as u32) & 255) as usize] ^ c >> 8)
}
fn adler32(b: &[u8]) -> u32 {
    let (mut s, mut t) = (1u32, 0u32);
    for c in b.chunks(5000) {
        for &x in c {
            s += x as u32;
            t += s;
        }
        s %= 65521;
        t %= 65521;
    }
    t << 16 | s
}
fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Stream codes come in groups of this size, one group per `Mode`.
const GROUP: u8 = 2 * NPARAM as u8;
/// How the contents end and whether wrapper fields can be recomputed.
const MARKED: u8 = 0; // fields follow; contents end at the first terminator
const COUNTED: u8 = 1; // fields follow; the length is stored
const LOOSE: u8 = 2; // fields kept as they are; the length is stored
const NEWLINE: u8 = 3; // as MARKED, with a line feed before the terminator

/// Position of the first terminator for this kind of wrapper.
fn terminator(host: Host, b: &[u8]) -> Option<usize> {
    match host {
        Host::Zip(_) => b.windows(4).position(|w| w[0] == b'P' && w[1] == b'K' && (w[2..] == [3, 4] || w[2..] == [1, 2])),
        Host::Zlib(_) => b.windows(9).position(|w| w == b"endstream"),
        Host::Gzip => None,
    }
}
/// The mode for contents `raw` followed by `after` in the original.
fn ending(host: Host, raw: &[u8], after: &[u8]) -> u8 {
    let look = &after[..after.len().min(10)];
    for (mode, nl) in [(MARKED, 0), (NEWLINE, 1)] {
        if nl == 1 && look.first() != Some(&b'\n') {
            break;
        }
        let mut v = raw.to_vec();
        v.extend_from_slice(look);
        if terminator(host, &v) == Some(raw.len() + nl) {
            return mode;
        }
    }
    COUNTED
}

// ZIP members written on Unix carry the modification time twice: in local time
// in the header and in UTC in an extra field.
fn dos_to_secs(t: u32) -> i64 {
    let (y, m, d) = ((t >> 25) as i64 + 1980, (t >> 21 & 15) as i64, (t >> 16 & 31) as i64);
    let y2 = if m <= 2 { y - 1 } else { y };
    let mp = (m + 9) % 12;
    let days = 365 * y2 + y2 / 4 - y2 / 100 + y2 / 400 + (153 * mp + 2) / 5 + d - 1 - 719_468;
    days * 86400 + (t >> 11 & 31) as i64 * 3600 + (t >> 5 & 63) as i64 * 60 + (t & 31) as i64 * 2
}
fn secs_to_dos(s: i64) -> Option<u32> {
    let days = s.div_euclid(86400);
    let r = s.rem_euclid(86400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 } - 1980;
    if !(0..128).contains(&y) {
        return None;
    }
    Some((y as u32) << 25 | (m as u32) << 21 | (d as u32) << 16 | r / 3600 << 11 | r / 60 % 60 << 5 | r % 60 / 2)
}
/// UTC time from the extra field of the header at `h`, rounded as stored.
fn utc(m: &[u8], h: usize) -> Option<i64> {
    let e = h + 30 + m[h + 26] as usize + ((m[h + 27] as usize) << 8);
    let x = m.get(e..e + 9)?;
    if x[0] == b'U' && x[1] == b'T' && x[2] >= 5 && x[3] == 0 && x[4] & 1 == 1 && m[h + 28] >= 9 {
        Some((le32(&x[5..]) as i32 as i64 + 1) & !1)
    } else {
        None
    }
}

/// Returns the unpacked data and the side information, checked by a replay.
pub fn unpack(src: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let r = forward(src);
    if r.1.is_empty() || repack(&r.0, &r.1).as_deref() != Some(src) {
        return (src.to_vec(), vec![]);
    }
    r
}

fn forward(src: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut m = Vec::with_capacity(src.len() * 2);
    let (mut codes, mut lens, mut notes) = (vec![], vec![], vec![]);
    let mut det = Detector::new();
    let mut i = 0;
    let mut zone = None; // local time minus UTC, in quarter hours
    let mut budget = 64 * src.len() + 100_000; // bounds work on hostile input
    while i < src.len() {
        m.push(src[i]);
        i += 1;
        let host = match det.step(&m) {
            Some(h) => h,
            None => continue,
        };
        let rest = &src[i..];
        let wb = if let Host::Zlib(w) = host { w } else { 15 };
        let u = if budget > 0 { analyse(rest, wb) } else { None };
        let u = match u {
            Some(u) => u,
            None => {
                budget = budget.saturating_sub(rest.len().min(1 << 16));
                codes.push(0);
                continue;
            }
        };
        let after = &rest[u.used..];
        let mut skip = u.used;
        let tight = match host {
            Host::Zip(h) => {
                let f = &m[h..];
                let ok = le32(&f[14..]) == crc32(&u.raw)
                    && le32(&f[18..]) as usize == u.used
                    && le32(&f[22..]) as usize == u.raw.len();
                if ok {
                    m[h + 14..h + 26].fill(0);
                    let dos = le32(&m[h + 10..]);
                    if let Some(t) = utc(&m, h) {
                        let gap = dos_to_secs(dos) - t;
                        if gap % 900 == 0 && gap.abs() < 90_000 && zone.map_or(true, |z| z == gap / 900) && secs_to_dos(t + gap) == Some(dos) && dos != 0 {
                            zone = Some(gap / 900);
                            m[h + 10..h + 14].fill(0);
                        }
                    }
                }
                ok
            }
            Host::Zlib(_) => {
                let ok = after.len() >= 4 && after[..4] == adler32(&u.raw).to_be_bytes();
                skip += if ok { 4 } else { 0 };
                ok
            }
            Host::Gzip => {
                let ok = after.len() >= 8
                    && le32(after) == crc32(&u.raw)
                    && le32(&after[4..]) == u.raw.len() as u32;
                skip += if ok { 8 } else { 0 };
                ok
            }
        };
        let mode = if tight { ending(host, &u.raw, &rest[skip..]) } else { LOOSE };
        if mode == COUNTED || mode == LOOSE {
            put_var(&mut lens, u.raw.len());
        }
        codes.push(u.code + mode * GROUP);
        notes.extend_from_slice(&u.notes);
        m.extend_from_slice(&u.raw);
        i += skip;
    }
    while codes.last() == Some(&0) {
        codes.pop();
    }
    if codes.is_empty() {
        return (m, vec![]);
    }
    let mut side = vec![];
    put_var(&mut side, codes.len());
    put_var(&mut side, lens.len());
    side.push(zone.map_or(0, |z| (z + 128) as u8));
    side.extend(codes);
    side.extend(lens);
    side.extend(notes);
    (m, side)
}

pub fn repack(m: &[u8], side: &[u8]) -> Option<Vec<u8>> {
    if side.is_empty() {
        return Some(m.to_vec());
    }
    let mut p = 0;
    let nc = get_var(side, &mut p)?;
    let nl = get_var(side, &mut p)?;
    let zone = *side.get(p)? as i64 - 128;
    p += 1;
    let codes = side.get(p..p + nc)?;
    let lens = side.get(p + nc..p + nc + nl)?;
    let notes = side.get(p + nc + nl..)?;
    let (mut ci, mut li, mut np) = (0, 0, 0);
    let mut out = Vec::with_capacity(m.len());
    let mut det = Detector::new();
    let mut i = 0;
    while i < m.len() {
        out.push(m[i]);
        i += 1;
        let host = match det.step(&m[..i]) {
            Some(h) => h,
            None => continue,
        };
        let code = codes.get(ci).copied().unwrap_or(0);
        ci += 1;
        if code == 0 {
            continue;
        }
        let mode = (code - 1) / GROUP;
        let code = (code - 1) % GROUP + 1;
        let tight = mode != LOOSE;
        let n = match mode {
            MARKED => terminator(host, &m[i..])?,
            NEWLINE => terminator(host, &m[i..])?.checked_sub(1)?,
            _ => get_var(lens, &mut li)?,
        };
        let raw = m.get(i..i + n)?;
        let wb = if let Host::Zlib(w) = host { w } else { 15 };
        let z = rebuild(raw, code, notes, &mut np, wb)?;
        i += n;
        if tight {
            match host {
                Host::Zip(h) => {
                    let o = out.len() - (i - n - h);
                    out[o + 14..o + 18].copy_from_slice(&crc32(raw).to_le_bytes());
                    out[o + 18..o + 22].copy_from_slice(&(z.len() as u32).to_le_bytes());
                    out[o + 22..o + 26].copy_from_slice(&(n as u32).to_le_bytes());
                    if m[h + 10..h + 14] == [0; 4] {
                        if let (Some(t), true) = (utc(m, h), zone != -128) {
                            let dos = secs_to_dos(t + zone * 900)?;
                            out[o + 10..o + 14].copy_from_slice(&dos.to_le_bytes());
                        }
                    }
                    out.extend(z);
                }
                Host::Zlib(_) => {
                    out.extend(z);
                    out.extend_from_slice(&adler32(raw).to_be_bytes());
                }
                Host::Gzip => {
                    out.extend(z);
                    out.extend_from_slice(&crc32(raw).to_le_bytes());
                    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                }
            }
        } else {
            out.extend(z);
        }
    }
    Some(out)
}
