# aluda rust rewrite — design traceability

Requirement → test traceability for the Rust rewrite, in the middleware
style: every requirement line names the test that demonstrates it, and
the CI guard `trace_every_requirement_has_a_test`
(`crates/aluda-cli/tests/traceability.rs`) parses this file and fails if
any named test does not exist as a `fn` under `crates/*/src` or
`crates/*/tests`. This replaces the Python repo's `assert True`
ISO-26262 placeholder with a real check.

Line grammar (checked by the guard):

```
- [ ] AL-<AREA>-<NN> <description> — <test_name>
```

Areas: MOD (model), EQN (equations, functions and contracts), VER (verification), IR, SIM (simulation), LWR (lowering), GEN (codegen),
APP (editor app), SIL / PIL / HIL (acceptance spine: rungs C3, C4 and
C5), FLT (fleet / remote deploy), WEB (browser app and browser deploy),
TRC (traceability).

The guard scans `crates/*/src` and `crates/*/tests` by directory, so it
covers `crates/aluda-pil` although that crate is deliberately **not** a
member of this cargo workspace (`docs/fleet-rung.md` §12.5). Its tests
run under their own `cargo test`, which `make test` and CI both invoke.

A requirement only takes the checkbox grammar above once the test it
names exists — the guard checks `- [ ]` lines as strictly as `- [x]`
ones, so a planned requirement written that way fails CI. Phase 2's
planned requirements therefore live in their own section below, in a
deliberately different grammar, and move up into `## Requirements` with
`- [x]` and the em-dash separator as each milestone lands. The guard
`planned_requirements_do_not_use_the_checkbox_grammar` keeps the two
sections from being confused.

## Requirements

- [x] AL-MOD-01 robot model parses clean — robot_model_parses_clean
- [x] AL-MOD-02 unknown keys produce spanned warnings — unknown_key_yields_spanned_warning
- [x] AL-MOD-03 dangling connections rejected — dangling_connection_is_error
- [x] AL-IR-01 signal names preserved through lowering — recorder_name_table_preserves_source_signal_names
- [x] AL-SIM-01 TC-1 nominal matches golden — tc1_matches_golden
- [x] AL-SIM-02 TC-2 goal-behind matches golden — tc2_matches_golden
- [x] AL-SIM-03 two runs bit-identical — determinism_two_runs_bitexact
- [x] AL-SIM-04 TC-3 weak motors fails per §4.3 v0.3 verdict — tc3_wmax4_fails_to_converge
- [x] AL-SIM-05 TC-4 low gain matches golden — tc4_matches_golden
- [x] AL-SIM-06 overrides are transient per run — override_does_not_persist_across_runs
- [x] AL-TRC-01 every requirement has a named test — trace_every_requirement_has_a_test
- [x] AL-SIM-07 rung G against normative spec goldens — rung_g_matches_spec_goldens
- [x] AL-MOD-04 identifier contract warning — uppercase_signal_name_warns
- [x] AL-GEN-01 payload bit-equals host controller via wasm-host load — payload_builds_and_loads
- [x] AL-GEN-02 payload mw.channels section correct — payload_mw_channels_section
- [x] AL-GEN-03 payload double build is reproducible — payload_build_is_reproducible
- [x] AL-SIL-01 payload equals reference bit-identically per tick, rung C3 — sil_tc1_payload_equals_reference
- [x] AL-SIL-02 TC-1 nominal matches golden through SIL — sil_tc1_matches_golden
- [x] AL-SIL-03 TC-2 goal-behind matches golden through SIL — sil_tc2_matches_golden
- [x] AL-SIL-04 TC-3 weak motors fails identically through SIL — sil_tc3_fails_identically
- [x] AL-SIL-05 TC-4 low gain matches golden through SIL — sil_tc4_matches_golden
- [x] AL-SIL-06 fuel within RL-019 per-call budget — sil_fuel_within_budget
- [x] AL-APP-01 app loads the robot model on startup — app_loads_robot_model
- [x] AL-APP-02 issues pane shows spanned diagnostics — issues_panel_shows_diag
- [x] AL-APP-03 scenarios pane runs TC-1 with visible metrics — scenarios_run_tc1
- [x] AL-HIL-01 TC-1 within §7.5 C5 tolerances on a posix-node — hil_tc1_within_hil_tolerance
- [x] AL-HIL-02 evidence record carries the HIL-12 required fields — hil_tc1_within_hil_tolerance
- [x] AL-MOD-05 thermostat model parses clean and lowers to an issue-free state table — thermostat_model_parses_clean
- [x] AL-MOD-06 state-table check issues mirror as spanned SM diags — sm_check_issue_mirrors_to_diag
- [x] AL-TRC-02 thermostat dispatch matches the Python reference tables — thermostat_sm_matches_reference_dispatch
- [x] AL-MOD-07 param and port units parse as optional schema data — param_unit_parses_and_survives
- [x] AL-MOD-08 compact params form equals the verbose form — compact_params_equivalent_to_verbose
- [x] AL-MOD-09 mixed param forms in one component are a spanned error — mixed_param_forms_is_spanned_error
- [x] AL-MOD-10 connection endpoints with differing units warn — connection_unit_mismatch_warns
- [x] AL-MOD-11 connections with absent units stay silent — connection_without_units_is_silent
- [x] AL-IR-02 signal units propagate from the source port — signal_unit_propagates_from_port
- [x] AL-APP-04 scenario verdicts shown, tc3 as spec-expected failure — scenarios_show_verdicts
- [x] AL-APP-05 status bar scopes model vs run-verdict summaries — status_bar_reports_run_results
- [x] AL-APP-06 scope groups traces into per-unit labeled plots — scope_groups_by_unit
- [x] AL-APP-07 scenario row click selects that run in the scope — clicking_scenario_row_selects_scope_run
- [x] AL-SIM-08 grid sweep covers the cartesian product in pinned order — sweep_grid_covers_cartesian_product
- [x] AL-SIM-09 grid sweep is deterministic across batch runs — sweep_grid_is_deterministic
- [x] AL-SIM-10 Monte-Carlo sweep reproduces from its recorded seed — monte_carlo_is_seed_reproducible
- [x] AL-SIM-11 sweep LCG pinned to the HIL-08 reference constants — lcg_matches_reference_sequence
- [x] AL-SIM-12 a model written in equations runs as written, bit-reproducibly — a_run_is_reproduced_bit_for_bit
- [x] AL-SIM-13 the robot in equations follows the reference kernel within rounding on every acceptance scenario — the_robot_in_equations_follows_the_reference_kernel
- [x] AL-SIM-14 the robot kernel runs with the parameter values of the open model — the_robot_kernel_runs_with_the_numbers_of_the_model
- [x] AL-SIM-15 a contract that breaks during a run is reported with its first time — a_broken_contract_is_reported_with_its_first_time
- [x] AL-SIM-16 a component whose assumptions fail gives its safe outputs and keeps its state — a_component_outside_its_assumptions_is_safe_and_reported
- [x] AL-EQN-01 expressions follow mathematical precedence — expressions_follow_mathematical_precedence
- [x] AL-EQN-02 every built-in function computes what its help says — every_built_in_function_computes_what_its_help_says
- [x] AL-EQN-03 a mistake in an equation is named at its place in the model file — a_problem_points_at_its_place_in_the_model_file
- [x] AL-EQN-04 a loop between components is refused unless it passes through a state — a_loop_without_a_state_is_refused_with_its_ports
- [x] AL-EQN-05 interval bounds contain every value computed inside the box — every_computed_value_is_inside_its_bounds
- [x] AL-VER-01 the example models are settled with no promise broken — the_example_models_are_settled
- [x] AL-VER-02 nothing that is proved is contradicted by running it — nothing_that_is_proved_is_contradicted
- [x] AL-VER-03 a counterexample is reported only when the running arithmetic breaks on it — nothing_that_is_proved_is_contradicted
- [x] AL-VER-04 undefined results are found without being asked for, and guards against them are understood — undefined_results_are_found_and_guards_are_understood
- [x] AL-VER-05 a promise that only rounding breaks is broken — rounding_is_not_overlooked
- [x] AL-VER-06 a proof that leaves rounding out says so — a_proof_without_rounding_is_marked
- [x] AL-VER-07 invariants are proved by induction before they are used — a_false_invariant_is_not_used_to_prove_anything
- [x] AL-VER-08 assumptions that contradict each other prove nothing — contradicting_assumptions_prove_nothing
- [x] AL-VER-09 what one component relies on is checked where it comes from — what_a_component_relies_on_is_checked_where_it_comes_from
- [x] AL-MDL-01 a deployed component computes what was simulated, bit for bit, for every operation and function — every_function_agrees_between_simulation_and_payload
- [x] AL-MDL-02 `aluda sim --sil` runs the payload beside the simulation — sim_with_sil_compares_the_payload
- [x] AL-MDL-03 `aluda build <model>` writes an image, its binding and a manifest naming every number — build_writes_image_binding_and_manifest
- [x] AL-MDL-04 a component goes to a board by the same signed steps as the reference robot — a_component_deploys_by_the_signed_steps
- [x] AL-MDL-05 a component runs on a real node program and answers as simulated — a_component_runs_on_a_node_and_computes_its_equations
- [x] AL-MDL-06 a model that misses a check or that a proof breaks is not deployed — a_model_that_does_not_hold_is_not_deployed
- [x] AL-MDL-07 a payload publishes nothing until every input has arrived — the_payload_waits_for_all_of_its_inputs
- [x] AL-MDL-08 `verify` fails on a promise that can be broken, and says which are proved, open and watched — verify_says_what_is_proved_open_and_broken
- [x] AL-MDL-09 a mistake is reported with its line and column by every command — a_mistake_is_reported_with_its_line_and_column
- [x] AL-APP-08 sweeps section runs a batch and lists its cells — sweep_runs_and_lists_cells
- [x] AL-APP-09 a model is made, simulated and validated in the app without text — a_model_is_made_in_the_app
- [x] AL-APP-10 an edit changes its own place in the file and can be undone — edits_change_the_file_and_can_be_undone
- [x] AL-APP-11 a payload is built only from a model that holds as it is now — only_a_model_that_holds_can_be_deployed
- [x] AL-APP-12 the examples in equations run and hold in the app — the_examples_in_equations_hold
- [x] AL-APP-13 the hub's examples fit the window, whatever its width — the_examples_fit_the_window
- [x] AL-APP-14 the colors of pass, fail and open can be read in a light and a dark theme — every_tone_can_be_read_in_both_themes
- [x] AL-EDT-01 an edit leaves the rest of the file as it was, comments included — an_edit_changes_only_its_own_line
- [x] AL-EDT-02 a renamed part is renamed everywhere it is referred to — a_renamed_part_is_renamed_everywhere
- [x] AL-EDT-03 a name that would mean two things is refused — a_name_that_would_mean_two_things_is_refused
- [x] AL-EDT-04 a file with a mistake in it can still be edited — a_file_with_a_mistake_can_still_be_edited
- [x] AL-TRC-03 planned requirements stay out of the checkbox grammar — planned_requirements_do_not_use_the_checkbox_grammar
- [x] AL-FLT-01 `aluda deploy` reaches a remote node through an mTLS mesh router and reports its ABI and node id — fleet_remote_node_answers_through_the_router
- [x] AL-FLT-02 a signed payload uploads and starts on a remote node over the mesh — fleet_c6_uploads_and_starts_remotely
- [x] AL-FLT-03 TC-1 closes the loop on a remote node within the C6 tolerances — fleet_c6_tc1_within_c6_tolerance
- [x] AL-FLT-04 the C6 tolerance profile widens timing and keeps trajectory, and differs from C5 only there — c6_tolerances_widen_timing_only
- [x] AL-FLT-05 the C6 evidence record carries node id, payload digest, router endpoint and the presented operator CN, labelled as tool-asserted — c6_evidence_record_fields
- [x] AL-FLT-06 credentials from the wrong CA are refused with a diagnosable error — fleet_wrong_ca_is_refused
- [x] AL-FLT-07 a certificate CN the router ACL does not list is reported as denied, not as offline — fleet_unenrolled_operator_is_denied
- [x] AL-FLT-08 an absent node fails with a clear timeout naming the node id — fleet_offline_node_reports_clearly
- [x] AL-FLT-09 a credentials dir missing `ca`, `cert` or `key` is reported before any connection attempt — fleet_incomplete_credentials_are_caught_early
- [x] AL-FLT-10 a `mwctl` built without the zenoh feature is detected before a target is called reachable — fleet_requires_a_zenoh_capable_mwctl
- [x] AL-FLT-11 the remote rig's node id is discovered, never defaulted — fleet_node_id_is_not_defaulted
- [x] AL-BRD-01 `aluda deploy --port <TTY>` selects the serial-cable form, the mesh form is unchanged beside it, and the two do not mix — deploy_port_selects_the_board_form
- [x] AL-BRD-02 a deploy that names neither form, or half of one, is answered with both forms and where each value comes from — deploy_without_a_target_names_both_forms
- [x] AL-BRD-03 the trust step is decided by the board's own record: claim when unclaimed (making the key only if the file is missing), go on when it pinned this key, stop when it pinned another; the signed version always exceeds the board's last — board_trust_step_is_decided_by_the_boards_own_record
- [x] AL-BRD-04 every failure a board deploy stops on names the next command, and progress lines are numbered out of five — board_messages_name_the_next_command
- [x] AL-BRD-05 on an unclaimed board the `mwctl` sequence is info, trust info, key new, trust claim, then the C5 bind and upload on the C5 argv — board_deploy_claims_an_unclaimed_board_then_uploads
- [x] AL-BRD-06 a board already pinned to this key is never re-claimed and the key file never rewritten; a board pinned to another key stops before bind or upload; an absent port stops before `mwctl` runs — board_deploy_never_reclaims_and_stops_on_a_foreign_key
- [x] AL-BRD-07 the whole `--port` deploy runs TC-1 against a real posix-node over a serial device and writes a record labelled `serial-tty` under its own name (a PTY stands in for the cable; timing over a real 115200-baud line is not covered) — board_deploy_runs_tc1_over_a_serial_port
- [x] AL-SGN-01 the payload signer is named once, to `mwctl`: `aluda deploy` with neither `--key` nor `--pkcs11` uses mwctl's default signer (`MW_SIGNER`, else its config), either flag overrides it for one deploy, and both together are a usage error — deploy_signer_is_named_once
- [x] AL-SGN-02 with no signer flag a deploy runs `mwctl signer` first and refuses before reaching the node when none is configured, or when the `mwctl` predates the command, naming the remedy; a named signer `mwctl` cannot open is reported as `mwctl`'s own error, not as a missing one — deploy_without_a_signer_refuses_before_reaching_the_node
- [x] AL-SGN-03 with mwctl's default signer no key flag reaches any `mwctl` verb, nothing is created, and the board's trust step compares its pinned key with the public key `mwctl signer` reports — board_deploy_with_the_default_signer_passes_no_key_flag
- [x] AL-SGN-04 `--pkcs11 <LABEL>` is passed through as `--pkcs11 <LABEL>` wherever `--key` goes, and the default signer as no flag, with the verb sequence otherwise unchanged — deploy_sequence_passes_the_signer_through
- [x] AL-SGN-05 the evidence record names the signer's source (`--key`, `--pkcs11` or mwctl default) and the public key `mwctl` reported, and keeps `trust.pinned_key` as the attributable identity — evidence_records_who_signed
- [x] AL-SGN-06 against the real `mwctl` and `mw-posix-node`: with `MW_SIGNER=file:<KEYFILE>` and no flag the deploy reads the signer's public key from `mwctl signer`, passes no key flag and is accepted by a node pinned to that key; with nothing set the real `mwctl signer` refusal stops the deploy before the node — board_deploy_signs_with_the_real_mwctl_default_signer
- [x] AL-WEB-01 producing a deployable image runs with no filesystem and no subprocess — image_production_is_pure
- [x] AL-WEB-02 the pure half of the payload pipeline builds for wasm32-unknown-unknown (opt-in: `ALUDA_WASM32_CHECK=1`, set by the `Wasm + app` job; skips with a printed reason elsewhere) — payload_image_builds_for_wasm32
- [x] AL-WEB-03 an image produced by patching the template is byte-identical to a compiler build of the same parameters — template_patching_equals_a_baked_build
- [x] AL-WEB-04 an ECDSA P-256 signature over the 54-byte commit message verifies against middleware's pinned-key path — p256_commit_signature_verifies
- [x] AL-WEB-07 the app reports a browser without Web Serial or JSPI as unsupported rather than as a failure — unsupported_browser_is_reported
- [x] AL-WEB-08 the template carries exactly one locatable parameter block, and patching moves nothing else — the_template_carries_one_locatable_parameter_block
- [x] AL-WEB-09 a patched image runs the parameters it was patched to — patched_image_runs_the_patched_parameters
- [x] AL-WEB-10 the in-page Deploy pane generates the payload it is about to sign — deploy_pane_generates_the_payload_in_page
- [x] AL-WEB-11 the written-out limit is bit-identical to `f64::clamp` where `clamp` is defined — held_is_bit_identical_to_clamp
- [x] AL-WEB-12 the Deploy pane reaches a remote node through the authenticated endpoint and reports its ABI and node id — web_remote_node_answers_through_the_endpoint
- [x] AL-WEB-13 a payload signed in the page uploads and starts on a remote node through the endpoint — web_signed_upload_starts_remotely
- [x] AL-WEB-15 the browser-to-endpoint round trip is measured and reported, with the clock's coarseness, before any rung verdict is claimed — web_endpoint_latency_is_measured
- [x] AL-WEB-16 an expired or absent OIDC session is reported as a sign-in to redo, never as an offline node — web_expired_session_reports_clearly
- [x] AL-WEB-17 a deploy key the endpoint's session allowlist does not carry is refused in the page, before the first frame — web_endpoint_allowlist_refuses_unlisted_keys
- [x] AL-WEB-18 the live telemetry trace is plotted beside the simulated one and judged against it on the §7.5 trajectory tolerances, with no simulated run reported as the absence of a verdict rather than a pass — web_live_trace_is_verdicted_against_the_simulation
- [x] AL-WEB-19 a simulated run that spans no time is not a baseline, so a one-sample live trace is never judged complete — a_run_spanning_no_time_is_not_a_live_baseline
- [x] AL-WEB-20 the operator the endpoint authenticated the page as is reported as endpoint-asserted, and an endpoint that disclosed none says so in words — web_endpoint_operator_is_reported_as_asserted
- [x] AL-WEB-21 starting a watch closes the previous endpoint session before opening the next, so no orphan holds a session's streams — closing_the_previous_session_is_what_start_does_first
- [x] AL-WEB-22 a publication the page could not stamp is counted and explained apart from a malformed one, so neither silences the other's reason — an_unstamped_publication_does_not_silence_a_malformed_one
- [x] AL-WEB-23 no second watch is offered while a session is open, and the pane says where the open one's controls are — only_one_watch_is_offered_while_a_session_is_open
- [x] AL-WEB-24 a sign-in awaiting the provider keeps the frame loop running, so a device grant's approval is not held until an unrelated input event — a_sign_in_in_flight_keeps_the_frame_loop_running
- [x] AL-WEB-25 the endpoint and the sign-in provider are named by the deployment serving the page (`config.json`), prefilled once and never over what the operator typed, with an address the page would not post a token to reported instead of prefilled — a_deployments_config_prefills_the_endpoint_and_issuer
- [x] AL-SIL-07 rung C3 asserts the interpreter it is defined over, so a build that resolved another backend fails rather than measuring something else — sil_runs_on_the_wasmi_interpreter
- [x] AL-PIL-01 rung C4 runs on the `wasm-micro` interpreter, asserted unconditionally with no cfg and no skip — pil_runs_on_the_micro_interpreter
- [x] AL-PIL-02 the payload equals the reference bit-identically per tick under `wasm-micro`, and its traces equal the pure simulator's — pil_tc1_payload_equals_reference
- [x] AL-PIL-03 TC-3 fails identically at rung C4, reproducing the §4.3 failure signature — pil_tc3_fails_identically
- [x] AL-PIL-04 rung C4 fuel is within the RL-019 per-call budget and reported in its own interpreter's units — pil_fuel_within_budget
- [x] AL-PIL-05 a measurement taken on one interpreter is not a verdict on a target whose firmware links the other — a_wasmi_measurement_cannot_be_claimed_for_a_micro_target
- [x] AL-PIL-06 a characteristic no run has measured is an unknown naming what would resolve it, never a pass and never derived from a clock rate — an_unmeasured_timing_row_is_an_unknown_that_names_what_is_missing
- [x] AL-PIL-07 an image over the target's store slot fails that row, with the limit beside it — an_image_over_the_targets_slot_fails_that_row
- [x] AL-PIL-08 a physical model's plant overlay withdraws the golden file as that run's baseline — a_plant_overlay_withdraws_the_golden_baseline
- [x] AL-PIL-09 every shipped physical model parses, cites the middleware file its numbers came from, and declares no unmeasured timing characteristic — every_shipped_physical_model_parses_and_cites_its_source
- [x] AL-PIL-10 a C4 run under a target's own linear-memory cap holds bit-identity and fits that target's heap, image and memory limits — pil_tc1_fits_the_rp2040_physical_model
- [x] AL-PIL-11 a C4 run against a wasmi target's model fails on the interpreter row rather than passing on the memory rows — a_c4_run_is_not_a_verdict_on_a_wasmi_target
- [x] AL-PIL-12 every shipped `micro` target gets a C4 verdict with its unknown rows named, without the test being edited per board — every_micro_target_gets_a_verdict_with_its_unknowns_named
- [x] AL-PIL-13 a bare PIL run judges only the targets its build's interpreter can speak for, and an interpreter no model names is an error rather than an empty pass — a_bare_run_judges_only_the_targets_this_build_speaks_for
- [x] AL-FLT-12 a fleet selection is an explicit, validated, ordered, duplicate-free node-id list, refused before any connection — a_fleet_selection_is_an_explicit_validated_node_list
- [x] AL-FLT-13 a fleet deploy is confirmed by its member count, and a mismatch touches no node — a_fleet_deploy_requires_a_confirmation_naming_the_member_count
- [x] AL-FLT-14 one member's failure does not stop the fleet or hide its reason, and a mixed run is not a pass — a_failing_member_does_not_stop_the_fleet_or_hide_its_reason
- [x] AL-FLT-15 the fleet record carries each member's own reported facts, with an absent digest staying absent and saying why — a_fleet_report_carries_each_members_own_evidence
- [x] AL-FLT-16 one deploy path serves a fleet: a member's `mwctl` argv differs from its neighbour's in exactly the node token — one_deploy_path_serves_a_fleet_differing_only_in_the_node_token
- [x] AL-FLT-17 a fleet deploy on a real mTLS mesh reaches a selection and the evidence comes back from the member, tagged per member — fleet_c6_deploys_to_a_selection_and_evidence_comes_back
- [x] AL-REQ-01 a duplicate element id is refused at insertion, not an overwrite — a_duplicate_element_id_is_refused_not_overwritten
- [x] AL-REQ-02 a relation naming an element the model does not hold is refused — a_relation_endpoint_must_exist
- [x] AL-REQ-03 a trace to a requirement nobody wrote is refused — a_trace_to_an_unknown_requirement_is_refused
- [x] AL-REQ-04 an unsatisfied or unverified requirement is a warning, not an error — unsatisfied_and_unverified_are_warnings_not_errors
- [x] AL-REQ-05 a parent requirement is covered by its children — a_parent_is_covered_by_its_children
- [x] AL-REQ-06 a trace from an element or requirement nobody defined is an error — a_trace_from_an_unknown_element_is_an_error
- [x] AL-REQ-07 findings are ordered errors first, then by code and subject, the same every run — findings_are_deterministically_ordered_errors_first
- [x] AL-REQ-08 a requirements document round-trips to the same text — a_document_round_trips_to_the_same_text
- [x] AL-REQ-09 a document path resolving outside the root is never opened — a_path_out_of_the_root_is_refused
- [x] AL-REQ-10 `aluda reqs` exits 0 on warnings, 1 on errors (or warnings with --strict), 2 on an unreadable document — exit_codes_follow_the_mbse_contract

## Proven upstream (middleware)

Requirements this repository depends on but cannot demonstrate, because
the code is middleware's. They carry no aluda test name on purpose: the
guard above checks only this repository's `crates/`, and a line pointing
at a test in another repository would look checked while checking
nothing. Each names the upstream test instead.

* AL-WEB-05 the browser's signing key is non-extractable and the key
  store refuses an extractable one → middleware `web/test/`,
  `web/src/trust/keyStore.ts` `storedKey` and `web/src/trust/crypto.ts`
  `createSigningKey`
* AL-WEB-06 a CSR built from the in-page key carries the compressed
  public point and a `tool-` CN → middleware `web/test/csr.test.ts`,
  against `tools/mwctl/src/csr.rs` as the reference encoder

What aluda *can* prove about its side of that boundary is AL-WEB-04
above: the 54-byte commit message built over an image this repository
produces, signed ECDSA P-256 as raw `r ‖ s`, is accepted by
`middleware::loader::trust::verify_signature` — the function the node
runs. The browser half (that a key generated with `extractable = false`
produces that signature and an in-memory device accepts the upload) is
middleware's vitest suite, because that is where the code is.

## Planned (Phase 2 — the fleet rung)

Not yet demonstrated. Each line names the test that will demonstrate it;
when that test exists and passes, the line moves into `## Requirements`
above as `- [x] AL-… — <test_name>`. Milestones are in `TODO.md`,
architecture and trust model in `docs/fleet-rung.md`.

M7's lines have moved up into `## Requirements` (`AL-FLT-01..11`), and
M8's into the same section (`AL-WEB-01..04`, `AL-WEB-07..11`). Two of
M8's seven planned lines changed shape as the work was done, and both
changes are recorded here rather than quietly applied.

The line now numbered AL-WEB-01 was planned as "payload *source*
generation runs without a filesystem or a subprocess". Source generation
turned out not to be what a browser needs — a page that can emit Rust
still cannot compile it — so the shipped line names image production,
which is what `aluda-payload-image` does. `docs/payload-image.md`
records the measurements that decided the design.

The planned test name under AL-WEB-03 was
`browser_payload_matches_native_build`. The shipped test is
`template_patching_equals_a_baked_build`: the same claim, named after
what it actually builds — the patched image and a compiler build of a
crate with those parameters in its source, both produced in the test and
compared byte for byte.

AL-WEB-05 and AL-WEB-06 moved to `## Proven upstream (middleware)`
above, because their code is middleware's.

### M9 — the browser to a remote node

No longer blocked on the transport decision: `docs/fleet-rung.md` §10 is
that design — a server-side terminating endpoint (`mw-wsgw`) that
authenticates a page by an OIDC bearer, maps it onto operator rights
under the same router ACL as a `tool-*` mTLS client, and **never signs
anything**, so the node still verifies against the key it pinned. The
alternatives (zenoh's own `ws` transport behind a proxy, the in-page
`mwctl` over the mesh, a store-and-forward queue) are rejected there
with their reasons.

With a design, these planned test names are no longer guesses. They are
aluda's side of that boundary; the endpoint itself is middleware's
subsystem and will carry its own tests there.

M9's first increment has moved `AL-WEB-12`, `AL-WEB-13`, `AL-WEB-15`,
`AL-WEB-16` and `AL-WEB-17` up into `## Requirements`, and added
`AL-WEB-18` there for the live trace and its verdict. Two of those lines
changed shape as the work was done and one cannot be built at all yet;
all three are recorded here rather than quietly applied:

AL-WEB-15 was planned as "round-trip latency **and tick staleness** are
measured". Tick staleness is a *closed-loop* statistic: it counts the
controller intervals a plant loop had to integrate with a held command
(`aluda_hil::plant::HilStats::stale_ticks`), and the page drives no plant
loop — the node's own payload closes the loop at its own cadence and the
page watches. So the shipped line measures the round trip and says so
with the browser clock's coarseness attached; staleness stays a C5/C6
figure. An honest browser staleness figure needs a closed loop through
the endpoint, and that run has not been made — no requirement is
reserved for it here, because reserving one would read as a rung already
planned when what exists is a measurement nobody has taken.

AL-WEB-17 was planned as "a key the endpoint's allowlist does not carry
is refused in the page, **before the socket**". It is refused before the
first *frame*, which is what is actually possible and what matters: the
allowlist arrives in the session's own `ready` envelope, so the page
cannot know it until the socket is open. Refusing earlier would mean
guessing at a deployment's configuration. The shipped check is therefore
"this session cannot carry a deploy, and here are the two gates that
could be withholding the key" (`middleware/docs/wsgw.md` §8).

AL-WEB-14 — the evidence record — **stays planned.** Its claim is that
the record names the endpoint and the *OIDC subject* as
transport-asserted, and the subject is still not what a page learns.
What it does learn, since middleware added the member, is an
endpoint-*asserted* operator: the verified address the endpoint's token
introspection reported and its `MW_WSGW_ALLOW` matched, carried in the
`ready` envelope beside the node id, the ABI and the two allowlists
(`middleware/web/src/mesh/wsgw.ts` `WsgwReady.operator`). A compromised
endpoint can write anything there and the node never learns it at all,
so it is one more transport assertion and not an attributable identity —
that stays the payload signing key the node pinned.

M9's second increment therefore plumbs that field through to the pane
and labels it (`AL-WEB-20` above) rather than writing a record around
it. The record itself is still not built, and the reason has moved: not
"the page has no field to write down" but "a record whose only identity
fields are transport assertions needs the C6 record's shape decided for
a caller that holds no certificate" — `aluda_hil::evidence` writes
`cn_asserted` with `authenticated_by_node: false` for exactly this, and
reusing it from a browser is the next increment's work, not a line to
tick here.

The three lines M9's second increment added for its own fixes
(`AL-WEB-21`, `AL-WEB-22`, `AL-WEB-23`) and the two for defects it found
in the first (`AL-WEB-19`, `AL-WEB-24`) were not planned at all: they are
what the increment's own tests caught — an orphaned endpoint session, a
count charged to the wrong end of the link, a second Watch that would
discard a judged trace, a baseline spanning no time, and a device grant
whose approval sat unread until an unrelated input event. They are
recorded here because a requirement that appears without a plan should
say where it came from.

* AL-WEB-14 the evidence record names the endpoint and the OIDC subject as transport-asserted, with the payload signing key as the attributable identity → planned test `web_evidence_names_the_endpoint_as_asserted`

### M10 — the PIL rung, and deployments to a fleet

M10's lines have moved up into `## Requirements`: `AL-PIL-01..12` for
rung C4 and the physical-model layer, `AL-FLT-12..17` for fleet
deployments, and `AL-SIL-07` for rung C3's mirror-image backend
assertion. A new area, **PIL**, joins SIL and HIL in the acceptance
spine.

None of these were planned here before the work, because M10 was a
*decision* rather than a specification: `TODO.md` offered a fleet view or
a PIL rung and asked for the choice to be made on evidence. The decision
and that evidence are `docs/fleet-rung.md` §12. What is recorded here is
what the shape of the requirements turned out to be, and the two places
it is narrower than the milestone's wording.

**`AL-PIL-06` exists because one characteristic could not be measured.**
The milestone's PIL direction asks for per-target *processor*
characteristics, and a physical model carries them: interpreter, heap
arena, linear-memory cap, image cap. The one that matters for a timing
verdict — nanoseconds per fuel unit — cannot come from a profile or a
datasheet, because a fuel unit is an interpreted instruction whose cost
depends on the chip, its flash wait states and the interpreter build. No
run of this payload on an RP2040 or an ESP32-C3 exists, so no shipped
model declares one, and `AL-PIL-06` is the requirement that this absence
is *reported as an unknown naming what would resolve it* rather than
filled with a number derived from a clock rate. An unknown row fails no
verdict and passes none.
`a_measured_characterisation_predicts_the_worst_call` tests the
arithmetic that will use the field once a board measurement exists, so
the increment that takes it does not have to invent the rule too.

**`AL-FLT-17` is one member, not a fleet, and says so.** The milestone's
fleet direction is a selection of nodes with evidence back from the
members, and `AL-FLT-12..16` demonstrate every multi-member behaviour —
the operator's order, the validated id list, the confirmed member count,
every member attempted after a failure, the conjunction verdict, the
per-member record — offline against the `FleetMember` seam. `AL-FLT-17`
is the docker-gated run that puts the *production* path through a real
`zenohd` and a real `mw-posix-node`, and the rig has one node:
`MeshRig` mints one node certificate and one ACL subject. So the line
claims what that rig can show (the path, the per-member evidence tag, the
roll-up, the node-confirmed digest) and no more. A second enrolled node
is the thing nobody can fake, and a two-node rig is recorded as the
residue in `TODO.md` rather than as a line ticked here.

**The fleet *listing* has no requirement line at all**, planned or
otherwise. Listing the enrolled nodes and the digest each runs needs a
middleware or deployment change (`docs/fleet-rung.md` §12.1 names both),
and a planned line would read as work scheduled here when what exists is
a dependency on another repository. It is in `TODO.md`'s backlog with its
unblocking items instead.
