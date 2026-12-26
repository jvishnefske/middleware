//! Physical models: what a *target* really is, layered on the generic
//! model.
//!
//! The model/IR/sim spine (`aluda-model` → `aluda-ir` → `aluda-sim`) is
//! the **generic model**: the plant, the controller, their connection and
//! the scenarios, written once and independent of where the code runs. It
//! is what every rung from C1 to C6 asks the same question of.
//!
//! A **physical model** is the other half a processor-in-the-loop rung
//! needs: the characteristics of one real target. It carries no plant
//! dynamics of its own unless it says so — it parameterises the *target*:
//!
//! * `interpreter` — which WebAssembly runtime that target's firmware
//!   links. This is not a preference: `wasmi` needs CAS atomics, so a
//!   `thumbv6m-none-eabi` (RP2040) or `riscv32imc-unknown-none-elf`
//!   (ESP32-C3) firmware must use `wasm-micro`
//!   (`middleware/wasm-host/Cargo.toml`). It is also the field that stops
//!   a rung claiming more than it measured: a C3 run is on wasmi, so it
//!   cannot speak for an RP2040, and a C4 run is on `micro`, so it cannot
//!   speak for an RP2350.
//! * the memory budget the firmware gives a payload — the heap arena, the
//!   linear-memory cap and the largest image the store accepts. These are
//!   facts of the product's own firmware profiles
//!   (`middleware/firmware-rp/src/chip.rs`,
//!   `middleware/firmware/src/chip.rs`), which is why each file names its
//!   source.
//! * optionally `ns_per_fuel_unit`, the only characteristic that cannot
//!   come from a datasheet or a profile: how long one fuel unit takes on
//!   that processor. A fuel unit is an interpreted instruction, so this is
//!   a property of chip, clock, flash wait states and interpreter build
//!   together. **No reference target declares one**, because nobody has
//!   run this payload on those boards — see [`RowStatus::Unknown`], which
//!   is how that absence is reported rather than guessed around.
//! * optionally a `[plant]` overlay. A physical model *may* re-parameterise
//!   the plant (a real rig's wheel radius is not the model's), and when it
//!   does the golden file no longer applies to the run —
//!   [`PhysicalModel::golden_applies`] is that rule, and it is the reason
//!   the overlay is a separate section rather than mixed into the target
//!   characteristics.
//!
//! # Why this is parsed and not hardcoded
//!
//! A target characteristic is a deployment's fact, not aluda's. Shipping
//! them as `models/targets/*.toml` means a new board is a file, the
//! provenance of every number is beside it, and a number that was measured
//! can replace one that was declared without a release. Diagnostics reuse
//! [`Diag`] — one diagnostic shape in the product — with spans where
//! `toml_edit` gives them.

use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

use aluda_model::{Diag, Severity};
use toml_edit::{DocumentMut, Item, Value};

/// The WebAssembly interpreter a target's firmware links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpreter {
    /// `wasmi`: validates and translates each module. Needs CAS atomics.
    /// What `mw-posix-node` links, so rung C3's measurement is about it.
    Wasmi,
    /// `wasm-micro`: interprets the image in place, no validator, builds
    /// without CAS atomics. What a chip like the RP2040 must use, so rung
    /// C4's measurement is about it.
    Micro,
}

impl Interpreter {
    /// The name `wasm_host::BACKEND` uses.
    #[must_use]
    pub fn backend_name(self) -> &'static str {
        match self {
            Interpreter::Wasmi => "wasmi",
            Interpreter::Micro => "micro",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "wasmi" => Some(Interpreter::Wasmi),
            "micro" => Some(Interpreter::Micro),
            _ => None,
        }
    }
}

impl fmt::Display for Interpreter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.backend_name())
    }
}

/// Where a physical model's numbers come from.
///
/// Kept as data, and reported, because a prediction is only worth its
/// weakest input: a declared characteristic is a number somebody read off
/// a profile or a datasheet, and a measured one came off the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// Read from a profile, a linker script or a datasheet. `source` says
    /// which.
    Declared {
        /// The citation, verbatim from the file.
        source: String,
    },
    /// Measured on the target. `on` names the rig.
    Measured {
        /// What the measurement ran on.
        on: String,
    },
}

impl Provenance {
    /// The citation either way.
    #[must_use]
    pub fn source(&self) -> &str {
        match self {
            Provenance::Declared { source } => source,
            Provenance::Measured { on } => on,
        }
    }
}

/// One target's physical model (module docs).
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicalModel {
    /// The target's name, as the firmware profile spells it.
    pub name: String,
    /// The interpreter that target's firmware links.
    pub interpreter: Interpreter,
    /// Processor clock, Hz. Reported, not judged: a clock alone predicts
    /// nothing without `ns_per_fuel_unit`.
    pub cpu_hz: Option<u64>,
    /// Total on-chip SRAM, bytes. Context for the heap figure.
    pub sram_bytes: Option<u32>,
    /// The heap arena the firmware gives the payload runtime, bytes.
    pub payload_heap_bytes: Option<u32>,
    /// The linear-memory cap the firmware enforces, bytes. This is also
    /// the `wasm_host::Limits` a PIL run loads the image under.
    pub max_memory_bytes: Option<u32>,
    /// The largest payload image the target's store accepts, bytes.
    pub max_image_bytes: Option<u32>,
    /// Nanoseconds per fuel unit on this processor, when a run on the
    /// board has measured it. `None` everywhere today.
    pub ns_per_fuel_unit: Option<f64>,
    /// Where the numbers came from.
    pub provenance: Provenance,
    /// An optional plant parameter overlay on the generic model, as
    /// `(path, value)` pairs in file order (e.g. `plant.r`).
    pub plant: Vec<(String, f64)>,
}

impl PhysicalModel {
    /// Whether `golden/robot.toml` still applies to a run parameterised by
    /// this model.
    ///
    /// It does exactly when the model leaves the plant alone. The golden
    /// file is the generic model's answer; a model that re-parameterises
    /// the plant is asking a different question, and the baseline has to
    /// be a re-simulation of the generic model with the overlay applied —
    /// never the golden, which would compare two different plants and call
    /// the difference an error.
    #[must_use]
    pub fn golden_applies(&self) -> bool {
        self.plant.is_empty()
    }
}

/// What a rung measured, for [`judge_target`] to hold against a physical
/// model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetFacts {
    /// `wasm_host::BACKEND` of the build that ran — the interpreter, as a
    /// property of the binary rather than of a flag.
    pub backend: &'static str,
    /// `payload.wasm` length in bytes.
    pub image_bytes: u32,
    /// `wasm_host::Limits::heap_needed` for this image: the bound on the
    /// heap it can use at any moment, under the limits it was loaded with.
    pub heap_needed_bytes: u32,
    /// `wasm_host::abi::memory_reach`: the linear memory the module can
    /// actually reach.
    pub memory_reach_bytes: u32,
    /// The most fuel any single call into the payload used.
    pub max_call_fuel: u64,
}

/// How one row of a target verdict came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowStatus {
    /// Measured and within the target's limit.
    Pass,
    /// Measured and over it.
    Fail,
    /// The model declares no limit for this row.
    NotApplicable,
    /// The row cannot be computed, and this is exactly what is missing.
    /// Never a pass and never a failure: an unknown.
    Unknown(String),
}

/// One row of a target verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRow {
    /// What is being held against the target.
    pub name: &'static str,
    /// The measured value, formatted.
    pub measured: String,
    /// The target's limit, formatted, or `"—"`.
    pub limit: String,
    /// The outcome.
    pub status: RowStatus,
}

/// A physical model's verdict on what a rung measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetVerdict {
    /// The target's name.
    pub target: String,
    /// Per-characteristic rows, in a fixed order.
    pub rows: Vec<TargetRow>,
    /// True when no row failed. [`RowStatus::Unknown`] rows do **not**
    /// fail a verdict and do not make it a pass either — they are listed,
    /// and [`TargetVerdict::unknowns`] counts them, so a reader can never
    /// mistake "nothing contradicted this" for "this was checked".
    pub pass: bool,
}

impl TargetVerdict {
    /// The rows that could not be computed, with what each needs.
    #[must_use]
    pub fn unknowns(&self) -> Vec<&TargetRow> {
        self.rows
            .iter()
            .filter(|r| matches!(r.status, RowStatus::Unknown(_)))
            .collect()
    }
}

/// Holds `facts` against `model` at a controller period of `ts_ms`.
///
/// The `interpreter` row comes first and is the one that makes the rest
/// mean anything: a measurement taken on another interpreter is not a
/// measurement of this target, whatever the numbers say.
#[must_use]
pub fn judge_target(
    model: &PhysicalModel,
    facts: &TargetFacts,
    ts_ms: u32,
    fuel_budget: u64,
) -> TargetVerdict {
    let mut rows = Vec::new();

    let interpreter_ok = facts.backend == model.interpreter.backend_name();
    rows.push(TargetRow {
        name: "interpreter",
        measured: facts.backend.to_string(),
        limit: model.interpreter.to_string(),
        status: if interpreter_ok {
            RowStatus::Pass
        } else {
            RowStatus::Fail
        },
    });

    let byte_row = |name: &'static str, measured: u32, limit: Option<u32>| TargetRow {
        name,
        measured: format!("{measured} B"),
        limit: limit.map_or_else(|| "—".to_string(), |l| format!("{l} B")),
        status: match limit {
            None => RowStatus::NotApplicable,
            Some(l) if measured <= l => RowStatus::Pass,
            Some(_) => RowStatus::Fail,
        },
    };
    rows.push(byte_row(
        "image_bytes",
        facts.image_bytes,
        model.max_image_bytes,
    ));
    rows.push(byte_row(
        "payload_heap_bytes",
        facts.heap_needed_bytes,
        model.payload_heap_bytes,
    ));
    rows.push(byte_row(
        "linear_memory_bytes",
        facts.memory_reach_bytes,
        model.max_memory_bytes,
    ));

    rows.push(TargetRow {
        name: "fuel_per_call",
        measured: facts.max_call_fuel.to_string(),
        limit: fuel_budget.to_string(),
        status: if facts.max_call_fuel <= fuel_budget {
            RowStatus::Pass
        } else {
            RowStatus::Fail
        },
    });

    // The only row that needs a number no profile or datasheet carries.
    let budget_us = f64::from(ts_ms) * 1000.0;
    rows.push(match model.ns_per_fuel_unit {
        Some(ns) => {
            #[allow(clippy::cast_precision_loss)]
            let predicted_us = facts.max_call_fuel as f64 * ns / 1000.0;
            TargetRow {
                name: "worst_call_us",
                measured: format!("{predicted_us:.1}"),
                limit: format!("{budget_us:.1}"),
                status: if predicted_us <= budget_us {
                    RowStatus::Pass
                } else {
                    RowStatus::Fail
                },
            }
        }
        None => TargetRow {
            name: "worst_call_us",
            measured: "unknown".to_string(),
            limit: format!("{budget_us:.1}"),
            status: RowStatus::Unknown(format!(
                "{} declares no ns_per_fuel_unit, so the worst call's duration cannot be \
                 predicted from its fuel. What would give it: one run of this payload on the \
                 board, timing the calls the interpreter has already counted. A clock rate is \
                 not a substitute — a fuel unit is an interpreted instruction, whose cost \
                 depends on the chip, its flash wait states and the interpreter build.",
                model.name
            )),
        },
    });

    let pass = !rows.iter().any(|r| r.status == RowStatus::Fail);
    TargetVerdict {
        target: model.name.clone(),
        rows,
        pass,
    }
}

/// Every key a physical model may carry at the top level.
const KNOWN_KEYS: &[&str] = &[
    "name",
    "interpreter",
    "cpu_hz",
    "sram_bytes",
    "payload_heap_bytes",
    "max_memory_bytes",
    "max_image_bytes",
    "ns_per_fuel_unit",
    "provenance",
    "source",
    "measured_on",
    "plant",
];

fn err(code: &str, span: Option<Range<usize>>, msg: String) -> Diag {
    Diag {
        code: code.to_owned(),
        severity: Severity::Error,
        span,
        msg,
    }
}

fn warn(code: &str, span: Option<Range<usize>>, msg: String) -> Diag {
    Diag {
        code: code.to_owned(),
        severity: Severity::Warning,
        span,
        msg,
    }
}

/// An integer field, rejecting a negative or oversized value rather than
/// truncating it.
fn u32_field(doc: &DocumentMut, key: &str, diags: &mut Vec<Diag>) -> Option<u32> {
    let item = doc.get(key)?;
    match item.as_integer() {
        Some(v) if (0..=i64::from(u32::MAX)).contains(&v) => u32::try_from(v).ok(),
        _ => {
            diags.push(err(
                "physical-bad-value",
                item.span(),
                format!("{key} must be an integer in 0..=4294967295"),
            ));
            None
        }
    }
}

fn u64_field(doc: &DocumentMut, key: &str, diags: &mut Vec<Diag>) -> Option<u64> {
    let item = doc.get(key)?;
    match item.as_integer() {
        Some(v) if v >= 0 => u64::try_from(v).ok(),
        _ => {
            diags.push(err(
                "physical-bad-value",
                item.span(),
                format!("{key} must be a non-negative integer"),
            ));
            None
        }
    }
}

fn str_field(doc: &DocumentMut, key: &str, diags: &mut Vec<Diag>) -> Option<String> {
    let item = doc.get(key)?;
    match item.as_str() {
        Some(s) => Some(s.to_owned()),
        None => {
            diags.push(err(
                "physical-bad-value",
                item.span(),
                format!("{key} must be a string"),
            ));
            None
        }
    }
}

fn parse_interpreter(doc: &DocumentMut, diags: &mut Vec<Diag>) -> Option<Interpreter> {
    let item = doc.get("interpreter")?;
    let parsed = item.as_str().and_then(Interpreter::parse);
    if parsed.is_none() {
        diags.push(err(
            "physical-bad-value",
            item.span(),
            "interpreter must be \"wasmi\" or \"micro\" (the two wasm-host backends)".to_string(),
        ));
    }
    parsed
}

fn parse_ns_per_fuel_unit(doc: &DocumentMut, diags: &mut Vec<Diag>) -> Option<f64> {
    let item = doc.get("ns_per_fuel_unit")?;
    let v = item.as_float().filter(|v| *v > 0.0 && v.is_finite());
    if v.is_none() {
        diags.push(err(
            "physical-bad-value",
            item.span(),
            "ns_per_fuel_unit must be a positive float, or absent when no run on the \
             target has measured it"
                .to_string(),
        ));
    }
    v
}

fn parse_provenance(doc: &DocumentMut, diags: &mut Vec<Diag>) -> Option<Provenance> {
    match str_field(doc, "provenance", diags).as_deref() {
        Some("declared") => match str_field(doc, "source", diags) {
            Some(source) => Some(Provenance::Declared { source }),
            None => {
                diags.push(err(
                    "physical-provenance",
                    doc.get("provenance").and_then(Item::span),
                    "provenance = \"declared\" needs a `source` naming where the numbers were \
                     read from"
                        .to_string(),
                ));
                None
            }
        },
        Some("measured") => match str_field(doc, "measured_on", diags) {
            Some(on) => Some(Provenance::Measured { on }),
            None => {
                diags.push(err(
                    "physical-provenance",
                    doc.get("provenance").and_then(Item::span),
                    "provenance = \"measured\" needs a `measured_on` naming the rig".to_string(),
                ));
                None
            }
        },
        Some(other) => {
            diags.push(err(
                "physical-bad-value",
                doc.get("provenance").and_then(Item::span),
                format!("provenance {other:?} must be \"declared\" or \"measured\""),
            ));
            None
        }
        None => None,
    }
}

fn parse_plant(doc: &DocumentMut, diags: &mut Vec<Diag>) -> Vec<(String, f64)> {
    let mut plant = Vec::new();
    if let Some(item) = doc.get("plant") {
        match item.as_table_like() {
            Some(table) => {
                for (path, value) in table.iter() {
                    match value.as_value().and_then(Value::as_float) {
                        Some(v) => plant.push((path.to_owned(), v)),
                        None => diags.push(err(
                            "physical-bad-value",
                            value.span(),
                            format!(
                                "plant overlay {path:?} must be a float: it is a parameter value \
                                 on the generic model"
                            ),
                        )),
                    }
                }
            }
            None => diags.push(err(
                "physical-bad-value",
                item.span(),
                "[plant] must be a table of parameter paths to values".to_string(),
            )),
        }
    }
    plant
}

/// Parses one physical model file, returning the model when it is usable
/// and every diagnostic either way.
///
/// Errors leave the model `None`; warnings (an unknown key) do not. The
/// required fields are `name`, `interpreter` and the provenance pair — a
/// file without them is not a physical model, it is a note.
#[must_use]
pub fn parse_physical(src: &str) -> (Option<PhysicalModel>, Vec<Diag>) {
    let mut diags = Vec::new();
    let doc: DocumentMut = match src.parse() {
        Ok(d) => d,
        Err(e) => {
            let span = e.span();
            diags.push(err("physical-toml", span, e.message().to_string()));
            return (None, diags);
        }
    };

    for (key, item) in doc.iter() {
        if !KNOWN_KEYS.contains(&key) {
            diags.push(warn(
                "unknown-key",
                item.span(),
                format!("unknown physical-model key {key:?}; ignored"),
            ));
        }
    }

    let name = str_field(&doc, "name", &mut diags);
    let interpreter = parse_interpreter(&doc, &mut diags);

    let cpu_hz = u64_field(&doc, "cpu_hz", &mut diags);
    let sram_bytes = u32_field(&doc, "sram_bytes", &mut diags);
    let payload_heap_bytes = u32_field(&doc, "payload_heap_bytes", &mut diags);
    let max_memory_bytes = u32_field(&doc, "max_memory_bytes", &mut diags);
    let max_image_bytes = u32_field(&doc, "max_image_bytes", &mut diags);

    let ns_per_fuel_unit = parse_ns_per_fuel_unit(&doc, &mut diags);
    let provenance = parse_provenance(&doc, &mut diags);
    let plant = parse_plant(&doc, &mut diags);

    for required in ["name", "interpreter", "provenance"] {
        if doc.get(required).is_none() {
            diags.push(err(
                "physical-missing",
                None,
                format!("a physical model needs {required}"),
            ));
        }
    }

    let model = match (name, interpreter, provenance) {
        (Some(name), Some(interpreter), Some(provenance)) => Some(PhysicalModel {
            name,
            interpreter,
            cpu_hz,
            sram_bytes,
            payload_heap_bytes,
            max_memory_bytes,
            max_image_bytes,
            ns_per_fuel_unit,
            provenance,
            plant,
        }),
        _ => None,
    };
    // A file with any error does not produce a model, even if the three
    // required fields parsed: a bad limit silently dropped is worse than a
    // refusal, because the row it belongs to would read as not applicable.
    if diags.iter().any(|d| d.severity == Severity::Error) {
        return (None, diags);
    }
    (model, diags)
}

/// Why a physical model could not be loaded from a file.
#[derive(Debug)]
pub enum PhysicalError {
    /// The file could not be read.
    Io(PathBuf, std::io::Error),
    /// It parsed to diagnostics rather than to a model.
    Diags(PathBuf, Vec<Diag>),
}

impl fmt::Display for PhysicalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PhysicalError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            PhysicalError::Diags(path, diags) => {
                write!(f, "{}: not a usable physical model", path.display())?;
                for d in diags {
                    write!(f, "\n  {:?}[{}]: {}", d.severity, d.code, d.msg)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PhysicalError {}

/// Where the shipped physical models live (`models/targets`).
#[must_use]
pub fn targets_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/targets")
}

/// Loads the physical model of `name` from [`targets_root`].
///
/// # Errors
///
/// [`PhysicalError::Io`] when there is no such target, and
/// [`PhysicalError::Diags`] when the file is not a usable model — never a
/// partial model with the bad fields dropped.
pub fn load(name: &str) -> Result<PhysicalModel, PhysicalError> {
    let path = targets_root().join(format!("{name}.toml"));
    load_path(&path)
}

/// [`load`] from an explicit path.
///
/// # Errors
///
/// As [`load`].
pub fn load_path(path: &Path) -> Result<PhysicalModel, PhysicalError> {
    let src =
        std::fs::read_to_string(path).map_err(|e| PhysicalError::Io(path.to_path_buf(), e))?;
    let (model, diags) = parse_physical(&src);
    match model {
        Some(m) => Ok(m),
        None => Err(PhysicalError::Diags(path.to_path_buf(), diags)),
    }
}

/// The names of every shipped physical model, sorted.
///
/// # Errors
///
/// [`PhysicalError::Io`] when [`targets_root`] cannot be read.
pub fn shipped() -> Result<Vec<String>, PhysicalError> {
    let root = targets_root();
    let entries = std::fs::read_dir(&root).map_err(|e| PhysicalError::Io(root.clone(), e))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            (path.extension().is_some_and(|x| x == "toml"))
                .then(|| path.file_stem()?.to_str().map(str::to_owned))
                .flatten()
        })
        .collect();
    names.sort();
    Ok(names)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const RP2040: &str = r#"
name = "rp2040"
interpreter = "micro"
cpu_hz = 133000000
sram_bytes = 270336
payload_heap_bytes = 163840
max_memory_bytes = 65536
max_image_bytes = 32768
provenance = "declared"
source = "middleware/firmware-rp/src/chip.rs RP2040_RUNTIME"
"#;

    fn facts() -> TargetFacts {
        TargetFacts {
            backend: "micro",
            image_bytes: 10_667,
            heap_needed_bytes: 80_000,
            memory_reach_bytes: 65_536,
            max_call_fuel: 2_372,
        }
    }

    #[test]
    fn a_physical_model_parses_with_its_provenance() {
        let (model, diags) = parse_physical(RP2040);
        assert!(diags.is_empty(), "{diags:?}");
        let m = model.unwrap();
        assert_eq!(m.name, "rp2040");
        assert_eq!(m.interpreter, Interpreter::Micro);
        assert_eq!(m.max_image_bytes, Some(32 * 1024));
        assert!(m.ns_per_fuel_unit.is_none());
        assert!(m.provenance.source().contains("chip.rs"));
        assert!(
            m.golden_applies(),
            "no plant overlay, so the golden applies"
        );
    }

    /// AL-PIL-05. The interpreter row is what stops a rung claiming more
    /// than it measured: the same numbers taken on wasmi are not a
    /// statement about a chip that cannot run wasmi.
    #[test]
    fn a_wasmi_measurement_cannot_be_claimed_for_a_micro_target() {
        let m = parse_physical(RP2040).0.unwrap();
        let mut f = facts();
        let ok = judge_target(&m, &f, 10, 1_000_000);
        assert!(ok.pass);
        f.backend = "wasmi";
        let bad = judge_target(&m, &f, 10, 1_000_000);
        assert!(!bad.pass, "a wasmi run must not pass an rp2040 model");
        let row = bad.rows.iter().find(|r| r.name == "interpreter").unwrap();
        assert_eq!(row.status, RowStatus::Fail);
    }

    /// AL-PIL-06. A timing row nobody measured is an unknown that names
    /// what is missing — not a pass, and not a number derived from a clock
    /// rate.
    #[test]
    fn an_unmeasured_timing_row_is_an_unknown_that_names_what_is_missing() {
        let m = parse_physical(RP2040).0.unwrap();
        let v = judge_target(&m, &facts(), 10, 1_000_000);
        let unknowns = v.unknowns();
        assert_eq!(unknowns.len(), 1);
        assert_eq!(unknowns[0].name, "worst_call_us");
        match &unknowns[0].status {
            RowStatus::Unknown(why) => {
                assert!(why.contains("ns_per_fuel_unit"));
                assert!(why.contains("on the board"));
            }
            other => panic!("expected an unknown, got {other:?}"),
        }
        // An unknown is not a failure, and it is not a pass either: the
        // verdict still stands on the rows that were measured.
        assert!(v.pass);
        assert!(!v.unknowns().is_empty());
    }

    /// A target that *has* been characterised predicts, and the prediction
    /// is judged against `Ts`.
    #[test]
    fn a_measured_characterisation_predicts_the_worst_call() {
        let src = RP2040.replace(
            "provenance = \"declared\"",
            "ns_per_fuel_unit = 50.0\nprovenance = \"measured\"\nmeasured_on = \"a Pico on a bench\"",
        );
        let src = src.replace("source = ", "unused_source = ");
        let (model, diags) = parse_physical(&src);
        let warnings: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(warnings.is_empty(), "{diags:?}");
        let m = model.unwrap();
        let v = judge_target(&m, &facts(), 10, 1_000_000);
        let row = v.rows.iter().find(|r| r.name == "worst_call_us").unwrap();
        // 2372 fuel * 50 ns = 118.6 us, inside a 10 ms period.
        assert_eq!(row.measured, "118.6");
        assert_eq!(row.status, RowStatus::Pass);
        assert!(v.pass);
        assert!(v.unknowns().is_empty());
    }

    /// AL-PIL-07. An image over the target's store slot fails, and the row
    /// says by how much — the question "does it fit an RP2040" has an
    /// answer, not an opinion.
    #[test]
    fn an_image_over_the_targets_slot_fails_that_row() {
        let m = parse_physical(RP2040).0.unwrap();
        let mut f = facts();
        f.image_bytes = 32 * 1024 + 1;
        let v = judge_target(&m, &f, 10, 1_000_000);
        assert!(!v.pass);
        let row = v.rows.iter().find(|r| r.name == "image_bytes").unwrap();
        assert_eq!(row.status, RowStatus::Fail);
        assert_eq!(row.limit, "32768 B");
    }

    /// A limit the model does not declare is `NotApplicable`, never a
    /// silent pass: a host's heap is not a payload budget.
    #[test]
    fn an_undeclared_limit_is_not_applicable_rather_than_a_pass() {
        let src = RP2040.replace("payload_heap_bytes = 163840\n", "");
        let m = parse_physical(&src).0.unwrap();
        let v = judge_target(&m, &facts(), 10, 1_000_000);
        let row = v
            .rows
            .iter()
            .find(|r| r.name == "payload_heap_bytes")
            .unwrap();
        assert_eq!(row.status, RowStatus::NotApplicable);
        assert_eq!(row.limit, "—");
    }

    /// AL-PIL-08. A plant overlay makes the golden file inapplicable, and
    /// the model says so rather than letting a run compare two different
    /// plants and call the difference an error.
    #[test]
    fn a_plant_overlay_withdraws_the_golden_baseline() {
        let src = format!("{RP2040}\n[plant]\n\"plant.r\" = 0.034\n");
        let (model, diags) = parse_physical(&src);
        assert!(diags.is_empty(), "{diags:?}");
        let m = model.unwrap();
        assert_eq!(m.plant, vec![("plant.r".to_string(), 0.034)]);
        assert!(!m.golden_applies());
    }

    #[test]
    fn a_model_missing_its_provenance_is_refused() {
        let src = "name = \"x\"\ninterpreter = \"micro\"\n";
        let (model, diags) = parse_physical(src);
        assert!(model.is_none());
        assert!(
            diags
                .iter()
                .any(|d| d.code == "physical-missing" && d.msg.contains("provenance"))
        );
    }

    #[test]
    fn an_unparseable_interpreter_is_an_error_not_a_default() {
        let src = "name = \"x\"\ninterpreter = \"wasmtime\"\nprovenance = \"declared\"\n\
                   source = \"s\"\n";
        let (model, diags) = parse_physical(src);
        assert!(model.is_none());
        assert!(diags.iter().any(|d| d.msg.contains("wasmi")));
    }

    #[test]
    fn an_unknown_key_warns_and_is_ignored() {
        let src = format!("{RP2040}clock_speed = 1\n");
        let (model, diags) = parse_physical(&src);
        assert!(model.is_some(), "a warning does not withdraw the model");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "unknown-key");
        assert_eq!(diags[0].severity, Severity::Warning);
    }

    /// AL-PIL-09. Every shipped physical model parses clean, cites where
    /// its numbers came from, and declares no timing characteristic —
    /// because no board measurement exists. A file that quietly gained an
    /// invented `ns_per_fuel_unit` would make a PIL run predict a duration
    /// from a number nobody measured, and this is the test that notices.
    #[test]
    fn every_shipped_physical_model_parses_and_cites_its_source() {
        let names = shipped().unwrap();
        assert!(
            names.contains(&"rp2040".to_string())
                && names.contains(&"posix-node".to_string())
                && names.len() >= 4,
            "expected the four reference targets, got {names:?}"
        );
        let mut interpreters = Vec::new();
        for name in &names {
            let m = load(name).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&m.name, name, "a model's name must match its file name");
            assert!(
                m.provenance.source().contains("middleware/"),
                "{name}: provenance must cite the middleware file it was read from, got {:?}",
                m.provenance.source()
            );
            assert!(
                m.ns_per_fuel_unit.is_none(),
                "{name}: a timing characteristic must come from a run on the target, and none \
                 has been made — see models/targets/README.md"
            );
            assert!(
                m.golden_applies(),
                "{name}: no reference target overlays the plant"
            );
            interpreters.push(m.interpreter);
        }
        assert!(
            interpreters.contains(&Interpreter::Wasmi)
                && interpreters.contains(&Interpreter::Micro),
            "both interpreter families must be modelled, or the interpreter row has nothing \
             to discriminate: {interpreters:?}"
        );
    }

    #[test]
    fn an_unknown_target_is_an_io_error_naming_the_path() {
        match load("no-such-chip") {
            Err(PhysicalError::Io(path, _)) => {
                assert!(path.ends_with("no-such-chip.toml"));
            }
            other => panic!("expected an Io error, got {other:?}"),
        }
    }

    #[test]
    fn a_negative_limit_is_refused_rather_than_truncated() {
        let src = RP2040.replace("max_image_bytes = 32768", "max_image_bytes = -1");
        let (model, diags) = parse_physical(&src);
        assert!(model.is_none(), "a bad limit must not vanish into a None");
        assert!(diags.iter().any(|d| d.code == "physical-bad-value"));
    }
}
