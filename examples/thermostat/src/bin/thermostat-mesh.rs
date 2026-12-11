//! The thermostat as a mesh service: see `mw_example_thermostat::mesh`.
//!
//! `thermostat-mesh` serves; `thermostat-mesh --print-manifests` writes
//! its Kubernetes and Istio objects to stdout.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use middleware::codec::prost::Prost;
use mw_example_thermostat::mesh::service;

/// The one caller admitted. Edit it for your trust domain.
const OPERATOR: &str = "spiffe://cluster.local/ns/apps/sa/thermostat-operator";

fn main() -> ExitCode {
    match service(Prost, OPERATOR) {
        Ok(service) => service.main(),
        Err(e) => {
            eprintln!("thermostat-mesh: {e}");
            ExitCode::FAILURE
        }
    }
}
