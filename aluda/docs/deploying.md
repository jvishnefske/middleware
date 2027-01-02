# Putting a component on a node

A component with a `sample_ms` and `equations` can run on a node that runs
middleware payloads. Nothing is rewritten for it and no compiler runs: the
step that the simulator interprets is written out as WebAssembly,
operation for operation.

```sh
aluda sim    models/speed_control.toml --sil       # simulate, and compare the payload
aluda verify models/speed_control.toml             # prove what can be proved
aluda build  models/speed_control.toml -o out      # out/controller/{payload.wasm,binding.bin,manifest.json}
aluda deploy models/speed_control.toml --component controller --port /dev/ttyUSB1
```

## What has to hold first

`aluda deploy <model>` stops before it touches the node unless

1. every scenario of the model meets its `expect` and keeps its contracts,
2. the payload, in the device runtime on this machine, gives the same bits
   as the simulation at every sample of every scenario, and
3. no proof attempt finds values that break the model.

What `aluda verify` leaves open is printed and does not stop the deploy:
an open question is not a fault, and you decide. See
[verification.md](verification.md) for what each answer means.

Signing is `mwctl`'s, as for the reference robot: the signer it is
configured with, or `--key` or `--pkcs11` for one deploy. Over a cable an
unclaimed board is claimed with that key. Over the mesh the node has to be
claimed already. The deploy succeeds when the node reports that it runs,
with the digest of the image that was sent.

## Channels and keys

A component sends all its outputs in one message, in port order, as
little-endian `f64`; a condition is 1 or 0. So a message is one consistent
sample, and everything that reads a component reads the same message.

| channel | key | holds |
|---|---|---|
| `out` | `app/<model>/<component>` | every output of this component |
| one per component it reads, by its name | `app/<model>/<that component>` | every output of that component |
| one per input that nothing is connected to, by its name | `app/<model>/<component>/<input>` | one number |

The keys are under `app/`, the part that a node's gateway passes between
its own link and the mesh, so two components of a model on two nodes find
each other. The gateway has to be told which keys to bring down
(`MW_GATEWAY_DOWNLINK`). `manifest.json` lists every channel, its key and
what each number is. Whatever plays the part of the model's plant, a
driver or a gateway, has to send the plant's message in that layout.

A payload has at most 8 input channels and 64 numbers in a message, and
its `sample_ms` is at least 10; a model outside that is refused with the
reason.

## Timing

* Nothing is published until every input channel has delivered once.
* Then the component runs once per `sample_ms` on the node's own clock. It
  uses the last message of each channel. Messages in between are dropped.
* An input that stops arriving is **not** detected: its last value holds.
  If that matters, send a counter with the values, and let the component
  compare it with a state that remembers the last one.
* The simulation samples every component on the same clock with no delay.
  On nodes, messages take time and clocks drift, and neither the proofs
  nor the bit comparison cover that.

## What was tested, and where

The whole path, signed upload included, is tested against a real
`mw-posix-node` over a pseudo-terminal, and every operation and function
in the device runtime. It has not been run on a microcontroller board or
over a real cable for a model's component. The closed loop in real time
against a node (`aluda deploy` without a model) exists for the reference
robot only.
