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
        let mut out = vec![0; self.digits.len() + other.digits.len() + 1];
        for (i, a) in self.digits.iter().enumerate() {
            let mut carry = 0;
            for j in 0..=other.digits.len() {
                let b = other.digits.get(j).copied().unwrap_or(0);
                let n = u64::from(out[i + j]) + u64::from(*a) * u64::from(b) + carry;
                out[i + j] = (n % BASE) as u32;
                carry = n / BASE;
            }
        }
        let digits = trim(out);
        Big {
            negative: self.negative != other.negative && !digits.is_empty(),
            digits,
        }
    }

    /// The quotient, truncated toward zero, and the remainder. `other` is not zero.
    pub fn div_rem(&self, other: &Big) -> (Big, Big) {
        let mut rest: Vec<u32> = vec![];
        let mut quotient = vec![0; self.digits.len()];
        let divisor = Big {
            negative: false,
            digits: other.digits.clone(),
        };
        for (i, d) in self.digits.iter().enumerate().rev() {
            rest.insert(0, *d);
            rest = trim(rest);
            // The largest q with divisor * q <= rest.
            let (mut low, mut high) = (0, BASE - 1);
            while low < high {
                let middle = (low + high).div_ceil(2);
                let product = divisor.mul(&Big::from(middle as i64));
                if size(&product.digits, &rest).is_le() {
                    low = middle;
                } else {
                    high = middle - 1;
                }
            }
            rest = minus(&rest, &divisor.mul(&Big::from(low as i64)).digits);
            quotient[i] = low as u32;
        }
        let quotient = trim(quotient);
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
}
