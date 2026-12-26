//! State-machine execution on `state_table` semantics, plus the
//! thermostat hysteresis discriminator (M6 Python parity).
//!
//! Transition selection is **not** re-implemented here:
//! [`SmInstance::handle`] calls [`state_table::step`], so the middleware
//! crate's reference dispatch *is* the semantics (first guarded row of
//! the cell whose guard is true, else the cell's unguarded row; row
//! actions, then the next state's entry actions when the state changes).
//!
//! [`Discriminator`] is disposition (a) of `docs/python-parity.md`: the
//! legacy analog guard functions of `thermostat_logic.py` computed
//! outside the table. Each step it evaluates the exact reference
//! comparisons on `(temp, target, mode)` and raises the ported
//! temperature events on each predicate's rising edge (the memory); the
//! current predicate values are the boolean guard inputs. Comparisons
//! copy the reference directions precisely: strict `<` / `>` for demand
//! and danger, `>=` / `<=` for the no-longer-required release.
//!
//! Determinism: pure `f64` comparisons only (no transcendentals, no
//! clocks), so the module keeps the crate's bit-determinism rules.

use state_table::{Action, Fired, Leaf, Machine, step};

/// Thermostat operating mode (legacy `ThermostatMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Heat,
    Cool,
}

/// Event raised when the mode changes to HEAT (legacy `MODE_CHANGED_TO_HEAT`).
pub const EV_MODE_HEAT: &str = "mode_heat";
/// Event raised when the mode changes to COOL (legacy `MODE_CHANGED_TO_COOL`).
pub const EV_MODE_COOL: &str = "mode_cool";
/// Event raised when the mode changes to OFF (legacy `MODE_CHANGED_TO_OFF`).
pub const EV_MODE_OFF: &str = "mode_off";
/// Heat demand rose (legacy `TEMP_TOO_LOW_AND_HEAT_MODE`).
pub const EV_TEMP_TOO_LOW_HEAT_MODE: &str = "temp_too_low_heat_mode";
/// Cool demand rose (legacy `TEMP_TOO_HIGH_AND_COOL_MODE`).
pub const EV_TEMP_TOO_HIGH_COOL_MODE: &str = "temp_too_high_cool_mode";
/// A no-longer-required predicate rose (legacy `TEMP_JUST_RIGHT`).
pub const EV_TEMP_JUST_RIGHT: &str = "temp_just_right";
/// Danger-high rose (legacy `TEMP_TOO_HIGH`).
pub const EV_TEMP_TOO_HIGH: &str = "temp_too_high";
/// Danger-low rose (legacy `TEMP_TOO_LOW`).
pub const EV_TEMP_TOO_LOW: &str = "temp_too_low";

/// Current values of the six boolean discriminator outputs — the
/// thermostat table's guard inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Levels {
    /// `mode == HEAT && temp < target - heat_hysteresis` (strict `<`).
    pub heat_required: bool,
    /// `mode == COOL && temp > target + cool_hysteresis` (strict `>`).
    pub cool_required: bool,
    /// `temp >= target`.
    pub heat_no_longer_required: bool,
    /// `temp <= target`.
    pub cool_no_longer_required: bool,
    /// `temp > target + danger_margin` (strict `>`).
    pub temp_dangerously_high: bool,
    /// `temp < target - danger_margin` (strict `<`).
    pub temp_dangerously_low: bool,
}

impl Levels {
    /// The level of the discriminator output named `label`, or `None`
    /// when `label` is not a discriminator output.
    pub fn level(&self, label: &str) -> Option<bool> {
        match label {
            "heat_required" => Some(self.heat_required),
            "cool_required" => Some(self.cool_required),
            "heat_no_longer_required" => Some(self.heat_no_longer_required),
            "cool_no_longer_required" => Some(self.cool_no_longer_required),
            "temp_dangerously_high" => Some(self.temp_dangerously_high),
            "temp_dangerously_low" => Some(self.temp_dangerously_low),
            _ => None,
        }
    }
}

/// The thermostat hysteresis discriminator: `(temp, target, mode)` to
/// boolean guard levels and edge-triggered events.
#[derive(Debug, Clone)]
pub struct Discriminator {
    heat_hysteresis: f64,
    cool_hysteresis: f64,
    danger_margin: f64,
    prev: Levels,
    prev_mode: Option<Mode>,
}

impl Discriminator {
    /// A discriminator with the given thresholds (degrees around target).
    pub fn new(heat_hysteresis: f64, cool_hysteresis: f64, danger_margin: f64) -> Self {
        Discriminator {
            heat_hysteresis,
            cool_hysteresis,
            danger_margin,
            prev: Levels::default(),
            prev_mode: None,
        }
    }

    /// The reference thresholds of `thermostat_logic.py`:
    /// `HEAT_HYSTERESIS = COOL_HYSTERESIS = 0.5`, `DANGER_MARGIN = 5.0`.
    pub fn reference() -> Self {
        Discriminator::new(0.5, 0.5, 5.0)
    }

    /// The six predicates at `(temp, target, mode)`, with the exact
    /// reference comparison directions (pure; no memory involved).
    pub fn levels(&self, temp: f64, target: f64, mode: Mode) -> Levels {
        Levels {
            heat_required: mode == Mode::Heat && temp < target - self.heat_hysteresis,
            cool_required: mode == Mode::Cool && temp > target + self.cool_hysteresis,
            heat_no_longer_required: temp >= target,
            cool_no_longer_required: temp <= target,
            temp_dangerously_high: temp > target + self.danger_margin,
            temp_dangerously_low: temp < target - self.danger_margin,
        }
    }

    /// One sample: returns the current levels and the events this sample
    /// raises, in a fixed order — the mode-change event (when the mode
    /// differs from the previous sample's), then, on rising edges of the
    /// predicates: danger high, danger low, heat demand, cool demand,
    /// just-right (either release predicate rising). The first sample
    /// raises no mode event; predicate memory starts all-false, so
    /// initially-true predicates count as rising.
    pub fn step(&mut self, temp: f64, target: f64, mode: Mode) -> (Levels, Vec<&'static str>) {
        let now = self.levels(temp, target, mode);
        let mut events = Vec::new();
        if self.prev_mode.is_some_and(|prev| prev != mode) {
            events.push(match mode {
                Mode::Off => EV_MODE_OFF,
                Mode::Heat => EV_MODE_HEAT,
                Mode::Cool => EV_MODE_COOL,
            });
        }
        let prev = self.prev;
        let mut rising = |name, now_v: bool, prev_v: bool| {
            if now_v && !prev_v {
                events.push(name);
            }
        };
        rising(
            EV_TEMP_TOO_HIGH,
            now.temp_dangerously_high,
            prev.temp_dangerously_high,
        );
        rising(
            EV_TEMP_TOO_LOW,
            now.temp_dangerously_low,
            prev.temp_dangerously_low,
        );
        rising(
            EV_TEMP_TOO_LOW_HEAT_MODE,
            now.heat_required,
            prev.heat_required,
        );
        rising(
            EV_TEMP_TOO_HIGH_COOL_MODE,
            now.cool_required,
            prev.cool_required,
        );
        // Either release predicate rising raises just-right (once).
        let heat_release = now.heat_no_longer_required && !prev.heat_no_longer_required;
        let cool_release = now.cool_no_longer_required && !prev.cool_no_longer_required;
        rising(EV_TEMP_JUST_RIGHT, heat_release || cool_release, false);
        self.prev = now;
        self.prev_mode = Some(mode);
        (now, events)
    }
}

/// What one [`SmInstance::handle`] call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handled<'a> {
    /// The row that fired, or `None` when no row of the cell did.
    pub fired: Option<Fired>,
    /// The actions that ran, in order: the row's, then the next state's
    /// entry actions when the state changed.
    pub actions: Vec<Action<'a>>,
}

/// A machine instance: a current state over a [`state_table::Machine`].
///
/// `Raise` actions are returned to the caller, not re-dispatched; a
/// multi-machine system wanting the bounded raise queue should drive
/// [`state_table::dispatch`] itself. The thermostat table raises nothing.
#[derive(Debug, Clone, Copy)]
pub struct SmInstance<'a> {
    /// The table (borrowed views; `Machine` is `Copy`).
    pub machine: Machine<'a>,
    /// Index into `machine.states`.
    pub state: usize,
}

impl<'a> SmInstance<'a> {
    /// An instance in the machine's initial state, with the entry actions
    /// that init runs (the state-table semantics run the initial state's
    /// entry actions once). `None` when `initial` names no state.
    pub fn new(machine: Machine<'a>) -> Option<(Self, Vec<Action<'a>>)> {
        let state = machine.state_index(machine.initial)?;
        let entry = machine
            .states
            .get(state)
            .map(|s| s.entry.to_vec())
            .unwrap_or_default();
        Some((SmInstance { machine, state }, entry))
    }

    /// The current state's name (empty when out of range).
    pub fn state_name(&self) -> &'a str {
        self.machine.states.get(self.state).map_or("", |s| s.name)
    }

    /// Raise event index `event`, reading guard leaves through `read`.
    /// Selection is [`state_table::step`] verbatim; this only runs the
    /// fired row's consequences and moves the state.
    pub fn handle(&mut self, event: usize, read: impl Fn(Leaf<'_>) -> bool) -> Handled<'a> {
        let Some(fired) = step(&self.machine, read, self.state, event) else {
            return Handled {
                fired: None,
                actions: Vec::new(),
            };
        };
        let mut actions: Vec<Action<'a>> = self
            .machine
            .rows
            .get(fired.row)
            .map(|r| r.actions.to_vec())
            .unwrap_or_default();
        if fired.next != self.state
            && let Some(next) = self.machine.states.get(fired.next)
        {
            actions.extend_from_slice(next.entry);
        }
        self.state = fired.next;
        Handled {
            fired: Some(fired),
            actions,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// The reference comparison directions, at the exact thresholds
    /// (`thermostat_logic.py`): demand and danger are strict, release
    /// meets the target.
    #[test]
    fn discriminator_copies_reference_comparison_directions() {
        let d = Discriminator::reference();
        let target = 22.0;
        // Strict <: at exactly target - 0.5 heat is NOT required.
        assert!(!d.levels(21.5, target, Mode::Heat).heat_required);
        assert!(d.levels(21.4999, target, Mode::Heat).heat_required);
        // Mode gating.
        assert!(!d.levels(21.0, target, Mode::Cool).heat_required);
        assert!(!d.levels(21.0, target, Mode::Off).heat_required);
        // Strict >: at exactly target + 0.5 cool is NOT required.
        assert!(!d.levels(22.5, target, Mode::Cool).cool_required);
        assert!(d.levels(22.5001, target, Mode::Cool).cool_required);
        assert!(!d.levels(23.0, target, Mode::Heat).cool_required);
        // >= / <=: both releases hold at exactly the target.
        let at_target = d.levels(22.0, target, Mode::Off);
        assert!(at_target.heat_no_longer_required);
        assert!(at_target.cool_no_longer_required);
        assert!(!d.levels(21.9999, target, Mode::Off).heat_no_longer_required);
        assert!(!d.levels(22.0001, target, Mode::Off).cool_no_longer_required);
        // Strict danger margins: exactly +-5.0 is NOT dangerous.
        assert!(!d.levels(27.0, target, Mode::Off).temp_dangerously_high);
        assert!(d.levels(27.0001, target, Mode::Off).temp_dangerously_high);
        assert!(!d.levels(17.0, target, Mode::Off).temp_dangerously_low);
        assert!(d.levels(16.9999, target, Mode::Off).temp_dangerously_low);
    }

    #[test]
    fn discriminator_raises_on_rising_edges_and_mode_changes() {
        let mut d = Discriminator::reference();
        // First sample: no mode event; initially-true predicates rise.
        let (_, ev) = d.step(18.0, 22.0, Mode::Off);
        assert_eq!(ev, vec![EV_TEMP_JUST_RIGHT]);
        // Same sample again: no edges, no events.
        let (_, ev) = d.step(18.0, 22.0, Mode::Off);
        assert!(ev.is_empty());
        // Mode change raises its event before the temperature events.
        let (levels, ev) = d.step(18.0, 22.0, Mode::Heat);
        assert_eq!(ev, vec![EV_MODE_HEAT, EV_TEMP_TOO_LOW_HEAT_MODE]);
        assert!(levels.heat_required);
        // Danger first in the fixed order.
        let (_, ev) = d.step(16.0, 22.0, Mode::Heat);
        assert_eq!(ev, vec![EV_TEMP_TOO_LOW]);
    }
}
