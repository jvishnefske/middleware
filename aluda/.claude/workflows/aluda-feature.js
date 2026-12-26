export const meta = {
  name: 'aluda-feature',
  description:
    'One aluda increment end to end: ground it in verified anchors, implement, adversarially verify (incl. mutation-testing the new tests), then sync traceability docs',
  whenToUse:
    'Invoke with args = a one-paragraph description of the increment (what to build and its exit gate, e.g. "dimensional unit algebra: derive [m]/[s] = [m/s] through component math, diagnose mismatches"). This is the shape every M2-M6 milestone and the PDR response ran in. The workflow never commits — reviewing, committing and pushing stay with the caller.',
  phases: [
    { title: 'Scout', detail: 'verified file:line anchors, conventions, gate definition' },
    { title: 'Implement', detail: 'code + tests to the stated gate' },
    { title: 'Verify', detail: 'adversarial: re-run gates, mutate the new tests' },
    { title: 'Repair', detail: 'only if verify refuted something' },
    { title: 'Docs', detail: 'design-rust.md traceability + affected docs' },
  ],
}

// Sequential by design. cargo/clippy/build all contend on the one shared
// `target/` dir, so parallel implement agents would serialize on the cargo
// lock while thrashing each other's artifacts with different flag sets.
// Parallelism in this repo belongs across REPOS (aluda vs ../middleware) or
// across non-cargo work -- see aluda-gate.js.

const task = typeof args === 'string' ? args : JSON.stringify(args ?? '')
if (!task)
  throw new Error(
    'aluda-feature needs args: a description of the increment and its exit gate')

// ---------------------------------------------------------------------------
// House rules. Every one of these was learned by hitting it; they are repeated
// verbatim into each agent because a subagent starts with no session memory.
// ---------------------------------------------------------------------------
const HOUSE = `Repo: /home/j/src/aludaModelBasedDevelopment (aluda) -- a Rust workspace turning TOML models into deterministic sims and signed WASM payloads for the ../middleware runtime. Read design.md first: it is the architecture doc and names which document owns what.

HOUSE RULES (non-negotiable):
* cargo/rustc/trunk are NOT on PATH. Every build, test and run goes through \`nix develop -c <cmd>\` from the repo root (rustc 1.95.0, wasm32-unknown-unknown installed, trunk available). Builds are slow -- be patient rather than concluding a hang.
* NEVER run cargo fmt. It is not a gate here and would diff the whole tree.
* NEVER edit golden/robot.toml, a golden digest, or an existing test's expectation to make something pass. The goldens are the normative spec's copy; if they move, the change is wrong. \`git status --porcelain golden/\` must stay empty.
* Workspace lints: \`unsafe_code\` forbidden; clippy \`unwrap_used\`/\`expect_used\`/\`panic\` denied. Tests use #[allow] where the repo already does.
* Edition 2024. Match the surrounding rustdoc-heavy comment style; document WHY, and state limits honestly rather than implying more coverage than exists.
* Do NOT commit, push, or open PRs. The caller reviews and commits.
* ../middleware is a sibling checkout currently on branch fleet/phase1 WITH uncommitted work. Read it and build from it freely; never modify its working tree. Upstream changes go in a git worktree off origin/main on a feature branch (and a PR), never on fleet/phase1.
* Reuse middleware semantics, never re-implement them: state-table executes state machines, wasm-host executes SIL, mwctl performs signed deploys. Where middleware has a checker (e.g. state_table::check()), lower to the middleware type and mirror its issues as aluda Diags.
* Determinism is the product. libm-only transcendentals, fixed accumulation order, integer-step time, no hash-order iteration, no \`-C target-cpu\`. Equality is asserted on BIT PATTERNS (to_bits / FNV-1a digests), never tolerances -- tolerances exist only where the spec defines them (rung C5 wall-clock HIL, section 7.5).
* Schema changes stay backward compatible: schema_version remains 1, additions optional, models/robot.toml and models/thermostat.toml keep parsing clean.

GATES (run them, quote real output -- never claim a gate you did not run):
  nix develop -c cargo test --workspace
  nix develop -c cargo clippy --workspace --all-targets -- -D warnings
  nix develop -c cargo run -p aluda-cli -- check models/robot.toml   (and models/thermostat.toml)
plus, when the increment touches them: \`cargo build -p aluda-app --target wasm32-unknown-unknown\`, the payload reproducibility tests, aluda-sil, aluda-hil.`

const STATUS = {
  type: 'object',
  required: ['ok', 'summary', 'details'],
  properties: {
    ok: { type: 'boolean', description: 'false if the stated gate could not be made green' },
    summary: { type: 'string', description: 'one paragraph: what was done or what blocked' },
    details: {
      type: 'string',
      description:
        'files touched, test names run with their real results, judgment calls made, caveats',
    },
  },
}

const VERDICT = {
  type: 'object',
  required: ['ok', 'summary', 'details'],
  properties: {
    ok: { type: 'boolean', description: 'false if any check refuted the work' },
    summary: { type: 'string' },
    details: { type: 'string', description: 'per-check verdict with the evidence for each' },
    refutations: {
      type: 'string',
      description: 'what specifically failed and the evidence, empty when ok',
    },
  },
}

phase('Scout')
const anchors = await agent(
  `${HOUSE}

TASK TO GROUND (do NOT implement it yet -- this is a read-only scouting pass):
${task}

Produce an anchor sheet the implementer can work from without re-deriving anything:
1. Every file:line this increment must touch or imitate, VERIFIED by reading it (not guessed from names). Include the sibling tests whose style new tests must mirror.
2. The current behavior being changed: run the relevant command or test and quote its ACTUAL output.
3. Which crate each piece belongs in, and why that layering is right (e.g. aluda-sim takes plain-data config rather than depending on aluda-model; the app owns scenario expectations, the sim owns the convergence predicate).
4. The exact exit gate: the named test functions that must exist and pass, plus which of the house gates apply.
5. Anything upstream in ../middleware this needs, and whether it exists in the LOCAL checkout (check, do not assume -- the local branch can lag origin/main).
6. Traps: existing catch-all match arms, shared state, tests that would silently still pass if the change were wrong, invariants that look incidental but are load-bearing.
Be decisive: recommend ONE design, not a survey.`,
  { label: 'scout', phase: 'Scout' })

phase('Implement')
const built = await agent(
  `${HOUSE}

TASK:
${task}

VERIFIED ANCHOR SHEET from the scout (trust its file:line claims, re-read anything you change):
${anchors}

Implement it to the stated gate, tests included. Requirements on the tests: they must FAIL if the implementation is wrong -- assert on bit patterns or exact values rather than smoke-level "it ran"; cover the negative path (the malformed input, the wrong image, the defect model), not only the happy one; and pin any external constant you depend on with its own test so it cannot drift silently.
Report every judgment call you made, especially where you deviated from the anchor sheet and why.`,
  { label: 'implement', phase: 'Implement', schema: STATUS })

if (!built || !built.ok) {
  log('Implementation did not reach its gate -- stopping before verify.')
  return { stage: 'implement', anchors, built }
}

// Adversarial verification with a bounded repair loop. The verifier is told to
// refute, not to confirm: in this repo that is what has caught vacuous tests
// (a parity test that passed under a mutated model) and silent-wrong catch-all
// match arms. Two repair rounds, then stop and hand the refutation back.
phase('Verify')
let verdict = null
let repairs = 0
while (repairs <= 2) {
  verdict = await agent(
    `${HOUSE}

TASK THAT WAS IMPLEMENTED:
${task}

The implementer claims it is done. TRUST NOTHING -- read the working tree yourself (\`git status\`, \`git diff\`) and try to REFUTE the work:
1. Re-run every applicable gate FRESH and quote the real output.
2. \`git status --porcelain golden/\` must be empty; inspect the diff of any pre-existing test file -- an assertion that was loosened, deleted, or retargeted is a refutation unless it corresponds to a legitimate wording/behavior change you can justify.
3. MUTATION-TEST the new tests: break the thing each new test claims to protect (flip a comparison, change a constant, retarget a row, point a harness at the wrong artifact) and confirm the test actually FAILS. Revert every mutation afterwards and verify with \`git status\` that nothing is left behind. A test that stays green under mutation is vacuous -- report it as a refutation.
4. Check the claims in the implementer's report against the code: does it call the shared/reference implementation or quietly re-implement it? Are comparisons exact where they claim bit-identity? Does an error path really error rather than silently taking a default?
5. Confirm the honesty rules hold: bounded harnesses report what they dropped or skipped; UI/CLI output does not over-claim (a spec-expected failure is reported as such, not as silence and not as a false alarm); documented limits match actual coverage.
Fix small mechanical problems yourself (a missing flag, test glue, a clippy nit) and note each fix. Anything structural -- wrong arithmetic, a vacuous test, an irreproducible build, a dishonest report -- set ok=false and put the exact evidence in \`refutations\`.`,
    { label: repairs ? `verify-${repairs + 1}` : 'verify', phase: 'Verify', schema: VERDICT })

  if (verdict && verdict.ok) break
  if (repairs === 2) {
    log('Verifier still refuting after 2 repair rounds -- stopping for human review.')
    return { stage: 'verify', anchors, built, verdict }
  }

  repairs += 1
  phase('Repair')
  log(`Verifier refuted the work -- repair round ${repairs}.`)
  await agent(
    `${HOUSE}

TASK:
${task}

An adversarial verifier refuted the current working tree. Its findings:
${verdict ? verdict.refutations || verdict.details : '(verifier returned nothing)'}

Fix the ROOT CAUSE of each finding -- do not weaken a test, relax an assertion, or edit a golden to make the complaint go away. If a finding is wrong, prove it is wrong with evidence in your report rather than ignoring it. Re-run the gates when done.`,
    { label: `repair-${repairs}`, phase: 'Repair', schema: STATUS })
}

phase('Docs')
const docs = await agent(
  `${HOUSE}

TASK THAT LANDED (implemented and adversarially verified):
${task}

Implementer's report:
${built.details}

Sync the documentation to what is now true. Read each file before editing and match its existing structure:
1. design-rust.md -- add a traceability line per new requirement in the file's exact grammar: \`- [x] AL-<AREA>-<NN> <description> -- <test_name>\` (areas MOD, IR, SIM, LWR, GEN, APP, SIL, HIL, TRC; continue the numbering). Mark [x] only after running the named tests and seeing them pass. The CI guard \`trace_every_requirement_has_a_test\` parses this file and fails if a named test does not exist.
2. Any doc the change makes stale: design.md (architecture, crate table, "Current plan"), TODO.md (backlog state), REQUIREMENTS.md (FR/NFR), docs/middleware-pin.md (what aluda consumes from middleware), docs/pdr-dispositions.md (if this resolves or changes a review disposition), README.md (user-facing commands).
3. Delete or rewrite claims that stopped being true -- a stale document is worse than a missing one.
GATE: \`nix develop -c cargo test -p aluda-cli --test traceability\` and \`nix develop -c cargo test --workspace\` both green.`,
  { label: 'docs', phase: 'Docs', schema: STATUS })

return {
  stage: 'done',
  repairs,
  anchors,
  built,
  verdict,
  docs,
  next: 'Review the working tree, then commit and push -- the workflow deliberately does neither.',
}
