# Review of the modeling front end (January 2027)

What the front end did before this work, measured against what established
model-based design tools offer, and what was decided. The front end here is
`crates/aluda-app`; `middleware/web` is the board flasher whose signed
upload the app reuses, and it was left alone.

## What was found

1. **The simulation ignored the open model.** The Scenarios pane ran the
   built-in robot with built-in numbers whatever was open. Changing a gain
   changed the payload that Deploy built but not the simulation beside it,
   so the run that looked like a check of the deploy was not one.
2. **Behavior was not in the model.** A component had ports and parameters;
   what it computed was Rust code elsewhere, and only for the robot. A new
   component could be drawn but not simulated, generated or deployed.
3. **No functions and no math** could be written in a model.
4. **Validation stopped at structure.** Names, units and connections were
   checked. Nothing said what a component may assume or must guarantee, and
   nothing tried to show that it does.
5. **Editing was text only.** The model tree could be read, not changed.
6. Good and kept: spanned diagnostics, a bit-deterministic kernel with
   normative goldens, the lock-step software-in-the-loop comparison, and
   signed deploys with evidence records.

## What established tools do

| Tool | What it offers | Taken from it |
|---|---|---|
| [Simulink Design Verifier](https://www.mathworks.com/help/sldv/index.html) | finds dead logic, division by zero, overflow and range violations; proves properties or gives a counterexample that runs as a test; [states where it approximates](https://www.mathworks.com/help/sldv/ug/role-of-approximations-during-model-analysis.html), including that it does not track rounding | the list of things checked without being asked; counterexamples that replay; saying what an answer covers |
| Simulink's edit-time checks and units | problems shown while editing, units propagated along signals | checks on every keystroke; units through every expression |
| [Kind 2](https://kind.cs.uiowa.edu/kind2_user_doc/2_input/1_lustre.html) (Lustre) | assume/guarantee contracts, k-induction over several SMT solvers, sampled dataflow in which a loop must pass through a delay | the contract form, induction, the causality rule |
| [Ansys SCADE](https://ansys.synopsys.com/products/embedded-software/ansys-scade-suite) | a small closed set of primitives with total meaning, and a qualified code generator | a closed language with no recursion, loops or allocation |
| [PropaFP](https://arxiv.org/abs/2207.00921), [dReal](https://arxiv.org/abs/1204.3513), Darulova and Kuncak (POPL 2014) | how to prove facts about floating-point programs with solvers over the reals, and what an answer then means | rounding error carried into the formula; "may be false" kept apart from "is false" |

## What was decided

- Behavior is equations in the model file ([equations.md](equations.md)):
  declarative, with memory only through `state`, functions expanded in
  place, units, and contracts. It is an addition to schema version 1, so
  existing models read as before.
- One arithmetic. Equations become a `wire_core::real::Program`, which the
  simulator interprets and the payload compiler emits operation for
  operation, so there is no second implementation to drift.
- The simulation runs the open model. The robot without equations keeps its
  kernel and its goldens, and now takes its numbers from the file.
- A component checks itself. A step whose assumptions fail is not taken, so
  an assumption in a proof is also a check in the payload.
