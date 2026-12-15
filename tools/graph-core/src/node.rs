//! The node interface. A node takes one JSON payload and returns zero or more
//! payloads for its successors.
//!
//! `process` returns a boxed future, so a node may await I/O (std adapters)
//! or be ready at once (pure nodes). A micro target polls each future once
//! with a no-op waker and rejects any node that is not ready.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::Pin;

use serde_json::Value;

use crate::Error;

/// The future a node returns. `Send` so that adapters on a multi-threaded
/// runtime can spawn graph runs; every built-in node satisfies it.
pub type NodeFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Value>, Error>> + Send + 'a>>;

/// One step of a graph: a payload in, zero or more payloads out.
///
/// Object safe on purpose: a graph holds its nodes as `Box<dyn Node>`
/// built by [`crate::Plugin`]s chosen at run time from graph JSON, so this
/// is the `dyn` facade `docs/trait-style.md` rule 7 allows, and `process`
/// returns a boxed [`NodeFuture`] rather than an `async fn` (rule 1). It
/// needs an allocator, which every graph target has.
pub trait Node: Send + Sync {
    /// Processes one `input` and returns the payloads for the node's
    /// successors, in order; an empty `Vec` drops the input.
    ///
    /// The future must be cancel safe only in the sense that dropping it
    /// leaves the node usable: an input it was processing is lost, not
    /// retried. A micro target polls it once and rejects a node that is
    /// not ready at once.
    ///
    /// # Errors
    ///
    /// [`Error`] when the input cannot be processed (a malformed payload,
    /// an adapter's I/O failure); the graph run reports it and stops.
    fn process<'a>(&'a self, input: Value) -> NodeFuture<'a>;
}
