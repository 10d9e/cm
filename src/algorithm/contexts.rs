//! Byte-level context construction: plain orders, words, columns, records,
//! markup nesting, and text drawn with PDF operators.

pub const NB: usize = 46; // contexts with bit-level statistics
pub const NR: usize = 56; // contexts with a run map
pub const NSEL: usize = 16;
pub const SEL_SIZE: [usize; NSEL] = [
    256, 2048, 2048, 2048, 2048, 2048, 2048, 2048, 2048, 2048, 2048, 1536, 2048, 2048, 2048, 2048,
];

pub struct Contexts {
    pub bit: [u64; NB],
    pub run: [u64; NR],
    pub buf: Vec<u8>,
    pub c4: u32,
    c8: u32,
    pub expect: u32,
    pub elen: usize,
    word: [u64; 5], // current word and the ones before it
    wlen: usize,
    raww: u64,
    line: usize, // start of this line
    prev: usize, // start of the line above
    first: u64,  // opening bytes of this line
    pfirst: u64,
    mask: u64,   // recent byte classes
    // Shown text: letters inside PDF strings, or text outside tags.
    shown: u64,
    sword: u64,
    sprev: u64,
    in_str: bool,
    pdf: u32,
    num: i32,
    neg: bool,
    space: u64, // last wide gap in the line
    since: usize,
    // Markup.
    tags: Vec<u64>,
    tag: u64,
    in_tag: u8, // 0 text, 1 name, 2 attributes
    closing: bool,
    attr: u64,
    quote: u8,
    // Records.
    last: [[u32; 4]; 256],
    vote: [u32; 1024],
    period: usize,
    nz: usize, // zero-run length
}

#[inline(always)]
fn h2(a: u64, b: u64) -> u64 {
    (a.rotate_left(17) ^ b).wrapping_mul(0xA24B_AED4_963E_E407).rotate_left(31) ^ a
}
#[inline(always)]
fn class(c: u8) -> u64 {
    match c {
        b'a'..=b'z' => 1,
        b'A'..=b'Z' => 2,
        b'0'..=b'9' => 3,
        b' ' => 4,
        b'\n' | b'\r' => 5,
        0 => 6,
        128..=255 => 7,
        1..=31 => 8,
        b'.' | b',' | b';' | b':' | b'!' | b'?' => 9,
        b'<' | b'(' | b'[' | b'{' => 10,
        b'>' | b')' | b']' | b'}' => 11,
        b'"' | b'\'' => 12,
        b'-' | b'_' => 13,
        b'/' | b'\\' => 14,
        _ => 15,
    }
}

impl Contexts {
    pub fn new(size: usize) -> Contexts {
        Contexts {
            bit: [0; NB],
            run: [0; NR],
            buf: Vec::with_capacity(size),
            c4: 0,
            c8: 0,
            expect: 0,
            elen: 0,
            word: [0; 5],
            wlen: 0,
            raww: 0,
            line: 0,
            prev: 0,
            first: 0,
            pfirst: 0,
            mask: 0,
            shown: 0,
            sword: 0,
            sprev: 0,
            in_str: false,
            pdf: 0,
            num: 0,
            neg: false,
            space: 0,
            since: 0,
            tags: vec![],
            tag: 0,
            in_tag: 0,
            closing: false,
            attr: 0,
            quote: 0,
            last: [[0; 4]; 256],
            vote: [0; 1024],
            period: 1,
            nz: 0,
        }
    }

    #[inline(always)]
    fn at(&self, back: usize) -> u8 {
        let n = self.buf.len();
        if back <= n && back > 0 {
            self.buf[n - back]
        } else {
            0
        }
    }

    fn show(&mut self, c: u8) {
        let l = c.to_ascii_lowercase();
        if self.shown as u8 == b' ' && c == b' ' {
            return;
        }
        self.shown = self.shown << 8 | c as u64;
        if l.is_ascii_alphabetic() || c >= 128 {
            self.sword = h2(self.sword, l as u64);
        } else if self.sword != 0 {
            self.sprev = self.sword;
            self.sword = 0;
        }
    }

    pub fn push(&mut self, c: u8) {
        let before = self.c4 as u8;
        self.buf.push(c);
        let n = self.buf.len();
        self.c8 = self.c8 << 8 | self.c4 >> 24;
        self.c4 = self.c4 << 8 | c as u32;
        self.mask = self.mask << 4 | class(c);
        self.nz = if c == 0 { self.nz + 1 } else { 0 };

        // Words.
        let l = c.to_ascii_lowercase();
        if l.is_ascii_alphabetic() || c >= 128 {
            self.word[0] = h2(self.word[0], l as u64);
            self.wlen += 1;
        } else if self.word[0] != 0 {
            for k in (1..5).rev() {
                self.word[k] = self.word[k - 1];
            }
            self.word[0] = 0;
            self.wlen = 0;
        }
        self.raww = if c > 32 { h2(self.raww, c as u64) } else { 0 };

        // Lines.
        if c == b'\n' || (c == b'\r' && before != b'\n') || (before == b'\r' && c != b'\n' && n - self.line > 1) {
            if !(c == b'\n' && before == b'\r' && n - self.line == 1) {
                self.prev = self.line;
            }
            self.line = n;
            self.pfirst = self.first;
            self.first = 0;
        }
        if n - self.line <= 4 && n > self.line {
            self.first = self.first << 8 | c as u64;
        }

        // PDF text operators: strings with kerning numbers between them.
        self.since += 1;
        if c == b'(' && before != b'\\' && matches!(before, b'[' | b')' | b' ' | b'\n' | b'0'..=b'9') {
            if self.pdf > 0 && !self.in_str {
                let v = if self.neg { -self.num } else { self.num };
                if v <= -200 || before == b'[' {
                    self.show(b' ');
                }
                if v <= -200 {
                    self.space = v as u64;
                }
            }
            self.in_str = true;
            self.since = 0;
        } else if self.in_str && c == b')' && before != b'\\' {
            self.in_str = false;
            self.num = 0;
            self.neg = false;
            self.since = 0;
        } else if self.in_str {
            if self.pdf > 0 {
                self.show(c);
            }
        } else if c.is_ascii_digit() {
            self.num = (self.num * 10 + (c - b'0') as i32).min(100_000);
        } else if c == b'-' {
            self.neg = true;
        } else {
            if c == b'j' || c == b'J' {
                if before == b'T' {
                    self.pdf = 4000;
                    self.show(b' ');
                }
            }
            self.num = 0;
            self.neg = false;
        }
        if self.pdf > 0 {
            self.pdf -= 1;
        }

        // Markup.
        match self.in_tag {
            0 => {
                if c == b'<' {
                    self.in_tag = 1;
                    self.tag = 0;
                    self.closing = false;
                    self.attr = 0;
                } else if self.pdf == 0 {
                    self.show(if c < 32 { b' ' } else { c });
                }
            }
            1 => {
                if c == b'/' && before == b'<' {
                    self.closing = true;
                } else if c == b'>' || c <= b' ' || c == b'/' {
                    if self.closing {
                        // Pop to the matching name if it is near the top.
                        let k = self.tags.iter().rev().take(4).position(|&t| t == self.tag);
                        if let Some(k) = k {
                            let l = self.tags.len() - k - 1;
                            self.tags.truncate(l);
                        } else {
                            self.tags.pop();
                        }
                    } else if c != b'/' && self.tag != 0 {
                        if self.tags.len() > 200 {
                            self.tags.remove(0);
                        }
                        self.tags.push(self.tag);
                    }
                    self.in_tag = if c == b'>' { 0 } else { 2 };
                } else if self.tag == 0 && !(c.is_ascii_alphabetic() || c == b'!' || c == b'?') {
                    self.in_tag = 0;
                } else {
                    self.tag = h2(self.tag, c as u64);
                }
            }
            _ => {
                if self.quote != 0 {
                    if c == self.quote {
                        self.quote = 0;
                    }
                } else if c == b'>' {
                    if before == b'/' && !self.closing {
                        self.tags.pop();
                    }
                    self.in_tag = 0;
                } else if c == b'"' || c == b'\'' {
                    self.quote = c;
                } else if c <= b' ' {
                    self.attr = 0;
                } else if c != b'=' {
                    self.attr = h2(self.attr, c as u64);
                }
                if c == b'\n' && self.quote == 0 && n - self.line > 2000 {
                    self.in_tag = 0;
                }
            }
        }

        // Records: vote for the distance at which bytes recur.
        let q = self.last[c as usize];
        let d1 = n as u32 - q[0];
        if d1 > 1 && d1 < 1024 && q[0] - q[1] == d1 && (d1 > 3 || q[1] - q[2] == d1) {
            self.vote[d1 as usize] += 16;
            if self.vote[d1 as usize] > 600 {
                for v in self.vote.iter_mut() {
                    *v = *v * 3 / 4;
                }
            }
            if self.vote[d1 as usize] > self.vote[self.period] + 32 {
                self.period = d1 as usize;
            }
        }
        self.last[c as usize] = [n as u32, q[0], q[1], q[2]];
        self.build();
    }

    fn build(&mut self) {
        let n = self.buf.len();
        let c4 = self.c4 as u64;
        let c8 = self.c8 as u64;
        let h8 = c8 << 32 | c4;
        let c1 = c4 & 255;
        let col = (n - self.line).min(400) as u64;
        let above = if self.prev + (col as usize) < self.line { self.buf[self.prev + col as usize] as u64 } else { 10 };
        let above2 = if self.prev + (col as usize) + 1 < self.line { self.buf[self.prev + col as usize + 1] as u64 } else { 10 };
        let r = self.period;
        let (r1, r2, r3) = (self.at(r) as u64, self.at(2 * r) as u64, self.at(r + 1) as u64);
        let w = &self.word;
        let sh = self.shown;
        let top = self.tags.last().copied().unwrap_or(0);
        let top2 = if self.tags.len() > 1 { self.tags[self.tags.len() - 2] } else { 0 };
        let state = (self.in_str as u64) | (self.in_tag as u64) << 1 | ((self.pdf > 0) as u64) << 3 | ((self.quote != 0) as u64) << 4;
        let num = if self.in_str { 0 } else { (self.num as u64) << 1 | self.neg as u64 };
        // Digits collapse so that numbers of one shape share a context.
        let mut m = self.mask;
        let a4 = (n & 3) as u64;

        let list: [u64; NB] = [
            0,
            c1,
            c4 & 0xffff,
            c4 & 0xffffff,
            c4,
            h8 & 0xff_ffff_ffff,
            h8 & 0xffff_ffff_ffff,
            h8,
            // Words.
            h2(w[0], 0),
            h2(w[0], c1 << 8 | 1),
            h2(h2(w[0], c1), w[1]),
            h2(h2(w[0], w[1]), w[2]),
            h2(h2(w[0], c1), w[2]),
            h2(w[1], c4 & 0xffff),
            h2(self.raww, c1),
            // Shown text.
            h2(sh & 0xffff, state),
            h2(sh & 0xffffff, state),
            h2(sh & 0xffff_ffff, state),
            h2(sh & 0xffff_ffff_ffff, state),
            h2(self.sword, state),
            h2(h2(self.sword, self.sprev), state),
            h2(sh & 0xffff, num << 8 | state),
            h2(self.space, num << 8 | state),
            h2(sh & 0xff, h2(self.space, num << 8 | state)),
            // Lines and columns.
            h2(above, c1 << 8 | 1),
            h2(col, above),
            h2(above << 8 | above2, c4 & 0xffff),
            h2(self.first, col.min(8)),
            h2(self.pfirst, h2(self.first, c1)),
            // Shape.
            m & 0xffff_ffff,
            h2(m & 0xffff, c1),
            h2(m & 0xffff_ffff_ffff, c1),
            // Sparse.
            c4 & 0xff00,
            c4 & 0xffff00,
            c4 & 0xff00ff,
            h2(c4 >> 16, 3),
            c4 & 0xf0f0f0f0,
            // Records.
            h2(r1 << 8 | c1, r as u64),
            h2(r1 << 16 | r2 << 8 | r3, 5),
            h2((n % r) as u64, r as u64),
            h2(a4 << 8 | c1, c8 & 0xff),
            h2(a4, c4 >> 24 | (c8 & 0xff000000) >> 16),
            // Markup.
            h2(top, h2(self.tag, state)),
            h2(h2(top, top2), h2(self.raww, state)),
            h2(self.attr, h2(self.tag, c1)),
            // What the match model expects.
            h2(self.expect as u64 | (self.elen.min(15) as u64) << 9, c1),
        ];
        for i in 0..NB {
            self.bit[i] = h2(list[i], (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
        let extra: [u64; NR - NB + 1] = [
            h2(h8, self.at(9) as u64),
            h2(h2(h8, self.at(9) as u64), (self.at(10) as u64) << 8 | self.at(11) as u64),
            h2(h2(w[0], w[1]), h2(w[2], w[3])),
            h2(h2(w[1], w[2]), c1),
            h2(self.shown, state),
            h2(h2(top, top2), h2(self.tag, c1)),
            h2(h2(self.first, above), c4 & 0xffffff),
            h2(self.sprev, h2(self.sword, c1)),
            h2(r1 << 8 | r3, c4 & 0xffff),
            h2(h2(w[0], w[2]), w[3]),
            h2(col, c4 & 0xffff),
        ];
        // Order 0 has no use for a run map; everything else has one.
        self.run[..NB - 1].copy_from_slice(&self.bit[1..]);
        for i in 0..NR - NB + 1 {
            self.run[NB - 1 + i] = h2(extra[i], (i as u64 + 101).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
        m = 0;
        let _ = m;
    }

    pub fn kind2(&self) -> usize {
        let c = class(self.c4 as u8) as usize;
        c << 4 | class((self.c4 >> 8) as u8) as usize
    }

    #[allow(clippy::too_many_arguments)]
    pub fn select(&self, c0: u32, bp: u32, mst: usize, seen: usize, firm: usize, nq: usize, s: &mut [usize; NSEL]) {
        let bp = bp as usize;
        let c1 = (self.c4 & 255) as usize;
        let c2 = (self.c4 >> 8 & 255) as usize;
        let c3 = (self.c4 >> 16 & 255) as usize;
        let k1 = class(c1 as u8) as usize;
        let k2 = class(c2 as u8) as usize;
        let k3 = class(c3 as u8) as usize;
        let state = (self.in_str as usize) | (self.in_tag as usize) << 1 | ((self.pdf > 0) as usize) << 3 | ((self.quote != 0) as usize) << 4;
        let col = (self.buf.len() - self.line).min(255);
        let ex = if self.expect != 0 && self.expect >> (8 - bp) == c0 { self.expect as usize & 255 } else { 0 };
        let r1 = self.at(self.period) as usize;
        let v = [
            c0 as usize,
            c1 << 3 | bp,
            c2 << 3 | bp,
            mst << 3 | bp,
            (k1 << 4 | k2) << 3 | bp,
            state << 6 | (seen.min(7)) << 3 | bp,
            col << 3 | bp,
            self.wlen.min(15) << 7 | (k1 & 15) << 3 | bp,
            seen << 7 | (firm / 3).min(15) << 3 | bp,
            ex << 3 | bp,
            r1 << 3 | bp,
            nq << 6 | (mst.min(15) >> 1) << 3 | bp,
            (k3 << 4 | k2) << 3 | bp,
            (self.period.min(63) << 2 | (self.buf.len() & 3)) << 3 | bp,
            (firm.min(47)) << 3 | bp,
            ((self.tag as usize ^ self.tags.last().copied().unwrap_or(0) as usize) & 255) << 3 | bp,
        ];
        for i in 0..NSEL {
            debug_assert!(v[i] < SEL_SIZE[i]);
            s[i] = v[i].min(SEL_SIZE[i] - 1);
        }
    }
}
