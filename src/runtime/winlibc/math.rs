// SPDX-License-Identifier: Apache-2.0

//! Mathematics. Android's `long double` is a 128-bit number that travels in
//! one vector register; its few users get the precision of a `double`.

use std::arch::x86_64::__m128i;
use std::ffi::c_int;

use super::*;

pub(super) fn from_quad(bits: u128) -> f64 {
    let sign = ((bits >> 127) as u64) << 63;
    let exponent = (bits >> 112 & 0x7fff) as i32;
    let fraction = bits & ((1 << 112) - 1);
    if exponent == 0x7fff {
        let fraction = u64::from(fraction != 0) << 51;
        return f64::from_bits(sign | 0x7ff << 52 | fraction);
    }
    // 62 bits, the lowest of which stands for all that were cut off.
    let mantissa =
        ((1_u128 << 112 | fraction) >> 51) as u64 | u64::from(fraction & ((1 << 51) - 1) != 0);
    let size = if exponent == 0 {
        0.0
    } else {
        scale(mantissa as f64, exponent - 16_383 - 61)
    };
    f64::from_bits(size.to_bits() | sign)
}

pub(super) fn to_quad(value: f64) -> u128 {
    let bits = value.to_bits();
    let sign = u128::from(bits >> 63) << 127;
    let (field, fraction) = ((bits >> 52 & 0x7ff) as i32, bits & ((1 << 52) - 1));
    let (exponent, fraction) = match (field, fraction) {
        (0, 0) => return sign,
        (0x7ff, _) => (0x7fff, fraction),
        (0, _) => {
            let shift = fraction.leading_zeros() as i32 - 11;
            (1 - shift + 15_360, fraction << shift & ((1 << 52) - 1))
        }
        _ => (field + 15_360, fraction),
    };
    sign | (exponent as u128) << 112 | u128::from(fraction) << 60
}

fn get(value: __m128i) -> f64 {
    from_quad(unsafe { std::mem::transmute::<__m128i, u128>(value) })
}

fn put(value: f64) -> __m128i {
    unsafe { std::mem::transmute(to_quad(value)) }
}

/// `value * 2^exponent`, rounded once.
pub(super) fn scale(mut value: f64, mut exponent: i32) -> f64 {
    let power = |exponent: i32| f64::from_bits(((exponent + 1023) as u64) << 52);
    while exponent > 1023 {
        if value.is_infinite() || value == 0.0 {
            return value;
        }
        value *= power(1023);
        exponent -= 1023;
    }
    // Stays clear of subnormal numbers until the last step.
    while exponent < -1022 {
        if value == 0.0 {
            return value;
        }
        value *= power(-1022 + 53);
        exponent += 1022 - 53;
    }
    value * power(exponent)
}

fn split(value: f64) -> (f64, i32) {
    if value == 0.0 || !value.is_finite() {
        return (value, 0);
    }
    let (value, shift) = if value.abs() < f64::MIN_POSITIVE {
        (value * scale(1.0, 64), -64)
    } else {
        (value, 0)
    };
    let bits = value.to_bits();
    let exponent = (bits >> 52 & 0x7ff) as i32 - 1022;
    (
        f64::from_bits(bits & !(0x7ff << 52) | 1022 << 52),
        exponent + shift,
    )
}

macro_rules! unary {
    ($($double:ident $float:ident $method:ident;)*) => { $(
        pub(super) extern "sysv64" fn $double(value: f64) -> f64 { value.$method() }
        pub(super) extern "sysv64" fn $float(value: f32) -> f32 { value.$method() }
    )* };
}
unary! {
    acos acosf acos; asin asinf asin; atan atanf atan; cbrt cbrtf cbrt; ceil ceilf ceil;
    cos cosf cos; cosh coshf cosh; exp expf exp; exp2 exp2f exp2; expm1 expm1f exp_m1;
    floor floorf floor; log logf ln; log10 log10f log10; log2 log2f log2; round roundf round;
    sin sinf sin; sinh sinhf sinh; tan tanf tan; tanh tanhf tanh; trunc truncf trunc;
    sqrt sqrtf sqrt; log1p log1pf ln_1p; fabs fabsf abs; asinh asinhf asinh; acosh acoshf acosh;
    atanh atanhf atanh; rint rintf round_ties_even; nearbyint nearbyintf round_ties_even;
}

macro_rules! binary {
    ($($double:ident $float:ident $method:ident;)*) => { $(
        pub(super) extern "sysv64" fn $double(a: f64, b: f64) -> f64 { a.$method(b) }
        pub(super) extern "sysv64" fn $float(a: f32, b: f32) -> f32 { a.$method(b) }
    )* };
}
binary! {
    atan2 atan2f atan2; hypot hypotf hypot; pow powf powf; fmax fmaxf max; fmin fminf min;
    copysign copysignf copysign;
}

pub(super) extern "sysv64" fn fmod(a: f64, b: f64) -> f64 {
    a % b
}
pub(super) extern "sysv64" fn fmodf(a: f32, b: f32) -> f32 {
    a % b
}

extern "C" {
    fn erf(value: f64) -> f64;
    fn erfc(value: f64) -> f64;
    #[link_name = "lgamma"]
    fn host_lgamma(value: f64) -> f64;
    #[link_name = "tgamma"]
    fn host_tgamma(value: f64) -> f64;
}
pub(super) extern "sysv64" fn guest_erf(value: f64) -> f64 {
    unsafe { erf(value) }
}
pub(super) extern "sysv64" fn guest_erfc(value: f64) -> f64 {
    unsafe { erfc(value) }
}
pub(super) extern "sysv64" fn erff(value: f32) -> f32 {
    unsafe { erf(value.into()) as f32 }
}
pub(super) extern "sysv64" fn erfcf(value: f32) -> f32 {
    unsafe { erfc(value.into()) as f32 }
}
pub(super) extern "sysv64" fn lgamma(value: f64) -> f64 {
    unsafe { host_lgamma(value) }
}
pub(super) extern "sysv64" fn tgamma(value: f64) -> f64 {
    unsafe { host_tgamma(value) }
}

pub(super) extern "sysv64" fn finitef(value: f32) -> c_int {
    value.is_finite().into()
}

pub(super) extern "sysv64" fn fma(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}
pub(super) extern "sysv64" fn fmaf(a: f32, b: f32, c: f32) -> f32 {
    a.mul_add(b, c)
}
// Android's `long double` has 128 bits, and travels like this type.
#[allow(improper_ctypes_definitions)]
mod long_double {
    use super::*;

    pub(in crate::runtime::winlibc) extern "sysv64" fn fmal(
        a: __m128i,
        b: __m128i,
        c: __m128i,
    ) -> __m128i {
        put(get(a).mul_add(get(b), get(c)))
    }
    pub(in crate::runtime::winlibc) extern "sysv64" fn powl(a: __m128i, b: __m128i) -> __m128i {
        put(get(a).powf(get(b)))
    }
    pub(in crate::runtime::winlibc) extern "sysv64" fn roundl(value: __m128i) -> __m128i {
        put(get(value).round())
    }
    pub(in crate::runtime::winlibc) extern "sysv64" fn llroundl(value: __m128i) -> i64 {
        get(value).round() as i64
    }
    pub(in crate::runtime::winlibc) unsafe extern "sysv64" fn strtold(
        text: *const c_char,
        end: *mut *mut c_char,
    ) -> __m128i {
        put(convert::strtod(text, end))
    }
}
pub(super) use long_double::*;

pub(super) unsafe extern "sysv64" fn frexp(value: f64, exponent: *mut c_int) -> f64 {
    let (fraction, power) = split(value);
    *exponent = power;
    fraction
}
pub(super) unsafe extern "sysv64" fn frexpf(value: f32, exponent: *mut c_int) -> f32 {
    frexp(value.into(), exponent) as f32
}
pub(super) extern "sysv64" fn ldexp(value: f64, exponent: c_int) -> f64 {
    scale(value, exponent)
}
pub(super) extern "sysv64" fn ldexpf(value: f32, exponent: c_int) -> f32 {
    scale(value.into(), exponent) as f32
}
pub(super) extern "sysv64" fn ilogb(value: f64) -> c_int {
    if value == 0.0 {
        return -c_int::MAX;
    }
    if !value.is_finite() {
        return c_int::MAX;
    }
    split(value).1 - 1
}
pub(super) extern "sysv64" fn logb(value: f64) -> f64 {
    match value {
        0.0 => f64::NEG_INFINITY,
        value if !value.is_finite() => value.abs(),
        value => f64::from(ilogb(value)),
    }
}

pub(super) unsafe extern "sysv64" fn modf(value: f64, whole: *mut f64) -> f64 {
    *whole = value.trunc();
    let rest = if value.is_infinite() {
        0.0
    } else {
        value - value.trunc()
    };
    rest.copysign(value)
}
pub(super) unsafe extern "sysv64" fn modff(value: f32, whole: *mut f32) -> f32 {
    *whole = value.trunc();
    let rest = if value.is_infinite() {
        0.0
    } else {
        value - value.trunc()
    };
    rest.copysign(value)
}

pub(super) extern "sysv64" fn lround(value: f64) -> i64 {
    value.round() as i64
}
pub(super) extern "sysv64" fn lroundf(value: f32) -> i64 {
    value.round() as i64
}
pub(super) extern "sysv64" fn lrint(value: f64) -> i64 {
    value.round_ties_even() as i64
}
pub(super) extern "sysv64" fn lrintf(value: f32) -> i64 {
    value.round_ties_even() as i64
}

pub(super) unsafe extern "sysv64" fn nan(_payload: *const c_char) -> f64 {
    f64::NAN
}

pub(super) extern "sysv64" fn nextafter(from: f64, to: f64) -> f64 {
    match from.partial_cmp(&to) {
        None => f64::NAN,
        Some(std::cmp::Ordering::Less) => from.next_up(),
        Some(std::cmp::Ordering::Greater) => from.next_down(),
        Some(std::cmp::Ordering::Equal) => to,
    }
}
pub(super) extern "sysv64" fn nextafterf(from: f32, to: f32) -> f32 {
    match from.partial_cmp(&to) {
        None => f32::NAN,
        Some(std::cmp::Ordering::Less) => from.next_up(),
        Some(std::cmp::Ordering::Greater) => from.next_down(),
        Some(std::cmp::Ordering::Equal) => to,
    }
}

/// The IEEE remainder and the last bits of the quotient. `f32` values fit into
/// `f64` exactly, and so does each step here.
fn remainder(a: f64, b: f64) -> (f64, c_int) {
    if b == 0.0 || !a.is_finite() || b.is_nan() {
        return (f64::NAN, 0);
    }
    if b.is_infinite() {
        return (a, 0);
    }
    let (size, step) = (a.abs(), b.abs());
    let mut rest = size % (step * 8.0);
    if !rest.is_finite() {
        rest = size;
    }
    let mut quotient = 0;
    for power in [4, 2, 1] {
        if rest >= step * f64::from(power) {
            rest -= step * f64::from(power);
            quotient += power;
        }
    }
    let twice = rest * 2.0;
    if twice > step || (twice == step && quotient & 1 == 1) {
        rest -= step;
        quotient += 1;
    }
    let quotient = quotient & 7;
    let is_negative = a.is_sign_negative() != b.is_sign_negative();
    let rest = if a.is_sign_negative() { -rest } else { rest };
    (rest, if is_negative { -quotient } else { quotient })
}

pub(super) extern "sysv64" fn remainderf(a: f32, b: f32) -> f32 {
    remainder(a.into(), b.into()).0 as f32
}
pub(super) unsafe extern "sysv64" fn remquof(a: f32, b: f32, quotient: *mut c_int) -> f32 {
    let (rest, bits) = remainder(a.into(), b.into());
    *quotient = bits;
    rest as f32
}
pub(super) extern "sysv64" fn guest_remainder(a: f64, b: f64) -> f64 {
    remainder(a, b).0
}

pub(super) unsafe extern "sysv64" fn sincos(value: f64, sine: *mut f64, cosine: *mut f64) {
    (*sine, *cosine) = value.sin_cos();
}
pub(super) unsafe extern "sysv64" fn sincosf(value: f32, sine: *mut f32, cosine: *mut f32) {
    (*sine, *cosine) = value.sin_cos();
}

#[repr(C)]
pub(super) struct Quotient {
    quot: c_long,
    rem: c_long,
}
pub(super) extern "sysv64" fn ldiv(value: c_long, divisor: c_long) -> Quotient {
    Quotient {
        quot: value.wrapping_div(divisor),
        rem: value.wrapping_rem(divisor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_keep_every_double() {
        let values = [
            0.0,
            -0.0,
            1.0,
            -1.5,
            0.1,
            f64::MAX,
            f64::MIN_POSITIVE,
            5e-324,
            f64::INFINITY,
        ];
        for value in values {
            assert_eq!(from_quad(to_quad(value)).to_bits(), value.to_bits());
        }
        assert!(from_quad(to_quad(f64::NAN)).is_nan());
        // 1.0 as a C compiler for Android writes it.
        assert_eq!(to_quad(1.0), 0x3fff_u128 << 112);
    }

    #[test]
    fn numbers_split_and_scale() {
        assert_eq!(split(8.0), (0.5, 4));
        assert_eq!(split(5e-324), (0.5, -1073));
        assert_eq!(scale(0.5, -1073), 5e-324);
        assert_eq!(scale(1.0, 2000), f64::INFINITY);
        assert_eq!(scale(0.75, 1024), 1.5 * 2_f64.powi(1023));
        assert_eq!(ilogb(0.75), -1);
        assert_eq!(remainder(5.0, 2.0), (1.0, 2));
        assert_eq!(remainder(7.0, 2.0), (-1.0, 4));
        assert_eq!(remainder(-5.0, 2.0), (-1.0, -2));
    }
}
