//! Versioned aluda system-model schema, parsed from TOML source text.
//!
//! The crate is wasm-clean: it never touches the filesystem and parses only
//! from `&str`. Parsing uses `toml_edit` so every diagnostic can carry a byte
//! span into the original source. Unlike the original Python implementation,
//! unknown keys are never silently dropped: they produce spanned warnings,
//! while type errors and missing required keys produce spanned errors. All
//! diagnostics are collected; parsing does not stop at the first problem.

use core::ops::Range;

use serde::{Deserialize, Serialize};
use toml_edit::{ImDocument, Item, TableLike, Value};

pub mod behavior;
pub mod sm;

pub use behavior::{InputValue, SourceText};

/// Severity of a [`Diag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// A diagnostic produced while parsing or validating a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diag {
    /// Stable machine-readable code, e.g. `"unknown-key"` or `"signal-collision"`.
    pub code: String,
    pub severity: Severity,
    /// Byte range into the source text this diagnostic refers to, when known.
    pub span: Option<Range<usize>>,
    pub msg: String,
}

impl Diag {
    fn error(code: &str, span: Option<Range<usize>>, msg: String) -> Self {
        Self {
            code: code.to_owned(),
            severity: Severity::Error,
            span,
            msg,
        }
    }

    fn warning(code: &str, span: Option<Range<usize>>, msg: String) -> Self {
        Self {
            code: code.to_owned(),
            severity: Severity::Warning,
            span,
            msg,
        }
    }
}

/// A named scalar parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub value: f64,
    /// Optional unit of measure, e.g. `"m"` or `"rad/s"` (PDR 1a). Units are
    /// schema *data*, not derived: absent means "no unit declared". Only the
    /// verbose array-of-tables param form can carry a unit; the compact
    /// table form (see [`parse_with_diags`]) always leaves it `None`.
    #[serde(default)]
    pub unit: Option<String>,
    /// The values the parameter may be tuned to, `range = [lo, hi]`. What
    /// is proved about the component is proved for all of them.
    #[serde(default)]
    pub range: Option<(f64, f64)>,
}

/// An input or output port of a component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Port {
    pub name: String,
    /// Whether the signal driven by / consumed at this port is recorded.
    #[serde(default = "default_true")]
    pub log: bool,
    /// Optional unit of measure for the signal at this port (PDR 1a), e.g.
    /// `"m"`. Units are opt-in: when both ends of a connection declare one
    /// and they differ, the parser emits a `unit-mismatch` warning.
    #[serde(default)]
    pub unit: Option<String>,
    /// Whether the port carries a condition, `type = "bool"`.
    #[serde(default)]
    pub boolean: bool,
    /// The values allowed on the port, `range = [lo, hi]`: assumed of an
    /// input and checked as it arrives, promised of an output and proved.
    #[serde(default)]
    pub range: Option<(f64, f64)>,
    /// What an output carries when a step cannot be taken (an input out of
    /// range, a result that is not a number). Zero when not given.
    #[serde(default)]
    pub safe: Option<f64>,
}

fn default_true() -> bool {
    true
}

/// A model component (block), e.g. a `"plant"` or a `"controller"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    /// Component kind, e.g. `"plant"` or `"controller"`.
    pub kind: String,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub inputs: Vec<Port>,
    #[serde(default)]
    pub outputs: Vec<Port>,
    /// Optional state machine, lowered onto `state_table` (see [`sm`]).
    #[serde(default)]
    pub state_machine: Option<sm::StateMachine>,
    /// How often the component runs. With a sample time its states move by
    /// `next`; without one it is continuous and they move by `der`.
    #[serde(default)]
    pub sample_ms: Option<u32>,
    /// What the component computes (see [`behavior`]).
    #[serde(default)]
    pub equations: Option<SourceText>,
    /// What must hold of the inputs for a step to be taken.
    #[serde(default)]
    pub requires: Vec<SourceText>,
    /// What holds of the outputs after every step that is taken.
    #[serde(default)]
    pub ensures: Vec<SourceText>,
    /// What holds of the states between steps.
    #[serde(default)]
    pub invariants: Vec<SourceText>,
    /// Where the editor draws the block, `at = [x, y]`. It means nothing
    /// to the model.
    #[serde(default)]
    pub at: Option<(f64, f64)>,
}

/// A directed connection between two component ports.
///
/// Endpoints are written `"component.port"`. When `signal` is absent the
/// signal is auto-named from its source port (spec-derived requirement).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub from: String,
    pub to: String,
    /// Explicit signal name; wins over the source-port auto-name.
    #[serde(default)]
    pub signal: Option<String>,
}

/// A parameter override applied by a scenario, e.g. path `"controller.kw"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Override {
    pub path: String,
    pub value: f64,
}

/// A named simulation scenario.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub name: String,
    pub t_end_s: f64,
    /// Goal position `(xg, yg)` as a scenario **input** (RL-011); absent
    /// means the model default.
    #[serde(default)]
    pub goal: Option<(f64, f64)>,
    #[serde(default)]
    pub overrides: Vec<Override>,
    /// Values for the ports a `source` component offers.
    #[serde(default)]
    pub inputs: Vec<InputValue>,
    /// What must hold at the end of the run, over `component.port` names.
    #[serde(default)]
    pub expect: Vec<SourceText>,
}

/// How a [`Sweep`] enumerates its cells (PDR 2b).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepMode {
    /// Cartesian product over explicit per-axis `values`; one run per cell.
    Grid,
    /// `runs` cells, each drawing every axis from its `[min, max)` range
    /// via a seeded LCG (the HIL-08 precedent) — fully reproducible.
    MonteCarlo,
}

/// The value source of one [`SweepAxis`].
///
/// The two variants are mode-bound: `Values` is the **grid** form, `Range`
/// the **monte_carlo** form. An axis written in the wrong form for its
/// sweep's mode is a spanned `sweep-axis-form` error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AxisSpec {
    /// Grid axis: the explicit (non-empty) list of values to visit.
    Values(Vec<f64>),
    /// Monte-Carlo axis: draws come from the half-open range `[min, max)`.
    Range { min: f64, max: f64 },
}

/// One swept parameter: a dotted override path (e.g. `"controller.kv"`,
/// the same paths scenario overrides use) plus its value source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepAxis {
    /// Dotted parameter path this axis overrides.
    pub param: String,
    /// Where the axis values come from (grid list or monte_carlo range).
    pub spec: AxisSpec,
}

/// A batch run declaration over one scenario (PDR 2b). TOML grammar:
///
/// ```toml
/// [[sweeps]]
/// name = "kv_kw_grid"        # identifier (SIG-09 contract, warned)
/// scenario = "tc1_nominal"   # must name a [[scenarios]] entry
/// mode = "grid"              # "grid" (default) | "monte_carlo"
/// axes = [                   # at least one axis, form bound to the mode:
///   { param = "controller.kv", values = [0.6, 0.8, 1.0] },  # grid
///   { param = "controller.kw", min = 2.0, max = 4.0 },      # monte_carlo
/// ]
/// runs = 20                  # monte_carlo only: number of draws (>= 1)
/// seed = 12345               # monte_carlo only: required LCG seed (u32)
/// ```
///
/// Each cell of the sweep runs `scenario` once with the cell's axis values
/// appended to the scenario's own overrides (so the cell wins). Validation
/// (all spanned errors): `scenario` must exist (`sweep-unknown-scenario`);
/// axes must be non-empty (`sweep-empty-axes`) and written in the mode's
/// form (`sweep-axis-form`, plus `sweep-axis-range` for `min >= max`);
/// `runs`/`seed` are rejected on grid sweeps (`sweep-grid-key`) and
/// required on monte_carlo sweeps (`sweep-missing-runs`,
/// `sweep-missing-seed` — no wall-clock seed default: determinism).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    pub name: String,
    /// Name of the `[[scenarios]]` entry every cell is based on.
    pub scenario: String,
    pub mode: SweepMode,
    pub axes: Vec<SweepAxis>,
    /// Number of Monte-Carlo draws; always `Some` for a valid
    /// `monte_carlo` sweep and `None` for a grid sweep.
    #[serde(default)]
    pub runs: Option<u32>,
    /// LCG seed; always `Some` for a valid `monte_carlo` sweep and `None`
    /// for a grid sweep.
    #[serde(default)]
    pub seed: Option<u32>,
}

/// A complete versioned system model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Schema version; this crate requires `1`.
    pub schema_version: u32,
    pub name: String,
    /// Model-scoped parameters.
    #[serde(default)]
    pub params: Vec<Param>,
    /// Functions every component's equations can call, each written
    /// `name(a, b) = expression`.
    #[serde(default)]
    pub functions: Vec<SourceText>,
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub connections: Vec<Connection>,
    #[serde(default)]
    pub scenarios: Vec<Scenario>,
    /// Optional batch-run declarations (PDR 2b); an addition within
    /// schema version 1, absent in older models.
    #[serde(default)]
    pub sweeps: Vec<Sweep>,
}

impl Model {
    /// Calls `f` on every expression text in the model.
    fn for_each_text(&mut self, f: &mut dyn FnMut(&mut SourceText)) {
        self.functions.iter_mut().for_each(&mut *f);
        for c in &mut self.components {
            c.equations.iter_mut().for_each(&mut *f);
            c.requires.iter_mut().for_each(&mut *f);
            c.ensures.iter_mut().for_each(&mut *f);
            c.invariants.iter_mut().for_each(&mut *f);
        }
        for s in &mut self.scenarios {
            s.expect.iter_mut().for_each(&mut *f);
        }
    }

    /// Whether any component says what it computes.
    #[must_use]
    pub fn has_equations(&self) -> bool {
        self.components.iter().any(|c| c.equations.is_some())
    }
}

/// Parse a model from TOML source.
///
/// Returns `Err` iff any collected [`Diag`] has [`Severity::Error`]; the
/// error vector then contains *all* diagnostics (warnings included).
/// Warnings alone do not fail the parse; use [`parse_with_diags`] to observe
/// them on success.
pub fn parse(src: &str) -> Result<Model, Vec<Diag>> {
    let (model, diags) = parse_with_diags(src);
    let has_error = diags.iter().any(|d| d.severity == Severity::Error);
    match (model, has_error) {
        (Some(m), false) => Ok(m),
        (_, _) => Err(diags),
    }
}

/// Parse a model, returning the model (when recoverable) together with all
/// collected diagnostics, including warnings.
///
/// The model is `None` only when at least one `Error` diagnostic is present.
pub fn parse_with_diags(src: &str) -> (Option<Model>, Vec<Diag>) {
    let mut diags = Vec::new();
    let doc: ImDocument<&str> = match ImDocument::parse(src) {
        Ok(d) => d,
        Err(e) => {
            diags.push(Diag::error(
                "toml-syntax",
                e.span(),
                format!("TOML syntax error: {}", e.message()),
            ));
            return (None, diags);
        }
    };
    let whole: Range<usize> = 0..src.len();
    let root: &toml_edit::Table = &doc;

    warn_unknown_keys(
        &mut diags,
        root,
        &[
            "schema_version",
            "name",
            "params",
            "functions",
            "components",
            "connections",
            "scenarios",
            "sweeps",
        ],
        "model root",
    );

    // schema_version (required, must be 1)
    let schema_version = parse_schema_version(&mut diags, root, &whole);

    // name (required string)
    let name = req_string(&mut diags, root, "name", &whole, "model root").unwrap_or_default();

    // model-scoped params (verbose array form or compact table form)
    let mut params = Vec::new();
    if let Some((_, item)) = root.get_key_value("params") {
        params = parse_params(&mut diags, item, "params", &whole);
    }

    let functions = behavior::texts(&mut diags, root, "functions", "model root", &whole);

    // components
    let mut components = Vec::new();
    if let Some((_, item)) = root.get_key_value("components") {
        for (t, span) in table_list(&mut diags, item, "components", &whole) {
            if let Some(c) = parse_component(&mut diags, t, &span) {
                components.push(c);
            }
        }
    }
    check_duplicate_components(&mut diags, &components, &whole);

    // connections (validated against the components above)
    let connections = parse_connections(&mut diags, root, &components, &whole);

    // scenarios
    let mut scenarios = Vec::new();
    if let Some((_, item)) = root.get_key_value("scenarios") {
        for (t, span) in table_list(&mut diags, item, "scenarios", &whole) {
            if let Some(s) = parse_scenario(&mut diags, t, &span) {
                scenarios.push(s);
            }
        }
    }

    // sweeps (PDR 2b): optional batch-run declarations over the scenarios.
    let mut sweeps = Vec::new();
    if let Some((_, item)) = root.get_key_value("sweeps") {
        for (t, span) in table_list(&mut diags, item, "sweeps", &whole) {
            if let Some(s) = parse_sweep(&mut diags, t, &span, &scenarios) {
                sweeps.push(s);
            }
        }
    }

    let has_error = diags.iter().any(|d| d.severity == Severity::Error);
    let mut model = Model {
        schema_version,
        name,
        params,
        functions,
        components,
        connections,
        scenarios,
        sweeps,
    };
    model.for_each_text(&mut |t| t.anchor(src));
    if has_error {
        (None, diags)
    } else {
        (Some(model), diags)
    }
}

/// `schema_version` is required and must be the integer 1; returns 0 when
/// absent or invalid (with a diagnostic).
fn parse_schema_version(
    diags: &mut Vec<Diag>,
    root: &toml_edit::Table,
    whole: &Range<usize>,
) -> u32 {
    match root.get_key_value("schema_version") {
        None => {
            diags.push(Diag::error(
                "missing-key",
                Some(whole.clone()),
                "missing required key `schema_version`".to_owned(),
            ));
            0
        }
        Some((_, item)) => match item.as_integer() {
            Some(1) => 1,
            Some(v) => {
                diags.push(Diag::error(
                    "schema-version",
                    item.span().or_else(|| Some(whole.clone())),
                    format!("unsupported schema_version {v}; this crate requires 1"),
                ));
                0
            }
            None => {
                diags.push(Diag::error(
                    "type-error",
                    item.span().or_else(|| Some(whole.clone())),
                    "`schema_version` must be an integer".to_owned(),
                ));
                0
            }
        },
    }
}

fn check_duplicate_components(
    diags: &mut Vec<Diag>,
    components: &[Component],
    whole: &Range<usize>,
) {
    let mut seen_components = Vec::new();
    for c in components {
        if seen_components.contains(&c.name.as_str()) {
            diags.push(Diag::error(
                "duplicate-component",
                Some(whole.clone()),
                format!("duplicate component name `{}`", c.name),
            ));
        } else {
            seen_components.push(c.name.as_str());
        }
    }
}

fn parse_connections(
    diags: &mut Vec<Diag>,
    root: &toml_edit::Table,
    components: &[Component],
    whole: &Range<usize>,
) -> Vec<Connection> {
    let mut connections = Vec::new();
    // signal name -> source endpoint string, for collision detection
    let mut signal_sources: Vec<(String, String)> = Vec::new();
    if let Some((_, item)) = root.get_key_value("connections") {
        for (t, span) in table_list(diags, item, "connections", whole) {
            if let Some(c) = parse_connection(diags, components, &mut signal_sources, t, &span) {
                connections.push(c);
            }
        }
    }
    connections
}

fn parse_connection(
    diags: &mut Vec<Diag>,
    components: &[Component],
    signal_sources: &mut Vec<(String, String)>,
    t: &dyn TableLike,
    span: &Range<usize>,
) -> Option<Connection> {
    warn_unknown_keys(diags, t, &["from", "to", "signal"], "connection");
    let from_kv = t.get_key_value("from");
    let to_kv = t.get_key_value("to");
    let from = req_string(diags, t, "from", span, "connection");
    let to = req_string(diags, t, "to", span, "connection");
    let signal = opt_string(diags, t, "signal", "connection");
    if let Some(sig) = &signal {
        warn_ident(diags, t, "signal", sig, "signal", span);
    }
    let (Some(from), Some(to)) = (from, to) else {
        return None;
    };
    let from_span = from_kv
        .and_then(|(_, i)| i.span())
        .or_else(|| Some(span.clone()));
    let to_span = to_kv
        .and_then(|(_, i)| i.span())
        .or_else(|| Some(span.clone()));

    let src_port = check_endpoint(diags, components, &from, EndpointDir::Source, from_span);
    let dst_port = check_endpoint(diags, components, &to, EndpointDir::Sink, to_span);

    // Unit mismatch (PDR 3): units are opt-in, so the check fires
    // only when BOTH ports declare one and they differ.
    if let (Some(src), Some(dst)) = (src_port, dst_port)
        && let (Some(su), Some(du)) = (&src.unit, &dst.unit)
        && su != du
    {
        diags.push(Diag::warning(
            "unit-mismatch",
            Some(span.clone()),
            format!(
                "connection joins output `{from}` [{su}] to input `{to}` [{du}]: \
                 declared units differ"
            ),
        ));
    }

    // Signal naming: explicit `signal` wins, else auto-name from the
    // SOURCE port. Two signals with the same name but different
    // sources collide.
    let resolved_name = signal
        .clone()
        .or_else(|| src_port.map(|p| p.name.clone()))
        .or_else(|| from.split_once('.').map(|(_, p)| p.to_owned()));
    if let Some(sig_name) = resolved_name {
        match signal_sources.iter().find(|(n, _)| *n == sig_name) {
            Some((_, source)) if *source != from => diags.push(Diag::error(
                "signal-collision",
                Some(span.clone()),
                format!("signal `{sig_name}` driven by both `{source}` and `{from}`"),
            )),
            Some(_) => {}
            None => signal_sources.push((sig_name, from.clone())),
        }
    }

    Some(Connection { from, to, signal })
}

enum EndpointDir {
    Source,
    Sink,
}

/// Validate a `"component.port"` endpoint. Returns the resolved port (for
/// sources, so the caller can auto-name the signal and read its log flag).
fn check_endpoint<'a>(
    diags: &mut Vec<Diag>,
    components: &'a [Component],
    endpoint: &str,
    dir: EndpointDir,
    span: Option<Range<usize>>,
) -> Option<&'a Port> {
    let Some((comp_name, port_name)) = endpoint.split_once('.') else {
        diags.push(Diag::error(
            "dangling-connection",
            span,
            format!("endpoint `{endpoint}` is not of the form `component.port`"),
        ));
        return None;
    };
    let Some(comp) = components.iter().find(|c| c.name == comp_name) else {
        diags.push(Diag::error(
            "dangling-connection",
            span,
            format!("endpoint `{endpoint}` references unknown component `{comp_name}`"),
        ));
        return None;
    };
    let (ports, port_kind) = match dir {
        EndpointDir::Source => (&comp.outputs, "output"),
        EndpointDir::Sink => (&comp.inputs, "input"),
    };
    let Some(port) = ports.iter().find(|p| p.name == port_name) else {
        diags.push(Diag::error(
            "dangling-connection",
            span,
            format!(
                "endpoint `{endpoint}` references unknown {port_kind} port `{port_name}` on component `{comp_name}`"
            ),
        ));
        return None;
    };
    Some(port)
}

fn parse_param(diags: &mut Vec<Diag>, t: &dyn TableLike, span: &Range<usize>) -> Option<Param> {
    warn_unknown_keys(diags, t, &["name", "value", "unit", "range"], "param");
    let name = req_string(diags, t, "name", span, "param");
    let value = req_f64(diags, t, "value", span, "param");
    let unit = opt_string(diags, t, "unit", "param");
    if let Some(n) = &name {
        warn_ident(diags, t, "name", n, "param", span);
    }
    let range = behavior::range(diags, t, "param", span);
    if let (Some(v), Some((lo, hi))) = (value, range)
        && !(lo <= v && v <= hi)
    {
        diags.push(Diag::error(
            "range",
            t.get_key_value("value")
                .and_then(|(_, i)| i.span())
                .or_else(|| Some(span.clone())),
            format!("param value {v} is outside its own range [{lo}, {hi}]"),
        ));
    }
    Some(Param {
        name: name?,
        value: value?,
        unit,
        range,
    })
}

/// Parse a `params` item in either of its two accepted forms (PDR 1c):
///
/// * **verbose** — an array of tables, each `{ name, value, unit? }`; the
///   only form that can carry units;
/// * **compact** — a plain table of `name = value` numeric pairs, e.g.
///   `params = { kv = 0.8, kw = 3.0 }`; no units expressible.
///
/// A compact table whose value is itself a table is the two forms mixed for
/// one owner: a spanned `mixed-param-forms` error (pick one form per
/// `params` key). Non-numeric compact values are spanned `type-error`s.
fn parse_params(
    diags: &mut Vec<Diag>,
    item: &Item,
    ctx: &str,
    fallback: &Range<usize>,
) -> Vec<Param> {
    // Verbose form: `[[...]]` array-of-tables or an inline array of tables.
    if item.as_array_of_tables().is_some() || item.as_array().is_some() {
        let mut params = Vec::new();
        for (t, span) in table_list(diags, item, ctx, fallback) {
            if let Some(p) = parse_param(diags, t, &span) {
                params.push(p);
            }
        }
        return params;
    }
    // Compact form: a plain (or inline) table of `name = value` pairs.
    if let Some(t) = item.as_table_like() {
        let mut params = Vec::new();
        for (key, val) in t.iter() {
            let span = t
                .get_key_value(key)
                .and_then(|(k, i)| k.span().or_else(|| i.span()))
                .unwrap_or_else(|| fallback.clone());
            if val.as_table_like().is_some() {
                diags.push(Diag::error(
                    "mixed-param-forms",
                    Some(span),
                    format!(
                        "`{key}` in {ctx} nests a table inside the compact param form; \
                         use either the compact table form (`params = {{ name = value }}`) \
                         or the verbose array form (`params = [{{ name = ..., value = ..., \
                         unit = ... }}]`), not both"
                    ),
                ));
                continue;
            }
            let Some(value) = as_f64(val) else {
                diags.push(Diag::error(
                    "type-error",
                    val.span().or(Some(span)),
                    format!("compact param `{key}` in {ctx} must be a number"),
                ));
                continue;
            };
            warn_ident(diags, t, key, key, "param", fallback);
            params.push(Param {
                name: key.to_owned(),
                value,
                unit: None,
                range: None,
            });
        }
        return params;
    }
    diags.push(Diag::error(
        "type-error",
        item.span().or_else(|| Some(fallback.clone())),
        format!("`{ctx}` must be an array of tables or a table of name = value pairs"),
    ));
    Vec::new()
}

fn parse_port(diags: &mut Vec<Diag>, t: &dyn TableLike, span: &Range<usize>) -> Option<Port> {
    warn_unknown_keys(
        diags,
        t,
        &["name", "log", "unit", "type", "range", "safe"],
        "port",
    );
    let name = req_string(diags, t, "name", span, "port")?;
    warn_ident(diags, t, "name", &name, "port", span);
    let unit = opt_string(diags, t, "unit", "port");
    let log = match t.get_key_value("log") {
        None => true,
        Some((_, item)) => match item.as_bool() {
            Some(b) => b,
            None => {
                diags.push(Diag::error(
                    "type-error",
                    item.span().or_else(|| Some(span.clone())),
                    "port `log` must be a boolean".to_owned(),
                ));
                true
            }
        },
    };
    Some(Port {
        name,
        log,
        unit,
        boolean: behavior::is_bool(diags, t, "port"),
        range: behavior::range(diags, t, "port", span),
        safe: behavior::number(diags, t, "safe", "port"),
    })
}

fn parse_component(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    span: &Range<usize>,
) -> Option<Component> {
    warn_unknown_keys(
        diags,
        t,
        &[
            "name",
            "kind",
            "params",
            "inputs",
            "outputs",
            "state_machine",
            "sample_ms",
            "equations",
            "requires",
            "ensures",
            "invariants",
            "at",
        ],
        "component",
    );
    let name = req_string(diags, t, "name", span, "component");
    let kind = req_string(diags, t, "kind", span, "component");
    if let Some(n) = &name {
        warn_ident(diags, t, "name", n, "component", span);
    }
    let mut params = Vec::new();
    if let Some((_, item)) = t.get_key_value("params") {
        params = parse_params(diags, item, "component params", span);
    }
    let mut inputs = Vec::new();
    if let Some((_, item)) = t.get_key_value("inputs") {
        for (pt, pspan) in table_list(diags, item, "component inputs", span) {
            if let Some(p) = parse_port(diags, pt, &pspan) {
                inputs.push(p);
            }
        }
    }
    let mut outputs = Vec::new();
    if let Some((_, item)) = t.get_key_value("outputs") {
        for (pt, pspan) in table_list(diags, item, "component outputs", span) {
            if let Some(p) = parse_port(diags, pt, &pspan) {
                outputs.push(p);
            }
        }
    }
    let mut state_machine = None;
    if let Some((_, item)) = t.get_key_value("state_machine") {
        let header = item.span().unwrap_or_else(|| span.clone());
        match item.as_table_like() {
            Some(sm_table) => {
                state_machine = sm::parse_state_machine(
                    diags,
                    sm_table,
                    &header,
                    name.as_deref(),
                    &inputs,
                    &outputs,
                );
            }
            None => diags.push(Diag::error(
                "type-error",
                Some(header),
                "`state_machine` must be a table".to_owned(),
            )),
        }
    }
    Some(Component {
        name: name?,
        kind: kind?,
        params,
        inputs,
        outputs,
        state_machine,
        sample_ms: behavior::sample_ms(diags, t, "component"),
        equations: behavior::text(diags, t, "equations", "component"),
        requires: behavior::texts(diags, t, "requires", "component", span),
        ensures: behavior::texts(diags, t, "ensures", "component", span),
        invariants: behavior::texts(diags, t, "invariants", "component", span),
        at: parse_at(diags, t, span),
    })
}

/// `at = [x, y]`.
fn parse_at(diags: &mut Vec<Diag>, t: &dyn TableLike, span: &Range<usize>) -> Option<(f64, f64)> {
    let (_, item) = t.get_key_value("at")?;
    let values = parse_f64_array(diags, item, "component `at`", span)?;
    match values[..] {
        [x, y] if x.is_finite() && y.is_finite() => Some((x, y)),
        _ => {
            diags.push(Diag::error(
                "type-error",
                item.span().or_else(|| Some(span.clone())),
                "component `at` is two numbers: [x, y]".to_owned(),
            ));
            None
        }
    }
}

fn parse_scenario(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    span: &Range<usize>,
) -> Option<Scenario> {
    warn_unknown_keys(
        diags,
        t,
        &["name", "t_end_s", "goal", "overrides", "inputs", "expect"],
        "scenario",
    );
    let name = req_string(diags, t, "name", span, "scenario");
    let t_end_s = req_f64(diags, t, "t_end_s", span, "scenario");
    let goal = parse_goal(diags, t, span);
    let mut overrides = Vec::new();
    if let Some((_, item)) = t.get_key_value("overrides") {
        for (ot, ospan) in table_list(diags, item, "scenario overrides", span) {
            warn_unknown_keys(diags, ot, &["path", "value"], "override");
            let path = req_string(diags, ot, "path", &ospan, "override");
            let value = req_f64(diags, ot, "value", &ospan, "override");
            if let (Some(path), Some(value)) = (path, value) {
                overrides.push(Override { path, value });
            }
        }
    }
    Some(Scenario {
        name: name?,
        t_end_s: t_end_s?,
        goal,
        overrides,
        inputs: behavior::inputs(diags, t, span),
        expect: behavior::texts(diags, t, "expect", "scenario", span),
    })
}

/// Parse the optional scenario `goal` input: a two-element numeric array
/// `[xg, yg]` (RL-011). A `type-error` diag when present but malformed.
fn parse_goal(diags: &mut Vec<Diag>, t: &dyn TableLike, span: &Range<usize>) -> Option<(f64, f64)> {
    let (_, item) = t.get_key_value("goal")?;
    let bad = || {
        Diag::error(
            "type-error",
            item.span().or_else(|| Some(span.clone())),
            "scenario `goal` must be a two-element numeric array [xg, yg]".to_owned(),
        )
    };
    let Some(arr) = item.as_array() else {
        diags.push(bad());
        return None;
    };
    let nums: Vec<f64> = arr
        .iter()
        .filter_map(|v| match v {
            Value::Float(f) => Some(*f.value()),
            #[allow(clippy::cast_precision_loss)]
            Value::Integer(i) => Some(*i.value() as f64),
            _ => None,
        })
        .collect();
    if nums.len() == 2 && arr.len() == 2 {
        Some((nums[0], nums[1]))
    } else {
        diags.push(bad());
        None
    }
}

/// Parse one `[[sweeps]]` entry; grammar and validation on [`Sweep`].
///
/// Returns `None` (after pushing diags) when the sweep is missing its
/// identity (`name`/`scenario`); other violations (wrong axis form, missing
/// seed, ...) push error diags but still yield a `Sweep` so later checks
/// keep running — the model is discarded on any error diag regardless.
fn parse_sweep(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    span: &Range<usize>,
    scenarios: &[Scenario],
) -> Option<Sweep> {
    warn_unknown_keys(
        diags,
        t,
        &["name", "scenario", "mode", "axes", "runs", "seed"],
        "sweep",
    );
    let name = req_string(diags, t, "name", span, "sweep");
    if let Some(n) = &name {
        warn_ident(diags, t, "name", n, "sweep", span);
    }

    // `scenario` must name an existing [[scenarios]] entry.
    let scenario = req_string(diags, t, "scenario", span, "sweep");
    if let Some(sc) = &scenario
        && !scenarios.iter().any(|s| s.name == *sc)
    {
        let sspan = t
            .get_key_value("scenario")
            .and_then(|(_, item)| item.span())
            .or_else(|| Some(span.clone()));
        diags.push(Diag::error(
            "sweep-unknown-scenario",
            sspan,
            format!("sweep references unknown scenario `{sc}`"),
        ));
    }

    // `mode`: optional, default "grid".
    let mode = match t.get_key_value("mode") {
        None => SweepMode::Grid,
        Some((_, item)) => match item.as_str() {
            Some("grid") => SweepMode::Grid,
            Some("monte_carlo") => SweepMode::MonteCarlo,
            Some(other) => {
                diags.push(Diag::error(
                    "sweep-mode",
                    item.span().or_else(|| Some(span.clone())),
                    format!("sweep `mode` must be \"grid\" or \"monte_carlo\", got \"{other}\""),
                ));
                SweepMode::Grid
            }
            None => {
                diags.push(Diag::error(
                    "type-error",
                    item.span().or_else(|| Some(span.clone())),
                    "sweep `mode` must be a string".to_owned(),
                ));
                SweepMode::Grid
            }
        },
    };

    // `runs` / `seed` are monte_carlo-only, and there required: Monte-Carlo
    // runs must be reproducible, so the seed is never defaulted from the
    // wall clock (HIL-08 precedent).
    let runs = opt_u32(diags, t, "runs", "sweep");
    let seed = opt_u32(diags, t, "seed", "sweep");
    match mode {
        SweepMode::Grid => {
            for key in ["runs", "seed"] {
                if let Some((_, item)) = t.get_key_value(key) {
                    diags.push(Diag::error(
                        "sweep-grid-key",
                        item.span().or_else(|| Some(span.clone())),
                        format!("`{key}` applies to monte_carlo sweeps only, not grid"),
                    ));
                }
            }
        }
        SweepMode::MonteCarlo => {
            // Guard on key absence so a type-error'd value isn't doubly
            // reported as missing.
            if t.get_key_value("seed").is_none() {
                diags.push(Diag::error(
                    "sweep-missing-seed",
                    Some(span.clone()),
                    "monte_carlo sweep requires an explicit `seed` \
                     (no wall-clock default: runs must be reproducible)"
                        .to_owned(),
                ));
            }
            if t.get_key_value("runs").is_none() {
                diags.push(Diag::error(
                    "sweep-missing-runs",
                    Some(span.clone()),
                    "monte_carlo sweep requires `runs` (the number of draws)".to_owned(),
                ));
            } else if runs == Some(0) {
                diags.push(Diag::error(
                    "sweep-runs",
                    t.get_key_value("runs").and_then(|(_, item)| item.span()),
                    "monte_carlo `runs` must be at least 1".to_owned(),
                ));
            }
        }
    }

    // `axes`: required, non-empty, each in the mode's form.
    let mut axes = Vec::new();
    match t.get_key_value("axes") {
        None => diags.push(Diag::error(
            "sweep-empty-axes",
            Some(span.clone()),
            "sweep declares no `axes`".to_owned(),
        )),
        Some((_, item)) => {
            let entries = table_list(diags, item, "sweep axes", span);
            if entries.is_empty() {
                diags.push(Diag::error(
                    "sweep-empty-axes",
                    item.span().or_else(|| Some(span.clone())),
                    "sweep `axes` must contain at least one axis".to_owned(),
                ));
            }
            for (at, aspan) in entries {
                if let Some(a) = parse_sweep_axis(diags, at, &aspan, mode) {
                    axes.push(a);
                }
            }
        }
    }

    Some(Sweep {
        name: name?,
        scenario: scenario?,
        mode,
        axes,
        runs,
        seed,
    })
}

/// Parse one sweep axis table in the form bound to the sweep's mode (see
/// [`AxisSpec`]): grid axes take explicit `values`, monte_carlo axes a
/// `min`/`max` range. The wrong form is a spanned `sweep-axis-form` error;
/// an empty `values` list likewise; a monte_carlo range with `min >= max`
/// is `sweep-axis-range`.
fn parse_sweep_axis(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    span: &Range<usize>,
    mode: SweepMode,
) -> Option<SweepAxis> {
    warn_unknown_keys(diags, t, &["param", "values", "min", "max"], "sweep axis");
    let param = req_string(diags, t, "param", span, "sweep axis");
    let has_values = t.get_key_value("values").is_some();
    let has_range = t.get_key_value("min").is_some() || t.get_key_value("max").is_some();

    let spec = match mode {
        SweepMode::Grid => {
            if has_range {
                diags.push(Diag::error(
                    "sweep-axis-form",
                    Some(span.clone()),
                    "grid axis takes explicit `values`, not a `min`/`max` range \
                     (ranges are monte_carlo-only)"
                        .to_owned(),
                ));
                return None;
            }
            if !has_values {
                diags.push(Diag::error(
                    "sweep-axis-form",
                    Some(span.clone()),
                    "grid axis must declare `values`".to_owned(),
                ));
                return None;
            }
            let (_, item) = t.get_key_value("values")?;
            let values = parse_f64_array(diags, item, "sweep axis `values`", span)?;
            if values.is_empty() {
                diags.push(Diag::error(
                    "sweep-axis-form",
                    item.span().or_else(|| Some(span.clone())),
                    "sweep axis `values` must not be empty".to_owned(),
                ));
                return None;
            }
            AxisSpec::Values(values)
        }
        SweepMode::MonteCarlo => {
            if has_values {
                diags.push(Diag::error(
                    "sweep-axis-form",
                    Some(span.clone()),
                    "monte_carlo axis takes a `min`/`max` range, not explicit `values` \
                     (values are grid-only)"
                        .to_owned(),
                ));
                return None;
            }
            let min = req_f64(diags, t, "min", span, "sweep axis");
            let max = req_f64(diags, t, "max", span, "sweep axis");
            let (min, max) = (min?, max?);
            if max <= min {
                diags.push(Diag::error(
                    "sweep-axis-range",
                    Some(span.clone()),
                    format!("monte_carlo axis range requires min < max, got [{min}, {max})"),
                ));
                return None;
            }
            AxisSpec::Range { min, max }
        }
    };
    Some(SweepAxis {
        param: param?,
        spec,
    })
}

/// Parse an item as a flat array of numbers (floats or integers).
fn parse_f64_array(
    diags: &mut Vec<Diag>,
    item: &Item,
    ctx: &str,
    fallback: &Range<usize>,
) -> Option<Vec<f64>> {
    let Some(arr) = item.as_array() else {
        diags.push(Diag::error(
            "type-error",
            item.span().or_else(|| Some(fallback.clone())),
            format!("{ctx} must be an array of numbers"),
        ));
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    for v in arr.iter() {
        match v {
            Value::Float(f) => out.push(*f.value()),
            #[allow(clippy::cast_precision_loss)]
            Value::Integer(i) => out.push(*i.value() as f64),
            other => {
                diags.push(Diag::error(
                    "type-error",
                    other.span().or_else(|| Some(fallback.clone())),
                    format!("each entry of {ctx} must be a number"),
                ));
                return None;
            }
        }
    }
    Some(out)
}

/// Fetch an optional `u32` key; `type-error` diag when present but not an
/// integer in `0..=u32::MAX`.
fn opt_u32(diags: &mut Vec<Diag>, t: &dyn TableLike, key: &str, ctx: &str) -> Option<u32> {
    let (_, item) = t.get_key_value(key)?;
    match item.as_integer().and_then(|i| u32::try_from(i).ok()) {
        Some(v) => Some(v),
        None => {
            diags.push(Diag::error(
                "type-error",
                item.span(),
                format!("`{key}` in {ctx} must be an integer in 0..=4294967295"),
            ));
            None
        }
    }
}

/// SIG-09 identifier contract (RL-010): 1-24 characters from `a-z`, `0-9`,
/// `_`. Names that become deployment channels **must** comply (that error
/// lands with lowering, M2); all others **should**, so the parser warns.
fn ident_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Emit an `identifier-charset` warning when `name` (held under `key` in
/// `t`) violates the SIG-09 identifier contract.
fn warn_ident(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    name: &str,
    ctx: &str,
    fallback: &Range<usize>,
) {
    if ident_ok(name) {
        return;
    }
    let span = t
        .get_key_value(key)
        .and_then(|(_, item)| item.span())
        .or_else(|| Some(fallback.clone()));
    diags.push(Diag::warning(
        "identifier-charset",
        span,
        format!(
            "{ctx} name `{name}` violates the identifier contract `[a-z0-9_]{{1,24}}` (SIG-09)"
        ),
    ));
}

/// Warn (with the key's span) about every key not in `allowed`.
fn warn_unknown_keys(diags: &mut Vec<Diag>, t: &dyn TableLike, allowed: &[&str], ctx: &str) {
    let unknown: Vec<String> = t
        .iter()
        .filter(|(k, _)| !allowed.contains(k))
        .map(|(k, _)| k.to_owned())
        .collect();
    for k in unknown {
        let span = t
            .get_key_value(&k)
            .and_then(|(key, item)| key.span().or_else(|| item.span()));
        diags.push(Diag::warning(
            "unknown-key",
            span,
            format!("unknown key `{k}` in {ctx} (ignored)"),
        ));
    }
}

/// Fetch a required string key; `missing-key`/`type-error` diags on failure.
fn req_string(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    fallback: &Range<usize>,
    ctx: &str,
) -> Option<String> {
    match t.get_key_value(key) {
        None => {
            diags.push(Diag::error(
                "missing-key",
                Some(fallback.clone()),
                format!("missing required key `{key}` in {ctx}"),
            ));
            None
        }
        Some((_, item)) => match item.as_str() {
            Some(s) => Some(s.to_owned()),
            None => {
                diags.push(Diag::error(
                    "type-error",
                    item.span().or_else(|| Some(fallback.clone())),
                    format!("`{key}` in {ctx} must be a string"),
                ));
                None
            }
        },
    }
}

/// Fetch an optional string key; `type-error` diag when present but not a string.
fn opt_string(diags: &mut Vec<Diag>, t: &dyn TableLike, key: &str, ctx: &str) -> Option<String> {
    let (_, item) = t.get_key_value(key)?;
    match item.as_str() {
        Some(s) => Some(s.to_owned()),
        None => {
            diags.push(Diag::error(
                "type-error",
                item.span(),
                format!("`{key}` in {ctx} must be a string"),
            ));
            None
        }
    }
}

/// Fetch a required numeric key (float or integer) as `f64`.
fn req_f64(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    fallback: &Range<usize>,
    ctx: &str,
) -> Option<f64> {
    match t.get_key_value(key) {
        None => {
            diags.push(Diag::error(
                "missing-key",
                Some(fallback.clone()),
                format!("missing required key `{key}` in {ctx}"),
            ));
            None
        }
        Some((_, item)) => match as_f64(item) {
            Some(v) => Some(v),
            None => {
                diags.push(Diag::error(
                    "type-error",
                    item.span().or_else(|| Some(fallback.clone())),
                    format!("`{key}` in {ctx} must be a number"),
                ));
                None
            }
        },
    }
}

#[allow(clippy::cast_precision_loss)]
fn as_f64(item: &Item) -> Option<f64> {
    item.as_float()
        .or_else(|| item.as_integer().map(|i| i as f64))
}

/// Interpret an item as a list of tables: either an array-of-tables
/// (`[[x]]`) or an inline array of inline tables. Each entry comes with the
/// best available span (the element's own span, else `fallback`).
fn table_list<'a>(
    diags: &mut Vec<Diag>,
    item: &'a Item,
    ctx: &str,
    fallback: &Range<usize>,
) -> Vec<(&'a dyn TableLike, Range<usize>)> {
    if let Some(aot) = item.as_array_of_tables() {
        return aot
            .iter()
            .map(|t| {
                let span = t.span().unwrap_or_else(|| fallback.clone());
                (t as &dyn TableLike, span)
            })
            .collect();
    }
    if let Some(arr) = item.as_array() {
        let mut out: Vec<(&'a dyn TableLike, Range<usize>)> = Vec::new();
        for v in arr.iter() {
            match v {
                Value::InlineTable(t) => {
                    let span = t.span().unwrap_or_else(|| fallback.clone());
                    out.push((t as &dyn TableLike, span));
                }
                other => diags.push(Diag::error(
                    "type-error",
                    other.span().or_else(|| Some(fallback.clone())),
                    format!("each entry in {ctx} must be a table"),
                )),
            }
        }
        return out;
    }
    diags.push(Diag::error(
        "type-error",
        item.span().or_else(|| Some(fallback.clone())),
        format!("`{ctx}` must be an array of tables"),
    ));
    Vec::new()
}
