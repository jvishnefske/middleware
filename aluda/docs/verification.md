# What `aluda verify` proves

```sh
aluda verify models/speed_control.toml
```

asks, for every component written in equations, whether any value the model
allows can break something. Each line of the answer is one of these:

| Word | Meaning |
|---|---|
| `proved` | true for every allowed input, every reachable state and every value a parameter with a `range` may be tuned to, in the 64-bit arithmetic that runs, rounding included |
| `proved*` | true in exact arithmetic; rounding could not be ruled out |
| `BROKEN` | broken by the values shown, computed with the arithmetic that runs, after the number of steps shown |
| `open` | not settled: either values that break it from a state no run was found to reach (an `invariants` clause may rule that state out), or a question neither method could decide |
| `watched` | not proved, and checked while it runs: by the component on its inputs, or by the simulation |

The exit status is 0 when nothing is `BROKEN` or `open`.

## What is asked

Without being told: no division by zero; no square root, logarithm, `asin`
or `acos` outside its domain; no angle too large for an accurate sine; a
`clamp` whose limits are in order; no infinite or undefined result; and that
what one component sends another stays within the range the other relies on.

Because the model says so: output ranges, `ensures` and `invariants`.

An assumption that no input can meet is reported, since everything follows
from it.

## How it is settled

1. **Trying.** Ends of ranges, the constants of the equations and a few
   thousand seeded draws; and runs of 60 steps from the start. What this
   finds is real.
2. **Interval bounds.** The box of allowed values is cut into smaller ones
   until the bounds of each rule the mistake out. The bounds are those of
   the floating-point operations themselves.
3. **An SMT solver** (Z3 or cvc5), for what depends on relations between
   values. Every operation is its exact result give or take the rounding
   error its bounds allow. Values the solver finds are tried in the real
   arithmetic before they are reported. When rounding is all that stands in
   the way, the question is asked again without it, and a proof found that
   way is marked `proved*`.

States are bounded by following steps from the start until no step leaves
the box, and by the `invariants`, which are proved by induction before they
are used.

## What it does not prove

- Anything about a continuous component over time. Its divisions and roots
  are checked; where its state goes is for simulation.
- Scenario `expect`s, settling times or stability.
- Timing, scheduling, or the network between components.
- The accuracy of `sin`, `cos`, `tan`, `tanh`, `atan2`, `exp` and `ln`.
  Their error is taken as at most 1e-14, more than eight times the largest
  found by the tests. Everything else rests on IEEE 754.
- That the contract says what you meant.

## The solver

`z3` or `cvc5` on the search path, or the program named by
`ALUDA_SMT_SOLVER`. It runs as a separate process, gets the formula on its
standard input and nothing else, and is stopped after `--seconds` (5) for
each question. Formulas hold numbers and generated names, never text of the
model. `--no-solver` uses the first two methods alone, which is also what a
web page can do. Z3 4.8.12 (Ubuntu 24.04's) and 5.5.0 are tested.
