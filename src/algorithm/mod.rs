//! Algorithm entry point.
//!
//! compress = unpack embedded DEFLATE data, then code the bytes with a
//! context-mixing model. The frozen contract is the pair of signatures below.

mod coder;
mod cm;
mod container;
mod contexts;
mod deflate;
mod derive;
mod num;

macro_rules! par {
    ($i:expr, $d:expr) => {
        $d
    };
}
pub(crate) use par;

use cm::Model;
use coder::{Decoder, Encoder};
use std::sync::{Condvar, Mutex};

/// Limits how many models are alive at once: the harness starts one thread per
/// file and each model holds large tables. It only affects when work runs.
struct Gate(Mutex<usize>, Condvar);
static GATE: Gate = Gate(Mutex::new(1), Condvar::new());
struct Pass;
impl Pass {
    fn take() -> Pass {
        let mut n = GATE.0.lock().unwrap();
        while *n == 0 {
            n = GATE.1.wait(n).unwrap();
        }
        *n -= 1;
        Pass
    }
}
impl Drop for Pass {
    fn drop(&mut self) {
        *GATE.0.lock().unwrap() += 1;
        GATE.1.notify_one();
    }
}

/// Compress `input` into a self-describing byte stream.
pub fn compress(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        return vec![];
    }
    let _pass = Pass::take();
    let mut plain = input.to_vec();
    let flags = derive::hide(&mut plain);
    let (mut data, side) = container::unpack(&plain);
    let mut out = vec![];
    deflate::put_var(&mut out, data.len());
    deflate::put_var(&mut out, side.len() << 2 | flags as usize);
    data.extend_from_slice(&side);
    let mut e = Encoder::new();
    let mut m = Model::new(data.len());
    for &c in &data {
        for i in (0..8).rev() {
            let bit = (c >> i & 1) as u32;
            e.put(bit, m.p());
            m.update(bit);
            m.ready();
        }
    }
    out.extend(e.finish());
    out
}

/// Decompress a stream produced by `compress`.
pub fn decompress(input: &[u8]) -> Vec<u8> {
    let mut p = 0;
    let (n, k) = match (deflate::get_var(input, &mut p), deflate::get_var(input, &mut p)) {
        (Some(n), Some(k)) => (n, k),
        _ => return vec![],
    };
    let (k, flags) = (k >> 2, k as u8 & 3);
    let _pass = Pass::take();
    let mut d = Decoder::new(&input[p..]);
    let mut m = Model::new(n + k);
    let mut data = Vec::with_capacity(n + k);
    for _ in 0..n + k {
        let mut c = 0u32;
        for _ in 0..8 {
            let bit = d.get(m.p());
            m.update(bit);
            m.ready();
            c = c << 1 | bit;
        }
        data.push(c as u8);
    }
    let side = data.split_off(n);
    let mut out = container::repack(&data, &side).unwrap_or_default();
    derive::restore(&mut out, flags);
    out
}
