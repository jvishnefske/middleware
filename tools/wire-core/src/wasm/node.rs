//! One [`Program`] as a payload of its own, between channels of `f64`.
//!
//! The payload of [`super::compile`] reads and writes a board's pins; this
//! one reads and writes *messages*. It declares its channels in an
//! `mw.channels` section (ABI 8), so a binding record says where they
//! lead. A message is the channel's numbers, little-endian `f64`, one after
//! the other.
//!
//! * `init` opens every channel, logs a line for one that is refused and
//!   sets the tick to the period.
//! * `on_message` copies a message of the right length into the state words
//!   of its channel. One of another length is ignored, and the first such
//!   message is logged.
//! * `tick` does nothing until every input channel has delivered once.
//!   Then it runs the program on the words as they are and publishes the
//!   outputs: what arrives between two ticks is held, and a tick without
//!   news uses the last values.
//!
//! The arithmetic is the program's own, operation for operation
//! ([`Program::eval`]), so a host that evaluates the program on the same
//! messages computes the same bits.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{
    CALL, Code, DATA_BASE, DROP, ELSE, END, F64, F64_CONST, Frame, I32, I32_CONST, I32_EQ, I32_EQZ,
    I32_LE_S, I32_LT_S, I32_OR, SELECT, T_LOG, T_ONE, T_SIN, T_TANH, T_THREE, T_TICK, T_TWO,
    T_VOID, TYPES, helper_body, locals_header, name, section, sleb, uleb,
};
use crate::real::{Op, Program, Val, atan2_program, sin_program, tanh_program};

/// A channel of numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    /// `a-z`, `0-9` and `_`, at most 24.
    pub name: String,
    /// How many numbers a message holds.
    pub len: u32,
}

/// What to compile.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// What the payload calls itself in its log lines.
    pub name: String,
    pub period_ms: u32,
    /// The input channels. Their numbers are state words 0, 1, 2 and so
    /// on of the program, in this order.
    pub inputs: Vec<Port>,
    /// The channel of the program's outputs, in order; `None` when it has
    /// none.
    pub output: Option<Port>,
    pub program: Program,
}

/// Why a node cannot be a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeError {
    /// More channels than a payload may declare.
    TooManyChannels,
    /// A name a channel cannot have, or the same one twice.
    ChannelName(String),
    /// A message of this channel would not fit one delivery.
    TooLong(String),
    /// The period is shorter than a runtime ticks, or more than an hour.
    Period,
    /// The program does not fit the channels: it reads, stores or gives
    /// something that is not there.
    Program(&'static str),
}

impl core::fmt::Display for NodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooManyChannels => {
                write!(
                    f,
                    "a payload has at most {MAX_INPUTS} input channels and {MAX_CHANNELS} in all"
                )
            }
            Self::ChannelName(n) => write!(
                f,
                "`{n}` cannot name a channel: use a-z, 0-9 and _, at most {MAX_NAME}, each once"
            ),
            Self::TooLong(n) => {
                write!(f, "channel `{n}` has more than {} numbers", MAX_MESSAGE / 8)
            }
            Self::Period => write!(
                f,
                "a node ticks at a period from {MIN_TICK_MS} ms to an hour"
            ),
            Self::Program(why) => write!(f, "the program does not fit: {why}"),
        }
    }
}

impl core::error::Error for NodeError {}

// The limits of `mw.channels` and of one delivery
// (`middleware::wasm_abi`, which this crate meets in its tests).
const MIN_TICK_MS: u32 = 10;
const MAX_CHANNELS: usize = 16;
/// Inputs a firmware subscribes to (`MAX_SUBSCRIPTIONS`).
const MAX_INPUTS: usize = 8;
const MAX_NAME: usize = 24;
/// Longest message taken, bytes.
const MAX_MESSAGE: u32 = 512;
/// Where a delivery is put, and where a message is built.
const INBOX: i32 = 0x8000;
const INBOX_LEN: i32 = 0x4000;
const OUTBOX: i32 = 0xc000;

const F64_LOAD: u8 = 0x2b;
const F64_STORE: u8 = 0x39;
/// `log2` of the alignment promised: none, a delivery can be anywhere.
const UNALIGNED: u32 = 0;
/// The type of `on_message`: three numbers in, nothing out.
const T_MESSAGE: u32 = TYPES.len() as u32;

// Imports, in order.
const LOG: u32 = 0;
const SET_TICK: u32 = 1;
const CHANNEL_OPEN: u32 = 2;
const CHANNEL_PUBLISH: u32 = 3;
const IMPORTS: [(&str, u32); 4] = [
    ("log", T_LOG),
    ("set_tick", T_ONE),
    ("channel_open", T_TWO),
    ("channel_publish", T_THREE),
];
// Functions after them.
const INIT: u32 = 4;
const TICK: u32 = 5;
const ALLOC: u32 = 6;
const ON_MESSAGE: u32 = 7;
/// The first helper the program needs, if any.
const HELPERS: u32 = 8;

// Globals: what has arrived, whether a bad message was logged, a handle
// per channel (the output's last), then the state words.
const ARRIVED: u32 = 0;
const WARNED: u32 = 1;
const HANDLES: u32 = 2;

/// Compiles a node.
///
/// # Errors
///
/// A [`NodeError`] when the node is outside what a payload can be.
pub fn compile_node(node: &Node) -> Result<Vec<u8>, NodeError> {
    check(node)?;
    let ports: Vec<&Port> = node.inputs.iter().chain(&node.output).collect();
    let mut data: Vec<u8> = Vec::new();
    let mut text = |text: &str| {
        let at = DATA_BASE + data.len() as u32;
        data.extend_from_slice(text.as_bytes());
        (at as i32, text.len() as i32)
    };
    let names: Vec<(i32, i32)> = ports.iter().map(|p| text(&p.name)).collect();
    let refused = text(&format!("{}: a channel was refused", node.name));
    let odd = text(&format!(
        "{}: a message of the wrong length was ignored",
        node.name
    ));

    let mut bodies = alloc::vec![
        (T_VOID, init_body(node, &names, refused)),
        (T_TICK, tick_body(node)),
        (T_ONE, alloc_body()),
        (T_MESSAGE, message_body(node, odd)),
    ];
    let p = &node.program;
    if p.uses_sin() {
        bodies.push((T_SIN, helper_body(&sin_program(), 2)));
    }
    if p.uses_atan2() {
        bodies.push((T_SIN, helper_body(&atan2_program(), 2)));
    }
    if p.uses_tanh() {
        bodies.push((T_TANH, helper_body(&tanh_program(), 1)));
    }

    let mut module: Vec<u8> = alloc::vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    channels_section(&mut module, node);
    types_section(&mut module);
    imports_section(&mut module);
    let mut s = Vec::new();
    uleb(&mut s, bodies.len() as u32);
    for (ty, _) in &bodies {
        uleb(&mut s, *ty);
    }
    section(&mut module, 3, &s);
    // Memory: one page, fixed.
    section(&mut module, 5, &[0x01, 0x01, 0x01, 0x01]);
    globals_section(&mut module, ports.len(), &node.program.init);
    exports_section(&mut module);
    let mut s = Vec::new();
    uleb(&mut s, bodies.len() as u32);
    for (_, body) in &bodies {
        uleb(&mut s, body.len() as u32);
        s.extend_from_slice(body);
    }
    section(&mut module, 10, &s);
    let mut s = alloc::vec![0x01, 0x00, I32_CONST];
    sleb(&mut s, i64::from(DATA_BASE));
    s.push(END);
    uleb(&mut s, data.len() as u32);
    s.extend_from_slice(&data);
    section(&mut module, 11, &s);
    Ok(module)
}

fn check(node: &Node) -> Result<(), NodeError> {
    let ports: Vec<&Port> = node.inputs.iter().chain(&node.output).collect();
    if ports.len() > MAX_CHANNELS || node.inputs.len() > MAX_INPUTS {
        return Err(NodeError::TooManyChannels);
    }
    if !(MIN_TICK_MS..=3_600_000).contains(&node.period_ms) {
        return Err(NodeError::Period);
    }
    for (i, p) in ports.iter().enumerate() {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
        let taken = ports[..i].iter().any(|q| q.name == p.name);
        if taken || !(1..=MAX_NAME).contains(&p.name.len()) || !p.name.bytes().all(plain) {
            return Err(NodeError::ChannelName(p.name.clone()));
        }
        if p.len > MAX_MESSAGE / 8 {
            return Err(NodeError::TooLong(p.name.clone()));
        }
    }
    let p = &node.program;
    let words = p.init.len() as u32;
    let uses = |f: fn(&Op) -> bool| p.ops.iter().any(f);
    if node.inputs.iter().map(|i| i.len).sum::<u32>() > words {
        return Err(NodeError::Program("fewer words than the inputs need"));
    }
    if uses(|op| matches!(op, Op::Chan(_) | Op::Arg(_))) {
        return Err(NodeError::Program("it reads a wiring's channels"));
    }
    let read = |op: &Op| matches!(op, Op::State(k) if *k >= words);
    if p.ops.iter().any(read) || p.stores.iter().any(|(k, _)| *k >= words) {
        return Err(NodeError::Program("it uses a word it does not have"));
    }
    if node.output.as_ref().map_or(0, |o| o.len as usize) != p.outputs.len() {
        return Err(NodeError::Program("its outputs do not fill the channel"));
    }
    let ops = &p.ops;
    let condition = |v: &Val| ops.get(*v as usize).is_none_or(|op| op.is_condition());
    if p.outputs.iter().any(condition) || p.stores.iter().any(|(_, v)| condition(v)) {
        return Err(NodeError::Program("a result is not a number"));
    }
    Ok(())
}

impl Code {
    fn memory(&mut self, op: u8, offset: u32) -> &mut Self {
        self.0.push(op);
        uleb(&mut self.0, UNALIGNED);
        uleb(&mut self.0, offset);
        self
    }

    fn say(&mut self, (at, len): (i32, i32)) -> &mut Self {
        self.constant(at).constant(len).index(CALL, LOG)
    }
}

fn first_word(node: &Node) -> u32 {
    HANDLES + (node.inputs.len() + usize::from(node.output.is_some())) as u32
}

fn init_body(node: &Node, names: &[(i32, i32)], refused: (i32, i32)) -> Vec<u8> {
    let mut c = Code(Vec::new());
    uleb(&mut c.0, 0);
    for (handle, &(at, len)) in (HANDLES..).zip(names) {
        c.constant(at).constant(len).index(CALL, CHANNEL_OPEN);
        c.set(handle);
        c.get(handle).constant(0).op(I32_LT_S).when();
        c.say(refused).op(END);
    }
    c.constant(node.period_ms as i32)
        .index(CALL, SET_TICK)
        .op(DROP)
        .op(END);
    c.0
}

/// `tick(now_ms)`.
fn tick_body(node: &Node) -> Vec<u8> {
    let p = &node.program;
    let locals = p.locals();
    let atan2_fn = HELPERS + u32::from(p.uses_sin());
    let mut c = Code(Vec::new());
    locals_header(&mut c.0, &[(locals.conditions, I32), (locals.reals, F64)]);
    let frame = Frame {
        program: p,
        locals: &locals,
        channels: &[],
        state: first_word(node),
        // Local 0 is the argument.
        bases: [1, 1 + locals.conditions],
        sin_fn: HELPERS,
        atan2_fn,
        tanh_fn: atan2_fn + u32::from(p.uses_atan2()),
    };
    c.get(ARRIVED).constant(all(node)).op(I32_EQ).when();
    frame.compute(&mut c);
    for (k, &v) in p.outputs.iter().enumerate() {
        c.constant(OUTBOX);
        frame.operand(&mut c, v);
        c.memory(F64_STORE, 8 * k as u32);
    }
    // Every new word is computed before any is written: a value kept on
    // the stack may still read an old one.
    for &(_, v) in &p.stores {
        frame.operand(&mut c, v);
    }
    for &(word, _) in p.stores.iter().rev() {
        c.set(first_word(node) + word);
    }
    if let Some(out) = &node.output {
        c.get(HANDLES + node.inputs.len() as u32)
            .constant(OUTBOX)
            .constant(8 * out.len as i32)
            .index(CALL, CHANNEL_PUBLISH)
            .op(DROP);
    }
    c.op(END).op(END);
    c.0
}

/// One bit per input channel.
fn all(node: &Node) -> i32 {
    (1i32 << node.inputs.len()) - 1
}

/// `mw_alloc(len) -> ptr`: the one inbox, or 0 for what it cannot hold.
fn alloc_body() -> Vec<u8> {
    let mut c = Code(Vec::new());
    uleb(&mut c.0, 0);
    c.constant(INBOX)
        .constant(0)
        .local(0)
        .constant(INBOX_LEN)
        .op(I32_LE_S)
        .op(SELECT)
        .op(END);
    c.0
}

/// `on_message(slot, ptr, len)`.
fn message_body(node: &Node, odd: (i32, i32)) -> Vec<u8> {
    let (slot, ptr, len) = (0, 1, 2);
    let mut c = Code(Vec::new());
    uleb(&mut c.0, 0);
    let mut word = first_word(node);
    for (i, port) in node.inputs.iter().enumerate() {
        c.local(slot).get(HANDLES + i as u32).op(I32_EQ).when();
        c.local(len).constant(8 * port.len as i32).op(I32_EQ).when();
        for k in 0..port.len {
            c.local(ptr).memory(F64_LOAD, 8 * k).set(word + k);
        }
        c.get(ARRIVED).constant(1 << i).op(I32_OR).set(ARRIVED);
        c.op(ELSE).get(WARNED).op(I32_EQZ).when();
        c.say(odd).constant(1).set(WARNED);
        c.op(END).op(END).op(END);
        word += port.len;
    }
    c.op(END);
    c.0
}

/// The `mw.channels` section: every channel required and of plain bytes.
fn channels_section(module: &mut Vec<u8>, node: &Node) {
    let mut s = Vec::new();
    name(&mut s, "mw.channels");
    let count = node.inputs.len() + usize::from(node.output.is_some());
    s.extend_from_slice(&[1, count as u8]);
    let inputs = node.inputs.iter().map(|p| (p, 0u8));
    for (port, direction) in inputs.chain(node.output.iter().map(|p| (p, 1))) {
        s.push(port.name.len() as u8);
        s.extend_from_slice(port.name.as_bytes());
        // Direction, kind (bytes), sensor (any), formats, channels.
        s.extend_from_slice(&[direction, 0, 0xff, 0, 0]);
        s.extend_from_slice(&0u32.to_le_bytes());
        s.extend_from_slice(&u32::MAX.to_le_bytes());
        // Flags: required.
        s.push(1);
    }
    section(module, 0, &s);
}

fn types_section(module: &mut Vec<u8>) {
    let mut s = Vec::new();
    uleb(&mut s, TYPES.len() as u32 + 1);
    let message: (&[u8], &[u8]) = (&[I32, I32, I32], &[]);
    for (params, results) in TYPES.into_iter().chain([message]) {
        s.push(0x60);
        uleb(&mut s, params.len() as u32);
        s.extend_from_slice(params);
        uleb(&mut s, results.len() as u32);
        s.extend_from_slice(results);
    }
    section(module, 1, &s);
}

fn imports_section(module: &mut Vec<u8>) {
    let mut s = Vec::new();
    uleb(&mut s, IMPORTS.len() as u32);
    for (import, ty) in IMPORTS {
        name(&mut s, "mw");
        name(&mut s, import);
        s.push(0x00);
        uleb(&mut s, ty);
    }
    section(module, 2, &s);
}

fn globals_section(module: &mut Vec<u8>, channels: usize, words: &[f64]) {
    let mut s = Vec::new();
    let integers = HANDLES as usize + channels;
    uleb(&mut s, (integers + words.len()) as u32);
    for i in 0..integers {
        // A handle is -1 until its channel is open.
        let start = if i < HANDLES as usize { 0 } else { -1 };
        s.extend_from_slice(&[I32, 0x01, I32_CONST]);
        sleb(&mut s, start);
        s.push(END);
    }
    for w in words {
        s.extend_from_slice(&[F64, 0x01, F64_CONST]);
        s.extend_from_slice(&w.to_le_bytes());
        s.push(END);
    }
    section(module, 6, &s);
}

fn exports_section(module: &mut Vec<u8>) {
    let functions = [
        ("init", INIT),
        ("tick", TICK),
        ("mw_alloc", ALLOC),
        ("on_message", ON_MESSAGE),
    ];
    let mut s = Vec::new();
    uleb(&mut s, 1 + functions.len() as u32);
    name(&mut s, "memory");
    s.extend_from_slice(&[0x02, 0x00]);
    for (export, index) in functions {
        name(&mut s, export);
        s.push(0x00);
        uleb(&mut s, index);
    }
    section(module, 7, &s);
}
