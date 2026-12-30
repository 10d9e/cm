//! Binary arithmetic coder with 64-bit bounds and 32-bit probabilities.

pub struct Encoder {
    lo: u64,
    hi: u64,
    out: Vec<u8>,
}
#[inline(always)]
fn split(lo: u64, hi: u64, p: u32) -> u64 {
    lo + (((hi - lo) as u128 * p as u128) >> 32) as u64
}
impl Encoder {
    pub fn new() -> Self {
        Encoder { lo: 0, hi: u64::MAX, out: vec![] }
    }
    /// `p` is the probability of a one, in 1..2^32.
    pub fn put(&mut self, bit: u32, p: u32) {
        let m = split(self.lo, self.hi, p);
        if bit != 0 {
            self.hi = m;
        } else {
            self.lo = m + 1;
        }
        while (self.lo ^ self.hi) >> 56 == 0 {
            self.out.push((self.hi >> 56) as u8);
            self.lo <<= 8;
            self.hi = self.hi << 8 | 255;
        }
    }
    /// Ends with the fewest bytes that stay inside the interval when the
    /// decoder reads zeros past the end.
    pub fn finish(mut self) -> Vec<u8> {
        if self.lo > 0 {
            for n in 1..=8 {
                let keep = u64::MAX << (64 - 8 * n);
                let v = self.lo.checked_add(!keep).map(|x| x & keep);
                if let Some(v) = v {
                    if v <= self.hi {
                        self.out.extend_from_slice(&v.to_be_bytes()[..n]);
                        break;
                    }
                }
            }
        }
        while self.out.last() == Some(&0) {
            self.out.pop();
        }
        self.out
    }
}

pub struct Decoder<'a> {
    lo: u64,
    hi: u64,
    x: u64,
    b: &'a [u8],
    i: usize,
}
impl<'a> Decoder<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        let mut d = Decoder { lo: 0, hi: u64::MAX, x: 0, b, i: 0 };
        for _ in 0..8 {
            d.shift();
        }
        d
    }
    fn shift(&mut self) {
        self.x = self.x << 8 | self.b.get(self.i).copied().unwrap_or(0) as u64;
        self.i += 1;
    }
    pub fn get(&mut self, p: u32) -> u32 {
        let m = split(self.lo, self.hi, p);
        let bit = (self.x <= m) as u32;
        if bit != 0 {
            self.hi = m;
        } else {
            self.lo = m + 1;
        }
        while (self.lo ^ self.hi) >> 56 == 0 {
            self.lo <<= 8;
            self.hi = self.hi << 8 | 255;
            self.shift();
        }
        bit
    }
}
