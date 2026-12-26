//! Scenario execution that never blocks the UI thread.
//!
//! Native: each enqueue spawns one `std::thread` that runs the scenarios in
//! order, sending every finished [`RunResult`] over an `mpsc` channel and
//! requesting a repaint so the UI picks it up promptly; the UI drains the
//! channel non-blockingly each frame via [`SimRunner::poll`].
//!
//! wasm32: there are no threads, so the queue is pumped from the frame
//! loop instead — [`SimRunner::poll`] runs **one scenario per frame**. A
//! single `run_scenario` call is a few milliseconds (15,001 plant steps of
//! a 3-state RK4), well under a frame budget, so finer-grained chunking
//! would add machinery without observable benefit; this choice is the
//! documented wasm "chunking" strategy.

use aluda_sim::Scenario;
use aluda_sim::robot::run_scenario;
use eframe::egui;

use crate::state::RunResult;

#[cfg(not(target_arch = "wasm32"))]
pub use native::SimRunner;
#[cfg(target_arch = "wasm32")]
pub use wasm::SimRunner;

fn run_one(s: &Scenario) -> RunResult {
    let (report, recorder) = run_scenario(s);
    RunResult {
        name: s.name.clone(),
        report,
        recorder,
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::mpsc;

    use super::{RunResult, Scenario, egui, run_one};

    /// Background-thread scenario executor (see the module docs).
    pub struct SimRunner {
        tx: mpsc::Sender<RunResult>,
        rx: mpsc::Receiver<RunResult>,
        in_flight: usize,
    }

    impl SimRunner {
        /// Create an idle runner.
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                tx,
                rx,
                in_flight: 0,
            }
        }

        /// Run `scenarios` on a background thread; results arrive via
        /// [`Self::poll`]. `ctx` is cloned into the thread so each finished
        /// run can request a repaint.
        pub fn enqueue(&mut self, scenarios: Vec<Scenario>, ctx: &egui::Context) {
            self.in_flight += scenarios.len();
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for s in &scenarios {
                    if tx.send(run_one(s)).is_err() {
                        return; // UI gone; stop quietly.
                    }
                    ctx.request_repaint();
                }
            });
        }

        /// Drain all results that finished since the last call (non-blocking).
        pub fn poll(&mut self, _ctx: &egui::Context) -> Vec<RunResult> {
            let mut done = Vec::new();
            while let Ok(r) = self.rx.try_recv() {
                self.in_flight = self.in_flight.saturating_sub(1);
                done.push(r);
            }
            done
        }

        /// Number of enqueued scenarios that have not finished yet.
        pub fn in_flight(&self) -> usize {
            self.in_flight
        }
    }

    impl Default for SimRunner {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::collections::VecDeque;

    use super::{RunResult, Scenario, egui, run_one};

    /// Frame-pumped scenario executor: one scenario per frame (module docs).
    #[derive(Default)]
    pub struct SimRunner {
        queue: VecDeque<Scenario>,
    }

    impl SimRunner {
        /// Create an idle runner.
        pub fn new() -> Self {
            Self::default()
        }

        /// Queue `scenarios`; they run one per frame from [`Self::poll`].
        pub fn enqueue(&mut self, scenarios: Vec<Scenario>, ctx: &egui::Context) {
            self.queue.extend(scenarios);
            ctx.request_repaint();
        }

        /// Run at most one queued scenario and return its result; requests
        /// a repaint while work remains so the frame loop keeps pumping.
        pub fn poll(&mut self, ctx: &egui::Context) -> Vec<RunResult> {
            let Some(s) = self.queue.pop_front() else {
                return Vec::new();
            };
            let result = run_one(&s);
            if !self.queue.is_empty() {
                ctx.request_repaint();
            }
            vec![result]
        }

        /// Number of scenarios still queued.
        pub fn in_flight(&self) -> usize {
            self.queue.len()
        }
    }
}
