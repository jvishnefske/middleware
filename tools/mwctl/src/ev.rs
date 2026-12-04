//! Observable events emitted by the imperative shell.
//!
//! The shell reports what it does as [`Ev`] values passed to a sink, a
//! `&mut dyn FnMut(Ev)` called synchronously, so output appears as it
//! happens and in order. The binary passes [`print`]; a test, a GUI or a
//! pipeline passes its own closure (one that forwards to a channel, say).

use crate::link::Event;
use crate::report::{format_event, is_sample_stream};

/// An observable event from the shell.
#[derive(Debug, Clone)]
pub enum Ev {
    /// A device publication or noise frame.
    Device(Event),
    /// An informational line (stderr on the console).
    Status(String),
    /// A result line (stdout on the console).
    Output(String),
}

/// The console sink: prints each event as mwctl always has.
pub fn print(ev: Ev) {
    match ev {
        Ev::Device(e) => print_device(&e),
        Ev::Status(s) => eprintln!("{s}"),
        Ev::Output(s) => println!("{s}"),
    }
}

/// A device event on stdout. Sample streams stay out of the default output
/// (`monitor --samples` shows them decoded).
pub fn print_device(e: &Event) {
    if !is_sample_stream(e) {
        println!("{}", format_event(e));
    }
}
