//! M6 parity: the thermostat state machine lowered from
//! `models/thermostat.toml` dispatches identically to a hand-built
//! `state_table::Machine` holding the reference rows of
//! `docs/python-parity.md`, both executed through `state_table::step()`.
//!
//! The hand-built table below is written out literally from the parity
//! document (NOT generated from the model), so the test cross-checks the
//! aluda-model lowering against an independent encoding.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;

use aluda_sim::sm::{Discriminator, Mode, SmInstance};
use state_table::{Action, Event, Guard, Leaf, Machine, Node, Row, State};

const THERMOSTAT: &str = include_str!("../../../models/thermostat.toml");

// ---------------------------------------------------- reference machine
// Literal transcription of docs/python-parity.md: 3 states, 8 events,
// 12 rows, exit actions folded first into rows 9-12, constant log text.

static OFF_ENTRY: [Action<'static>; 2] = [
    Action::Write {
        label: "heat_valve",
        level: false,
    },
    Action::Write {
        label: "cool_valve",
        level: false,
    },
];
static HEATING_ENTRY: [Action<'static>; 1] = [Action::Write {
    label: "heat_valve",
    level: true,
}];
static COOLING_ENTRY: [Action<'static>; 1] = [Action::Write {
    label: "cool_valve",
    level: true,
}];

static STATES: [State<'static>; 3] = [
    State {
        name: "off",
        entry: &OFF_ENTRY,
    },
    State {
        name: "heating",
        entry: &HEATING_ENTRY,
    },
    State {
        name: "cooling",
        entry: &COOLING_ENTRY,
    },
];

static EVENTS: [Event<'static>; 8] = [
    Event { name: "mode_heat" },
    Event { name: "mode_cool" },
    Event { name: "mode_off" },
    Event {
        name: "temp_too_low_heat_mode",
    },
    Event {
        name: "temp_too_high_cool_mode",
    },
    Event {
        name: "temp_just_right",
    },
    Event {
        name: "temp_too_high",
    },
    Event {
        name: "temp_too_low",
    },
];

static G_HEAT_REQUIRED: [Node<'static>; 1] = [Node::Pin("heat_required")];
static G_COOL_REQUIRED: [Node<'static>; 1] = [Node::Pin("cool_required")];
static G_HEAT_NO_LONGER: [Node<'static>; 1] = [Node::Pin("heat_no_longer_required")];
static G_COOL_NO_LONGER: [Node<'static>; 1] = [Node::Pin("cool_no_longer_required")];
static G_DANGER_HIGH: [Node<'static>; 1] = [Node::Pin("temp_dangerously_high")];
static G_DANGER_LOW: [Node<'static>; 1] = [Node::Pin("temp_dangerously_low")];

static LOG_MODE: [Action<'static>; 1] = [Action::Log {
    text: "mode transition",
}];
static LOG_TEMP: [Action<'static>; 1] = [Action::Log {
    text: "temp triggered action",
}];
static HEAT_OFF_LOG: [Action<'static>; 2] = [
    Action::Write {
        label: "heat_valve",
        level: false,
    },
    Action::Log {
        text: "temp triggered action",
    },
];
static COOL_OFF_LOG: [Action<'static>; 2] = [
    Action::Write {
        label: "cool_valve",
        level: false,
    },
    Action::Log {
        text: "temp triggered action",
    },
];

const fn row(
    state: &'static str,
    event: &'static str,
    guard: Option<&'static [Node<'static>]>,
    next: &'static str,
    actions: &'static [Action<'static>],
) -> Row<'static> {
    Row {
        state,
        event,
        guard: match guard {
            Some(nodes) => Some(Guard { nodes }),
            None => None,
        },
        next,
        actions,
    }
}

static ROWS: [Row<'static>; 12] = [
    // 1-6: mode-change rows.
    row(
        "off",
        "mode_heat",
        Some(&G_HEAT_REQUIRED),
        "heating",
        &LOG_MODE,
    ),
    row(
        "off",
        "mode_cool",
        Some(&G_COOL_REQUIRED),
        "cooling",
        &LOG_MODE,
    ),
    row("heating", "mode_off", None, "off", &LOG_MODE),
    row("cooling", "mode_off", None, "off", &LOG_MODE),
    row("heating", "mode_cool", None, "cooling", &LOG_MODE),
    row("cooling", "mode_heat", None, "heating", &LOG_MODE),
    // 7-8: sensor demand rows.
    row(
        "off",
        "temp_too_low_heat_mode",
        Some(&G_HEAT_REQUIRED),
        "heating",
        &LOG_TEMP,
    ),
    row(
        "off",
        "temp_too_high_cool_mode",
        Some(&G_COOL_REQUIRED),
        "cooling",
        &LOG_TEMP,
    ),
    // 9-12: release and danger rows (exit actions folded first).
    row(
        "heating",
        "temp_just_right",
        Some(&G_HEAT_NO_LONGER),
        "off",
        &HEAT_OFF_LOG,
    ),
    row(
        "heating",
        "temp_too_high",
        Some(&G_DANGER_HIGH),
        "off",
        &HEAT_OFF_LOG,
    ),
    row(
        "cooling",
        "temp_just_right",
        Some(&G_COOL_NO_LONGER),
        "off",
        &COOL_OFF_LOG,
    ),
    row(
        "cooling",
        "temp_too_low",
        Some(&G_DANGER_LOW),
        "off",
        &COOL_OFF_LOG,
    ),
];

fn reference_machine() -> Machine<'static> {
    Machine {
        id: "thermostat",
        initial: "off",
        states: &STATES,
        events: &EVENTS,
        rows: &ROWS,
    }
}

// ------------------------------------------------------------ the trace
// Scripted (temp, mode) samples around target 22.0 degC, crossing every
// hysteresis and danger threshold so that every state is visited, every
// event fires at least one row (danger shutoffs included), and
// guard-false and no-row dispatches are exercised too.

const TARGET: f64 = 22.0;
const SAMPLES: [(f64, Mode); 23] = [
    (18.0, Mode::Off),  // cold, idle
    (18.0, Mode::Heat), // mode_heat fires row 1 -> heating
    (20.0, Mode::Heat), // warming, nothing
    (22.0, Mode::Heat), // release: row 9 -> off
    (23.0, Mode::Heat), // overshoot, nothing
    (23.0, Mode::Cool), // mode_cool fires row 2 -> cooling
    (28.0, Mode::Cool), // danger-high event in cooling: no row
    (22.0, Mode::Cool), // release: row 11 -> off
    (16.0, Mode::Heat), // mode_heat -> heating; danger-low event: no row
    (28.0, Mode::Heat), // DANGER: row 10 (heating shutoff) -> off
    (24.0, Mode::Cool), // mode_cool fires row 2 -> cooling
    (16.0, Mode::Cool), // DANGER: row 12 (cooling shutoff) -> off
    (22.0, Mode::Cool), // settle, nothing fires
    (22.0, Mode::Heat), // mode_heat with heat_required false: no fire
    (21.0, Mode::Heat), // demand edge: row 7 -> heating
    (21.0, Mode::Cool), // mode_cool: unguarded row 5 -> cooling
    (21.0, Mode::Heat), // mode_heat: unguarded row 6 -> heating
    (21.0, Mode::Off),  // mode_off: row 3 -> off
    (24.0, Mode::Cool), // mode_cool fires row 2 -> cooling (guard-false just_right)
    (24.0, Mode::Off),  // mode_off: row 4 -> off
    (22.0, Mode::Cool), // mode_cool with cool_required false: no fire
    (23.0, Mode::Cool), // demand edge: row 8 -> cooling
    (22.0, Mode::Cool), // release: row 11 -> off
];

fn render_action(a: &Action<'_>) -> String {
    match *a {
        Action::Write { label, level } => {
            format!("{} {label}", if level { "set" } else { "clear" })
        }
        Action::Toggle { label } => format!("toggle {label}"),
        Action::Publish { key, text } => format!("publish {key} {text}"),
        Action::Log { text } => format!("log {text}"),
        Action::Raise { machine, event } => match machine {
            Some(m) => format!("raise {m}.{event}"),
            None => format!("raise {event}"),
        },
    }
}

fn render_actions(actions: &[Action<'_>]) -> String {
    actions
        .iter()
        .map(render_action)
        .collect::<Vec<_>>()
        .join(", ")
}

struct Trace {
    /// One line per raised event: what fired and what ran.
    log: Vec<String>,
    /// Names of states the machine was in at any point.
    states_visited: BTreeSet<String>,
    /// Names of events that fired at least one row.
    events_fired: BTreeSet<String>,
}

/// Drive the scripted samples through `machine` via the discriminator
/// and `SmInstance` (i.e. `state_table::step`).
fn run_trace(machine: Machine<'_>) -> Trace {
    let (mut inst, init_actions) = SmInstance::new(machine).expect("initial state");
    let mut log = vec![format!(
        "init -> {} [{}]",
        inst.state_name(),
        render_actions(&init_actions)
    )];
    let mut states_visited = BTreeSet::from([inst.state_name().to_owned()]);
    let mut events_fired = BTreeSet::new();
    let mut disc = Discriminator::reference();
    for (temp, mode) in SAMPLES {
        let (levels, events) = disc.step(temp, TARGET, mode);
        for event in events {
            let idx = machine
                .event_index(event)
                .unwrap_or_else(|| panic!("machine lacks event {event}"));
            let handled = inst.handle(idx, |leaf| match leaf {
                Leaf::Pin(label) => levels.level(label).unwrap_or(false),
                Leaf::State { .. } => false,
            });
            match handled.fired {
                Some(_) => {
                    log.push(format!(
                        "t={temp} {event} -> {} [{}]",
                        inst.state_name(),
                        render_actions(&handled.actions)
                    ));
                    states_visited.insert(inst.state_name().to_owned());
                    events_fired.insert(event.to_owned());
                }
                None => log.push(format!("t={temp} {event} -> (nothing)")),
            }
        }
    }
    Trace {
        log,
        states_visited,
        events_fired,
    }
}

#[test]
fn thermostat_sm_matches_reference_dispatch() {
    // (a) the machine lowered from models/thermostat.toml.
    let (model, diags) = aluda_model::parse_with_diags(THERMOSTAT);
    assert!(diags.is_empty(), "model diags: {diags:#?}");
    let model = model.expect("thermostat model must parse");
    let component = model
        .components
        .iter()
        .find(|c| c.name == "thermostat")
        .expect("thermostat component");
    let sm = component.state_machine.as_ref().expect("state machine");
    let lowered = aluda_model::sm::Lowered::new(&component.name, sm);
    let model_trace = lowered.with_machine(|machine, _pins| run_trace(machine));

    // (b) the hand-built reference table, against state_table::step.
    let reference_trace = run_trace(reference_machine());

    // Identical state and fired-action sequences, line by line.
    assert_eq!(
        model_trace.log, reference_trace.log,
        "model dispatch diverges from the reference table"
    );

    // The trace earns its keep: all 3 states, every event fired a row.
    let all_states: BTreeSet<String> = ["off", "heating", "cooling"].map(str::to_owned).into();
    assert_eq!(reference_trace.states_visited, all_states);
    let all_events: BTreeSet<String> = EVENTS.map(|e| e.name.to_owned()).into();
    assert_eq!(
        reference_trace.events_fired, all_events,
        "every event (danger shutoffs included) must fire a row"
    );

    // Both danger shutoffs appear with their folded exit action.
    let danger_high = "t=28 temp_too_high -> off \
                       [clear heat_valve, log temp triggered action, \
                       clear heat_valve, clear cool_valve]";
    let danger_low = "t=16 temp_too_low -> off \
                      [clear cool_valve, log temp triggered action, \
                      clear heat_valve, clear cool_valve]";
    assert!(
        reference_trace.log.iter().any(|l| l == danger_high),
        "missing heating danger shutoff in {:#?}",
        reference_trace.log
    );
    assert!(
        reference_trace.log.iter().any(|l| l == danger_low),
        "missing cooling danger shutoff in {:#?}",
        reference_trace.log
    );
}

/// The hand-built reference table itself passes `state_table::check`
/// (so the parity baseline is a legal table, not just a lookalike).
#[test]
fn reference_table_checks_clean() {
    use state_table::{Pin, PinUse};
    static PINS: [Pin<'static>; 8] = [
        Pin {
            label: "heat_required",
            func: PinUse::Input,
        },
        Pin {
            label: "cool_required",
            func: PinUse::Input,
        },
        Pin {
            label: "heat_no_longer_required",
            func: PinUse::Input,
        },
        Pin {
            label: "cool_no_longer_required",
            func: PinUse::Input,
        },
        Pin {
            label: "temp_dangerously_high",
            func: PinUse::Input,
        },
        Pin {
            label: "temp_dangerously_low",
            func: PinUse::Input,
        },
        Pin {
            label: "heat_valve",
            func: PinUse::Output,
        },
        Pin {
            label: "cool_valve",
            func: PinUse::Output,
        },
    ];
    let machines = [reference_machine()];
    let mut issues = Vec::new();
    state_table::check(
        &machines,
        &PINS,
        |_: &str| Ok::<(), state_table::KeyProblem>(()),
        &mut |issue| issues.push(format!("{issue:?}")),
    );
    assert!(issues.is_empty(), "{issues:#?}");
}
