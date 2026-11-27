// Entry point: loads protocol-wasm, builds the six tabs (Start, Flash,
// Device, Editor, Blocks, Wire) and the shared serial-port bar, and opens
// the last-shown tab, or Start on a first visit. mwctl (the command-line
// tool compiled for WASI) is fetched in the background for the Wire tab.

import "./style.css";
import { FIRMWARE_BASE, fetchManifest } from "./flash/manifest";
import type { BoardId } from "./onboarding/boards";
import { Mwctl } from "./mwctl/host";
import mwctlUrl from "./pkg/mwctl.wasm?url";
import { loadProtocol } from "./protocol/wasm";
import { PortManager, describePort, webSerialProblem } from "./serial/ports";
import { type App, type PayloadHandoff, type TabId, initialTab } from "./ui/app";
import { blocksPage } from "./ui/blocksPage";
import { devicePage } from "./ui/devicePage";
import { errorText, h } from "./ui/dom";
import { editorPage } from "./ui/editorPage";
import { flashPage } from "./ui/flashPage";
import { startPage } from "./ui/startPage";
import { wirePage } from "./ui/wirePage";

async function main() {
  const root = document.getElementById("app");
  if (!root) return;
  let proto;
  try {
    proto = await loadProtocol();
  } catch (e) {
    root.append(h("p", { class: "note" }, `Could not load protocol-wasm: ${errorText(e)}. Run npm run build:wasm.`));
    return;
  }

  const serialProblem = webSerialProblem(window);
  const ports = new PortManager(() => navigator.serial.requestPort());
  const offerListeners: ((p: PayloadHandoff) => void)[] = [];
  const tryListeners: ((id: string) => void)[] = [];
  const boardListeners: ((id: BoardId) => void)[] = [];
  const infoListeners: ((i: import("./protocol/wasm").DeviceInfo | null) => void)[] = [];
  const connectedListeners: ((b: import("./ui/app").ConnectedBoard | null) => void)[] = [];
  const plantListeners: ((p: import("./model/plant").PlantModel) => void)[] = [];
  let lastPlant: import("./model/plant").PlantModel | null = null;
  const usePlantListeners: ((p: import("./model/plant").PlantModel) => void)[] = [];
  const tabs: Record<TabId, HTMLButtonElement> = {} as Record<TabId, HTMLButtonElement>;
  const pages: Record<TabId, HTMLElement> = {} as Record<TabId, HTMLElement>;

  const app: App = {
    proto,
    ports,
    serialProblem,
    showTab(id) {
      for (const k of Object.keys(pages) as TabId[]) {
        pages[k].hidden = k !== id;
        tabs[k].setAttribute("aria-selected", String(k === id));
      }
      try {
        localStorage.setItem("tab", id);
      } catch {
        /* storage unavailable */
      }
    },
    offerPayload: (p) => offerListeners.forEach((f) => f(p)),
    onPayloadOffered: (f) => offerListeners.push(f),
    tryExample(id) {
      app.showTab("blocks");
      tryListeners.forEach((f) => f(id));
    },
    onTryExample: (f) => tryListeners.push(f),
    chooseBoard: (id) => boardListeners.forEach((f) => f(id)),
    onBoardChosen: (f) => boardListeners.push(f),
    reportDeviceInfo: (i) => infoListeners.forEach((f) => f(i)),
    onDeviceInfo: (f) => infoListeners.push(f),
    reportBoard: (b) => connectedListeners.forEach((f) => f(b)),
    onBoard: (f) => connectedListeners.push(f),
    reportPlant(p) {
      lastPlant = p;
      plantListeners.forEach((f) => f(p));
    },
    onPlant(f) {
      plantListeners.push(f);
      if (lastPlant) f(lastPlant);
    },
    usePlant(p) {
      app.showTab("blocks");
      usePlantListeners.forEach((f) => f(p));
    },
    onUsePlant: (f) => usePlantListeners.push(f),
  };

  // One fetch of firmware/manifest.json for the Start (Pico UF2s) and Flash (ESP images) tabs.
  const manifest = fetchManifest(FIRMWARE_BASE);
  pages.start = startPage(app, manifest);
  pages.flash = flashPage(app, manifest);
  pages.device = devicePage(app);
  pages.editor = editorPage(app);
  pages.blocks = blocksPage(app);
  pages.wire = wirePage(app, Mwctl.load(mwctlUrl));

  const nav = h("nav", { role: "tablist" });
  for (const [id, label] of [
    ["start", "Start"],
    ["flash", "Flash"],
    ["device", "Device"],
    ["editor", "Editor"],
    ["blocks", "Blocks"],
    ["wire", "Wire"],
  ] as [TabId, string][]) {
    tabs[id] = h("button", { role: "tab", id: `tab-${id}`, "aria-controls": `page-${id}`, onclick: () => app.showTab(id) }, label);
    pages[id].id = `page-${id}`;
    pages[id].setAttribute("role", "tabpanel");
    pages[id].setAttribute("aria-labelledby", `tab-${id}`);
    nav.append(tabs[id]);
  }

  const portLabel = h("span", { class: "muted" }, "No port selected");
  const chooseBtn = h("button", { disabled: serialProblem !== null }, "Choose port");
  chooseBtn.addEventListener("click", () => ports.choose().catch(() => {}));
  ports.onChange(() => {
    const p = ports.current;
    portLabel.textContent = p
      ? `${describePort(p.getInfo())}${ports.currentOwner ? ` (in use by ${ports.currentOwner})` : ""}`
      : "No port selected";
  });

  root.append(
    h(
      "header",
      {},
      h("h1", {}, "Middleware"),
      nav,
      h("div", { class: "portbar" }, "Serial port: ", portLabel, " ", chooseBtn),
    ),
    serialProblem ? h("p", { class: "note warn" }, serialProblem, " Flashing and the device console are disabled; the editors and simulator still work.") : "",
    pages.start,
    pages.flash,
    pages.device,
    pages.editor,
    pages.blocks,
    pages.wire,
  );

  let saved: string | null = null;
  try {
    saved = localStorage.getItem("tab");
  } catch {
    /* storage unavailable */
  }
  app.showTab(initialTab(saved));
}

void main();
