//! Work that never blocks the UI thread: scenario runs and proofs.
//!
//! Native: each enqueue spawns one `std::thread` that does the jobs in
//! order, sending every [`Done`] over an `mpsc` channel and requesting a
//! repaint so the UI picks it up promptly; the UI drains the channel
//! non-blockingly each frame via [`Runner::poll`].
//!
//! wasm32: there are no threads, so the queue is pumped from the frame
//! loop instead: [`Runner::poll`] does **one job per frame**. A run is a
//! few milliseconds and the proofs of one component well under a second,
//! so finer-grained chunking would add machinery without observable
//! benefit; this choice is the documented wasm "chunking" strategy.

use std::sync::Arc;

use aluda_ir::system::{Case, System};
use aluda_model::Model;
use aluda_sil::component::run_component;
use aluda_sim::robot::run_scenario;
use aluda_sim::{Scenario, system};
use aluda_verify::Finding;

use crate::state::{ModelRun, RunResult};

#[cfg(not(target_arch = "wasm32"))]
pub use native::Runner;
#[cfg(target_arch = "wasm32")]
pub use wasm::Runner;

/// One piece of work.
#[derive(Debug, Clone)]
pub enum Job {
    /// A scenario of the reference robot, by its kernel.
    Robot(Scenario),
    /// A scenario of a model in equations.
    Run {
        /// The state of the model this is about ([`crate::state::AppState::revision`]).
        revision: u64,
        system: Arc<System>,
        case: Box<Case>,
        /// Also run the payload of every component that has one, and
        /// compare.
        payloads: bool,
    },
    /// The proofs about one component.
    Prove {
        revision: u64,
        system: Arc<System>,
        model: Arc<Model>,
        unit: usize,
    },
}

/// What came of a [`Job`].
pub enum Done {
    Robot(RunResult),
    Run(ModelRun),
    Proved {
        revision: u64,
        unit: usize,
        findings: Vec<Finding>,
        /// The solver that was there to ask.
        solver: Option<String>,
    },
}

fn work(job: &Job) -> Done {
    match job {
        Job::Robot(s) => {
            let (report, recorder) = run_scenario(s);
            Done::Robot(RunResult {
                name: s.name.clone(),
                report,
                recorder,
            })
        }
        Job::Run {
            revision,
            system,
            case,
            payloads,
        } => {
            let compare = |name: &String| {
                let run = run_component(system, case, name);
                let samples = run.map(|r| r.samples).map_err(|e| e.to_string());
                (name.clone(), samples)
            };
            let names: Vec<String> = system.sampled().map(|u| u.name.clone()).collect();
            Done::Run(ModelRun {
                revision: *revision,
                run: system::run(system, case),
                payloads: if *payloads {
                    names.iter().map(compare).collect()
                } else {
                    Vec::new()
                },
            })
        }
        Job::Prove {
            revision,
            system,
            model,
            unit,
        } => {
            let (findings, solver) = prove(system, model, *unit);
            Done::Proved {
                revision: *revision,
                unit: *unit,
                findings,
                solver,
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn prove(system: &System, model: &Model, unit: usize) -> (Vec<Finding>, Option<String>) {
    use aluda_verify::solver::{Program, Solve};
    /// How long the solver may think about one question.
    const PATIENCE: core::time::Duration = core::time::Duration::from_secs(10);
    let solver = Program::find(PATIENCE);
    let name = solver.as_ref().map(|s| s.name().to_owned());
    let solver = solver.as_ref().map(|s| s as &dyn Solve);
    let findings = aluda_verify::verify_unit(system, model, unit, solver);
    (findings, name)
}

/// A page cannot start a solver: sampling and interval bounds only.
#[cfg(target_arch = "wasm32")]
fn prove(system: &System, model: &Model, unit: usize) -> (Vec<Finding>, Option<String>) {
    (aluda_verify::verify_unit(system, model, unit, None), None)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::mpsc;

    use eframe::egui;

    use super::{Done, Job, work};

    /// Background-thread executor (see the module docs).
    pub struct Runner {
        tx: mpsc::Sender<Done>,
        rx: mpsc::Receiver<Done>,
        in_flight: usize,
    }

    impl Runner {
        /// Create an idle runner.
        #[must_use]
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                tx,
                rx,
                in_flight: 0,
            }
        }

        /// Do `jobs` on a background thread; results arrive via
        /// [`Self::poll`]. `ctx` is cloned into the thread so each finished
        /// job can request a repaint.
        pub fn enqueue(&mut self, jobs: Vec<Job>, ctx: &egui::Context) {
            self.in_flight += jobs.len();
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for job in &jobs {
                    if tx.send(work(job)).is_err() {
                        return; // UI gone; stop quietly.
                    }
                    ctx.request_repaint();
                }
            });
        }

        /// Drain everything that finished since the last call
        /// (non-blocking).
        pub fn poll(&mut self, _ctx: &egui::Context) -> Vec<Done> {
            let mut done = Vec::new();
            while let Ok(r) = self.rx.try_recv() {
                self.in_flight = self.in_flight.saturating_sub(1);
                done.push(r);
            }
            done
        }

        /// Number of enqueued jobs that have not finished yet.
        #[must_use]
        pub fn in_flight(&self) -> usize {
            self.in_flight
        }
    }

    impl Default for Runner {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::collections::VecDeque;

    use eframe::egui;

    use super::{Done, Job, work};

    /// Frame-pumped executor: one job per frame (module docs).
    #[derive(Default)]
    pub struct Runner {
        queue: VecDeque<Job>,
    }

    impl Runner {
        /// Create an idle runner.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Queue `jobs`; they are done one per frame from [`Self::poll`].
        pub fn enqueue(&mut self, jobs: Vec<Job>, ctx: &egui::Context) {
            self.queue.extend(jobs);
            ctx.request_repaint();
        }

        /// Do at most one queued job and return its result; requests a
        /// repaint while work remains so the frame loop keeps pumping.
        pub fn poll(&mut self, ctx: &egui::Context) -> Vec<Done> {
            let Some(job) = self.queue.pop_front() else {
                return Vec::new();
            };
            let done = work(&job);
            if !self.queue.is_empty() {
                ctx.request_repaint();
            }
            vec![done]
        }

        /// Number of jobs still queued.
        #[must_use]
        pub fn in_flight(&self) -> usize {
            self.queue.len()
        }
    }
}
