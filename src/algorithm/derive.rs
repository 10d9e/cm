//! Same-length rewrites of fields that follow from the rest of the data: tar
//! header checksums and PDF cross-reference offsets. Each rewrite is undone
//! from its own output and is only kept when that gives back the input.

use std::collections::HashMap;

fn tar_sum(h: &[u8]) -> u32 {
    h.iter().map(|&b| b as u32).sum::<u32>() - h[148..156].iter().map(|&b| b as u32).sum::<u32>() + 256
}
fn tar_text(style: u8, sum: u32) -> [u8; 8] {
    let s = if style == 1 { format!("{:6o}\0 ", sum) } else { format!("{:06o}\0 ", sum) };
    let mut r = [0u8; 8];
    r.copy_from_slice(&s.as_bytes()[..8]);
    r
}
const HIDDEN: [u8; 7] = [b'~', 0, 0, 0, 0, 0, b'~'];
fn hidden(h: &[u8]) -> bool {
    (h[148] == 1 || h[148] == 2) && h[149..156] == HIDDEN
}
fn tar_hide(d: &mut [u8]) -> bool {
    let mut any = false;
    if d.chunks_exact(512).any(hidden) {
        return false; // would be mistaken for a rewritten field
    }
    for h in d.chunks_exact_mut(512) {
        if h[0] == 0 {
            continue;
        }
        let s = tar_sum(h);
        for style in [1, 2] {
            if h[148..156] == tar_text(style, s) {
                h[148] = style;
                h[149..156].copy_from_slice(&HIDDEN);
                any = true;
                break;
            }
        }
    }
    any
}
fn tar_show(d: &mut [u8]) {
    for h in d.chunks_exact_mut(512) {
        if hidden(h) {
            let t = tar_text(h[148], tar_sum(h));
            h[148..156].copy_from_slice(&t);
        }
    }
}

fn number(d: &[u8], p: &mut usize) -> Option<usize> {
    let s = *p;
    let mut v = 0usize;
    while *p < d.len() && d[*p].is_ascii_digit() && *p - s < 10 {
        v = v * 10 + (d[*p] - b'0') as usize;
        *p += 1;
    }
    if *p > s {
        Some(v)
    } else {
        None
    }
}

const BLANK: &[u8; 10] = b"----------";

/// Walks cross-reference tables. `hide` replaces offsets that point at their
/// object by dashes; otherwise dashes become offsets again.
fn xref(d: &mut [u8], hide: bool) -> bool {
    let mut base = None;
    let mut objs: HashMap<(usize, usize), usize> = HashMap::new();
    let mut any = false;
    let mut i = 0;
    while i < d.len() {
        let start = i == 0 || d[i - 1] == b'\n' || d[i - 1] == b'\r';
        if d[i] == b'%' && d[i..].starts_with(b"%PDF-") {
            base = Some(i);
            objs.clear();
            i += 5;
            continue;
        }
        let b = match base {
            Some(b) if start => b,
            _ => {
                i += 1;
                continue;
            }
        };
        if d[i].is_ascii_digit() {
            let mut p = i;
            if let Some(k) = number(d, &mut p) {
                if d.get(p) == Some(&b' ') {
                    p += 1;
                    if let Some(g) = number(d, &mut p) {
                        if d[p..].starts_with(b" obj") {
                            objs.insert((k, g), i - b);
                        }
                    }
                }
            }
        } else if d[i..].starts_with(b"xref") {
            let mut p = i + 4;
            loop {
                while p < d.len() && matches!(d[p], b' ' | b'\r' | b'\n') {
                    p += 1;
                }
                let first = match number(d, &mut p) {
                    Some(v) => v,
                    None => break,
                };
                if d.get(p) != Some(&b' ') {
                    break;
                }
                p += 1;
                let count = match number(d, &mut p) {
                    Some(v) => v,
                    None => break,
                };
                while p < d.len() && matches!(d[p], b' ' | b'\r' | b'\n') {
                    p += 1;
                }
                for k in 0..count {
                    if p + 20 > d.len() || d[p + 10] != b' ' || d[p + 16] != b' ' {
                        break;
                    }
                    let mut q = p + 11;
                    let g = number(d, &mut q);
                    let at = g.and_then(|g| objs.get(&(first.wrapping_add(k), g)));
                    if let (b'n', Some(at)) = (d[p + 17], at) {
                        let t = format!("{:010}", at);
                        if hide && d[p..p + 10] == *t.as_bytes() {
                            d[p..p + 10].copy_from_slice(BLANK);
                            any = true;
                        } else if !hide && d[p..p + 10] == *BLANK {
                            d[p..p + 10].copy_from_slice(t.as_bytes());
                        }
                    }
                    p += 20;
                }
            }
            i = p.max(i + 4);
            continue;
        }
        i += 1;
    }
    any
}

/// Rewrites `d` in place and returns the flags `restore` needs.
pub fn hide(d: &mut Vec<u8>) -> u8 {
    let mut flags = 0;
    let mut t = d.clone();
    if tar_hide(&mut t) {
        let mut u = t.clone();
        tar_show(&mut u);
        if u == *d {
            *d = t;
            flags |= 1;
        }
    }
    let mut t = d.clone();
    if xref(&mut t, true) {
        let mut u = t.clone();
        xref(&mut u, false);
        if u == *d {
            *d = t;
            flags |= 2;
        }
    }
    flags
}
pub fn restore(d: &mut [u8], flags: u8) {
    if flags & 2 != 0 {
        xref(d, false);
    }
    if flags & 1 != 0 {
        tar_show(d);
    }
}
