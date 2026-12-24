//! Integers of any size, for the few queries whose numbers leave 64 bits.

use std::cmp::Ordering;
use std::fmt;

const BASE: u64 = 1_000_000_000;

/// The digits in base 10^9, the lowest first, without leading zeros. Zero has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Big {
    negative: bool,
    digits: Vec<u32>,
}

impl From<i64> for Big {
    fn from(n: i64) -> Big {
        let mut rest = n.unsigned_abs();
        let mut digits = vec![];
        while rest > 0 {
            digits.push((rest % BASE) as u32);
            rest /= BASE;
        }
        Big {
            negative: n < 0,
            digits,
        }
    }
}

impl fmt::Display for Big {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Some((last, rest)) = self.digits.split_last() else {
            return f.write_str("0");
        };
        write!(f, "{}{last}", if self.negative { "-" } else { "" })?;
        rest.iter().rev().try_for_each(|d| write!(f, "{d:09}"))
    }
}

impl PartialOrd for Big {
    fn partial_cmp(&self, other: &Big) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Big {
    fn cmp(&self, other: &Big) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => size(&self.digits, &other.digits),
            (true, true) => size(&other.digits, &self.digits),
        }
    }
}

fn size(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn trim(mut digits: Vec<u32>) -> Vec<u32> {
    while digits.last() == Some(&0) {
        digits.pop();
    }
    digits
}

fn plus(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut carry = 0;
    let mut out = vec![];
    for i in 0..=a.len().max(b.len()) {
        let sum = [a, b].iter().filter_map(|d| d.get(i)).sum::<u32>() + carry;
        out.push(sum % BASE as u32);
        carry = sum / BASE as u32;
    }
    trim(out)
}

/// a - b, where a is not the smaller one.
fn minus(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut borrow = 0;
    let mut out = vec![];
    for (i, d) in a.iter().enumerate() {
        let n = i64::from(*d) - i64::from(b.get(i).copied().unwrap_or(0)) - borrow;
        borrow = i64::from(n < 0);
        out.push((n + borrow * BASE as i64) as u32);
    }
    trim(out)
}

/// Adds b, moved up by `at` digits, to `out`, which has room for the sum.
fn add_at(out: &mut [u32], b: &[u32], at: usize) {
    let mut carry = 0;
    for (i, to) in out.iter_mut().skip(at).enumerate() {
        if i >= b.len() && carry == 0 {
            break;
        }
        let sum = *to + b.get(i).copied().unwrap_or(0) + carry;
        *to = sum % BASE as u32;
        carry = sum / BASE as u32;
    }
}

/// The product. Long numbers are cut in halves that need three products instead of four
/// (Karatsuba), or doubling the digits would take four times as long.
fn times(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut out = vec![0; long.len() + short.len() + 1];
    if short.len() < 48 {
        for (i, a) in short.iter().enumerate() {
            let mut carry = 0;
            for (to, b) in out[i..].iter_mut().zip(long.iter().chain([&0])) {
                let n = u64::from(*to) + u64::from(*a) * u64::from(*b) + carry;
                *to = (n % BASE) as u32;
                carry = n / BASE;
            }
        }
        return trim(out);
    }
    if long.len() >= 2 * short.len() {
        for (i, part) in long.chunks(short.len()).enumerate() {
            add_at(&mut out, &times(part, short), i * short.len());
        }
        return trim(out);
    }
    let half = long.len() / 2;
    let halves = |d: &[u32]| (trim(d[..half].to_vec()), trim(d[half..].to_vec()));
    let ((a_low, a_high), (b_low, b_high)) = (halves(long), halves(short));
    let (low, high) = (times(&a_low, &b_low), times(&a_high, &b_high));
    let both = times(&plus(&a_low, &a_high), &plus(&b_low, &b_high));
    add_at(&mut out, &low, 0);
    add_at(&mut out, &minus(&minus(&both, &low), &high), half);
    add_at(&mut out, &high, 2 * half);
    trim(out)
}

/// The quotient and the remainder, by long division (Knuth's algorithm D). b is not zero.
fn divide(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if size(a, b).is_lt() {
        return (vec![], a.to_vec());
    }
    if let [b] = b {
        let (b, mut rest) = (u64::from(*b), 0);
        let mut quotient = vec![0; a.len()];
        for (to, d) in quotient.iter_mut().zip(a).rev() {
            let n = rest * BASE + u64::from(*d);
            *to = (n / b) as u32;
            rest = n % b;
        }
        return (trim(quotient), trim(vec![rest as u32]));
    }
    // With a high first digit, the first two digits give the next one or at most two more.
    let n = b.len();
    let scale = [(BASE / (u64::from(b[n - 1]) + 1)) as u32];
    let b = times(b, &scale);
    let mut rest = times(a, &scale);
    rest.resize(a.len() + 1, 0);
    let mut quotient = vec![0; a.len() + 1 - n];
    let (top, second) = (u64::from(b[n - 1]), u64::from(b[n - 2]));
    for i in (0..quotient.len()).rev() {
        let head = u64::from(rest[i + n]) * BASE + u64::from(rest[i + n - 1]);
        let (mut q, mut r) = (head / top, head % top);
        while q >= BASE || q * second > r * BASE + u64::from(rest[i + n - 2]) {
            q -= 1;
            r += top;
            if r >= BASE {
                break;
            }
        }
        let mut borrow = 0;
        for (j, to) in rest[i..=i + n].iter_mut().enumerate() {
            let n = q * b.get(j).map_or(0, |b| u64::from(*b)) + borrow;
            let less = i64::from(*to) - (n % BASE) as i64;
            let down = u64::from(less < 0);
            *to = (less + (down * BASE) as i64) as u32;
            borrow = n / BASE + down;
        }
        if borrow > 0 {
            q -= 1;
            let mut carry = 0;
            for (j, to) in rest[i..=i + n].iter_mut().enumerate() {
                let sum = *to + b.get(j).copied().unwrap_or(0) + carry;
                *to = sum % BASE as u32;
                carry = sum / BASE as u32;
            }
        }
        quotient[i] = q as u32;
    }
    let rest = divide(&trim(rest), &scale).0;
    (trim(quotient), rest)
}

impl Big {
    /// Decimal digits with an optional sign.
    pub fn parse(s: &str) -> Option<Big> {
        let digits = s.strip_prefix(['-', '+']).unwrap_or(s).as_bytes();
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let group = |g: &[u8]| g.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0'));
        let digits = trim(digits.rchunks(9).map(group).collect());
        Some(Big {
            negative: s.starts_with('-') && !digits.is_empty(),
            digits,
        })
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.negative
    }

    pub fn negated(&self) -> Big {
        Big {
            negative: !self.negative && !self.is_zero(),
            digits: self.digits.clone(),
        }
    }

    pub fn add(&self, other: &Big) -> Big {
        if self.negative == other.negative {
            return Big {
                negative: self.negative,
                digits: plus(&self.digits, &other.digits),
            };
        }
        let (long, short) = match size(&self.digits, &other.digits) {
            Ordering::Less => (other, self),
            _ => (self, other),
        };
        let digits = minus(&long.digits, &short.digits);
        Big {
            negative: long.negative && !digits.is_empty(),
            digits,
        }
    }

    pub fn sub(&self, other: &Big) -> Big {
        self.add(&other.negated())
    }

    pub fn mul(&self, other: &Big) -> Big {
        let digits = times(&self.digits, &other.digits);
        Big {
            negative: self.negative != other.negative && !digits.is_empty(),
            digits,
        }
    }

    /// The quotient, truncated toward zero, and the remainder. `other` is not zero.
    pub fn div_rem(&self, other: &Big) -> (Big, Big) {
        let (quotient, rest) = divide(&self.digits, &other.digits);
        (
            Big {
                negative: self.negative != other.negative && !quotient.is_empty(),
                digits: quotient,
            },
            Big {
                negative: self.negative && !rest.is_empty(),
                digits: rest,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_integers_past_64_bits_it_computes_exactly() {
        let big = |s: &str| Big::parse(s).expect("digits");
        let (a, b) = (
            big("-340282366920938463463374607431768211456"),
            big("18446744073709551616"),
        );
        assert_eq!(a.div_rem(&b), (big("-18446744073709551616"), big("0")));
        assert_eq!(b.mul(&b), a.negated());
        assert_eq!(
            a.add(&b).to_string(),
            "-340282366920938463444927863358058659840"
        );
        assert_eq!(b.sub(&b).to_string(), "0");
        assert_eq!(
            big("-1000000000000000000007").div_rem(&big("10")),
            (big("-100000000000000000000"), big("-7"))
        );
        assert!(a < b && big("1000000000000000000") > Big::from(999_999_999));
    }

    /// Digits that look random, some of them all nines or zeros, which need the rare corrections.
    fn some_digits(seed: &mut u64, len: usize) -> Vec<u32> {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let digit = |n: u64| match n % 8 {
            0 => 0,
            1 => BASE as u32 - 1,
            _ => (n / 8 % BASE) as u32,
        };
        trim((0..len).map(|_| digit(next())).collect())
    }

    #[test]
    fn given_numbers_of_any_length_division_undoes_multiplication() {
        let mut seed = 88_172_645_463_325_252;
        for i in 0..2000 {
            let a = some_digits(&mut seed, i % 170);
            let mut b = some_digits(&mut seed, 1 + i % 97);
            if b.is_empty() {
                b = vec![1];
            }
            let (q, r) = divide(&a, &b);
            assert!(size(&r, &b).is_lt(), "{a:?} / {b:?}");
            assert_eq!(plus(&times(&q, &b), &r), a, "{a:?} / {b:?}");
            // (a + 1) b = ab + b, whichever way each product is made.
            assert_eq!(times(&plus(&a, &[1]), &b), plus(&times(&a, &b), &b));
        }
    }

    #[test]
    fn given_a_long_number_squared_it_has_every_digit() {
        let mut n = Big::parse("100000000000000000000007").expect("digits");
        for _ in 0..13 {
            n = n.mul(&n);
        }
        assert_eq!(n.to_string().len(), 23 * (1 << 13) + 1);
    }
}
