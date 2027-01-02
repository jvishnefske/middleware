//! The functions every model can use.
//!
//! One table names them, says how many arguments each takes and how it is
//! written, so the type checker, the error messages and the editor's
//! function palette cannot disagree.

/// A built-in function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Abs,
    Acos,
    Asin,
    Atan,
    Atan2,
    Ceil,
    Clamp,
    Cos,
    Deadzone,
    Exp,
    Floor,
    Hypot,
    Lerp,
    Ln,
    Log10,
    Max,
    Min,
    Mod,
    Pow,
    Round,
    Sign,
    Sin,
    Sqrt,
    Table,
    Tan,
    Tanh,
}

/// Most arguments of a variadic function.
pub const MAX_ARGS: usize = 33;

/// One row of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub builtin: Builtin,
    pub name: &'static str,
    /// Fewest and most arguments.
    pub arity: (usize, usize),
    /// How it is written.
    pub usage: &'static str,
    /// What it gives, in a few words.
    pub help: &'static str,
}

const fn row(
    builtin: Builtin,
    name: &'static str,
    arity: (usize, usize),
    usage: &'static str,
    help: &'static str,
) -> Row {
    Row {
        builtin,
        name,
        arity,
        usage,
        help,
    }
}

/// Every built-in function, by name.
pub const TABLE: [Row; 26] = [
    row(Builtin::Abs, "abs", (1, 1), "abs(x)", "magnitude"),
    row(
        Builtin::Acos,
        "acos",
        (1, 1),
        "acos(x)",
        "angle whose cosine is x, in rad",
    ),
    row(
        Builtin::Asin,
        "asin",
        (1, 1),
        "asin(x)",
        "angle whose sine is x, in rad",
    ),
    row(
        Builtin::Atan,
        "atan",
        (1, 1),
        "atan(x)",
        "angle whose tangent is x, in rad",
    ),
    row(
        Builtin::Atan2,
        "atan2",
        (2, 2),
        "atan2(y, x)",
        "angle of the point (x, y), in rad",
    ),
    row(
        Builtin::Ceil,
        "ceil",
        (1, 1),
        "ceil(x)",
        "smallest whole number not below x",
    ),
    row(
        Builtin::Clamp,
        "clamp",
        (3, 3),
        "clamp(x, lo, hi)",
        "x held between lo and hi",
    ),
    row(Builtin::Cos, "cos", (1, 1), "cos(x)", "cosine of x in rad"),
    row(
        Builtin::Deadzone,
        "deadzone",
        (2, 2),
        "deadzone(x, w)",
        "0 within w of 0, then x less w",
    ),
    row(Builtin::Exp, "exp", (1, 1), "exp(x)", "e to the x"),
    row(
        Builtin::Floor,
        "floor",
        (1, 1),
        "floor(x)",
        "largest whole number not above x",
    ),
    row(
        Builtin::Hypot,
        "hypot",
        (2, 2),
        "hypot(x, y)",
        "length of the vector (x, y)",
    ),
    row(
        Builtin::Lerp,
        "lerp",
        (3, 3),
        "lerp(a, b, t)",
        "a at t = 0, b at t = 1, a line between",
    ),
    row(Builtin::Ln, "ln", (1, 1), "ln(x)", "natural logarithm"),
    row(
        Builtin::Log10,
        "log10",
        (1, 1),
        "log10(x)",
        "base-10 logarithm",
    ),
    row(
        Builtin::Max,
        "max",
        (2, MAX_ARGS),
        "max(a, b, ...)",
        "largest",
    ),
    row(
        Builtin::Min,
        "min",
        (2, MAX_ARGS),
        "min(a, b, ...)",
        "smallest",
    ),
    row(
        Builtin::Mod,
        "mod",
        (2, 2),
        "mod(a, b)",
        "remainder of a / b, with the sign of b",
    ),
    row(
        Builtin::Pow,
        "pow",
        (2, 2),
        "pow(a, b)",
        "a to the b, for a above 0",
    ),
    row(
        Builtin::Round,
        "round",
        (1, 1),
        "round(x)",
        "nearest whole number, halves up",
    ),
    row(Builtin::Sign, "sign", (1, 1), "sign(x)", "-1, 0 or 1"),
    row(Builtin::Sin, "sin", (1, 1), "sin(x)", "sine of x in rad"),
    row(Builtin::Sqrt, "sqrt", (1, 1), "sqrt(x)", "square root"),
    row(
        Builtin::Table,
        "table",
        (5, MAX_ARGS),
        "table(x, x1, y1, x2, y2, ...)",
        "straight lines through the points, flat outside them",
    ),
    row(Builtin::Tan, "tan", (1, 1), "tan(x)", "tangent of x in rad"),
    row(
        Builtin::Tanh,
        "tanh",
        (1, 1),
        "tanh(x)",
        "hyperbolic tangent",
    ),
];

/// The row of the function called `name`.
#[must_use]
pub fn find(name: &str) -> Option<&'static Row> {
    TABLE.iter().find(|r| r.name == name)
}

/// The closest built-in name to a misspelt one, for an error message.
#[must_use]
pub fn suggest(name: &str) -> Option<&'static str> {
    const SPELLINGS: [(&str, &str); 14] = [
        ("log", "ln"),
        ("arctan", "atan"),
        ("arctan2", "atan2"),
        ("arcsin", "asin"),
        ("arccos", "acos"),
        ("fabs", "abs"),
        ("sat", "clamp"),
        ("saturate", "clamp"),
        ("limit", "clamp"),
        ("sgn", "sign"),
        ("power", "pow"),
        ("fmod", "mod"),
        ("lookup", "table"),
        ("interp", "table"),
    ];
    let lower = name.to_ascii_lowercase();
    SPELLINGS
        .iter()
        .find(|(from, _)| *from == lower)
        .map(|(_, to)| *to)
        .or_else(|| find(&lower).map(|r| r.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_names_are_unique() {
        for pair in TABLE.windows(2) {
            assert!(pair[0].name < pair[1].name, "{}", pair[1].name);
        }
        for r in TABLE {
            assert!(r.usage.starts_with(r.name));
            assert!(r.arity.0 <= r.arity.1);
            assert_eq!(find(r.name).map(|f| f.builtin), Some(r.builtin));
        }
    }

    #[test]
    fn common_spellings_lead_to_the_name_here() {
        assert_eq!(suggest("log"), Some("ln"));
        assert_eq!(suggest("SIN"), Some("sin"));
        assert_eq!(suggest("saturate"), Some("clamp"));
        assert_eq!(suggest("frobnicate"), None);
        for name in ["log", "arctan", "limit", "interp"] {
            assert!(suggest(name).and_then(find).is_some());
        }
    }
}
