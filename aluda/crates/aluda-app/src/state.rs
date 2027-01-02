//! Application state: model source, parse/lower products, and run results.
//!
//! The state is UI-free so the egui_kittest tests can assert on it directly
//! through [`crate::AludaApp`]. Parsing is live: every editor change calls
//! [`AppState::reparse`], which re-runs `parse_with_diags` and (when the
//! model is recoverable) `lower`, merging the diagnostics of both stages.

use std::sync::Arc;

use aluda_edit::{Editor, Refused, View};
use aluda_ir::Ir;
use aluda_ir::system::{Case, System};
use aluda_model::{Diag, Model};
use aluda_sim::system::SystemRun;
use aluda_sim::{Recorder, RunReport};

use crate::check::Check;
use crate::deploy::DeployState;
use crate::live::{self, LiveState};
use crate::panes::Pane;
use crate::panes::diagram::DiagramState;
use crate::sim::{Done, Job, Runner};

/// The built-in model source: the reference robot, embedded so the wasm32
/// build (no filesystem) opens the same model as the native build.
pub const DEFAULT_MODEL_TOML: &str = include_str!("../../../models/robot.toml");

/// One completed scenario run: the metric report plus the full-rate traces.
///
/// The [`Recorder`] keeps the full-rate data; the Scope pane decimates a
/// *copy* at the plot boundary only (SIM-09) — metrics and digests are
/// always computed upstream from the full-rate traces.
pub struct RunResult {
    /// Scenario name (e.g. `"tc1_nominal"`).
    pub name: String,
    /// Metric summary of the run.
    pub report: RunReport,
    /// Full-rate traces in insertion order (`x, y, theta, v, omega, w_r, w_l`).
    pub recorder: Recorder,
}

/// One completed scenario of a model written in equations.
#[derive(Debug, Clone)]
pub struct ModelRun {
    /// The state of the model it was run in ([`AppState::revision`]).
    pub revision: u64,
    pub run: SystemRun,
    /// For each component a node can run, when that was asked for: how
    /// many samples its payload agreed with the simulation at, or how it
    /// did not.
    pub payloads: Vec<(String, Result<usize, String>)>,
}

/// The source before an edit.
struct Before {
    /// What the edit was. Edits of the same thing in a row, such as
    /// letters typed into one field, are undone together.
    tag: String,
    source: String,
}

/// How many edits can be undone.
const MEMORY: usize = 200;

/// All mutable application state shared by the panes.
pub struct AppState {
    /// The TOML model source shown in the Editor pane.
    pub source: String,
    /// Snapshot of [`Self::source`] as of the last load or save, used by
    /// [`Self::is_dirty`] to detect unsaved changes.
    pub saved_source: String,
    /// Optional native filesystem path of the active project (`None` on web or
    /// for unsaved / embedded models).
    pub current_path: Option<String>,
    /// Optional primary domain label associated with the active model.
    pub current_domain: Option<String>,
    /// Last successful parse of [`Self::source`] (present even with warnings).
    pub model: Option<Model>,
    /// All diagnostics of the last parse + lower, in emission order.
    pub diags: Vec<Diag>,
    /// Lowered IR of [`Self::model`]; `None` when parse or lower failed.
    pub ir: Option<Ir>,
    /// The model's behavior, when it is written in equations and nothing in
    /// it is an error.
    pub system: Option<Arc<System>>,
    /// What the file holds, errors or not; `None` only while it is not
    /// TOML.
    pub view: Option<View>,
    /// Counts the changes of [`Self::source`], from 1.
    pub revision: u64,
    undo: Vec<Before>,
    redo: Vec<String>,
    /// Why the last edit was not made.
    pub refused: Option<String>,
    /// The diagram's view of the model.
    pub diagram: DiagramState,
    /// For each of [`Self::diags`], the component it is in.
    pub diag_blocks: Vec<Option<String>>,
    /// The component open in the Block pane.
    pub block: Option<String>,
    /// A pane that an action in another one wants to be seen.
    pub reveal: Option<Pane>,
    /// Runs of a model written in equations, one to a scenario.
    pub model_runs: Vec<ModelRun>,
    /// The last validation ([`crate::check`]).
    pub check: Check,
    /// Selection id of the ModelTree (e.g. `"block:plant"` or `"signal:x"`).
    pub selected_node: Option<String>,
    /// Pending "jump the Editor to this byte offset" request from Issues.
    pub jump_to: Option<usize>,
    /// Completed runs, newest result replacing an older one of the same name.
    pub results: Vec<RunResult>,
    /// Scenario whose traces the Scope pane plots.
    pub selected_run: Option<String>,
    /// Signal names the Scope pane plots (defaults to `x` and `y`).
    pub enabled_signals: Vec<String>,
    /// Runs and proofs (background thread natively, per-frame on wasm).
    pub runner: Runner,
    /// The Deploy pane's template, payload and backend ([`crate::deploy`]).
    pub deploy: DeployState,
    /// Live telemetry from a node, in its own [`Recorder`] beside the
    /// simulated runs ([`crate::live`]).
    pub live: LiveState,
}

impl AppState {
    /// Create a state around the given model source and parse it once.
    pub fn with_source(source: String) -> Self {
        let saved_source = source.clone();
        let mut state = Self {
            source,
            saved_source,
            current_path: None,
            current_domain: None,
            model: None,
            diags: Vec::new(),
            ir: None,
            system: None,
            view: None,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            refused: None,
            diagram: DiagramState::default(),
            diag_blocks: Vec::new(),
            block: None,
            reveal: None,
            model_runs: Vec::new(),
            check: Check::default(),
            selected_node: None,
            jump_to: None,
            results: Vec::new(),
            selected_run: None,
            enabled_signals: vec!["x".to_owned(), "y".to_owned()],
            runner: Runner::new(),
            deploy: DeployState::new(),
            live: LiveState::new(),
        };
        state.reparse();
        state
    }

    /// Whether the model source has been modified since it was last loaded or
    /// saved.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.source != self.saved_source
    }

    /// Mark the current [`Self::source`] as saved.
    pub fn mark_saved(&mut self) {
        self.saved_source = self.source.clone();
    }

    /// Human-readable project name derived from the parsed model, file path,
    /// or a fallback `"untitled"`.
    #[must_use]
    pub fn project_name(&self) -> String {
        if let Some(model) = &self.model {
            let trimmed = model.name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        if let Some(path) = &self.current_path {
            let base = crate::file_io::file_display_name(path);
            let stem = base
                .strip_suffix(".aluda")
                .or_else(|| base.strip_suffix(".toml"))
                .or_else(|| base.strip_suffix(".json"))
                .unwrap_or(&base);
            if !stem.is_empty() {
                return stem.to_owned();
            }
        }
        "untitled".to_owned()
    }

    /// Replace the active model with `source` as a clean (unmodified) document,
    /// resetting previous run results and selections.
    pub fn load_clean_source(
        &mut self,
        source: String,
        path: Option<String>,
        domain: Option<String>,
    ) {
        self.source = source.clone();
        self.saved_source = source;
        self.current_path = path;
        self.current_domain = domain;
        self.selected_node = None;
        self.jump_to = None;
        self.results.clear();
        self.selected_run = None;
        self.undo.clear();
        self.redo.clear();
        self.refused = None;
        self.block = None;
        self.model_runs.clear();
        self.check = Check::default();
        self.diagram = DiagramState::default();
        self.reparse();
    }

    /// Makes one edit of the model file ([`aluda_edit`]) and gives what it
    /// gave. Nothing is changed by an edit that is refused, and
    /// [`Self::refused`] says why it was.
    ///
    /// Edits in a row with the same `tag` are undone together; an empty
    /// tag is never the same.
    pub fn edit<T>(
        &mut self,
        tag: &str,
        make: impl FnOnce(&mut Editor) -> Result<T, Refused>,
    ) -> Option<T> {
        let made = Editor::open(&self.source).and_then(|mut e| {
            let value = make(&mut e)?;
            Ok((e.text(), value))
        });
        match made {
            Ok((text, value)) => {
                self.refused = None;
                let before = core::mem::replace(&mut self.source, text);
                if before != self.source {
                    self.edited(tag, before);
                }
                Some(value)
            }
            Err(why) => {
                self.refused = Some(why.to_string());
                None
            }
        }
    }

    /// The source was `before` and was changed.
    pub fn edited(&mut self, tag: &str, before: String) {
        let same = self.undo.last().is_some_and(|b| b.tag == tag);
        if !same || tag.is_empty() {
            if self.undo.len() == MEMORY {
                self.undo.remove(0);
            }
            self.undo.push(Before {
                tag: tag.to_owned(),
                source: before,
            });
        }
        self.redo.clear();
        self.reparse();
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(before) = self.undo.pop() {
            let now = core::mem::replace(&mut self.source, before.source);
            self.redo.push(now);
            // What is typed next is an edit of its own.
            if let Some(last) = self.undo.last_mut() {
                last.tag.clear();
            }
            self.refused = None;
            self.reparse();
        }
    }

    pub fn redo(&mut self) {
        if let Some(after) = self.redo.pop() {
            let now = core::mem::replace(&mut self.source, after);
            self.undo.push(Before {
                tag: String::new(),
                source: now,
            });
            self.refused = None;
            self.reparse();
        }
    }

    /// Runs scenarios of a model written in equations.
    pub fn run_cases(&mut self, cases: Vec<Case>, ctx: &eframe::egui::Context) {
        let Some(system) = self.system.clone() else {
            return;
        };
        let job = |case: Case| Job::Run {
            revision: self.revision,
            system: Arc::clone(&system),
            case: Box::new(case),
            payloads: false,
        };
        let jobs = cases.into_iter().map(job).collect();
        self.runner.enqueue(jobs, ctx);
    }

    /// Starts a validation of the model as it is now.
    pub fn start_check(&mut self, ctx: &eframe::egui::Context) {
        let (Some(system), Some(model)) = (self.system.clone(), &self.model) else {
            return;
        };
        let model = Arc::new(model.clone());
        self.check = Check::of(self.revision, system.cases.len(), system.units.len());
        let revision = self.revision;
        let runs = system.cases.iter().map(|case| Job::Run {
            revision,
            system: Arc::clone(&system),
            case: Box::new(case.clone()),
            payloads: true,
        });
        let proofs = (0..system.units.len()).map(|unit| Job::Prove {
            revision,
            system: Arc::clone(&system),
            model: Arc::clone(&model),
            unit,
        });
        self.runner.enqueue(runs.chain(proofs).collect(), ctx);
    }

    /// Takes in finished work. What is about the model as it no longer is
    /// counts for nothing.
    pub fn take(&mut self, done: Done) {
        match done {
            Done::Robot(result) => self.insert_result(result),
            Done::Run(run) => {
                if run.revision != self.revision {
                    return;
                }
                if self.check.revision == run.revision && !run.payloads.is_empty() {
                    self.check.runs.push(run.clone());
                }
                let name = run.run.scenario.clone();
                self.show_signals_of(&run.run);
                match self.model_run_index(&name) {
                    Some(at) => self.model_runs[at] = run,
                    None => self.model_runs.push(run),
                }
                self.selected_run = Some(name);
            }
            Done::Proved {
                revision,
                unit,
                findings,
                solver,
            } => {
                if revision == self.check.revision
                    && let Some(slot) = self.check.proofs.get_mut(unit)
                {
                    *slot = Some(findings);
                    self.check.solver = solver;
                }
            }
        }
    }

    fn model_run_index(&self, name: &str) -> Option<usize> {
        self.model_runs.iter().position(|r| r.run.scenario == name)
    }

    /// The completed run of a scenario of a model written in equations.
    #[must_use]
    pub fn model_run(&self, name: &str) -> Option<&ModelRun> {
        self.model_runs.iter().find(|r| r.run.scenario == name)
    }

    /// Puts something on the Scope when nothing chosen there is in this
    /// run: the signals its checks are about, or else the first few.
    fn show_signals_of(&mut self, run: &SystemRun) {
        let names = run.recorder.names();
        if names
            .iter()
            .any(|n| self.enabled_signals.iter().any(|e| e == n))
        {
            return;
        }
        let asked = |name: &&&str| {
            let mut texts = run.expect.iter().map(|e| &e.text);
            texts.any(|t| t.contains(**name))
        };
        let mut chosen: Vec<String> = names
            .iter()
            .filter(asked)
            .map(|n| (*n).to_owned())
            .collect();
        if chosen.is_empty() {
            chosen = names.iter().take(4).map(|n| (*n).to_owned()).collect();
        }
        self.enabled_signals = chosen;
    }

    /// The names of all completed runs, and the traces of one.
    #[must_use]
    pub fn run_names(&self) -> Vec<String> {
        let robot = self.results.iter().map(|r| r.name.clone());
        let model = self.model_runs.iter().map(|r| r.run.scenario.clone());
        robot.chain(model).collect()
    }

    #[must_use]
    pub fn traces_of(&self, name: &str) -> Option<&Recorder> {
        let robot = self.result_for(name).map(|r| &r.recorder);
        robot.or_else(|| self.model_run(name).map(|r| &r.run.recorder))
    }

    /// The scenarios of the open model as the robot kernel runs them: with
    /// the model's own parameter values, then each scenario's overrides.
    /// Empty when the kernel is not this model's behavior.
    #[must_use]
    pub fn robot_scenarios(&self) -> Vec<aluda_sim::Scenario> {
        self.model
            .as_ref()
            .filter(|m| aluda_sim::adapt::is_robot(m))
            .map(|m| {
                m.scenarios
                    .iter()
                    .map(|s| aluda_sim::adapt::scenario(m, s))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Enqueue all scenarios declared in the current model on [`Self::runner`].
    ///
    /// Returns `true` if at least one scenario was enqueued.
    pub fn enqueue_model_scenarios(&mut self, ctx: &eframe::egui::Context) -> bool {
        let scenarios = self.robot_scenarios();
        if scenarios.is_empty() {
            let cases = self.system.as_ref().map(|s| s.cases.clone());
            let cases = cases.unwrap_or_default();
            let some = !cases.is_empty();
            self.run_cases(cases, ctx);
            return some;
        }
        self.run_robot(scenarios, ctx);
        true
    }

    /// Runs scenarios of the reference robot.
    pub fn run_robot(&mut self, scenarios: Vec<aluda_sim::Scenario>, ctx: &eframe::egui::Context) {
        let jobs = scenarios.into_iter().map(Job::Robot).collect();
        self.runner.enqueue(jobs, ctx);
    }

    /// The simulated run a live trace is held against: whichever run the
    /// Scope has selected, else the first completed one.
    ///
    /// Deliberately the *selected* run rather than a fixed scenario: the
    /// operator decides what the live node is supposed to be doing, and a
    /// comparison against a run they are not looking at would be a
    /// verdict about something else.
    #[must_use]
    pub fn live_baseline(&self) -> Option<live::Baseline<'_>> {
        let run = self
            .selected_run
            .as_deref()
            .and_then(|name| self.result_for(name))
            .or_else(|| self.results.first())?;
        // `t_end` as the run itself recorded it, not as the scenario
        // declared it: what the live trace is compared against is the
        // trace that exists.
        //
        // A run with no pose trace, or one spanning no time, is **not** a
        // baseline: `live::compare` reads `span_s` as the duration a live
        // trace has to cover before it may be judged, so a zero would
        // make a one-sample live trace "complete" and judge a verdict
        // over nothing. `None` is the honest answer, and the pane already
        // says what no baseline means (`Comparison::NoBaseline`).
        let span_s = run
            .recorder
            .trace("x")
            .and_then(|t| t.last().map(|&(t, _)| t))
            .filter(|span| *span > 0.0)?;
        Some(live::Baseline {
            name: &run.name,
            report: &run.report,
            span_s,
        })
    }

    /// What the live trace is worth against the simulation
    /// ([`live::compare`]).
    ///
    /// The goal and `wmax` come from the same resolution the Deploy pane
    /// would deploy with ([`crate::deploy::resolved_params`] and the
    /// selected scenario), so the metrics are computed against the
    /// parameters the node is actually running rather than the reference
    /// defaults.
    #[must_use]
    pub fn live_comparison(&self) -> live::Comparison {
        let params = crate::deploy::resolved_params(self);
        let goal = crate::deploy::selected_scenario(self)
            .and_then(|s| s.goal)
            .unwrap_or(aluda_sim::robot::DEFAULT_GOAL);
        let metrics = self.live.metrics(goal, params.wmax);
        live::compare(
            metrics.as_ref(),
            self.live_baseline(),
            self.live.covered_s(),
            &live::LIVE_WATCH,
        )
    }

    /// Re-run `parse_with_diags` and `lower` over [`Self::source`], merging
    /// the diagnostics of both stages into [`Self::diags`].
    pub fn reparse(&mut self) {
        let (model, mut diags) = aluda_model::parse_with_diags(&self.source);
        let checked = model.as_ref().map(aluda_ir::check).unwrap_or_default();
        diags.extend(checked.diags);
        self.model = model;
        self.diags = diags;
        self.ir = checked.ir;
        self.system = checked.system.map(Arc::new);
        self.view = Editor::open(&self.source).ok().map(|e| e.view());
        self.revision += 1;
        let owner = |d: &Diag| {
            let span = d.span.as_ref()?;
            let whole = span.start == 0 && span.end == self.source.len();
            (!whole).then(|| aluda_edit::block_at(&self.source, span.start))?
        };
        self.diag_blocks = self.diags.iter().map(owner).collect();
        let known = |view: &View, name: &str| view.block(name).is_some();
        if let (Some(view), Some(name)) = (&self.view, &self.block)
            && !known(view, name)
        {
            self.block = None;
        }
    }

    /// Whether the open model is one the robot kernel runs. A file with an
    /// error in it is taken for what its blocks say.
    #[must_use]
    pub fn model_is_robot(&self) -> bool {
        self.model.as_ref().is_some_and(aluda_sim::adapt::is_robot)
    }

    /// Whether a component has an error in it.
    #[must_use]
    pub fn is_faulty(&self, block: &str) -> bool {
        let mut all = self.diags.iter().zip(&self.diag_blocks);
        all.any(|(d, owner)| {
            d.severity == aluda_model::Severity::Error && owner.as_deref() == Some(block)
        })
    }

    /// Number of `Error`-severity diagnostics.
    pub fn n_errors(&self) -> usize {
        self.diags
            .iter()
            .filter(|d| d.severity == aluda_model::Severity::Error)
            .count()
    }

    /// Number of `Warning`-severity diagnostics.
    pub fn n_warnings(&self) -> usize {
        self.diags
            .iter()
            .filter(|d| d.severity == aluda_model::Severity::Warning)
            .count()
    }

    /// The completed run for `name`, if any.
    pub fn result_for(&self, name: &str) -> Option<&RunResult> {
        self.results.iter().find(|r| r.name == name)
    }

    /// Whether any completed run is a plain scenario run (not a sweep
    /// cell) — the gate for the status line's `runs:` summary.
    pub fn has_scenario_runs(&self) -> bool {
        let robot = self.results.iter().any(|r| !is_sweep_cell(&r.name));
        robot || self.current_runs().next().is_some()
    }

    /// Scenario runs of the model in equations as it is now, without the
    /// cells of sweeps.
    fn current_runs(&self) -> impl Iterator<Item = &ModelRun> {
        let now = |r: &&ModelRun| r.revision == self.revision && !is_sweep_cell(&r.run.scenario);
        self.model_runs.iter().filter(now)
    }

    /// Verdict counts over all completed **scenario** runs:
    /// `(pass, fail, expected_fail)` (PDR 2a — the honest status line).
    ///
    /// Sweep cells ([`is_sweep_cell`]) are excluded: a sweep explores the
    /// envelope, so a non-converging cell is a data point, not a failed
    /// expectation — counting cells here would let an exploratory sweep
    /// flip the status line red (or, worse, pad the pass count). Sweeps
    /// get their own per-sweep "N/M converged" label in the Scenarios
    /// pane instead.
    pub fn run_summary(&self) -> (usize, usize, usize) {
        let mut pass = 0;
        let mut fail = 0;
        let mut expected_fail = 0;
        for r in &self.results {
            if is_sweep_cell(&r.name) {
                continue;
            }
            match crate::verdict::verdict(&r.report) {
                crate::verdict::Verdict::Pass => pass += 1,
                crate::verdict::Verdict::ExpectedFail => expected_fail += 1,
                crate::verdict::Verdict::Fail { .. } => fail += 1,
            }
        }
        for r in self.current_runs() {
            if r.run.passed() {
                pass += 1;
            } else {
                fail += 1;
            }
        }
        (pass, fail, expected_fail)
    }

    /// Name of the first completed run (in run order) whose verdict is
    /// FAIL, if any — the run the Scope auto-selects after a batch.
    ///
    /// Sweep cells are excluded for the same reason as in
    /// [`Self::run_summary`]: verdict expectations apply to scenario
    /// runs, so a non-converging sweep cell must not hijack the Scope.
    pub fn first_failing_run(&self) -> Option<String> {
        self.results
            .iter()
            .filter(|r| !is_sweep_cell(&r.name))
            .find(|r| crate::verdict::verdict(&r.report).is_fail())
            .map(|r| r.name.clone())
            .or_else(|| {
                let mut runs = self.current_runs();
                let failing = runs.find(|r| !r.run.passed())?;
                Some(failing.run.scenario.clone())
            })
    }

    /// Record a completed run (replacing a previous run of the same
    /// scenario) and focus the Scope pane on it.
    pub fn insert_result(&mut self, result: RunResult) {
        self.selected_run = Some(result.name.clone());
        if let Some(slot) = self.results.iter_mut().find(|r| r.name == result.name) {
            *slot = result;
        } else {
            self.results.push(result);
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::with_source(DEFAULT_MODEL_TOML.to_owned())
    }
}

/// Whether a run name denotes a sweep cell (`"<sweep>#<index>"`).
///
/// `#` is an unambiguous marker: scenario and sweep names follow the
/// SIG-09 identifier contract (`[a-z0-9_]{1,24}`), which can never contain
/// `#` — only the cell-name scheme of `aluda_sim::sweep::cell_scenarios`
/// introduces it.
pub fn is_sweep_cell(name: &str) -> bool {
    name.contains('#')
}

/// 1-based `(line, column)` of a byte offset into `src`.
///
/// The column is a *byte* column (sufficient for the ASCII-identifier TOML
/// sources the schema allows; multi-byte characters inside strings would
/// shift it).
pub fn line_col(src: &str, byte: usize) -> (usize, usize) {
    let byte = byte.min(src.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for &b in &src.as_bytes()[..byte] {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// `(start, end)` *char* indices of the line containing byte offset `byte`,
/// excluding the trailing newline — the range the Editor selects when an
/// issue is clicked (egui text cursors are char-indexed).
pub fn line_char_span(src: &str, byte: usize) -> (usize, usize) {
    let byte = byte.min(src.len());
    let mut line_start = 0usize;
    let mut n_chars = 0usize;
    for (b, ch) in src.char_indices() {
        if ch == '\n' {
            if b < byte {
                line_start = n_chars + 1;
            } else {
                return (line_start, n_chars);
            }
        }
        n_chars += 1;
    }
    (line_start, n_chars)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn default_state_parses_robot_model() {
        let state = AppState::default();
        assert!(state.model.is_some());
        assert!(state.ir.is_some());
        assert_eq!(state.n_errors(), 0);
    }

    #[test]
    fn line_col_counts_from_one() {
        let src = "ab\ncd\nef";
        assert_eq!(line_col(src, 0), (1, 1));
        assert_eq!(line_col(src, 1), (1, 2));
        assert_eq!(line_col(src, 3), (2, 1));
        assert_eq!(line_col(src, 7), (3, 2));
    }

    #[test]
    fn line_char_span_selects_whole_line() {
        let src = "ab\ncd\nef";
        assert_eq!(line_char_span(src, 0), (0, 2));
        assert_eq!(line_char_span(src, 4), (3, 5));
        assert_eq!(line_char_span(src, 7), (6, 8));
    }

    /// A synthetic completed run with the given convergence outcome; the
    /// metrics the verdict never reads are zeroed.
    fn result(name: &str, t_2cm: Option<f64>, final_error_m: f64) -> RunResult {
        RunResult {
            name: name.to_owned(),
            report: RunReport {
                scenario: name.to_owned(),
                final_error_m,
                time_to_within_2cm_s: t_2cm,
                path_length_m: 0.0,
                n_lim: 0,
                wheel_limit_time_s: 0.0,
                final_heading_rad: 0.0,
                min_distance_m: 0.0,
                digest: 0,
            },
            recorder: Recorder::new(),
        }
    }

    /// `first_failing_run` — the run the Scope auto-selects when a batch
    /// drains (PDR 3b) — must pick the FAILing run, not tc3's expected
    /// failure and not the last-finished run; `run_summary` counts each
    /// verdict kind once here.
    #[test]
    fn first_failing_run_skips_expected_failures() {
        let mut state = AppState::default();
        assert_eq!(state.first_failing_run(), None, "no runs, no fail");

        state.insert_result(result("tc1_nominal", Some(5.0), 0.001));
        state.insert_result(result("tc3_weak_motors", None, 0.4));
        assert_eq!(
            state.first_failing_run(),
            None,
            "tc3's expected failure is pass-like, not a FAIL"
        );

        state.insert_result(result("tc4_low_turn_gain", None, 0.5));
        assert_eq!(state.run_summary(), (1, 1, 1));
        assert_eq!(
            state.first_failing_run().as_deref(),
            Some("tc4_low_turn_gain"),
            "the contradicting run is the one the Scope should focus"
        );
    }

    /// AL-WEB-19. A run that spans no time is not a baseline.
    ///
    /// `span_s` is the duration a live trace has to cover before
    /// [`live::compare`] will judge it, so a zero would make the *first*
    /// live sample a complete trace and produce a pass computed over one
    /// publication. The honest answer is no baseline, which the pane
    /// already explains ([`live::Comparison::NoBaseline`]).
    ///
    /// Three shapes, because they reach the filter differently: no pose
    /// trace at all, a trace whose only sample sits at t = 0, and a real
    /// one — which must still be a baseline, or the guard would have
    /// turned the feature off.
    #[test]
    fn a_run_spanning_no_time_is_not_a_live_baseline() {
        let mut state = AppState::default();
        assert!(state.live_baseline().is_none(), "no runs, no baseline");

        state.insert_result(result("tc1_nominal", Some(5.0), 0.001));
        assert!(
            state.live_baseline().is_none(),
            "a run with no pose trace cannot bound a live trace"
        );

        let mut zero = result("tc1_nominal", Some(5.0), 0.001);
        zero.recorder.push("x", 0.0, 0.0);
        state.insert_result(zero);
        assert!(
            state.live_baseline().is_none(),
            "one sample at t = 0 spans nothing"
        );
        // With no telemetry yet the pane says *that* first
        // ([`live::compare`] checks the live metrics before the
        // baseline), which is the right order: both are "no verdict", and
        // the one the operator can act on is the missing session.
        // `web_live_trace_is_verdicted_against_the_simulation` drives the
        // `NoBaseline` wording with a live trace in hand.
        assert_eq!(state.live_comparison(), live::Comparison::NoTelemetry);

        let mut real = result("tc1_nominal", Some(5.0), 0.001);
        real.recorder.push("x", 0.0, 0.0);
        real.recorder.push("x", 7.5, 1.0);
        state.insert_result(real);
        let baseline = state.live_baseline().expect("a run that spans time");
        assert_eq!(baseline.span_s, 7.5, "t_end as the run recorded it");
        assert_eq!(baseline.name, "tc1_nominal");
    }

    /// Sweep cells (`"<sweep>#<i>"` names) stay out of the verdict
    /// machinery: the `runs:` summary, its gate and the Scope's
    /// focus-the-first-FAIL rule all ignore them — a non-converging cell
    /// is envelope data, not a failed expectation (see `run_summary`).
    #[test]
    fn sweep_cells_are_excluded_from_run_summary() {
        assert!(is_sweep_cell("kv_kw_grid#3"));
        assert!(!is_sweep_cell("tc1_nominal"));

        let mut state = AppState::default();
        state.insert_result(result("kv_kw_grid#0", None, 0.9)); // would be FAIL
        state.insert_result(result("kv_kw_grid#1", Some(1.0), 0.001));
        assert!(!state.has_scenario_runs(), "cells alone gate `runs:` off");
        assert_eq!(state.run_summary(), (0, 0, 0));
        assert_eq!(
            state.first_failing_run(),
            None,
            "a non-converging sweep cell must not hijack the Scope"
        );

        state.insert_result(result("tc1_nominal", Some(5.0), 0.001));
        assert!(state.has_scenario_runs());
        assert_eq!(state.run_summary(), (1, 0, 0));
    }
}
