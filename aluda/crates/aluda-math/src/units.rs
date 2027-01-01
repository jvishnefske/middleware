//! Units of measure: dimensional analysis over the declared unit strings.
//!
//! A unit is a product of powers of SI base dimensions and a scale to SI.
//! Angles are dimensionless, as in SI (`rad` is 1, so `rad/s * m` is
//! `m/s`), and `deg` is a scaled angle, so adding degrees to radians is
//! caught as a scale mismatch.
//!
//! Units are opt-in. A value without a declared unit, or with a unit
//! string this table does not know, is [`Dim::Unknown`] and is never
//! complained about: the check finds contradictions, it does not demand
//! annotations.

use core::fmt;

/// Base dimensions: metre, kilogram, second, ampere, kelvin.
const BASES: usize = 5;
const BASE_NAMES: [&str; BASES] = ["m", "kg", "s", "A", "K"];

/// A known unit: exponents of the base dimensions and the factor to SI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Unit {
    powers: [i8; BASES],
    scale: f64,
}

/// What is known about a value's unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dim {
    /// Nothing declared (or not understood): compatible with everything.
    Unknown,
    /// A literal number: a pure factor in a product, and compatible with
    /// whatever it is added to or compared with.
    Literal,
    /// A declared or derived unit.
    Known(Unit),
}

impl Unit {
    /// The unit of a pure number.
    pub const ONE: Self = Self {
        powers: [0; BASES],
        scale: 1.0,
    };

    const fn base(i: usize, scale: f64) -> Self {
        let mut powers = [0; BASES];
        powers[i] = 1;
        Self { powers, scale }
    }

    fn combine(self, other: Self, sign: i8) -> Option<Self> {
        let mut powers = self.powers;
        for (p, q) in powers.iter_mut().zip(other.powers) {
            *p = p.checked_add(q.checked_mul(sign)?)?;
        }
        let scale = if sign > 0 {
            self.scale * other.scale
        } else {
            self.scale / other.scale
        };
        Some(Self { powers, scale })
    }

    fn power(self, n: i32) -> Option<Self> {
        let mut out = Self::ONE;
        for _ in 0..n.unsigned_abs() {
            out = out.combine(self, if n > 0 { 1 } else { -1 })?;
        }
        Some(out)
    }

    /// Whether the two measure the same quantity at the same scale.
    #[must_use]
    pub fn same(self, other: Self) -> bool {
        self.powers == other.powers && self.scale_matches(other)
    }

    fn scale_matches(self, other: Self) -> bool {
        let ratio = self.scale / other.scale;
        (ratio - 1.0).abs() < 1e-9
    }

    /// Reads a unit as it is written in a model: `m/s^2`, `N*m`, `1/s`,
    /// `rad`. `None` when a symbol in it is not in the table.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.len() > 64 {
            return None;
        }
        let mut out = Self::ONE;
        let mut sign = 1i8;
        let mut rest = text;
        loop {
            let cut = rest.find(['*', '/']).unwrap_or(rest.len());
            out = out.combine(factor(rest[..cut].trim())?, sign)?;
            let Some(op) = rest[cut..].chars().next() else {
                return Some(out);
            };
            sign = if op == '/' { -1 } else { 1 };
            rest = &rest[cut + 1..];
        }
    }
}

fn factor(text: &str) -> Option<Unit> {
    let (name, n) = match text.split_once('^') {
        Some((name, n)) => (name.trim(), n.trim().parse::<i32>().ok()?),
        None => (text, 1),
    };
    if n.abs() > 8 {
        return None;
    }
    symbol(name)?.power(n)
}

fn derived(powers: [i8; BASES], scale: f64) -> Unit {
    Unit { powers, scale }
}

/// The table of unit symbols.
fn symbol(name: &str) -> Option<Unit> {
    use core::f64::consts::PI;
    Some(match name {
        "1" | "rad" | "count" => Unit::ONE,
        "%" => derived([0; BASES], 0.01),
        "deg" => derived([0; BASES], PI / 180.0),
        "rev" => derived([0; BASES], 2.0 * PI),
        "m" => Unit::base(0, 1.0),
        "km" => Unit::base(0, 1e3),
        "cm" => Unit::base(0, 1e-2),
        "mm" => Unit::base(0, 1e-3),
        "um" => Unit::base(0, 1e-6),
        "kg" => Unit::base(1, 1.0),
        "g" => Unit::base(1, 1e-3),
        "s" => Unit::base(2, 1.0),
        "ms" => Unit::base(2, 1e-3),
        "us" => Unit::base(2, 1e-6),
        "min" => Unit::base(2, 60.0),
        "h" => Unit::base(2, 3600.0),
        "A" => Unit::base(3, 1.0),
        "mA" => Unit::base(3, 1e-3),
        "K" => Unit::base(4, 1.0),
        "Hz" => derived([0, 0, -1, 0, 0], 1.0),
        "kHz" => derived([0, 0, -1, 0, 0], 1e3),
        "rpm" => derived([0, 0, -1, 0, 0], 2.0 * PI / 60.0),
        "N" => derived([1, 1, -2, 0, 0], 1.0),
        "Pa" => derived([-1, 1, -2, 0, 0], 1.0),
        "kPa" => derived([-1, 1, -2, 0, 0], 1e3),
        "bar" => derived([-1, 1, -2, 0, 0], 1e5),
        "J" => derived([2, 1, -2, 0, 0], 1.0),
        "W" => derived([2, 1, -3, 0, 0], 1.0),
        "kW" => derived([2, 1, -3, 0, 0], 1e3),
        "V" => derived([2, 1, -3, -1, 0], 1.0),
        "mV" => derived([2, 1, -3, -1, 0], 1e-3),
        "ohm" => derived([2, 1, -3, -2, 0], 1.0),
        "H" => derived([2, 1, -2, -2, 0], 1.0),
        "F" => derived([-2, -1, 4, 2, 0], 1.0),
        "C" => derived([0, 0, 1, 1, 0], 1.0),
        // degC is not here on purpose: it is an offset scale, so sums and
        // products of it are not dimensional analysis.
        _ => return None,
    })
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut wrote = false;
        if (self.scale - 1.0).abs() > 1e-9 {
            write!(f, "{}", self.scale)?;
            wrote = true;
        }
        for (name, &p) in BASE_NAMES.iter().zip(&self.powers) {
            if p == 0 {
                continue;
            }
            if wrote {
                f.write_str("*")?;
            }
            f.write_str(name)?;
            if p != 1 {
                write!(f, "^{p}")?;
            }
            wrote = true;
        }
        if wrote { Ok(()) } else { f.write_str("1") }
    }
}

impl Dim {
    /// The dimension a declared unit string stands for.
    #[must_use]
    pub fn declared(unit: Option<&str>) -> Self {
        unit.and_then(Unit::parse)
            .map_or(Self::Unknown, Self::Known)
    }

    /// Whether the two may be added, compared or assigned.
    #[must_use]
    pub fn agrees(self, other: Self) -> bool {
        match (self, other) {
            (Self::Known(a), Self::Known(b)) => a.same(b),
            _ => true,
        }
    }

    /// The dimension of a sum of the two: the one that is known.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Known(_), _) => self,
            (_, Self::Known(_)) => other,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Literal,
        }
    }

    fn product(self, other: Self, sign: i8) -> Self {
        let known = |d: Self| match d {
            Self::Known(u) => Some(u),
            Self::Literal => Some(Unit::ONE),
            Self::Unknown => None,
        };
        if self == Self::Literal && other == Self::Literal {
            return Self::Literal;
        }
        match (known(self), known(other)) {
            (Some(a), Some(b)) => a.combine(b, sign).map_or(Self::Unknown, Self::Known),
            _ => Self::Unknown,
        }
    }

    /// The dimension of a product.
    #[must_use]
    pub fn times(self, other: Self) -> Self {
        self.product(other, 1)
    }

    /// The dimension of a quotient.
    #[must_use]
    pub fn over(self, other: Self) -> Self {
        self.product(other, -1)
    }

    /// The dimension of a whole power.
    #[must_use]
    pub fn pow(self, n: u32) -> Self {
        match self {
            Self::Known(u) => i32::try_from(n)
                .ok()
                .and_then(|n| u.power(n))
                .map_or(Self::Unknown, Self::Known),
            other => other,
        }
    }

    /// The dimension of a square root, [`Dim::Unknown`] for a unit that is
    /// not a square.
    #[must_use]
    pub fn sqrt(self) -> Self {
        let Self::Known(u) = self else { return self };
        if u.powers.iter().any(|p| p % 2 != 0) {
            return Self::Unknown;
        }
        Self::Known(Unit {
            powers: u.powers.map(|p| p / 2),
            scale: u.scale.sqrt(),
        })
    }
}

impl fmt::Display for Dim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("?"),
            Self::Literal => f.write_str("1"),
            Self::Known(u) => write!(f, "{u}"),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn unit(s: &str) -> Unit {
        Unit::parse(s).unwrap()
    }

    #[test]
    fn derived_units_reduce_to_base_dimensions() {
        assert!(unit("N*m").same(unit("J")));
        assert!(unit("V*A").same(unit("W")));
        assert!(unit("J/s").same(unit("W")));
        assert!(unit("kg*m/s^2").same(unit("N")));
        assert!(unit("ohm*F").same(unit("s")));
        assert!(unit("rad/s").same(unit("1/s")));
        assert!(unit("rpm").same(unit("rev/min")));
    }

    #[test]
    fn a_scale_is_part_of_the_unit() {
        assert!(!unit("mm").same(unit("m")));
        assert!(!unit("deg").same(unit("rad")));
        assert!(!unit("km/h").same(unit("m/s")));
    }

    #[test]
    fn what_is_not_in_the_table_is_unknown_and_never_complains() {
        for text in ["", "degC", "furlong", "m/", "m^x", "m^99", "/s"] {
            assert!(Unit::parse(text).is_none(), "{text}");
        }
        assert!(Dim::declared(Some("degC")).agrees(Dim::declared(Some("m"))));
        assert!(Dim::declared(None).agrees(Dim::declared(Some("m"))));
    }

    #[test]
    fn arithmetic_on_dimensions() {
        let m = Dim::declared(Some("m"));
        let s = Dim::declared(Some("s"));
        assert!(m.over(s).agrees(Dim::declared(Some("m/s"))));
        assert!(!m.over(s).agrees(m));
        assert_eq!(Dim::Literal.times(m), m);
        assert_eq!(Dim::Unknown.times(m), Dim::Unknown);
        assert_eq!(Dim::Literal.times(Dim::Literal), Dim::Literal);
        assert!(m.pow(2).sqrt().agrees(m));
        assert_eq!(m.sqrt(), Dim::Unknown);
        assert_eq!(Dim::Literal.join(m), m);
        assert_eq!(m.over(m).to_string(), "1");
        assert_eq!(unit("mm/s^2").to_string(), "0.001*m*s^-2");
    }
}
