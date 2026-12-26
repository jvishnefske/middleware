# Physical models

One file per target. The **generic model** is `models/robot.toml` — the
plant, the controller, their connection and the scenarios, independent of
where the code runs. A **physical model** here is the other half a
processor-in-the-loop run needs: what one real target is.

Every number in these files is a fact of the product's own firmware, and
each file cites where it was read from. Nothing here is estimated. The
one characteristic that cannot be read off a profile —
`ns_per_fuel_unit`, how long one interpreted instruction takes on that
processor — is **absent from every file**, because nobody has run this
payload on those boards. A PIL run reports that row as an unknown naming
what would give it, rather than deriving a number from a clock rate (a
fuel unit's cost depends on the chip, its flash wait states and the
interpreter build, not just the clock).

| file | interpreter | why that interpreter |
| --- | --- | --- |
| `posix-node.toml` | `wasmi` | `mw-posix-node` links it; the rung C3/C5/C6 target |
| `rp2350.toml` | `wasmi` | RP2350 has CAS atomics, so wasmi builds for it |
| `rp2040.toml` | `micro` | `thumbv6m-none-eabi` has no CAS atomics, which wasmi needs |
| `esp32c3.toml` | `micro` | `riscv32imc-unknown-none-elf`, same reason |

The `interpreter` field is what stops a rung claiming more than it
measured: a rung C3 run is on wasmi, so it cannot speak for an RP2040, and
a rung C4 run is on `micro`, so it cannot speak for an RP2350. The
`interpreter` row of a target verdict fails on that mismatch
(`aluda_rung::physical::judge_target`).

Schema (`aluda_rung::physical::parse_physical`):

| key | required | meaning |
| --- | --- | --- |
| `name` | yes | the target, spelled as the firmware profile spells it |
| `interpreter` | yes | `"wasmi"` or `"micro"` |
| `provenance` | yes | `"declared"` (then `source`) or `"measured"` (then `measured_on`) |
| `cpu_hz` | no | processor clock; reported, never judged on its own |
| `sram_bytes` | no | total on-chip SRAM, context for the heap figure |
| `payload_heap_bytes` | no | the heap arena the firmware gives the payload runtime |
| `max_memory_bytes` | no | the linear-memory cap the firmware enforces; a PIL run loads the image under it |
| `max_image_bytes` | no | the largest image the target's payload store accepts |
| `ns_per_fuel_unit` | no | nanoseconds per fuel unit, only from a run on the target |
| `[plant]` | no | a plant parameter overlay on the generic model |

A limit the file does not declare is reported `not applicable`, never a
pass. An overlay in `[plant]` withdraws `golden/robot.toml` as the
baseline for that run: the golden is the generic model's answer, and a
re-parameterised plant is a different question.
