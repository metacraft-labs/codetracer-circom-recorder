//! Arithmetic in the prime field a Circom circuit computes in.
//!
//! Every Circom value is an integer in `[0, p)`. The operators follow
//! `circom_algebra/src/modular_arithmetic.rs` of the compiler: `/` multiplies
//! by the modular inverse, `\` and `%` divide the integers, comparisons read
//! values above `p / 2` as negative, and shifts by more than `p / 2` shift
//! the other way.

use std::cmp::Ordering;

use num_bigint::BigUint;

/// The default prime of the Circom compiler (`bn128`). The recorder never
/// passes `--prime`, so every circuit it compiles uses this one.
const BN128_PRIME: &str =
    "21888242871839275222246405745257275088548364400416034343698204186575808495617";

/// A prime field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    prime: BigUint,
    /// `p / 2`, rounded down: the largest value that counts as positive.
    half: BigUint,
    /// `2^b - 1`, where `b` is the bit length of `p`.
    mask: BigUint,
}

impl Default for Field {
    fn default() -> Self {
        Self::new(BN128_PRIME.parse().expect("the prime is a decimal number"))
    }
}

fn from_bool(value: bool) -> BigUint {
    BigUint::from(u8::from(value))
}

impl Field {
    pub fn new(prime: BigUint) -> Self {
        let half = &prime >> 1u32;
        let mask = (BigUint::from(1u8) << prime.bits()) - 1u8;
        Self { prime, half, mask }
    }

    pub fn prime(&self) -> &BigUint {
        &self.prime
    }

    pub fn reduce(&self, value: BigUint) -> BigUint {
        value % &self.prime
    }

    pub fn is_true(value: &BigUint) -> bool {
        *value != BigUint::ZERO
    }

    pub fn add(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a + b) % &self.prime
    }

    pub fn neg(&self, a: &BigUint) -> BigUint {
        (&self.prime - a) % &self.prime
    }

    pub fn sub(&self, a: &BigUint, b: &BigUint) -> BigUint {
        self.add(a, &self.neg(b))
    }

    pub fn mul(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a * b) % &self.prime
    }

    /// `a / b`. The witness calculator gives 0 for a division by 0; the
    /// compiler already refuses one between constants.
    pub fn div(&self, a: &BigUint, b: &BigUint) -> BigUint {
        match b.modinv(&self.prime) {
            Some(inverse) => self.mul(a, &inverse),
            None => BigUint::ZERO,
        }
    }

    /// `a \ b`, or `None` for a division by 0.
    pub fn int_div(&self, a: &BigUint, b: &BigUint) -> Option<BigUint> {
        Self::is_true(b).then(|| a / b)
    }

    /// `a % b`, or `None` for a division by 0.
    pub fn modulo(&self, a: &BigUint, b: &BigUint) -> Option<BigUint> {
        Self::is_true(b).then(|| a % b)
    }

    pub fn pow(&self, base: &BigUint, exponent: &BigUint) -> BigUint {
        base.modpow(exponent, &self.prime)
    }

    pub fn shl(&self, a: &BigUint, by: &BigUint) -> BigUint {
        if *by > self.half {
            return self.shift_right(a, &(&self.prime - by));
        }
        self.shift_left(a, by)
    }

    pub fn shr(&self, a: &BigUint, by: &BigUint) -> BigUint {
        if *by > self.half {
            return self.shift_left(a, &(&self.prime - by));
        }
        self.shift_right(a, by)
    }

    fn shift_left(&self, a: &BigUint, by: &BigUint) -> BigUint {
        match self.small_shift(by) {
            Some(by) => ((a << by) & &self.mask) % &self.prime,
            None => BigUint::ZERO,
        }
    }

    fn shift_right(&self, a: &BigUint, by: &BigUint) -> BigUint {
        match self.small_shift(by) {
            Some(by) => a >> by,
            None => BigUint::ZERO,
        }
    }

    /// The shift distance, or `None` when it moves every bit out.
    fn small_shift(&self, by: &BigUint) -> Option<u64> {
        u64::try_from(by).ok().filter(|by| *by < self.prime.bits())
    }

    pub fn bit_and(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a & b) % &self.prime
    }

    pub fn bit_or(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a | b) % &self.prime
    }

    pub fn bit_xor(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a ^ b) % &self.prime
    }

    /// Order of two values, with those above `p / 2` read as negative.
    pub fn compare(&self, a: &BigUint, b: &BigUint) -> Ordering {
        let a_negative = *a > self.half;
        let b_negative = *b > self.half;
        // Within one sign, `v` and `v - p` have the same order.
        b_negative.cmp(&a_negative).then_with(|| a.cmp(b))
    }

    pub fn not(&self, a: &BigUint) -> BigUint {
        from_bool(!Self::is_true(a))
    }

    pub fn truth(value: bool) -> BigUint {
        from_bool(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(value: u64) -> BigUint {
        BigUint::from(value)
    }

    #[test]
    fn subtraction_and_negation_wrap_at_the_prime() {
        let f = Field::default();
        assert_eq!(f.sub(&n(3), &n(5)), f.prime() - 2u8);
        assert_eq!(f.neg(&n(0)), n(0));
        assert_eq!(f.add(&f.sub(&n(3), &n(5)), &n(2)), n(0));
    }

    #[test]
    fn division_multiplies_by_the_inverse() {
        let f = Field::default();
        let third = f.div(&n(1), &n(3));
        assert_eq!(f.mul(&third, &n(3)), n(1));
        assert_ne!(third, n(0));
        assert_eq!(f.int_div(&n(7), &n(2)), Some(n(3)));
        assert_eq!(f.int_div(&n(7), &n(0)), None);
        assert_eq!(f.modulo(&n(7), &n(0)), None);
    }

    #[test]
    fn comparison_reads_large_values_as_negative() {
        let f = Field::default();
        let minus_one = f.neg(&n(1));
        let minus_two = f.neg(&n(2));
        assert_eq!(f.compare(&minus_one, &n(0)), Ordering::Less);
        assert_eq!(f.compare(&n(0), &minus_one), Ordering::Greater);
        assert_eq!(f.compare(&minus_two, &minus_one), Ordering::Less);
        assert_eq!(f.compare(&n(2), &n(1)), Ordering::Greater);
        assert_eq!(f.compare(&minus_one, &minus_one), Ordering::Equal);
    }

    #[test]
    fn shifts_keep_the_field_width_and_turn_around_when_negative() {
        let f = Field::default();
        assert_eq!(f.shl(&n(1), &n(70)), BigUint::from(1u8) << 70u32);
        assert_eq!(f.shr(&(BigUint::from(5u8) << 70u32), &n(70)), n(5));
        assert_eq!(f.shl(&n(1), &n(254)), n(0));
        assert_eq!(f.shr(&n(1), &n(1000)), n(0));
        assert_eq!(f.shr(&n(3), &f.neg(&n(2))), n(12));
        assert_eq!(f.shl(&n(12), &f.neg(&n(2))), n(3));
    }
}
