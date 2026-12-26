# PDR review dispositions

Dispositions for the seven findings of the external PDR review of the
aluda tool. Each finding gets a disposition, the evidence that closes it
(code, tests, traceability lines), and — where a finding was accepted
only in part — the residue recorded in the `TODO.md` backlog.

Hard constraints honored throughout: `golden/robot.toml` and all golden
digests are untouched (sim numerics unchanged), `schema_version` stays 1
with optional additions only, and the pre-existing `models/*.toml` keep
parsing.

| # | Finding (summary) | Disposition | Evidence |
|----|------------------|-------------|----------|
| 1a | Units live only in TOML comments | **Accepted — implemented** | `AL-MOD-07`, `AL-MOD-10/11`, `AL-IR-02` |
| 1b | "No wiring graph; execution order is inferred" | **Corrected** (partially accepted) | `models/robot.toml:54-74`, `AL-MOD-03`, spec §2.5; residue → backlog |
| 1c | Verbose `params = [{name=..., value=...}]` boilerplate | **Accepted — implemented** | `AL-MOD-08/09` |
| 2a | App said "no issues" while tc3_weak_motors visibly failed | **Accepted — implemented** | `AL-APP-04/05`, `crates/aluda-app/src/verdict.rs` |
| 2b | No parameter sweeps / Monte-Carlo | **Implemented (MVP)** | `AL-SIM-08..11`, `AL-APP-08`, `aluda sweep`; residue → backlog |
| 3a | Scope plots mixed units on one unlabeled "value" axis | **Accepted — implemented** | `AL-APP-06`, `crates/aluda-app/src/panes/scope.rs` |
| 3b | Scope showed tc4 while tc3 was the outlier | **Accepted — implemented** | `AL-APP-07` |

---

## 1a — Units live only in TOML comments

**Disposition: accepted — implemented.**

Units are now optional schema *data* on params and ports
(`unit = "m/s^2"` on a param entry, `unit = "rad"` on a port entry;
`crates/aluda-model/src/lib.rs`, `Param::unit` / `Port::unit`). Absent
means "no unit declared" — both shipped models parse unchanged under
`schema_version = 1`. `models/robot.toml` and `models/thermostat.toml`
now carry their units as data instead of comments.

Downstream:

* **IR propagation** — lowering copies the *source* port's unit onto the
  signal (`Signal::unit`), including under an explicit `signal = "..."`
  rename, so the app can label and group traces (`AL-IR-02`
  `signal_unit_propagates_from_port`).
* **Connection checking** — when both endpoints of a connection declare
  a unit and they differ, the parser emits a spanned `unit-mismatch`
  warning (`AL-MOD-10` `connection_unit_mismatch_warns`). The check is
  opt-in: one or both units absent stays silent (`AL-MOD-11`
  `connection_without_units_is_silent`).

**Deliberate limit (recorded as possible future work):** this is unit
*equality* checking, not dimensional algebra. Units are opaque strings —
the tool will flag `m` connected to `rad`, but it cannot infer that
`[m]/[s] = [m/s]` or check derived quantities through component math.
Dimensional analysis is a backlog entry in `TODO.md`.

## 1b — "No wiring graph; execution order is inferred"

**Disposition: corrected (partially accepted).**

The premise is wrong on two counts:

* **The wiring graph is explicit and checked.** `[[connections]]` is a
  first-class block of the schema (`models/robot.toml:54-74`), and a
  connection endpoint that names no declared port is a parse *error*,
  not a silent default (`AL-MOD-03` `dangling_connection_is_error`).
* **Execution ordering is normative, not inferred.** The use-case spec's
  §2.5 fixes the reference method: ZOH controller at 10 ms, RK4 plant at
  1 ms, in a prescribed order. The simulator implements that method and
  is held to the spec's golden values (`AL-SIM-01..07`); there is no
  topology-derived scheduler to mis-infer.

**Accepted residue:** general scheduling — multiple independent rates,
cycles beyond the single controller/plant loop, topology-driven
execution order for arbitrary models — is real future work and is now a
backlog entry in `TODO.md`.

## 1c — Verbose `params = [{name=..., value=...}]` boilerplate

**Disposition: accepted — implemented.**

`params` now also accepts a compact plain table of `name = value`
pairs — `params = { kv = 0.8, kw = 3.0 }`, inline or as a dotted
sub-table — producing a `Model` identical to the verbose form
(`AL-MOD-08` `compact_params_equivalent_to_verbose`). The verbose
array-of-tables form remains, and is the only form that can carry a
`unit` (finding 1a). Mixing the forms inside one `params` value is a
spanned `mixed-param-forms` error (`AL-MOD-09`
`mixed_param_forms_is_spanned_error`); non-numeric compact values are
spanned type errors. Both shipped models now use the compact form where
no unit is needed.

## 2a — App said "no issues" while tc3_weak_motors visibly failed

**Disposition: accepted — implemented.**

The Issues pane covers parse/lower *diagnostics*; scenario *outcomes*
needed their own channel. Implemented
(`crates/aluda-app/src/verdict.rs`):

* **Verdict column** — every completed run is judged against a
  per-scenario expectation table. tc1/tc2/tc4 must converge (green
  "pass"). **tc3_weak_motors is specified to fail** — non-convergence is
  the spec-mandated outcome per use-case §4.3 / RL-012 — so a
  non-converging tc3 shows the amber **"expected fail (pass)"** verdict,
  not an error, with its saturation note ("saturated all run");
  a tc3 that converged anyway would be "fail (unexpectedly converged)"
  (`AL-APP-04` `scenarios_show_verdicts`). Unknown scenarios default to
  must-converge, the conservative choice.
* **Scoped status bar** — the blanket "no issues" is gone. Before any
  run the status line claims only "model: ok"; after Run All it adds the
  verdict summary, e.g. "runs: 3 pass · 0 fail · 1 expected-fail"
  (`AL-APP-05` `status_bar_reports_run_results`).
* **Failing-run auto-focus** — after Run All, the first run with a FAIL
  verdict is auto-selected in the Scope (none here, so the last finished
  run is; see finding 3b).

## 2b — No parameter sweeps / Monte-Carlo

**Disposition: implemented (MVP)** — promoted from the original
deferred/backlog disposition, built exactly on the blocks that
disposition named: per-run transient overrides (`AL-SIM-06`) and the
HIL-08 seeded-RNG precedent.

What landed (`schema_version` stays 1; `[[sweeps]]` is an optional
addition):

* **Declarative batches** — a `[[sweeps]]` entry names a base scenario
  and its axes. `mode = "grid"` runs one cell per entry of the cartesian
  product of its `values` axes, first axis slowest, ordering pinned
  (`AL-SIM-08` `sweep_grid_covers_cartesian_product`) and the whole
  batch deterministic (`AL-SIM-09` `sweep_grid_is_deterministic`).
  `mode = "monte_carlo"` draws every `[min, max)` axis from a seeded
  LCG, one continuous stream for the whole batch, so the recorded seed
  reproduces every draw, report, and digest (`AL-SIM-10`
  `monte_carlo_is_seed_reproducible`). The generator is the HIL-08
  precedent LCG — `x' = (1664525·x + 1013904223) mod 2^32`, the
  platform SIL engine's — with its output sequence pinned so the
  constants can never silently change (`AL-SIM-11`
  `lcg_matches_reference_sequence`).
* **CLI surface** — `aluda sweep <model> --name <sweep>` runs every
  cell and prints the cell table plus a summary block: min/mean/max
  final error, converged counts, the **worst cell** by final error, and
  a determinism self-check (one cell re-run and digest-compared).
  Unconverged cells do not fail the exit code — sweeps explore the
  envelope. `--seed` overrides a monte_carlo seed and is refused on
  grid sweeps (`crates/aluda-cli/tests/sweep_cli.rs`).
* **App surface** — a Sweeps section under the scenario grid runs a
  whole sweep through the background runner and lists its cells in a
  results grid with a converged-count label; clicking a cell retargets
  the Scope. Cells are excluded from the status line's `runs:` verdict
  summary by design (`AL-APP-08` `sweep_runs_and_lists_cells`).

Sim numerics are untouched: each cell is an ordinary
`robot::run_scenario` with transient overrides, and all pre-existing
golden digests are unchanged.

**Still deferred (backlog in `TODO.md`):** distribution shapes beyond
uniform `[min, max)`, parallel cell execution (cells run sequentially),
and sweep-over-sweeps composition.

## 3a — Scope plotted mixed units on one unlabeled "value" axis

**Disposition: accepted — implemented.**

The Scope (`crates/aluda-app/src/panes/scope.rs`) now groups enabled
traces by unit: one plot per unit, stacked vertically, y-axis labeled
with the unit (e.g. `[m]`, `[rad/s]`), x-axes linked through an
`egui_plot` link group so panning/zooming in time stays synchronized.
Units come from the lowered IR signals (finding 1a); recorder-only
traces with no model signal (e.g. `omega`) resolve through a static
fallback map, and unknowns land in an "other" group (`AL-APP-06`
`scope_groups_by_unit`).

## 3b — Scope showed tc4 while tc3 was the outlier

**Disposition: accepted — implemented.**

Clicking a scenario row selects that scenario's run in the Scope, and
after Run All the first FAIL-verdict run is auto-selected so the outlier
is what the user sees first; with no FAILs (the reference set — tc3 is
an *expected* failure, finding 2a), the last finished run is selected
(`AL-APP-07` `clicking_scenario_row_selects_scope_run`).
