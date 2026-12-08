//! Transcendental functions that give the same bits on every platform.
//!
//! `f64::sin` and its relatives call the platform's math library, and Rust documents their
//! last bit as unspecified. Two machines compiling the same mission log would then disagree
//! wherever a result is compared against a threshold. These go through the `libm` crate,
//! which is one implementation in Rust. Everything between a mission event and a craft's
//! position uses these and not the `f64` methods.
//!
//! `sqrt`, `abs`, `%` and the four arithmetic operators are exact under IEEE 754 and need no
//! wrapper. `f64::powi` is not: use multiplication.

macro_rules! unary {
    ($($name:ident),*) => {
        $(#[inline] pub fn $name(x: f64) -> f64 { libm::$name(x) })*
    };
}

unary!(sin, cos, tan, asin, acos, atan, sinh, cosh, tanh, asinh, acosh, atanh, exp, cbrt);

#[inline]
pub fn ln(x: f64) -> f64 {
    libm::log(x)
}

#[inline]
pub fn atan2(y: f64, x: f64) -> f64 {
    libm::atan2(y, x)
}

#[inline]
pub fn powf(base: f64, exponent: f64) -> f64 {
    libm::pow(base, exponent)
}

#[inline]
pub fn sin_cos(x: f64) -> (f64, f64) {
    (libm::sin(x), libm::cos(x))
}
