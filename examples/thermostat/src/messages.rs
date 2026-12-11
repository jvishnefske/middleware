//! The application's messages.
//!
//! Each is one Rust struct that is a protobuf message with feature `prost`
//! and a serde type with feature `postcard`. The repository has no
//! `.proto` files and no code generation step: the `#[prost(...)]` tags
//! below are the schema. They are this proto3 file, which a peer in
//! another language compiles (`tests/app.rs` pins the bytes):
//!
//! ```proto
//! syntax = "proto3";
//! package thermostat.v1;
//!
//! message Reading  { uint32 millikelvin = 1; bool heating = 2; }
//! message SetPoint { uint32 millikelvin = 1; }
//! message Ack      { uint32 millikelvin = 1; uint64 revision = 2; }
//!
//! service Thermostat { rpc SetPoint(SetPoint) returns (Ack); }
//! ```
//!
//! The fields are scalars, so none of the messages owns heap memory; the
//! `prost` crate still links `alloc` (see the README, "Protobuf on a
//! microcontroller").

/// A temperature sample, published on [`READING`](crate::app::READING).
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "prost", derive(prost::Message))]
#[cfg_attr(not(feature = "prost"), derive(Debug, Default))]
#[cfg_attr(feature = "postcard", derive(serde::Serialize, serde::Deserialize))]
pub struct Reading {
    /// The measured temperature, in millikelvin.
    #[cfg_attr(feature = "prost", prost(uint32, tag = "1"))]
    pub millikelvin: u32,
    /// Whether the heater is on: the reading is below the set point.
    #[cfg_attr(feature = "prost", prost(bool, tag = "2"))]
    pub heating: bool,
}

/// The request on [`SET_POINT`](crate::app::SET_POINT): a new target.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "prost", derive(prost::Message))]
#[cfg_attr(not(feature = "prost"), derive(Debug, Default))]
#[cfg_attr(feature = "postcard", derive(serde::Serialize, serde::Deserialize))]
pub struct SetPoint {
    /// The target temperature, in millikelvin.
    #[cfg_attr(feature = "prost", prost(uint32, tag = "1"))]
    pub millikelvin: u32,
}

/// The response to a [`SetPoint`].
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "prost", derive(prost::Message))]
#[cfg_attr(not(feature = "prost"), derive(Debug, Default))]
#[cfg_attr(feature = "postcard", derive(serde::Serialize, serde::Deserialize))]
pub struct Ack {
    /// The set point now in force, in millikelvin.
    #[cfg_attr(feature = "prost", prost(uint32, tag = "1"))]
    pub millikelvin: u32,
    /// The store revision of the write that persisted it.
    #[cfg_attr(feature = "prost", prost(uint64, tag = "2"))]
    pub revision: u64,
}
