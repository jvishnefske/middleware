# Writing a component's behavior

A model file says what a component computes in its `equations`, what it may
assume in `requires` and the ranges of its inputs, and what it promises in
`ensures`, `invariants` and the ranges of its outputs. `aluda check` reads
all of it, `aluda sim` runs it, and the crate behind both is `aluda-math`.

`models/speed_control.toml`, `models/heater.toml` and
`models/robot_equations.toml` are complete examples.

```toml
functions = ["drive(u, limit) = clamp(u, -limit, limit)"]

[[components]]
name = "controller"
kind = "controller"
sample_ms = 10
params  = [{ name = "kp", value = 0.08, unit = "V*s/rad", range = [0.0, 0.5] }]
inputs  = [{ name = "speed", unit = "rad/s", range = [-400.0, 400.0] }]
outputs = [{ name = "volts", unit = "V", range = [-12.0, 12.0], safe = 0.0 }]
equations = """
err   = 120 - speed            # a value
state integ = 0                # a remembered value and its start
next  integ = clamp(integ + 0.9 * err * dt, -12, 12)
volts = drive(kp * err + integ, 12)
"""
ensures = ["abs(volts) <= 12"]
```

## Equations

| Form | Meaning |
|---|---|
| `name = expression` | a value of this step; every output needs one (a state may be an output) |
| `state name = expression` | memory, and its start value over the parameters |
| `next name = expression` | the state's value at the next sample (with `sample_ms`) |
| `der name = expression` | the state's rate of change (without `sample_ms`) |

The order of the lines does not matter: each value is computed after the
values it reads. A loop that meets no state is refused, within a component
and between components, and the message spells the loop out. A newline ends
an equation unless the expression plainly goes on (an open bracket, an
operator, `then` or `else` at either side of the break).

Numbers are 64-bit floating point. A condition (`<`, `<=`, `>`, `>=`, `==`,
`!=`, `and`, `or`, `not`, `true`, `false`) is not a number: it goes into
`if c then a else b`, a `type = "bool"` port, a boolean state or a contract.
`^` takes a whole exponent from 0 to 16. `pi` is a constant and `dt` is the
sample time in seconds.

## Functions

`abs acos asin atan atan2 ceil clamp cos deadzone exp floor hypot lerp ln
log10 max min mod pow round sign sin sqrt table tan tanh`. What each takes
is in `aluda_math::builtin::TABLE`, which the error messages use too.

A model adds its own in `functions`, one line each: a name, its arguments
and one expression over them. They may call each other but not themselves,
at most 8 deep; every call is expanded in place, so there is no recursion,
no stack and no cost that is not visible.

## Units

Ports and parameters may have a `unit` (`m/s`, `V*s/rad`, `kg*m^2`).
Adding, comparing or assigning values of different dimensions is a warning
that names both. A plain number fits any unit, and what has no unit is not
checked.

## Time

A component with `sample_ms` takes a step at that period, starting at time
0, and holds its outputs in between. One without is continuous: all of them
are integrated together by fourth-order Runge-Kutta at 1 ms.

A component of kind `source` without equations offers its outputs to the
scenarios, which set them under `inputs`, as they may set any input that
nothing is connected to.

## When a step is not taken

A sampled component checks itself before every step. When an input is not an
ordinary number, is outside its range, breaks a `requires`, or a result
would not be an ordinary number, the outputs that read inputs take their
`safe` values (0 unless given) and the states stay as they were. That check
is part of what is simulated, so a simulation shows it.

## Contracts

| Key | Speaks of | Holds |
|---|---|---|
| input `range`, `requires` | inputs and parameters | assumed; checked as the step is taken |
| output `range`, `ensures` | anything in the component | whenever the step is taken |
| `invariants` | states and parameters | between steps |
| scenario `expect` | `component.name` values | at the scenario's end |

`aluda sim` checks every one of them at every step and names the first time
each fails. That is a test of the scenarios that were run, not a proof;
`aluda verify` ([verification.md](verification.md)) is the proof.

## Limits

A block has at most 512 equations, 64 KiB of text and 16,000 operations
after functions are expanded; a run is at most ten simulated minutes.
