//! `mw-service`: write a [`Handler`](middleware::Handler), get a meshed,
//! traced, SPIFFE-authenticated gRPC service, with Kubernetes manifests
//! derived from the same code.
//!
//! ```no_run
//! use middleware::transport::{HandlerError, handler_fn};
//! use mw_service::Service;
//!
//! fn main() -> std::process::ExitCode {
//!     let echo = handler_fn(|req, out| {
//!         let dst = out.get_mut(..req.body.len()).ok_or(HandlerError::BufferTooSmall)?;
//!         dst.copy_from_slice(req.body);
//!         Ok(req.body.len())
//!     });
//!     match Service::builder("demo/echo")
//!         .serve("demo/echo", echo)
//!         .allow_callers(["spiffe://infra.local/ns/apps/sa/demo-caller"])
//!         .replicas(3)
//!         .build()
//!     {
//!         Ok(service) => service.main(),
//!         Err(e) => {
//!             eprintln!("{e}");
//!             std::process::ExitCode::FAILURE
//!         }
//!     }
//! }
//! ```
//!
//! # Modules
//!
//! * [`builder`] — [`Service::builder`] → [`ServiceBuilder`] (immutable by
//!   value) → [`Service`].
//! * [`spec`] — [`ServiceSpec`], the pure, serializable record of every
//!   declaration, and its validation; manifests render from it.
//! * [`config`] — [`Config::from_env`], the pure parser of the deployment
//!   environment (`MW_PORT`, `POD_NAMESPACE`, `MW_SERVICE_MAP`, ...).
//! * [`lifecycle`] — [`Lifecycle`], the pure start/serve/drain/stop state
//!   machine the runner drives.
//! * [`endpoints`] — [`StaticEndpoints`] (`MW_STATIC_ENDPOINTS`): fixed
//!   dial addresses and `:authority` for called kinds, for services running
//!   off cluster (a robot behind its local Envoy).
//! * [`ctx`] — [`ServiceHandler`] (async, with a blanket implementation for
//!   every plain `Handler`) and its per-request [`Ctx`]: caller metadata,
//!   this span's trace context, downstream clients that continue the trace
//!   ([`Downstream`]) and the declared publisher ([`ServicePublisher`]).
//! * [`run`] — the command line ([`Command`]), [`Service::main`],
//!   [`Service::run`], [`Service::run_with`] and
//!   [`Service::run_with_options`] ([`RunOptions`]): the runner itself
//!   (serving, drain, discovery of called kinds, node ids, telemetry,
//!   Zenoh).
//! * [`manifest`] — `--print-manifests`: the Kubernetes and Istio objects
//!   rendered from the spec ([`manifest::render`], [`ManifestOptions`]).
//! * [`zenoh_router`] — the Zenoh router (zenohd): per-service
//!   credentials, access-control rules derived from the specs, its config
//!   and Kubernetes manifests ([`render_router`]).
//! * [`error`] — [`ServiceError`].
//!
//! # Status
//!
//! 0.6: the API, the pure parts, the runner (serving, drain, OTLP
//! traces, `calls` discovery, node ids, the Zenoh session) and
//! `--print-manifests` are implemented; design.md "Mesh service runner
//! (`mw-service`)" tracks which requirement each phase closes.
//!
//! # Feature isolation
//!
//! This crate is host only: it depends on `middleware` with `grpc`,
//! `istio`, `dns-sd` and `zenoh`, and on tokio, tracing and OpenTelemetry.
//! The embedded builds of `middleware` never see it
//! (`scripts/check-features.sh`).
#![forbid(unsafe_code)]

pub mod builder;
pub mod config;
pub mod ctx;
pub mod endpoints;
pub mod error;
pub mod lifecycle;
pub mod manifest;
pub mod run;
pub mod spec;
pub mod stack;
pub mod zenoh_router;

pub use builder::{SampleHook, Served, Service, ServiceBuilder};
pub use config::{Config, ConfigError};
pub use ctx::{
    BoxedHandler, Ctx, Downstream, DownstreamClient, Links, PublishError, ServiceHandler,
    ServicePublisher, server_trace,
};
pub use endpoints::{StaticEndpoint, StaticEndpoints};
pub use error::ServiceError;
pub use lifecycle::{Action, Event, Lifecycle, Monotonic, Outcome};
pub use manifest::{ManifestError, ManifestOptions, PullPolicy, Route};
pub use run::{ArgsError, Command, Parsed, RunOptions};
pub use spec::{Mebibytes, MilliCpu, Resources, ServiceSpec, SpecError};
pub use stack::block_on_thread;
pub use zenoh_router::{RouterBundle, RouterError, RouterOptions, RouterPlan, render_router};
