//! The Istio wiring (feature `mesh`): an `mw-service` declaration.
//!
//! In the mesh the runner owns the listener and the serve loop, so the
//! application hands it the [`Thermostat`] handler instead of calling
//! [`run`](crate::app::run). The runner serves it as gRPC on h2c behind
//! the pod's Istio sidecar, which terminates mutual TLS and reports the
//! caller's SPIFFE ID; the handler sees it as `RequestMeta::principal`.
//! The same declaration renders the Deployment, Service,
//! AuthorizationPolicy and the rest (`thermostat-mesh --print-manifests`).
//!
//! What this wiring does not do: publish readings. The runner gives a
//! handler a publisher only while it answers a request
//! (`Ctx::publisher`), so a periodic report needs a task of the
//! application's own with its own Zenoh session.

use middleware::codec::Codec;
use middleware::kv::table::KvTable;
use mw_service::{Service, SpecError};

use crate::app::{SET_POINT, Thermostat};
use crate::messages::{Ack, SetPoint};

/// The pod's store: in RAM, so each replica has its own set point and
/// loses it on restart. One replica is declared for that reason.
pub type Store = KvTable<1, 32, 4>;

/// The thermostat as a mesh service named `thermostat`, taking set points
/// from `operator` (a SPIFFE ID) and nobody else: the sidecar's
/// AuthorizationPolicy and the runner admit only that caller, and the
/// handler checks the principal again.
pub fn service<C>(codec: C, operator: &'static str) -> Result<Service, SpecError>
where
    C: Codec<SetPoint> + Codec<Ack> + Send + 'static,
{
    let app = Thermostat::new(codec, Store::new()).with_operator(operator);
    Service::builder("thermostat")
        .serve(SET_POINT.as_str(), app)
        .allow_callers([operator])
        .build()
}
