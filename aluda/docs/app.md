# The app: from nothing to a node

`aluda-app` runs as a desktop program (`cargo run -p aluda-app`, or with a
model file as its argument) and as a web page (`trunk serve` in
`crates/aluda-app`). The model file is all there is: every control edits
it, and `aluda` on the command line reads the same file.

| step | where | what it does |
|---|---|---|
| make | **New Model** on the hub, then **Add controller**, **Add plant**, **Add source** over the diagram | each block starts with equations that run |
| edit | the diagram, **Block**, **Scenarios** | see below |
| validate | **Validate** | runs every scenario, compares each payload with its simulation bit for bit, and proves or breaks every promise |
| simulate | **Scenarios**, and the **Scope** | runs one scenario, all of them or a sweep, and plots them by unit |
| deploy | **Deploy** | builds the payload of one block and sends it signed, by USB from the page or through the mesh endpoint |

## Editing

* In the diagram, drag a block to move it. Drag an output onto an input to
  connect them, or click one and then the other. Right-click an input to
  disconnect it. Scroll to move, Ctrl+scroll to zoom.
* **Block** holds everything about the chosen one: ports with unit, range
  and safe value, what feeds each input, parameters with the range they may
  be tuned in, the equations, and what it relies on and promises. The
  functions of the language are under **Insert**, with their help.
* Problems show in the block that has them while you type, and as a red
  mark in the diagram. **Issues** has all of them with their places.
* Renaming a block, a port or a parameter renames it in the connections,
  the equations, the conditions, the scenarios and the sweeps.
* Undo and Redo go over every edit, also those made in the text.

An edit changes the value it is about and nothing around it: the layout,
the order and the comments of the file stay. So a model can be edited here
and by hand in turns. A block that was moved gets `at = [x, y]`, which
means nothing to the model. State machines and sweeps are edited in the
text (**View > Advanced: Code Preview**).

## What opens the way to a deploy

**Build payload** is there only while the model, as it is now, holds:
every scenario met its checks, every payload gave the bits of its
simulation, and no proof found values that break a promise. Any edit
closes it until the model is validated again. Promises that are not
settled are counted and shown, and do not close it; see
[verification.md](verification.md) for what each answer means and
[deploying.md](deploying.md) for what is sent and what was tested.

**In a web page there is no SMT solver.** Validation there uses sampling
and interval bounds, which settle fewer promises: for
`models/speed_control.toml`, 7 of 10, where the desktop app and `aluda
verify` settle all 10 with Z3 or cvc5 installed.
