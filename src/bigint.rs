//! A small arbitrary-precision integer, enough for the interpreter (D057):
//! `Int` values that outgrow 128 bits continue here instead of overflowing.
//! Sign and magnitude, magnitude in base 2^32, least significant limb first.

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigInt {
    neg: bool,
    /// No trailing zero limbs; zero is the empty vector, never negative.
    mag: Vec<u32>,
}

fn trim(mut mag: Vec<u32>) -> Vec<u32> {
    while mag.last() == Some(&0) {
        mag.pop();
    }
    mag
}

fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0u64;
    for i in 0..a.len().max(b.len()) {
        let s = u64::from(*a.get(i).unwrap_or(&0)) + u64::from(*b.get(i).unwrap_or(&0)) + carry;
        out.push(s as u32);
        carry = s >> 32;
    }
    out.push(carry as u32);
    trim(out)
}

/// `a - b`, with `a >= b` in magnitude.
fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, &x) in a.iter().enumerate() {
        let mut d = i64::from(x) - i64::from(*b.get(i).unwrap_or(&0)) - borrow;
        borrow = 0;
        if d < 0 {
            d += 1 << 32;
            borrow = 1;
        }
        out.push(d as u32);
    }
    trim(out)
}

fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        out[i + b.len()] = carry as u32;
    }
    trim(out)
}

/// Quotient and remainder of magnitudes, by binary long division.
fn divrem_mag(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let mut q = vec![0u32; a.len()];
    let mut r: Vec<u32> = Vec::new();
    for bit in (0..a.len() * 32).rev() {
        // r = r * 2 + bit
        let mut carry = (a[bit / 32] >> (bit % 32)) & 1;
        for limb in r.iter_mut() {
            let next = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next;
        }
        if carry != 0 {
            r.push(carry);
        }
        if cmp_mag(&r, b) != Ordering::Less {
            r = sub_mag(&r, b);
            q[bit / 32] |= 1 << (bit % 32);
        }
    }
    (trim(q), r)
}

fn divrem_small(a: &[u32], d: u32) -> (Vec<u32>, u32) {
    let mut q = vec![0u32; a.len()];
    let mut rem = 0u64;
    for i in (0..a.len()).rev() {
        let cur = (rem << 32) | u64::from(a[i]);
        q[i] = (cur / u64::from(d)) as u32;
        rem = cur % u64::from(d);
    }
    (trim(q), rem as u32)
}

impl BigInt {
    fn new(neg: bool, mag: Vec<u32>) -> BigInt {
        let mag = trim(mag);
        BigInt {
            neg: neg && !mag.is_empty(),
            mag,
        }
    }

    pub fn from_i128(n: i128) -> BigInt {
        let mut u = n.unsigned_abs();
        let mut mag = Vec::new();
        while u > 0 {
            mag.push(u as u32);
            u >>= 32;
        }
        BigInt::new(n < 0, mag)
    }

    pub fn to_i128(&self) -> Option<i128> {
        if self.mag.len() > 4 {
            return None;
        }
        let u = self
            .mag
            .iter()
            .rev()
            .fold(0u128, |acc, &l| (acc << 32) | u128::from(l));
        if self.neg {
            if u <= i128::MAX as u128 + 1 {
                Some((u as i128).wrapping_neg())
            } else {
                None
            }
        } else {
            i128::try_from(u).ok()
        }
    }

    /// Parses an optionally signed decimal number.
    pub fn parse(text: &str) -> Option<BigInt> {
        let (neg, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut mag: Vec<u32> = Vec::new();
        for b in digits.bytes() {
            mag = add_mag(&mul_mag(&mag, &[10]), &[u32::from(b - b'0')]);
        }
        Some(BigInt::new(neg, mag))
    }

    pub fn neg(&self) -> BigInt {
        BigInt::new(!self.neg, self.mag.clone())
    }

    pub fn add(&self, o: &BigInt) -> BigInt {
        if self.neg == o.neg {
            return BigInt::new(self.neg, add_mag(&self.mag, &o.mag));
        }
        match cmp_mag(&self.mag, &o.mag) {
            Ordering::Less => BigInt::new(o.neg, sub_mag(&o.mag, &self.mag)),
            _ => BigInt::new(self.neg, sub_mag(&self.mag, &o.mag)),
        }
    }

    pub fn sub(&self, o: &BigInt) -> BigInt {
        self.add(&o.neg())
    }

    pub fn mul(&self, o: &BigInt) -> BigInt {
        BigInt::new(self.neg != o.neg, mul_mag(&self.mag, &o.mag))
    }

    /// Truncating division and remainder, like Rust's `/` and `%`. `None` when dividing by zero.
    pub fn div_rem(&self, o: &BigInt) -> Option<(BigInt, BigInt)> {
        if o.mag.is_empty() {
            return None;
        }
        let (q, r) = divrem_mag(&self.mag, &o.mag);
        Some((BigInt::new(self.neg != o.neg, q), BigInt::new(self.neg, r)))
    }
}

impl Ord for BigInt {
    fn cmp(&self, o: &Self) -> Ordering {
        match (self.neg, o.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => cmp_mag(&self.mag, &o.mag),
            (true, true) => cmp_mag(&o.mag, &self.mag),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl std::fmt::Display for BigInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.mag.is_empty() {
            return write!(f, "0");
        }
        let mut chunks = Vec::new();
        let mut mag = self.mag.clone();
        while !mag.is_empty() {
            let (q, r) = divrem_small(&mag, 1_000_000_000);
            chunks.push(r);
            mag = q;
        }
        let mut out = String::new();
        if self.neg {
            out.push('-');
        }
        out.push_str(&chunks.pop().unwrap_or(0).to_string());
        for c in chunks.iter().rev() {
            out.push_str(&format!("{c:09}"));
        }
        write!(f, "{out}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(s: &str) -> BigInt {
        BigInt::parse(s).unwrap()
    }

    #[test]
    fn arithmetic_matches_i128_and_goes_beyond() {
        let samples = [
            0i128,
            1,
            -1,
            7,
            -13,
            1 << 40,
            -(1 << 70),
            i128::MAX / 3,
            i128::MIN / 5,
        ];
        for &a in &samples {
            for &b in &samples {
                let (x, y) = (BigInt::from_i128(a), BigInt::from_i128(b));
                if let Some(s) = a.checked_add(b) {
                    assert_eq!(x.add(&y).to_i128(), Some(s));
                }
                if let Some(p) = a.checked_mul(b) {
                    assert_eq!(x.mul(&y).to_i128(), Some(p));
                }
                if b != 0 {
                    let (q, r) = x.div_rem(&y).unwrap();
                    assert_eq!(
                        (q.to_i128(), r.to_i128()),
                        (Some(a / b), Some(a % b)),
                        "{a} / {b}"
                    );
                }
                assert_eq!(x.cmp(&y), a.cmp(&b));
            }
        }
        let f = big("170141183460469231731687303715884105727");
        let two = BigInt::from_i128(2);
        assert_eq!(
            f.add(&BigInt::from_i128(1)).to_string(),
            "170141183460469231731687303715884105728"
        );
        assert_eq!(f.mul(&f).div_rem(&f).unwrap().0, f);
        assert_eq!(f.mul(&two).to_i128(), None);
        assert_eq!(
            big("-123456789012345678901234567890").to_string(),
            "-123456789012345678901234567890"
        );
        assert_eq!(BigInt::from_i128(i128::MIN).to_i128(), Some(i128::MIN));
    }
}
