//! Reversible unpacking of DEFLATE streams (RFC 1951).
//!
//! `analyse` inflates a stream and describes it relative to what a
//! hash-chain/lazy-match encoder of the common family would have produced.
//! `rebuild` replays that description. A stream made by such an encoder needs
//! only its parameter number; any other stream carries corrections. Written
//! from RFC 1951 and from the documented behaviour of the encoder family; no
//! code was copied.

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn len_code(len: usize) -> usize {
    if len == 258 {
        return 28;
    }
    let mut c = 0;
    while c + 1 < 28 && LEN_BASE[c + 1] as usize <= len {
        c += 1;
    }
    c
}
fn dist_code(d: usize) -> usize {
    let mut c = 0;
    while c + 1 < 30 && DIST_BASE[c + 1] as usize <= d {
        c += 1;
    }
    c
}

/// A literal (`dist == 0`, byte in `len`) or a copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tok {
    len: u16,
    dist: u16,
}

struct BitIn<'a> {
    b: &'a [u8],
    pos: usize, // in bits
}
impl<'a> BitIn<'a> {
    fn bit(&mut self) -> Option<u32> {
        let v = *self.b.get(self.pos >> 3)? >> (self.pos & 7) & 1;
        self.pos += 1;
        Some(v as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Some(v)
    }
}
#[derive(Default)]
struct BitOut {
    b: Vec<u8>,
    n: usize,
}
impl BitOut {
    fn put(&mut self, v: u32, n: u32) {
        for i in 0..n {
            if self.n & 7 == 0 {
                self.b.push(0);
            }
            let l = self.b.len() - 1;
            self.b[l] |= ((v >> i & 1) as u8) << (self.n & 7);
            self.n += 1;
        }
    }
    fn code(&mut self, c: (u16, u8)) {
        for i in (0..c.1).rev() {
            self.put((c.0 >> i & 1) as u32, 1);
        }
    }
}

/// Canonical codes from lengths.
fn codes(l: &[u8]) -> Vec<(u16, u8)> {
    let mut cnt = [0u32; 17];
    for &x in l {
        cnt[x as usize] += 1;
    }
    cnt[0] = 0;
    let mut next = [0u32; 17];
    let mut c = 0;
    for i in 1..=15 {
        c = (c + cnt[i - 1]) << 1;
        next[i] = c;
    }
    l.iter()
        .map(|&x| {
            if x == 0 {
                (0, 0)
            } else {
                let v = next[x as usize];
                next[x as usize] += 1;
                (v as u16, x)
            }
        })
        .collect()
}
struct Huff {
    cnt: [u32; 16],
    sym: Vec<u16>,
}
impl Huff {
    fn new(l: &[u8]) -> Option<Huff> {
        let mut cnt = [0u32; 16];
        for &x in l {
            cnt[x as usize] += 1;
        }
        cnt[0] = 0;
        let mut left = 1i64;
        for i in 1..16 {
            left = left * 2 - cnt[i] as i64;
            if left < 0 {
                return None;
            }
        }
        let mut off = [0usize; 17];
        for i in 1..16 {
            off[i + 1] = off[i] + cnt[i] as usize;
        }
        let mut sym = vec![0u16; off[16]];
        for (s, &x) in l.iter().enumerate() {
            if x > 0 {
                sym[off[x as usize]] = s as u16;
                off[x as usize] += 1;
            }
        }
        Some(Huff { cnt, sym })
    }
    /// Ok(None) = input exhausted, Err = invalid code.
    fn get(&self, r: &mut BitIn) -> Result<Option<usize>, ()> {
        let (mut code, mut first, mut idx) = (0i64, 0i64, 0usize);
        for i in 1..16 {
            match r.bit() {
                None => return Ok(None),
                Some(b) => code |= b as i64,
            }
            let c = self.cnt[i] as i64;
            if code - c < first {
                return Ok(Some(self.sym[idx + (code - first) as usize] as usize));
            }
            idx += c as usize;
            first = (first + c) << 1;
            code <<= 1;
        }
        Err(())
    }
}

fn fixed_lens() -> (Vec<u8>, Vec<u8>) {
    let mut l = vec![8u8; 288];
    for x in l[144..256].iter_mut() {
        *x = 9;
    }
    for x in l[256..280].iter_mut() {
        *x = 7;
    }
    (l, vec![5u8; 30])
}

#[derive(Clone, Default, PartialEq)]
struct Block {
    kind: u8,
    last: bool,
    ntok: usize,         // symbols (stored: bytes)
    head: Vec<u8>,       // dynamic: header bits, one per byte; stored: padding bits
    ll: Vec<u8>,
    dl: Vec<u8>,
}

struct Parsed {
    raw: Vec<u8>,
    toks: Vec<Tok>,
    blocks: Vec<Block>,
    end_bits: usize,
    cut: bool, // input ended inside the stream
}

fn read_dyn(r: &mut BitIn) -> Option<(Vec<u8>, Vec<u8>)> {
    let hl = r.bits(5)? as usize + 257;
    let hd = r.bits(5)? as usize + 1;
    let hc = r.bits(4)? as usize + 4;
    if hl > 286 || hd > 30 {
        return None;
    }
    let mut cl = [0u8; 19];
    for i in 0..hc {
        cl[CL_ORDER[i]] = r.bits(3)? as u8;
    }
    let h = Huff::new(&cl)?;
    let mut l = Vec::with_capacity(hl + hd);
    while l.len() < hl + hd {
        let s = h.get(r).ok()??;
        let (v, n) = match s {
            0..=15 => (s as u8, 1),
            16 => (*l.last()?, 3 + r.bits(2)? as usize),
            17 => (0, 3 + r.bits(3)? as usize),
            _ => (0, 11 + r.bits(7)? as usize),
        };
        for _ in 0..n {
            l.push(v);
        }
    }
    if l.len() != hl + hd || l[256] == 0 {
        return None;
    }
    let d = l.split_off(hl);
    Some((l, d))
}

fn parse(data: &[u8], limit: usize) -> Option<Parsed> {
    let mut r = BitIn { b: data, pos: 0 };
    let mut p = Parsed { raw: vec![], toks: vec![], blocks: vec![], end_bits: 0, cut: false };
    loop {
        let start = (p.raw.len(), p.blocks.len());
        let head = r.pos;
        let mut b = Block::default();
        // A stream cut inside a block header simply ends before that block.
        macro_rules! need {
            ($e:expr) => {
                match $e {
                    Some(v) => v,
                    None => {
                        if start.1 > 0 && r.pos >> 3 >= data.len() {
                            p.cut = true;
                            p.end_bits = head;
                            return Some(p);
                        }
                        return None;
                    }
                }
            };
        }
        b.last = need!(r.bit()) == 1;
        b.kind = need!(r.bits(2)) as u8;
        match b.kind {
            0 => {
                while r.pos & 7 != 0 {
                    b.head.push(need!(r.bit()) as u8);
                }
                let n = need!(r.bits(16)) as usize;
                let m = need!(r.bits(16)) as usize;
                if n != m ^ 0xffff || (r.pos >> 3) + n > data.len() {
                    return None;
                }
                let s = r.pos >> 3;
                p.raw.extend_from_slice(&data[s..s + n]);
                r.pos += n * 8;
                b.ntok = n;
            }
            1 | 2 => {
                if b.kind == 1 {
                    let f = fixed_lens();
                    b.ll = f.0;
                    b.dl = f.1;
                } else {
                    let hs = r.pos;
                    let x = need!(read_dyn(&mut r));
                    b.ll = x.0;
                    b.dl = x.1;
                    b.head = (hs..r.pos).map(|i| data[i >> 3] >> (i & 7) & 1).collect();
                }
                let hl = Huff::new(&b.ll)?;
                let hd = Huff::new(&b.dl)?;
                loop {
                    let at = r.pos;
                    macro_rules! want {
                        ($e:expr) => {
                            match $e {
                                Some(v) => v,
                                None => {
                                    p.cut = true;
                                    p.end_bits = at;
                                    p.blocks.push(b);
                                    return Some(p);
                                }
                            }
                        };
                    }
                    let s = want!(hl.get(&mut r).ok()?);
                    if s < 256 {
                        p.raw.push(s as u8);
                        p.toks.push(Tok { len: s as u16, dist: 0 });
                    } else if s == 256 {
                        break;
                    } else {
                        let c = s - 257;
                        if c >= 29 {
                            return None;
                        }
                        let len = LEN_BASE[c] as usize + want!(r.bits(LEN_EXTRA[c] as u32)) as usize;
                        let dc = want!(hd.get(&mut r).ok()?);
                        if dc >= 30 {
                            return None;
                        }
                        let d = DIST_BASE[dc] as usize + want!(r.bits(DIST_EXTRA[dc] as u32)) as usize;
                        if d > p.raw.len() || (len == 258 && c != 28) {
                            return None;
                        }
                        for _ in 0..len {
                            p.raw.push(p.raw[p.raw.len() - d]);
                        }
                        p.toks.push(Tok { len: len as u16, dist: d as u16 });
                    }
                    b.ntok += 1;
                    if p.raw.len() > limit {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        let last = b.last;
        p.blocks.push(b);
        p.end_bits = r.pos;
        if last {
            return Some(p);
        }
        if p.raw.len() > limit || p.blocks.len() > 100_000 {
            return None;
        }
    }
}

// ---------------------------------------------------------------- encoder model

/// (good, lazy, nice, chain, lazy evaluation?) for effort 1..=9.
const EFFORT: [(usize, usize, usize, usize, bool); 9] = [
    (4, 4, 8, 4, false),
    (4, 5, 16, 8, false),
    (4, 6, 32, 32, false),
    (4, 4, 16, 16, true),
    (8, 16, 32, 32, true),
    (8, 16, 128, 128, true),
    (8, 32, 128, 256, true),
    (32, 128, 258, 1024, true),
    (32, 258, 258, 4096, true),
];
/// (hash bits, symbols per block)
const SHAPE: [(u32, usize); 3] = [(15, 16383), (16, 32767), (15, 32767)];
pub const NPARAM: usize = 27;

struct Finder<'a> {
    b: &'a [u8],
    n: usize,
    head: Vec<u32>,
    prev: Vec<u32>,
    shift: u32,
    mask: usize,
    far: usize,
    good: usize,
    lazy: usize,
    nice: usize,
    chain: usize,
    slow: bool,
    ins: usize,                        // next position to enter in the chains
    held: Option<(usize, usize, usize)>, // (position, len, dist) already searched
}
impl<'a> Finder<'a> {
    fn new(b: &'a [u8], param: usize, wbits: u32) -> Self {
        let e = EFFORT[param % 9];
        let hb = SHAPE[param / 9].0;
        Finder {
            b,
            n: b.len(),
            head: vec![0; 1 << hb],
            prev: vec![0; b.len() + 1],
            shift: (hb + 2) / 3,
            mask: (1 << hb) - 1,
            far: (1usize << wbits) - 262,
            good: e.0,
            lazy: e.1,
            nice: e.2,
            chain: e.3,
            slow: e.4,
            ins: 0,
            held: None,
        }
    }
    fn enter(&mut self, to: usize) {
        while self.ins < to {
            let p = self.ins;
            if p + 2 < self.n {
                let h = ((self.b[p] as usize) << (2 * self.shift)
                    ^ (self.b[p + 1] as usize) << self.shift
                    ^ self.b[p + 2] as usize)
                    & self.mask;
                self.prev[p] = self.head[h];
                self.head[h] = p as u32;
            }
            self.ins += 1;
        }
    }
    /// Longest match at `p` that beats `floor`, searched as the encoder would.
    fn search(&mut self, p: usize, floor: usize) -> (usize, usize) {
        self.enter(p);
        if p + 2 >= self.n || (self.slow && floor >= self.lazy) {
            return (2, 0);
        }
        let b = self.b;
        let h = ((b[p] as usize) << (2 * self.shift)
            ^ (b[p + 1] as usize) << self.shift
            ^ b[p + 2] as usize)
            & self.mask;
        let mut c = self.head[h] as usize;
        if c == 0 || p - c > self.far {
            return (2, 0);
        }
        let room = (self.n - p).min(258);
        let nice = self.nice.min(self.n - p);
        let low = p.saturating_sub(self.far);
        let mut left = if floor >= self.good { self.chain >> 2 } else { self.chain };
        let (mut best, mut bd) = (floor, 0);
        loop {
            if best >= room {
                break;
            }
            if b[c + best] == b[p + best] {
                let mut l = 0;
                while l < room && b[c + l] == b[p + l] {
                    l += 1;
                }
                if l > best {
                    best = l;
                    bd = p - c;
                    if l >= nice {
                        break;
                    }
                }
            }
            c = self.prev[c] as usize;
            left -= 1;
            if c <= low || left == 0 {
                break;
            }
        }
        if bd == 0 {
            return (2, 0);
        }
        if self.slow && best == 3 && bd > 4096 {
            return (2, 0);
        }
        (best, bd)
    }
    /// What the encoder would emit at `p`.
    fn guess(&mut self, p: usize) -> Tok {
        let lit = Tok { len: self.b[p] as u16, dist: 0 };
        let (l, d) = match self.held.take() {
            Some((q, l, d)) if q == p => (l, d),
            _ => self.search(p, 2),
        };
        if self.slow {
            if l < 3 {
                // The next position is searched with no match to beat.
                return lit;
            }
            let (l2, d2) = self.search(p + 1, l);
            if l2 > l {
                self.held = Some((p + 1, l2, d2));
                return lit;
            }
            Tok { len: l as u16, dist: d as u16 }
        } else if l >= 3 {
            Tok { len: l as u16, dist: d as u16 }
        } else {
            lit
        }
    }
    fn accept(&mut self, p: usize, t: Tok) -> usize {
        if t.dist == 0 {
            return p + 1;
        }
        let e = p + t.len as usize;
        if !self.slow && t.len as usize > self.lazy {
            self.enter(p + 1);
            self.ins = e;
        }
        self.held = None;
        e
    }
}

// ------------------------------------------------------------ code construction

fn build(freq: &[u32], maxbits: usize) -> (Vec<u8>, usize) {
    let n = freq.len();
    let mut f: Vec<u64> = freq.iter().map(|&x| x as u64).collect();
    f.resize(2 * n + 2, 0);
    let mut depth = vec![0u32; 2 * n + 2];
    let mut dad = vec![0usize; 2 * n + 2];
    let mut len = vec![0usize; 2 * n + 2];
    let mut heap: Vec<usize> = vec![0];
    let mut top = 0usize;
    for i in 0..n {
        if f[i] > 0 {
            heap.push(i);
            top = i;
        }
    }
    let none = heap.len() == 1;
    let mut m = if none { -1i64 } else { top as i64 };
    while heap.len() < 3 {
        let k = if m < 2 {
            m += 1;
            m as usize
        } else {
            0
        };
        heap.push(k);
        f[k] = 1;
    }
    let maxc = m as usize;
    let less = |f: &[u64], d: &[u32], a: usize, b: usize| f[a] < f[b] || (f[a] == f[b] && d[a] <= d[b]);
    fn sift(h: &mut [usize], hl: usize, mut k: usize, f: &[u64], d: &[u32], less: &dyn Fn(&[u64], &[u32], usize, usize) -> bool) {
        let v = h[k];
        let mut j = k * 2;
        while j <= hl {
            if j < hl && less(f, d, h[j + 1], h[j]) {
                j += 1;
            }
            if less(f, d, v, h[j]) {
                break;
            }
            h[k] = h[j];
            k = j;
            j *= 2;
        }
        h[k] = v;
    }
    let mut hl = heap.len() - 1;
    for k in (1..=hl / 2).rev() {
        sift(&mut heap, hl, k, &f, &depth, &less);
    }
    let mut order = Vec::new(); // reverse of the final heap area
    let mut node = n;
    loop {
        let a = heap[1];
        heap[1] = heap[hl];
        hl -= 1;
        sift(&mut heap, hl, 1, &f, &depth, &less);
        let b = heap[1];
        order.push(a);
        order.push(b);
        f[node] = f[a] + f[b];
        depth[node] = depth[a].max(depth[b]) + 1;
        dad[a] = node;
        dad[b] = node;
        heap[1] = node;
        node += 1;
        sift(&mut heap, hl, 1, &f, &depth, &less);
        if hl < 2 {
            break;
        }
    }
    let root = heap[1];
    len[root] = 0;
    let mut cnt = vec![0i64; maxbits + 2];
    let mut over = 0i64;
    for &x in order.iter().rev() {
        let mut b = len[dad[x]] + 1;
        if b > maxbits {
            b = maxbits;
            over += 1;
        }
        len[x] = b;
        if x < n {
            cnt[b] += 1;
        }
    }
    if over > 0 {
        while over > 0 {
            let mut b = maxbits - 1;
            while cnt[b] == 0 {
                b -= 1;
            }
            cnt[b] -= 1;
            cnt[b + 1] += 2;
            cnt[maxbits] -= 1;
            over -= 2;
        }
        let mut it = order.iter().filter(|&&x| x < n);
        for b in (1..=maxbits).rev() {
            for _ in 0..cnt[b] {
                len[*it.next().unwrap()] = b;
            }
        }
    }
    ((0..n).map(|i| len[i] as u8).collect(), maxc)
}

/// Run-length symbols for one code-length list: (symbol, extra value).
fn rle(l: &[u8], maxc: usize, out: &mut Vec<(u8, u8)>) {
    let mut prev = 255u8;
    let mut i = 0;
    while i <= maxc {
        let c = l[i];
        let mut j = i;
        while j <= maxc && l[j] == c {
            j += 1;
        }
        let mut run = j - i;
        i = j;
        // A run is taken in pieces, each limited by what the encoder can say.
        while run > 0 {
            if c == 0 {
                let k = run.min(138);
                if k < 3 {
                    for _ in 0..k {
                        out.push((0, 0));
                    }
                } else if k <= 10 {
                    out.push((17, k as u8 - 3));
                } else {
                    out.push((18, k as u8 - 11));
                }
                run -= k;
                prev = 0;
            } else if c != prev {
                let k = run.min(7);
                if k < 4 {
                    for _ in 0..k {
                        out.push((c, 0));
                    }
                } else {
                    out.push((c, 0));
                    out.push((16, k as u8 - 4));
                }
                run -= k;
                prev = c;
            } else {
                let k = run.min(6);
                if k < 3 {
                    for _ in 0..k {
                        out.push((c, 0));
                    }
                } else {
                    out.push((16, k as u8 - 3));
                }
                run -= k;
            }
        }
    }
}

struct Plan {
    kind: u8,
    head: Vec<u8>,
    ll: Vec<u8>,
    dl: Vec<u8>,
}
/// The block form and code tables the encoder would choose.
fn plan(toks: &[Tok], bytes: usize) -> Plan {
    let mut fl = vec![0u32; 286];
    let mut fd = vec![0u32; 30];
    let mut extra = 0u64;
    fl[256] = 1;
    for t in toks {
        if t.dist == 0 {
            fl[t.len as usize] += 1;
        } else {
            let c = len_code(t.len as usize);
            fl[257 + c] += 1;
            let d = dist_code(t.dist as usize);
            fd[d] += 1;
            extra += LEN_EXTRA[c] as u64 + DIST_EXTRA[d] as u64;
        }
    }
    let (ll, ml) = build(&fl, 15);
    let (dl, md) = build(&fd, 15);
    let mut seq = vec![];
    rle(&ll, ml, &mut seq);
    rle(&dl, md, &mut seq);
    let mut fc = vec![0u32; 19];
    for s in &seq {
        fc[s.0 as usize] += 1;
    }
    let (cl, _) = build(&fc, 7);
    let mut hc = 18;
    while hc >= 3 && cl[CL_ORDER[hc]] == 0 {
        hc -= 1;
    }
    let mut o = BitOut::default();
    o.put(ml as u32 + 1 - 257, 5);
    o.put(md as u32, 5);
    o.put(hc as u32 + 1 - 4, 4);
    for i in 0..=hc {
        o.put(cl[CL_ORDER[i]] as u32, 3);
    }
    let cc = codes(&cl);
    for s in &seq {
        o.code(cc[s.0 as usize]);
        match s.0 {
            16 => o.put(s.1 as u32, 2),
            17 => o.put(s.1 as u32, 3),
            18 => o.put(s.1 as u32, 7),
            _ => {}
        }
    }
    let fx = fixed_lens();
    let sum = |f: &[u32], l: &[u8]| -> u64 { f.iter().zip(l).map(|(&a, &b)| a as u64 * b as u64).sum() };
    let dynb = o.n as u64 + sum(&fl, &ll) + sum(&fd, &dl) + extra;
    let fixb = sum(&fl, &fx.0) + sum(&fd, &fx.1) + extra;
    let (db, fb) = ((dynb + 10) >> 3, (fixb + 10) >> 3);
    let best = db.min(fb);
    if bytes as u64 + 4 <= best && bytes < 65536 {
        Plan { kind: 0, head: vec![], ll: vec![], dl: vec![] }
    } else if fb <= db {
        Plan { kind: 1, head: vec![], ll: fx.0, dl: fx.1 }
    } else {
        let head = (0..o.n).map(|i| o.b[i >> 3] >> (i & 7) & 1).collect();
        Plan { kind: 2, head, ll, dl }
    }
}

fn emit(o: &mut BitOut, toks: &[Tok], ll: &[u8], dl: &[u8], close: bool) {
    let cl = codes(ll);
    let cd = codes(dl);
    for t in toks {
        if t.dist == 0 {
            o.code(cl[t.len as usize]);
        } else {
            let c = len_code(t.len as usize);
            o.code(cl[257 + c]);
            o.put(t.len as u32 - LEN_BASE[c] as u32, LEN_EXTRA[c] as u32);
            let d = dist_code(t.dist as usize);
            o.code(cd[d]);
            o.put(t.dist as u32 - DIST_BASE[d] as u32, DIST_EXTRA[d] as u32);
        }
    }
    if close {
        o.code(cl[256]);
    }
}

// ---------------------------------------------------------------- description

pub fn put_var(o: &mut Vec<u8>, mut v: usize) {
    while v >= 128 {
        o.push(v as u8 | 128);
        v >>= 7;
    }
    o.push(v as u8);
}
pub fn get_var(b: &[u8], p: &mut usize) -> Option<usize> {
    let (mut v, mut s) = (0usize, 0);
    loop {
        let x = *b.get(*p)?;
        *p += 1;
        v |= ((x & 127) as usize) << s;
        if x < 128 {
            return Some(v);
        }
        s += 7;
        if s > 56 {
            return None;
        }
    }
}

pub struct Unpacked {
    pub raw: Vec<u8>,
    /// 1..=NPARAM: exactly the modelled encoder. NPARAM+1..: `notes` follow.
    pub code: u8,
    pub notes: Vec<u8>,
    /// Whole input bytes covered by the stream.
    pub used: usize,
}

/// Blocks as the modelled encoder would cut them.
fn default_cuts(ntok: usize, per: usize) -> Vec<usize> {
    let mut v = vec![];
    let mut left = ntok;
    while left >= per {
        v.push(per);
        left -= per;
    }
    v.push(left);
    v
}

pub fn analyse(data: &[u8], wbits: u32) -> Option<Unpacked> {
    let p = parse(data, 1 << 27)?;
    if p.raw.len() < 24 || p.end_bits < 64 {
        return None;
    }
    // Symbols of stored blocks are not predicted, so only offer the plain case.
    let has_stored = p.blocks.iter().any(|b| b.kind == 0);
    if has_stored && p.toks.is_empty() {
        return None;
    }
    // Choose the parameters that explain the parse best.
    let mut best = (usize::MAX, 0usize);
    let probe = p.toks.len().min(6000);
    for param in [5usize, 14, 8, 0, 17, 9, 1, 2, 3, 4, 6, 7, 10, 11, 12, 13, 15, 16] {
        let e = misses(&p, param, wbits, probe, best.0);
        if e < best.0 {
            best = (e, param);
            if e == 0 {
                break;
            }
        }
    }
    if best.0 * 6 > probe {
        return None;
    }
    let mut param = best.1;
    let sizes: Vec<usize> = p.blocks.iter().map(|b| b.ntok).collect();
    if param < 9 && !has_stored && sizes != default_cuts(p.toks.len(), 16383) {
        param += 18;
    }
    let mut notes = vec![];
    let ok = describe(&p, param, wbits, &mut notes);
    let bytes = if p.cut { p.end_bits >> 3 } else { (p.end_bits + 7) >> 3 };
    let code = (param + 1 + if ok { 0 } else { NPARAM }) as u8;
    if ok {
        notes.clear();
    } else if notes.len() * 5 > bytes + 400 {
        return None;
    }
    let u = Unpacked { raw: p.raw, code, notes, used: bytes };
    // Trust nothing: replay before accepting.
    let mut at = 0;
    if rebuild(&u.raw, u.code, &u.notes, &mut at, wbits)? != data[..bytes] || at != u.notes.len() {
        return None;
    }
    Some(u)
}

fn misses(p: &Parsed, param: usize, wbits: u32, probe: usize, stop: usize) -> usize {
    let mut f = Finder::new(&p.raw, param, wbits);
    let (mut at, mut e) = (0, 0);
    let mut ti = 0;
    for b in &p.blocks {
        if b.kind == 0 {
            at += b.ntok;
            continue;
        }
        for _ in 0..b.ntok {
            let t = p.toks[ti];
            if f.guess(at) != t {
                e += 1;
                if e >= stop {
                    return e;
                }
            }
            at = f.accept(at, t);
            ti += 1;
            if ti >= probe {
                return e;
            }
        }
    }
    e
}

/// Writes the notes; returns true when they carry no information.
fn describe(p: &Parsed, param: usize, wbits: u32, o: &mut Vec<u8>) -> bool {
    let mut plain = !p.cut;
    let sizes: Vec<usize> = p.blocks.iter().map(|b| b.ntok).collect();
    plain &= sizes == default_cuts(p.toks.len(), SHAPE[param / 9].1);
    // Tail: bits past the last whole byte of a cut stream stay in the host data.
    let whole = if p.cut { p.end_bits & !7 } else { p.end_bits };
    o.push(p.cut as u8);
    if p.cut {
        o.push((p.end_bits - whole) as u8);
    }
    put_var(o, p.blocks.len());
    let (mut ti, mut at) = (0, 0);
    for (i, b) in p.blocks.iter().enumerate() {
        let open = p.cut && i + 1 == p.blocks.len();
        put_var(o, b.ntok);
        let (toks, bytes): (&[Tok], usize) = if b.kind == 0 {
            (&[], b.ntok)
        } else {
            let t = &p.toks[ti..ti + b.ntok];
            (t, t.iter().map(|t| if t.dist == 0 { 1 } else { t.len as usize }).sum())
        };
        ti += toks.len();
        at += bytes;
        let _ = at;
        let q = if b.kind == 0 {
            Plan { kind: 0, head: vec![], ll: vec![], dl: vec![] }
        } else {
            plan(toks, bytes)
        };
        let same = b.kind != 0 && q.kind == b.kind && q.head == b.head;
        let expect_last = i + 1 == p.blocks.len();
        plain &= same && b.last == expect_last;
        o.push(same as u8 | (b.last as u8) << 1 | b.kind << 2 | (open as u8) << 4);
        if !same {
            put_var(o, b.head.len());
            for c in b.head.chunks(8) {
                o.push(c.iter().enumerate().map(|(k, &v)| v << k).sum());
            }
        }
    }
    // Symbols that differ from the guess.
    let mut f = Finder::new(&p.raw, param, wbits);
    let (mut at, mut ti, mut gap) = (0, 0, 0usize);
    let mut fixes = vec![];
    let mut nfix = 0;
    for b in &p.blocks {
        if b.kind == 0 {
            at += b.ntok;
            continue;
        }
        for _ in 0..b.ntok {
            let t = p.toks[ti];
            ti += 1;
            if f.guess(at) != t {
                put_var(&mut fixes, gap);
                gap = 0;
                nfix += 1;
                if t.dist == 0 {
                    fixes.push(0);
                } else {
                    put_var(&mut fixes, t.len as usize - 2);
                    put_var(&mut fixes, t.dist as usize);
                }
            } else {
                gap += 1;
            }
            at = f.accept(at, t);
        }
    }
    put_var(o, nfix);
    o.extend_from_slice(&fixes);
    // Padding after the final block.
    plain && nfix == 0
}

pub fn rebuild(raw: &[u8], code: u8, notes: &[u8], np: &mut usize, wbits: u32) -> Option<Vec<u8>> {
    let c = code as usize - 1;
    let param = c % NPARAM;
    let mut f = Finder::new(raw, param, wbits);
    let mut o = BitOut::default();
    if c < NPARAM {
        let mut toks = vec![];
        let mut starts = vec![0usize];
        let mut at = 0;
        while at < raw.len() {
            let t = f.guess(at);
            at = f.accept(at, t);
            toks.push(t);
            starts.push(at);
        }
        let cuts = default_cuts(toks.len(), SHAPE[param / 9].1);
        let mut ti = 0;
        for (i, &n) in cuts.iter().enumerate() {
            let ts = &toks[ti..ti + n];
            let q = plan(ts, starts[ti + n] - starts[ti]);
            if q.kind == 0 {
                return None;
            }
            ti += n;
            o.put((i + 1 == cuts.len()) as u32, 1);
            o.put(q.kind as u32, 2);
            for &b in &q.head {
                o.put(b as u32, 1);
            }
            emit(&mut o, ts, &q.ll, &q.dl, true);
        }
        return Some(o.b);
    }
    let cut = *notes.get(*np)? != 0;
    *np += 1;
    let mut drop = 0;
    if cut {
        drop = *notes.get(*np)? as usize;
        *np += 1;
    }
    struct Bk {
        n: usize,
        fl: u8,
        head: Vec<u8>,
    }
    let nb = get_var(notes, np)?;
    let mut bks = vec![];
    for _ in 0..nb {
        let n = get_var(notes, np)?;
        let fl = *notes.get(*np)?;
        *np += 1;
        let mut head = vec![];
        if fl & 1 == 0 {
            let hb = get_var(notes, np)?;
            for i in 0..hb {
                head.push(*notes.get(*np + (i >> 3))? >> (i & 7) & 1);
            }
            *np += (hb + 7) >> 3;
        }
        bks.push(Bk { n, fl, head });
    }
    let mut nfix = get_var(notes, np)?;
    let mut gap = if nfix > 0 { get_var(notes, np)? } else { usize::MAX };
    let mut at = 0;
    for b in &bks {
        let kind = b.fl >> 2 & 3;
        o.put((b.fl >> 1 & 1) as u32, 1);
        o.put(kind as u32, 2);
        if kind == 0 {
            for &x in &b.head {
                o.put(x as u32, 1);
            }
            o.put(b.n as u32, 16);
            o.put(b.n as u32 ^ 0xffff, 16);
            if at + b.n > raw.len() || o.n & 7 != 0 {
                return None;
            }
            o.b.extend_from_slice(&raw[at..at + b.n]);
            o.n += b.n * 8;
            at += b.n;
            continue;
        }
        let from = at;
        let mut toks = Vec::with_capacity(b.n);
        for _ in 0..b.n {
            if at >= raw.len() {
                return None;
            }
            let mut t = f.guess(at);
            if gap == 0 {
                let l = get_var(notes, np)?;
                t = if l == 0 {
                    Tok { len: raw[at] as u16, dist: 0 }
                } else {
                    Tok { len: l as u16 + 2, dist: get_var(notes, np)? as u16 }
                };
                nfix -= 1;
                gap = if nfix > 0 { get_var(notes, np)? } else { usize::MAX };
            } else {
                gap = gap.wrapping_sub(1);
            }
            at = f.accept(at, t);
            toks.push(t);
        }
        let open = b.fl >> 4 & 1 == 1;
        let (head, ll, dl);
        if b.fl & 1 == 1 {
            let q = plan(&toks, at - from);
            head = q.head;
            ll = q.ll;
            dl = q.dl;
        } else {
            head = b.head.clone();
            if kind == 1 {
                let fx = fixed_lens();
                ll = fx.0;
                dl = fx.1;
            } else {
                let mut h = BitOut::default();
                for &x in &head {
                    h.put(x as u32, 1);
                }
                let x = read_dyn(&mut BitIn { b: &h.b, pos: 0 })?;
                ll = x.0;
                dl = x.1;
            }
        }
        for &x in &head {
            o.put(x as u32, 1);
        }
        emit(&mut o, &toks, &ll, &dl, !open);
    }
    if cut {
        let keep = o.n.checked_sub(drop)?;
        o.b.truncate(keep >> 3);
    }
    Some(o.b)
}
