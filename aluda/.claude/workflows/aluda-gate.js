export const meta = {
  name: 'aluda-gate',
  description:
    'Full pre-push verification sweep: every gate in the order they can safely run, plus a docs/hygiene audit, reported as one pass/fail table',
  whenToUse:
    'Before pushing a milestone, after a merge, or when you want to know whether main is actually green rather than assuming it. Read-only: it never edits, commits or pushes. Takes args = optional extra focus (e.g. "pay attention to the sweep CLI"), otherwise sweeps everything.',
  phases: [
    { title: 'Build & run', detail: 'tests, clippy, wasm32, trunk, CLI smoke, HIL rig' },
    { title: 'Audit', detail: 'docs/traceability/hygiene -- no cargo, runs concurrently' },
  ],
}

// WHY THIS IS ONLY TWO LANES.
//
// Everything cargo touches contends on the single shared `target/` dir: a
// second cargo process blocks on the build lock and thrashes artifacts when
// flag sets differ, so splitting `test` / `clippy` / `wasm32` / `trunk` across
// agents buys queueing, not speed.
//
// Worse, it is not merely slow but WRONG for the HIL lane: `cargo test
// --workspace` already runs hil_tc1_within_hil_tolerance, which spawns socat,
// a zenoh router and an mw-posix-node. A concurrent second rig races it for
// those ports and PTYs. The HIL rig must have the machine to itself, so it
// stays inside the one sequential lane.
//
// The audit lane is pure grep/git/read -- no cargo, no processes -- so it is
// genuinely free to run alongside. Do not add a third lane that builds.

const focus = typeof args === 'string' && args ? args : ''

const LANE = {
  type: 'object',
  required: ['ok', 'checks', 'summary'],
  properties: {
    ok: { type: 'boolean', description: 'true only if every check in this lane passed' },
    summary: { type: 'string', description: 'one paragraph: the state of this lane' },
    checks: {
      type: 'array',
      description: 'one entry per check, in the order run',
      items: {
        type: 'object',
        required: ['name', 'pass', 'evidence'],
        properties: {
          name: { type: 'string' },
          pass: { type: 'boolean' },
          evidence: {
            type: 'string',
            description: 'the actual command output or finding, not a restatement of the name',
          },
        },
      },
    },
  },
}

const REPO = `Repo: /home/j/src/aludaModelBasedDevelopment (aluda). cargo/rustc/trunk are NOT on PATH -- everything runs through \`nix develop -c <cmd>\` from the repo root. Builds are slow; be patient rather than concluding a hang. This is a READ-ONLY audit: do not edit files, do not commit, do not push, do not run cargo fmt. If a gate fails, report it with its real output -- never fix it, and never edit a golden or a test to make it pass.${focus ? `\n\nEXTRA FOCUS REQUESTED BY THE CALLER: ${focus}` : ''}`

phase('Build & run')

const buildLaneTask = () => agent(
  `${REPO}

Run the full build-and-run gate, IN THIS ORDER, and report each as its own check with real output. Do not parallelize these with each other -- they share one target dir, and the HIL rig needs the machine to itself.

1. \`nix develop -c cargo test --workspace\` -- the whole suite. Record the pass/fail counts and name any failing test. NOTE this already includes the aluda-hil rig test (spawns socat + zenohd + mw-posix-node, ~16 s plus build) and the payload reproducibility test (builds wasm twice and byte-compares).
2. \`nix develop -c cargo clippy --workspace --all-targets -- -D warnings\`.
3. \`nix develop -c cargo build -p aluda-app --target wasm32-unknown-unknown\`.
4. \`cd crates/aluda-app && nix develop ../.. -c trunk build\` (the wasm app artifact).
5. CLI smoke, each its own check -- quote a line or two of actual output:
   - \`nix develop -c cargo run -p aluda-cli -- check models/robot.toml\` and the same for models/thermostat.toml (both must print ok, exit 0)
   - \`nix develop -c cargo run -p aluda-cli -- batch\` (4 scenarios, all det=ok)
   - \`nix develop -c cargo run -p aluda-cli -- batch --sil\` (same digests plus a fuel column; fuel max_call should be a few thousand against the 1,000,000 budget)
   - \`nix develop -c cargo run -p aluda-cli -- sweep models/robot.toml --name kv_kw_grid\` (6 cells + summary, exit 0)
   - \`nix develop -c cargo run -p aluda-cli -- build -o target/aluda-payloads\` (3 image sets with sha256s)
6. Process hygiene afterwards: \`pgrep -a socat\`, \`pgrep -fa mw-posix-node\`, \`pgrep -a zenohd\` -- the HIL rig must leave nothing behind (a long-running system mw-posix-node service started at boot is not the rig's; check the binary path before calling it a leak).

Set ok=false if ANY check failed. Report the real numbers -- the pass counts, the fuel figures, the shas -- not just "passed".`,
  { label: 'build-and-run', phase: 'Build & run', schema: LANE })

const auditLaneTask = () => agent(
  `${REPO}

Audit the repository's claims WITHOUT running cargo (another agent is using the build dir -- do not compete for it; git, grep, and reading files only). Each item is its own check:

1. Goldens untouched: \`git status --porcelain golden/\` empty, and \`git log --oneline -5 -- golden/\` shows no unexpected recent rewrite.
2. Working tree sanity: \`git status --short\` -- report anything uncommitted or untracked that looks accidental (build output, scratch files, editor droppings).
3. Traceability consistency: parse design-rust.md's \`- [x] AL-<AREA>-<NN> ... -- <test_name>\` lines yourself and grep \`fn <test_name>\` under crates/*/src and crates/*/tests. Report any line whose test is missing (the CI guard enforces this, but find it here too), and any line still marked \`[ ]\` whose test DOES exist and should be ticked.
4. Determinism invariants, by grep: no \`target-cpu\` anywhere; no \`cargo fmt\` wired into Makefile/CI; \`[profile.dev.package.wasmi*] opt-level = 3\` still present in the root Cargo.toml (debug wasmi is ~100x slower and SIL depends on it); no use of \`f64::sin/cos/atan2/tanh\` where libm is required (check crates/aluda-sim and crates/aluda-robot-core).
5. Doc truthfulness spot-check: read design.md's crate table and "Current plan", TODO.md's milestone list, and docs/pdr-dispositions.md. Flag any claim contradicted by the tree -- a crate described that does not exist, a backlog item marked done whose code is absent, a disposition claiming a test that is gone, a "blocked/in flight" note for work that has since landed.
6. middleware contract drift: read docs/middleware-pin.md's pinned constants (ABI_VERSION, MAX_MESSAGE, FUEL_PER_CALL, MIN_TICK_MS) and compare them against /home/j/src/middleware/src/wasm_abi.rs as it is on disk. A mismatch is a contract break worth reporting loudly. Also note whether the local middleware checkout's branch contains the Op::Atan2/Op::Tanh work (\`git -C /home/j/src/middleware log --oneline -1\`, grep tools/wire-core/src/real.rs) -- the generic wire-core lowering path depends on it.

Set ok=false if any check found a real problem. Quote the specific line or output as evidence.`,
  { label: 'docs-audit', phase: 'Audit', schema: LANE })

const [buildLane, auditLane] = await parallel([buildLaneTask, auditLaneTask])

// Plain-JS synthesis: no agent needed to merge two structured results, and a
// summarizer would only add a chance to soften a failure.
const lanes = [
  { lane: 'build-and-run', result: buildLane },
  { lane: 'docs-audit', result: auditLane },
]
const failures = []
for (const { lane, result } of lanes) {
  if (!result) {
    failures.push({ lane, name: '(lane did not report)', evidence: 'agent returned nothing' })
    continue
  }
  for (const c of result.checks || []) if (!c.pass) failures.push({ lane, ...c })
}
const green = failures.length === 0 && lanes.every(l => l.result && l.result.ok)

log(green
  ? 'All gates green.'
  : `${failures.length} failing check(s): ${failures.map(f => f.name).join(', ')}`)

return {
  green,
  failures,
  buildAndRun: buildLane,
  docsAudit: auditLane,
}
