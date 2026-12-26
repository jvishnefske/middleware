# Python thermostat parity reference (M6)

This document is the normative capture of the Python stack's thermostat
state machine (from `aluda_system_model.toml` `[components.Thermostat]`
and `thermostat_logic.py`), recorded **before** those files are retired.
The Rust port (`models/thermostat.toml`, `aluda-model::sm`,
`aluda-sim::sm`) must match the tables below; the parity test
`thermostat_sm_matches_reference_dispatch` hand-encodes them literally.

The Python stack's C++17/CMake/GTest deliverable is retired, not ported:
C/C++ codegen is a v1 non-goal (spec §0.4 / RL-006). What ports is the
model and its state-machine semantics, executed through
`state_table::step()` so the middleware crate's dispatch definition *is*
the reference.

## Reference dispatch semantics (what the Python/C++ stack implemented)

From `thermostat_logic.py::handle_thermostat_event_internal` and the
generated `dispatchStateMachineEvent`:

* Transitions are scanned **in table order**; the first row matching
  `(current_state, event)` whose condition holds fires; a row with no
  condition fires unconditionally when reached. No row matching: state
  unchanged, nothing runs.
* On fire, conceptually in order: the transition's `exit_action`, the
  transition's `action`, then the new state's `entry_action`. (In the
  Python prototype the exit/entry calls were commented-out scaffolding;
  the model declares them and the C++ generator was meant to emit them.)
* Entry actions of the initial state run at init.

`state_table::step()` differs only in that, within one `(state, event)`
cell, a **guarded** row that is true wins over an earlier unguarded row
(the unguarded row is the cell's default). In the thermostat table every
cell has exactly one row, so the two dispatch disciplines coincide — no
behavioural difference exists for this table.

## States (3)

| # | name (ref) | ported name | entry action (ref)      | ported entry actions                      |
|---|------------|-------------|-------------------------|-------------------------------------------|
| 0 | `Off`      | `off`       | `turn_off_all_valves`   | `clear heat_valve`, `clear cool_valve`    |
| 1 | `Heating`  | `heating`   | `turn_on_heating_valve` | `set heat_valve`                          |
| 2 | `Cooling`  | `cooling`   | `turn_on_cooling_valve` | `set cool_valve`                          |

Initial state: `Off` / `off`.

## Events (8 — note: the M6 task brief said 7; the reference table
actually uses 8 distinct event names, listed exhaustively here)

| # | name (ref)                    | ported name               | raised by                              |
|---|-------------------------------|---------------------------|----------------------------------------|
| 0 | `MODE_CHANGED_TO_HEAT`        | `mode_heat`               | `setMode` command path (mode change)   |
| 1 | `MODE_CHANGED_TO_COOL`        | `mode_cool`               | `setMode` command path (mode change)   |
| 2 | `MODE_CHANGED_TO_OFF`         | `mode_off`                | `setMode` command path (mode change)   |
| 3 | `TEMP_TOO_LOW_AND_HEAT_MODE`  | `temp_too_low_heat_mode`  | sensor path: `is_heat_required` rises  |
| 4 | `TEMP_TOO_HIGH_AND_COOL_MODE` | `temp_too_high_cool_mode` | sensor path: `is_cool_required` rises  |
| 5 | `TEMP_JUST_RIGHT`             | `temp_just_right`         | sensor path: a `*_no_longer_required` predicate rises |
| 6 | `TEMP_TOO_HIGH`               | `temp_too_high`           | sensor path: `is_temp_dangerously_high` rises |
| 7 | `TEMP_TOO_LOW`                | `temp_too_low`            | sensor path: `is_temp_dangerously_low` rises  |

Renaming is forced: `state-table` identifiers are
`[A-Za-z][A-Za-z0-9_]*` of at most 24 bytes and the aluda SIG-09
contract wants lowercase; `TEMP_TOO_LOW_AND_HEAT_MODE` (26 bytes) and
`TEMP_TOO_HIGH_AND_COOL_MODE` (27 bytes) exceed the limit. The ported
names above are the canonical mapping.

## Guard functions (`thermostat_logic.py`, exact comparisons)

Constants: `HEAT_HYSTERESIS = 0.5`, `COOL_HYSTERESIS = 0.5`,
`DANGER_MARGIN = 5.0` (degrees Celsius).

| reference guard              | definition (exact)                                   | ported boolean input       |
|------------------------------|------------------------------------------------------|----------------------------|
| `is_heat_required`           | `mode == HEAT and temp < target - 0.5`  (strict `<`) | `heat_required`            |
| `is_cool_required`           | `mode == COOL and temp > target + 0.5`  (strict `>`) | `cool_required`            |
| `is_heat_no_longer_required` | `temp >= target`                                     | `heat_no_longer_required`  |
| `is_cool_no_longer_required` | `temp <= target`                                     | `cool_no_longer_required`  |
| `is_temp_dangerously_high`   | `temp > target + 5.0`  (strict `>`)                  | `temp_dangerously_high`    |
| `is_temp_dangerously_low`    | `temp < target - 5.0`  (strict `<`)                  | `temp_dangerously_low`     |

## Transition rows (12, in reference table order)

| #  | state   | event                     | guard                      | next    | ref transition action       | ref exit action           |
|----|---------|---------------------------|----------------------------|---------|-----------------------------|---------------------------|
| 1  | off     | mode_heat                 | `heat_required`            | heating | `log_mode_transition`       | —                         |
| 2  | off     | mode_cool                 | `cool_required`            | cooling | `log_mode_transition`       | —                         |
| 3  | heating | mode_off                  | —                          | off     | `log_mode_transition`       | —                         |
| 4  | cooling | mode_off                  | —                          | off     | `log_mode_transition`       | —                         |
| 5  | heating | mode_cool                 | —                          | cooling | `log_mode_transition`       | —                         |
| 6  | cooling | mode_heat                 | —                          | heating | `log_mode_transition`       | —                         |
| 7  | off     | temp_too_low_heat_mode    | `heat_required`            | heating | `log_temp_triggered_action` | —                         |
| 8  | off     | temp_too_high_cool_mode   | `cool_required`            | cooling | `log_temp_triggered_action` | —                         |
| 9  | heating | temp_just_right           | `heat_no_longer_required`  | off     | `log_temp_triggered_action` | `turn_off_heating_valve`  |
| 10 | heating | temp_too_high             | `temp_dangerously_high`    | off     | `log_temp_triggered_action` | `turn_off_heating_valve`  |
| 11 | cooling | temp_just_right           | `cool_no_longer_required`  | off     | `log_temp_triggered_action` | `turn_off_cooling_valve`  |
| 12 | cooling | temp_too_low              | `temp_dangerously_low`     | off     | `log_temp_triggered_action` | `turn_off_cooling_valve`  |

Rows 10 and 12 are the safety ("danger") shutoffs.

Reference quirk, preserved: rows 5 and 6 (direct `heating <-> cooling`
mode switches) have **no** exit action, so the previously-active valve is
left on; only the new state's entry action runs. Only the `off` entry
(`turn_off_all_valves`) clears both valves.

### Ported row action lists (after dispositions b and c below)

| #  | row actions (run before entry actions of `next`)      |
|----|-------------------------------------------------------|
| 1–6  | `log mode transition`                               |
| 7, 8 | `log temp triggered action`                         |
| 9, 10 | `clear heat_valve`, `log temp triggered action`    |
| 11, 12 | `clear cool_valve`, `log temp triggered action`   |

## Known mismatch dispositions

**(a) Analog guards become boolean discriminator inputs.**
`state-table` guards are expressions over 0/1 leaves (pins); they cannot
compare floats. The six analog predicates above are computed **outside**
the table by a hysteresis discriminator block
(`aluda_sim::sm::Discriminator`): each step it evaluates the exact
`thermostat_logic.py` comparisons on `(temp, target, mode)` and (with
memory of the previous step's values) raises the matching ported event on
each predicate's **rising edge**, in the fixed order
`temp_too_high`, `temp_too_low`, `temp_too_low_heat_mode`,
`temp_too_high_cool_mode`, `temp_just_right` (a mode change raises its
`mode_*` event before the temperature events of the same step). The
current predicate values feed the table's guard leaves as boolean inputs
(`heat_required`, …). The ±0.5 °C band around the target *is* the
hysteresis: demand asserts strictly outside the band, release at the
target (`>=`/`<=`), so between the two thresholds the machine holds its
state. The edge memory only de-duplicates event raises; guard levels are
always the current predicate values, so dispatch decisions match the
reference's per-event re-evaluation of the analog guards.

**(b) No exit-action slot → exit actions fold into outgoing rows.**
`state-table` rows run `row.actions` then, if the state changes, the next
state's entry actions; there is no exit slot. The reference declares exit
actions **per transition** (not per state), and only on rows 9–12. Each
is folded as the *first* action of its row's action list, which preserves
the reference order exit → transition-action → entry exactly. This is
semantically equivalent here because (i) exit actions were already
per-row in the reference, so no fan-out ambiguity exists, and (ii) none
of rows 9–12 is a self-transition, so the reference would have run the
exit action on every firing of those rows — exactly when the folded
action now runs.

**(c) Log/Publish text must be constant → parameterized log args dropped.**
`state_table::Action::Log` carries constant text only. Dropped arguments:
`log_mode_transition(old_mode, new_mode)` loses `(old_mode, new_mode)` →
constant `log mode transition`; `log_temp_triggered_action(event_type,
current_temp)` loses `(event_type, current_temp)` → constant
`log temp triggered action`. The component-level event/telemetry
definitions of the legacy TOML (`StateChanged`, `ValveStatus`,
`TemperatureEvent` format strings and the four telemetry channels) are
likewise not representable as table actions and are not ported into the
state machine; channels survive as ordinary component ports and
connections in `models/thermostat.toml`.

## What replaced what (retirement map)

| Python-era piece | Rust replacement |
|---|---|
| TOML/Pydantic parser (`src/aluda/models`, `aluda_system_model.toml`) | `aluda-model` (`parse_with_diags`, spanned diags; `models/*.toml`) |
| `PythonToCppTransformer` + Jinja C++/CMake/GTest codegen | `aluda-lower` + `aluda-codegen-wasm` WASM payload generation (RL-009); the C++ deliverable itself is retired per RL-006, not ported |
| Hand-rolled `dispatchStateMachineEvent` C++ state machines | `aluda-model::sm` lowering to `state_table::Machine`; middleware `check()`/`step()` are the dispatch reference |
| pytest suite (`tests/test_parser.py`, `test_transformer.py`, `test_codegen.py`) | `cargo test` gates: `AL-*` traceability lines in `design-rust.md` enforced by `trace_every_requirement_has_a_test` |
| FastAPI server + planned web editor (`src/aluda/api`) | `aluda-app` eframe/egui editor (native + wasm32) |

## Channel mapping

Legacy `sensorInput` (temperature) → `sensor.temp` →
`hysteresis.temp`; `setMode` command (target, mode) → `setpoint.target`,
`setpoint.mode` → the hysteresis block; the six boolean discriminator
outputs connect to the `thermostat` component's inputs (the guard
leaves); `valveOutput` → the `heat_valve` / `cool_valve` output ports
written by the table's actions.
