//! The key exchange of the EcoFlow login: Diffie-Hellman on secp160r1 (SEC 2, version 1). No
//! crate in the tree has this old curve, and a login needs one key pair and one product, so the
//! plain affine formulas do. Each key pair is used for one login.

use std::sync::LazyLock;

use num_bigint::BigUint;

/// Bytes in one coordinate.
const SIZE: usize = 20;
/// A public key: x, then y.
pub const PUBLIC: usize = 2 * SIZE;

struct Curve {
    p: BigUint,
    a: BigUint,
    b: BigUint,
    g: (BigUint, BigUint),
}

static CURVE: LazyLock<Curve> = LazyLock::new(|| {
    let number = |hex: &[u8]| BigUint::parse_bytes(hex, 16).unwrap_or_default();
    Curve {
        p: number(b"ffffffffffffffffffffffffffffffff7fffffff"),
        a: number(b"ffffffffffffffffffffffffffffffff7ffffffc"),
        b: number(b"1c97befc54bd7a8b65acf89f81d4d4adc565fa45"),
        g: (
            number(b"4a96b5688ef573284664698968c38bb913cbfc82"),
            number(b"23a628553168947d59dcc912042351377ac5fb32"),
        ),
    }
});

/// A point, or `None` for the point at infinity.
type Point = Option<(BigUint, BigUint)>;

impl Curve {
    /// `a - b`, both below the prime.
    fn minus(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a + &self.p - b) % &self.p
    }

    fn add(&self, left: &Point, right: &Point) -> Point {
        let (Some((x1, y1)), Some((x2, y2))) = (left, right) else {
            return left.clone().or_else(|| right.clone());
        };
        let slope = if x1 != x2 {
            self.minus(y2, y1) * self.minus(x2, x1).modinv(&self.p)?
        } else if y1 == y2 && y1.bits() > 0 {
            (BigUint::from(3u8) * x1 * x1 + &self.a) * (BigUint::from(2u8) * y1).modinv(&self.p)?
        } else {
            return None;
        } % &self.p;
        let x = self.minus(&self.minus(&(&slope * &slope % &self.p), x1), x2);
        let y = self.minus(&(slope * self.minus(x1, &x) % &self.p), y1);
        Some((x, y))
    }

    fn times(&self, scalar: &BigUint, point: &(BigUint, BigUint)) -> Point {
        let mut sum = None;
        let mut doubled = Some(point.clone());
        for bit in 0..scalar.bits() {
            if scalar.bit(bit) {
                sum = self.add(&sum, &doubled);
            }
            doubled = self.add(&doubled, &doubled);
        }
        sum
    }

    fn has(&self, (x, y): &(BigUint, BigUint)) -> bool {
        x < &self.p
            && y < &self.p
            && y * y % &self.p == (x * x * x + &self.a * x + &self.b) % &self.p
    }
}

/// A key pair for one login.
pub struct Pair {
    secret: BigUint,
    pub public: [u8; PUBLIC],
}

impl Pair {
    /// From random bytes; `None` for all zeros. Every other value is below the order of the
    /// curve, which has 161 bits.
    pub fn new(random: [u8; SIZE]) -> Option<Self> {
        let secret = BigUint::from_bytes_be(&random);
        let (x, y) = CURVE.times(&secret, &CURVE.g)?;
        let mut public = [0; PUBLIC];
        public[..SIZE].copy_from_slice(&padded(&x));
        public[SIZE..].copy_from_slice(&padded(&y));
        Some(Self { secret, public })
    }

    /// The secret shared with the owner of `public`: the x coordinate of the product. `None` when
    /// `public` isn't a point of the curve.
    pub fn shared(&self, public: &[u8; PUBLIC]) -> Option<[u8; SIZE]> {
        let point = (
            BigUint::from_bytes_be(&public[..SIZE]),
            BigUint::from_bytes_be(&public[SIZE..]),
        );
        if !CURVE.has(&point) {
            return None;
        }
        CURVE.times(&self.secret, &point).map(|(x, _)| padded(&x))
    }
}

/// Big-endian, with the zeros a short number leaves out.
fn padded(number: &BigUint) -> [u8; SIZE] {
    let bytes = number.to_bytes_be();
    let mut out = [0; SIZE];
    out[SIZE - bytes.len()..].copy_from_slice(&bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The constants belong together: the base point is on the curve, and the curve's published
    /// order takes it to infinity. A wrong digit in any of them breaks one or the other.
    #[test]
    fn the_constants_are_those_of_secp160r1() {
        assert!(CURVE.has(&CURVE.g));
        let order = BigUint::parse_bytes(b"0100000000000000000001f4c8f927aed3ca752257", 16)
            .expect("a number");
        assert_eq!(CURVE.times(&order, &CURVE.g), None);
        // One short of it is the negative of the base point.
        let (x, y) = CURVE.times(&(order - 1u8), &CURVE.g).expect("not infinity");
        assert_eq!(
            (&x, (y + &CURVE.g.1) % &CURVE.p),
            (&CURVE.g.0, BigUint::ZERO)
        );
    }

    #[test]
    fn both_sides_reach_the_same_secret() {
        for seed in 1..12u8 {
            let one = Pair::new([seed; SIZE]).expect("a pair");
            let other = Pair::new([seed ^ 0xA5; SIZE]).expect("a pair");
            let shared = one.shared(&other.public).expect("on the curve");
            assert_eq!(Some(shared), other.shared(&one.public));
        }
    }

    #[test]
    fn a_short_coordinate_keeps_its_zeros() {
        let short = padded(&BigUint::from(0x0102u32));
        assert_eq!(
            (short[..18].iter().max(), &short[18..]),
            (Some(&0), &[1, 2][..])
        );
    }

    #[test]
    fn a_point_off_the_curve_is_refused() {
        let pair = Pair::new([7; SIZE]).expect("a pair");
        let mut wrong = pair.public;
        wrong[PUBLIC - 1] ^= 1;
        assert_eq!(pair.shared(&wrong), None);
        assert_eq!(pair.shared(&[0; PUBLIC]), None);
        assert_eq!(pair.shared(&[0xFF; PUBLIC]), None);
        assert!(Pair::new([0; SIZE]).is_none());
    }
}
