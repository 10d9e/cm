//! Small numeric kernels. Everything here uses only IEEE add, multiply and
//! divide in a fixed order, so results do not depend on the C library, on the
//! vector width chosen at run time, or on the machine.

/// e^x with a relative error near 1e-7.
#[inline(always)]
pub fn exp(x: f32) -> f32 {
    let x = if x < -87.0 { -87.0 } else if x > 87.0 { 87.0 } else { x };
    let t = x * 1.442_695_04;
    let b = t + 12_582_912.0; // rounds to nearest; the integer sits in the low bits
    let k = b - 12_582_912.0;
    let r = (x - k * 0.693_145_75) - k * 1.428_606_8e-6;
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (0.166_666_67 + r * (0.041_666_67 + r * (0.008_333_334 + r * 0.001_388_889)))));
    p * f32::from_bits(b.to_bits().wrapping_sub(0x4B40_0000 - 127) << 23)
}
#[inline(always)]
pub fn squash(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}
pub fn ln(x: f64) -> f64 {
    let b = x.to_bits();
    let e = (b >> 52) as i64 - 1023;
    let m = f64::from_bits(b & ((1 << 52) - 1) | 1023 << 52);
    let z = (m - 1.0) / (m + 1.0);
    let (mut t, mut s, z2) = (z, 0.0, z * z);
    let mut k = 1.0;
    while k < 60.0 {
        s += t / k;
        t *= z2;
        k += 2.0;
    }
    2.0 * s + e as f64 * 0.693_147_180_559_945_3
}
pub fn stretch(p: f64) -> f64 {
    ln(p / (1.0 - p))
}

#[inline(always)]
pub fn dot_body(a: &[f32], b: &[f32]) -> f32 {
    let mut s = [[0f32; 8]; 2];
    let n = a.len() & !15;
    let (a, b) = (&a[..n], &b[..n]);
    for (x, y) in a.chunks_exact(16).zip(b.chunks_exact(16)) {
        for i in 0..8 {
            s[0][i] += x[i] * y[i];
        }
        for i in 0..8 {
            s[1][i] += x[8 + i] * y[8 + i];
        }
    }
    let mut t = [0f32; 8];
    for i in 0..8 {
        t[i] = s[0][i] + s[1][i];
    }
    ((t[0] + t[4]) + (t[1] + t[5])) + ((t[2] + t[6]) + (t[3] + t[7]))
}
#[inline(always)]
pub fn axpy_body(k: f32, x: &[f32], y: &mut [f32]) {
    let n = x.len() & !7;
    for (x, y) in x[..n].chunks_exact(8).zip(y[..n].chunks_exact_mut(8)) {
        for i in 0..8 {
            y[i] += k * x[i];
        }
    }
}

macro_rules! wide {
    ($name:ident, $body:ident, ($($a:ident : $t:ty),*) $(-> $r:ty)?) => {
        #[inline]
        pub fn $name(wide: bool, $($a: $t),*) $(-> $r)? {
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2")]
                unsafe fn v($($a: $t),*) $(-> $r)? { $body($($a),*) }
                if wide {
                    // SAFETY: `wide` is only set when the CPU reports AVX2.
                    return unsafe { v($($a),*) };
                }
            }
            let _ = wide;
            $body($($a),*)
        }
    };
}


wide!(dot, dot_body, (a: &[f32], b: &[f32]) -> f32);
wide!(axpy, axpy_body, (k: f32, x: &[f32], y: &mut [f32]));

pub fn has_wide() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        return std::arch::is_x86_feature_detected!("avx2");
    }
    #[allow(unreachable_code)]
    false
}

#[inline(always)]
pub fn prefetch<T>(p: *const T) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        // SAFETY: prefetch never faults.
        std::arch::x86_64::_mm_prefetch(p as *const i8, std::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}
