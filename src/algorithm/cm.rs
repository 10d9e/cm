//! Context-mixing predictor.
//!
//! Every context keeps, per bit node, an adaptive probability and a short bit
//! history; the history is turned into a probability by a learned map. A run
//! map per context remembers the last byte seen and how often it repeated.
//! These, match models, and an online recurrent network feed a set of logistic
//! mixers chosen by different contexts, a second mixing layer and a final
//! calibration stage.


use super::contexts::{Contexts, NB, NR, NSEL, SEL_SIZE};
use super::num::{axpy, dot, has_wide, prefetch, squash, stretch};
use super::par;

#[derive(Clone, Copy)]
#[repr(C)]
struct Node {
    p: u16,
    h: u8,
    n: u8,
}
#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Slot {
    chk: u32,
    node: [Node; 15],
}
const FRESH: Slot = Slot { chk: 0, node: [Node { p: 32768, h: 1, n: 0 }; 15] };

/// Adaptive probability with a visit count: 22-bit value, 10-bit count.
#[derive(Clone, Copy)]
struct Cell(u32);
impl Cell {
    fn at(p: f64) -> Cell {
        Cell((((p * 4194303.0) as u32) << 10) | 0)
    }
    #[inline(always)]
    fn p16(self) -> usize {
        (self.0 >> 20) as usize // 12 bits
    }
    #[inline(always)]
    fn learn(&mut self, bit: u32, lim: u32, rec: &[u32; 1024]) {
        let n = self.0 & 1023;
        let p = (self.0 >> 10) as i64;
        let t = if bit != 0 { 4194303i64 } else { 0 };
        let q = p + (((t - p) * rec[n as usize] as i64) >> 16);
        self.0 = (q as u32) << 10 | if n < lim { n + 1 } else { n };
    }
}

const NM: usize = 3; // match models
const MINLEN: [usize; NM] = [5, 9, 20];
const EXTRA: usize = 8;
const SMN: usize = 128 + 1024;

struct Match {
    ptr: usize,
    len: usize,
    miss: u32,
    byte: u32, // expected byte | 256, or 0
    cell: usize,
}

pub struct Model {
    wide: bool,
    st: Vec<f32>,        // stretch of a 12-bit probability
    rec: Box<[u32; 1024]>,
    rate: [u32; 256],
    slots: Vec<Slot>,
    smask: usize,
    cur: [u32; NB],
    ni: usize,           // node in the current nibble
    sm: Vec<Cell>,
    smi: [u32; NB],
    runs: Vec<u32>,
    rmask: usize,
    rcur: [u32; NR],
    rval: [u32; NR],     // byte | 256 and count of the live prediction
    rm: Vec<Cell>,
    rmi: [u32; NR],
    pub cx: Contexts,
    mt: [Match; NM],
    mh: Vec<u32>,
    mm: Vec<Cell>,
    n_in: usize,
    x: Vec<f32>,
    w: Vec<Vec<f32>>,
    sel: [usize; NSEL],
    out: [f32; 32],      // first-layer log odds
    outp: [f32; 32],
    w2: Vec<Vec<f32>>,
    sel2: [usize; 3],
    p2: [f32; 3],
    mixed: f32,
    apm: Vec<Vec<f32>>,
    api: [(usize, f32); 4],
    apo: [f32; 4],
    pub c0: u32,
    pub bp: u32,
    t: usize,
    pub netp: f32, // the network's probability of a one
}

#[inline(always)]
fn mix64(a: u64) -> u64 {
    let x = (a ^ a >> 32).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^ x >> 29
}

impl Model {
    pub fn new(size: usize) -> Model {
        let mut st = vec![0f32; 4096];
        for i in 0..4096 {
            st[i] = stretch((i as f64 + 0.5) / 4096.0) as f32;
        }
        let mut rec = Box::new([0u32; 1024]);
        for i in 0..1024 {
            rec[i] = (65536.0 / (i as f64 + 1.6)) as u32;
        }
        let lim = par!(0, 150.0) as usize;
        let mut rate = [0u32; 256];
        for i in 0..256 {
            rate[i] = (65536.0 / (i.min(lim) as f64 + 1.55)) as u32;
        }
        let mut bits = 16;
        while bits < 23 && (1usize << bits) < size * NB {
            bits += 1;
        }
        let mut rb = 12;
        while rb < 22 && (1usize << rb) < size * 2 {
            rb += 1;
        }
        // History map: start from what the history itself suggests.
        let mut one = vec![Cell(0); SMN];
        for (i, c) in one.iter_mut().enumerate() {
            let p = if i < 128 {
                let n = 31 - (i.max(1) as u32).leading_zeros();
                let (mut a, mut b) = (0.4, 0.4);
                for k in 0..n {
                    if i >> (n - 1 - k) & 1 == 1 {
                        a += 1.0;
                        b *= 0.6;
                    } else {
                        b += 1.0;
                        a *= 0.6;
                    }
                }
                a / (a + b)
            } else {
                let q = ((i - 128) >> 5) as f64;
                super::num::squash(((q - 15.5) * 0.5) as f32) as f64
            };
            *c = Cell::at(p.clamp(0.001, 0.999));
        }
        let mut sm = Vec::with_capacity(SMN * NB);
        for _ in 0..NB {
            sm.extend_from_slice(&one);
        }
        let mut rm = vec![Cell(0); NR * 1024];
        for (i, c) in rm.iter_mut().enumerate() {
            let k = (i & 1023) >> 4;
            *c = Cell::at(1.0 - 0.4 / (k as f64 + 1.5));
        }
        let mut mm = vec![Cell(0); NM * 4096];
        for (i, c) in mm.iter_mut().enumerate() {
            let k = (i & 4095) >> 6;
            *c = Cell::at(1.0 - 0.3 / (k as f64 + 1.5));
        }
        let n_in = (NB * 3 + NR + NM * 2 + EXTRA + 15) & !15;
        let mut w = vec![];
        for s in 0..NSEL {
            w.push(vec![par!(1, 0.06) as f32; SEL_SIZE[s] * n_in]);
        }
        let w2 = [256usize, 2048, 2048]
            .iter()
            .map(|&k| vec![1.0 / NSEL as f32; k * 32])
            .collect();
        let line = |k: usize| -> Vec<f32> {
            let mut v = Vec::with_capacity(k * 33);
            for _ in 0..k {
                for j in 0..33 {
                    v.push(squash((j as f32 - 16.0) * 0.75));
                }
            }
            v
        };
        let mut m = Model {
            wide: has_wide(),
            st,
            rec,
            rate,
            slots: vec![FRESH; 1 << bits],
            smask: (1 << bits) - 1,
            cur: [0; NB],
            ni: 0,
            sm,
            smi: [0; NB],
            runs: vec![0; NR << rb],
            rmask: (1 << rb) - 1,
            rcur: [0; NR],
            rval: [0; NR],
            rm,
            rmi: [u32::MAX; NR],
            cx: Contexts::new(size),
            mt: std::array::from_fn(|_| Match { ptr: 0, len: 0, miss: 0, byte: 0, cell: 0 }),
            mh: vec![0; NM << 18],
            mm,
            n_in,
            x: vec![0.0; n_in],
            w,
            sel: [0; NSEL],
            out: [0.0; 32],
            outp: [0.0; 32],
            w2,
            sel2: [0; 3],
            p2: [0.5; 3],
            mixed: 0.0,
            apm: vec![line(65536), line(65536), line(16384), line(65536)],
            api: [(0, 0.0); 4],
            apo: [0.5; 4],
            c0: 1,
            bp: 0,
            t: 0,
            netp: 0.5,
        };
        m.byte_start();
        m
    }

    /// Finds the slot for one context, evicting the least used neighbour.
    #[inline(always)]
    fn find(slots: &mut [Slot], mask: usize, h: u64) -> u32 {
        let chk = (h >> 40) as u32 | 1;
        let base = h as usize & mask;
        let mut worst = (u32::MAX, base);
        for k in 0..4 {
            let i = base ^ k;
            let s = &slots[i];
            if s.chk == chk {
                return i as u32;
            }
            let v = if s.chk == 0 { 0 } else { s.node[0].n as u32 + 1 };
            if v < worst.0 {
                worst = (v, i);
            }
        }
        let i = worst.1;
        slots[i] = FRESH;
        slots[i].chk = chk;
        // Age the others so that stale entries can leave.
        for k in 0..4 {
            let n = &mut slots[base ^ k].node[0].n;
            if (h >> 34) & 3 == 0 && *n > 1 && *n < 40 {
                *n -= 1;
            }
        }
        i as u32
    }

    fn nibble(&mut self) {
        let part = if self.bp == 0 { 0 } else { self.c0 as u64 };
        let mut hs = [0u64; NB];
        for i in 0..NB {
            hs[i] = mix64(self.cx.bit[i].wrapping_add(part.wrapping_mul(0xD6E8_FEB8_6659_FD93)));
            prefetch(&self.slots[hs[i] as usize & self.smask]);
        }
        for i in 0..NB {
            self.cur[i] = Self::find(&mut self.slots, self.smask, hs[i]);
        }
        self.ni = 0;
    }

    fn byte_start(&mut self) {
        for i in 0..NR {
            let h = mix64(self.cx.run[i]);
            let at = (i * (self.rmask + 1)) + (h as usize & self.rmask);
            prefetch(&self.runs[at]);
            self.rcur[i] = at as u32;
            self.rval[i] = (h >> 48) as u32; // check, resolved below
        }
        for i in 0..NR {
            let e = self.runs[self.rcur[i] as usize];
            let chk = self.rval[i];
            self.rval[i] = if e >> 16 == chk && e & 255 != 0 {
                (e >> 8 & 255 | 256) | (e & 255) << 16
            } else {
                0
            };
        }
        self.nibble();
        self.match_find();
        self.predict_inputs();
    }

    fn match_find(&mut self) {
        let n = self.cx.buf.len();
        for k in 0..NM {
            let ml = MINLEN[k];
            if n < ml {
                continue;
            }
            let h = {
                let mut h = 0u64;
                for &b in &self.cx.buf[n - ml..] {
                    h = (h ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23);
                }
                (k << 18) + (mix64(h) >> 46) as usize
            };
            let m = &mut self.mt[k];
            if m.len > 0 {
                if self.cx.buf[m.ptr] == self.cx.buf[n - 1] {
                    m.ptr += 1;
                    if m.len < 65535 {
                        m.len += 1;
                    }
                } else {
                    m.miss += 1;
                    m.ptr += 1;
                    m.len = 1;
                    if m.miss > 8 {
                        m.len = 0;
                    }
                }
            }
            let cand = self.mh[h] as usize;
            if cand > 0 && (m.len < ml) {
                let mut l = 0;
                while l < cand && l < 400 && self.cx.buf[cand - 1 - l] == self.cx.buf[n - 1 - l] {
                    l += 1;
                }
                if l >= ml.min(m.len + 3).max(4) {
                    m.ptr = cand;
                    m.len = l;
                    m.miss = 0;
                }
            }
            self.mh[h] = n as u32;
            m.byte = if m.len > 0 { self.cx.buf[m.ptr] as u32 | 256 } else { 0 };
        }
        // The best live prediction goes to the shared contexts.
        let mut best = (0usize, 0u32);
        for m in self.mt.iter().rev() {
            if m.byte != 0 && m.len > best.0 {
                best = (m.len, m.byte);
            }
        }
        self.cx.expect = best.1;
        self.cx.elen = best.0;
    }

    pub fn predict_inputs(&mut self) {
        let bp = self.bp as usize;
        let mut k = 0;
        let mut seen = 0usize;
        let mut firm = 0usize;
        for i in 0..NB {
            let nd = self.slots[self.cur[i] as usize].node[self.ni];
            let (a, b, c);
            if nd.n == 0 {
                self.smi[i] = u32::MAX;
                a = 0.0;
                b = 0.0;
                c = 0.0;
            } else {
                let p = self.st[nd.p as usize >> 4];
                let idx = if nd.h < 128 {
                    nd.h as usize
                } else {
                    let q = ((p * 2.0 + 16.0).clamp(0.0, 31.0)) as usize;
                    let nq = match nd.n {
                        0..=11 => 0,
                        12..=31 => 1,
                        32..=99 => 2,
                        _ => 3,
                    };
                    128 + (q << 5 | nq << 3 | (nd.h & 7) as usize)
                };
                let j = i * SMN + idx;
                self.smi[i] = j as u32;
                let q = self.sm[j].p16();
                a = p * par!(2, 0.5) as f32;
                b = self.st[q];
                c = (q as f32 - 2047.5) * (par!(3, 2.0) as f32 / 2048.0);
                if i < 8 {
                    seen += 1;
                }
                firm += (nd.h.is_power_of_two() || nd.h == 255 || (nd.h as u32 + 1).is_power_of_two()) as usize;
            }
            self.x[k] = a;
            self.x[k + 1] = b;
            self.x[k + 2] = c;
            k += 3;
        }
        for i in 0..NR {
            let v = self.rval[i];
            let mut s = 0.0;
            self.rmi[i] = u32::MAX;
            if v != 0 && (v & 511) >> (8 - bp) == self.c0 {
                let bit = v >> (7 - bp) & 1;
                let n = (v >> 16).min(63) as usize;
                let j = i * 1024 + (n << 4 | bp << 1 | bit as usize);
                self.rmi[i] = j as u32;
                s = self.st[self.rm[j].p16()];
                if bit == 0 {
                    s = -s;
                }
            }
            self.x[k] = s;
            k += 1;
        }
        let mut mst = 0usize;
        for i in 0..NM {
            let m = &mut self.mt[i];
            let (mut s, mut c) = (0.0, 0.0);
            m.cell = usize::MAX;
            if m.byte != 0 && m.byte >> (8 - bp) == self.c0 {
                let bit = m.byte >> (7 - bp) & 1;
                let l = m.len;
                let lq = if l < 16 { l } else if l < 32 { 16 + (l - 16) / 4 } else if l < 64 { 20 + (l - 32) / 8 } else if l < 512 { 24 + (l - 64) / 64 } else { 31 };
                let j = i * 4096 + ((m.miss.min(3) as usize) << 9 | lq << 4 | bp << 1 | bit as usize);
                m.cell = j;
                let q = self.mm[j].p16();
                s = self.st[q];
                c = (q as f32 - 2047.5) * (2.0 / 2048.0);
                if bit == 0 {
                    s = -s;
                    c = -c;
                }
                mst = mst.max(1 + lq / 4) | (bit as usize) << 4;
            }
            self.x[k] = s;
            self.x[k + 1] = c;
            k += 2;
        }
        let ns = {
            let p = self.netp.clamp(1e-6, 1.0 - 1e-6);
            stretch(p as f64) as f32
        };
        self.x[k] = ns;
        self.x[k + 1] = (self.netp - 0.5) * 4.0;
        self.x[k + 2] = 0.3;
        let nq = ((ns * 2.0 + 12.0).clamp(0.0, 23.0)) as usize;
        self.cx.select(self.c0, self.bp, mst, seen, firm, nq, &mut self.sel);

        // First layer.
        let n = self.n_in;
        let mut x2 = [0f32; 32];
        for s in 0..NSEL {
            let o = self.sel[s] * n;
            let d = dot(self.wide, &self.x, &self.w[s][o..o + n]);
            let d = d.clamp(-14.0, 14.0);
            self.out[s] = d;
            self.outp[s] = squash(d);
            x2[s] = d;
        }
        self.sel2 = [self.c0 as usize, (mst * 8 + bp).min(2047), self.cx.kind2() * 8 + bp];
        let mut d = 0.0;
        for j in 0..3 {
            let o = self.sel2[j] * 32;
            let v = dot(self.wide, &x2, &self.w2[j][o..o + 32]).clamp(-14.0, 14.0);
            self.p2[j] = squash(v);
            d += v;
        }
        self.mixed = d / 3.0;

        // Calibration.
        let c1 = self.cx.c4 & 255;
        let ex = self.cx.expect;
        let exb = if ex != 0 && ex >> (8 - bp) == self.c0 { ex & 255 } else { 0 };
        let ctx = [
            (self.c0 | c1 << 8) as usize,
            (mix64(((self.cx.c4 & 0xffff) << 8 | self.c0) as u64 ^ 0x5555) >> 48) as usize,
            (exb << 6 | (self.cx.elen.min(31) as u32) << 1 | (exb != 0) as u32) as usize & 16383,
            (mix64(((self.cx.c4 & 0xffffff) as u64) << 8 | self.c0 as u64) >> 48) as usize,
        ];
        let pos = ((self.mixed + 12.0) * (1.0 / 0.75)).clamp(0.0, 31.999);
        let lo = pos as usize;
        let fr = pos - lo as f32;
        for j in 0..4 {
            let i = ctx[j] * 33 + lo;
            self.apo[j] = self.apm[j][i] * (1.0 - fr) + self.apm[j][i + 1] * fr;
            self.api[j] = (i, fr);
        }
    }

    /// Probability that the next bit is a one, as a 32-bit fraction.
    pub fn p(&self) -> u32 {
        let p0 = squash(self.mixed) as f64;
        let a = (self.apo[0] + self.apo[1] + self.apo[2] + self.apo[3]) as f64 * 0.25;
        let k = par!(4, 0.4);
        let p = p0 * (1.0 - k) + a * k;
        (p * 4294967296.0).clamp(2048.0, 4294965248.0) as u32
    }

    pub fn update(&mut self, bit: u32) {
        let y = bit as f32;
        // Mixers.
        let warm = 1.0 + par!(5, 6.0) as f32 / (1.0 + self.t as f32 / 3000.0);
        let lr = par!(6, 0.004) as f32 * warm;
        let n = self.n_in;
        for s in 0..NSEL {
            let e = (y - self.outp[s]) * lr;
            let o = self.sel[s] * n;
            axpy(self.wide, e, &self.x, &mut self.w[s][o..o + n]);
        }
        let lr2 = par!(7, 0.001) as f32 * warm;
        for j in 0..3 {
            let e = (y - self.p2[j]) * lr2;
            let o = self.sel2[j] * 32;
            axpy(self.wide, e, &self.out, &mut self.w2[j][o..o + 32]);
        }
        for j in 0..4 {
            let (i, fr) = self.api[j];
            let v = &mut self.apm[j];
            let r = par!(8, 0.02) as f32;
            v[i] += (y - v[i]) * r * (1.0 - fr);
            v[i + 1] += (y - v[i + 1]) * r * fr;
        }
        // Statistics.
        let lim = par!(9, 400.0) as u32;
        for i in 0..NB {
            let nd = &mut self.slots[self.cur[i] as usize].node[self.ni];
            let p = nd.p as i32;
            let t = if bit != 0 { 65535 } else { 0 };
            nd.p = (p + (((t - p) as i64 * self.rate[nd.n as usize] as i64) >> 16) as i32) as u16;
            if nd.n < 255 {
                nd.n += 1;
            }
            let h = (nd.h as u32) << 1 | bit;
            nd.h = if h > 255 { h as u8 | 128 } else { h as u8 };
            let j = self.smi[i];
            if j != u32::MAX {
                self.sm[j as usize].learn(bit, lim, &self.rec);
            }
        }
        let lim = par!(10, 400.0) as u32;
        for i in 0..NR {
            let j = self.rmi[i];
            if j != u32::MAX {
                self.rm[j as usize].learn((j & 1 == bit) as u32, lim, &self.rec);
            }
        }
        for m in &self.mt {
            if m.cell != usize::MAX {
                self.mm[m.cell].learn((m.cell as u32 & 1 == bit) as u32, 500, &self.rec);
            }
        }
        self.c0 = self.c0 << 1 | bit;
        self.bp += 1;
        self.t += 1;
        if self.bp == 8 {
            let c = self.c0 & 255;
            for i in 0..NR {
                let v = self.rval[i];
                let e = &mut self.runs[self.rcur[i] as usize];
                let chk = (mix64(self.cx.run[i]) >> 48) as u32;
                let n = if v == 0 {
                    1
                } else if v & 255 == c {
                    ((v >> 16) + 1).min(255)
                } else {
                    1
                };
                *e = chk << 16 | c << 8 | n;
            }
            self.c0 = 1;
            self.bp = 0;
            self.cx.push(c as u8);
        } else {
            self.ni = (self.ni * 2 + 1 + bit as usize) % 15;
            if self.bp == 4 {
                self.nibble();
            }
        }
    }
    /// Prepares the prediction of the next bit.
    pub fn ready(&mut self) {
        if self.bp == 0 {
            self.byte_start();
        } else {
            self.predict_inputs();
        }
    }
}
