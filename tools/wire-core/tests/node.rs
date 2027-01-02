//! One program as a payload between channels of numbers
//! ([`wire_core::wasm::compile_node`]). The reference is
//! [`Program::eval`]: in the device runtime the payload must publish the
//! same bits, on every tick.

use middleware::Key;
use middleware::loader::binding::{Binding, Target};
use middleware::loader::trust::Version;
use middleware::wasm_abi;
use wasm_host::{AbiError, Compiled, Device, Limits, Payload, Pull};
use wire_core::real::{Helpers, Op, Program};
use wire_core::wasm::{Node, NodeError, Port, compile_node};

#[derive(Default)]
struct Bench {
    published: Vec<(String, Vec<u8>)>,
    logs: Vec<String>,
}

impl Device for Bench {
    fn log(&mut self, line: &str) {
        self.logs.push(line.to_string());
    }
    fn publish(&mut self, key: Key<'_>, data: &[u8]) -> Result<(), AbiError> {
        self.published.push((key.as_str().to_string(), data.into()));
        Ok(())
    }
    fn now_ms(&mut self) -> u32 {
        0
    }
    fn gpio_output(&mut self, _pin: u8) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }
    fn gpio_input(&mut self, _pin: u8, _pull: Pull) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }
    fn gpio_write(&mut self, _pin: u8, _high: bool) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }
    fn gpio_read(&mut self, _pin: u8) -> Result<bool, AbiError> {
        Err(AbiError::Unsupported)
    }
    fn adc_read(&mut self, _pin: u8) -> Result<u16, AbiError> {
        Err(AbiError::Unsupported)
    }
}

fn port(name: &str, len: u32) -> Port {
    Port {
        name: name.to_string(),
        len,
    }
}

/// Inputs `a` (2 numbers) and `b` (1), a state that swaps with another,
/// and one of every operation.
fn node() -> Node {
    let program = Program {
        ops: vec![
            Op::State(0),
            Op::State(1),
            Op::State(2),
            Op::State(3),
            Op::State(4),
            Op::Const(0.0),
            Op::Add(0, 1),
            Op::Sub(6, 2),
            Op::Mul(7, 3),
            Op::Div(8, 1),
            Op::Min(9, 4),
            Op::Max(9, 2),
            Op::Neg(10),
            Op::Abs(12),
            Op::Sqrt(13),
            Op::Floor(11),
            Op::Sin(0, 5),
            Op::Atan2(1, 2),
            Op::Tanh(7),
            Op::Lt(0, 1),
            Op::Le(1, 2),
            Op::And(19, 20),
            Op::Eq(15, 5),
            Op::Select(21, 14, 16),
            Op::Select(22, 17, 18),
            Op::Add(4, 23),
        ],
        // Each state takes what came of the other.
        stores: vec![(3, 25), (4, 3)],
        outputs: vec![9, 15, 23, 24, 3, 4],
        init: vec![0.0, 0.0, 0.0, 0.25, -1.5],
        faults: None,
    };
    Node {
        name: "bench".to_string(),
        period_ms: 20,
        inputs: vec![port("a", 2), port("b", 1)],
        output: Some(port("out", 6)),
        program,
    }
}

/// One update of the reference: the outputs, and the words after it.
fn step(p: &Program, words: &mut [f64]) -> Vec<f64> {
    let v = p.eval(&|_| 0, &[], words, &Helpers::new());
    for &(word, value) in &p.stores {
        words[word as usize] = v[value as usize];
    }
    p.outputs.iter().map(|&o| v[o as usize]).collect()
}

fn load(node: &Node) -> Payload<Bench> {
    let wasm = compile_node(node).expect("compiles");
    let compiled = Compiled::new(&wasm, Limits::default()).expect("loads");
    let mut binding = Binding::new([0; 32], Version(1));
    let ports = node.inputs.iter().chain(&node.output);
    let keys: Vec<(&str, String)> = ports
        .map(|p| (p.name.as_str(), format!("bench/{}", p.name)))
        .collect();
    for (channel, key) in &keys {
        let key = Key::new(key).expect("a key");
        binding.bind(channel, Target::Key(key)).expect("binds");
    }
    Payload::instantiate_bound(compiled, Bench::default(), Some(&binding)).expect("starts")
}

fn bytes(numbers: &[f64]) -> Vec<u8> {
    numbers.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn deliver(p: &mut Payload<Bench>, channel: &str, message: &[u8]) {
    let key = format!("bench/{channel}");
    let taken = p.deliver(Key::new(&key).expect("a key"), message);
    assert_eq!(taken, Ok(true));
}

/// Moves the clock on one period and takes what was published.
fn tick(p: &mut Payload<Bench>, n: u32) -> Vec<(String, Vec<u8>)> {
    p.tick(20 * n).expect("ticks");
    std::mem::take(&mut p.device().published)
}

#[test]
fn a_node_publishes_what_its_program_computes() {
    let node = node();
    let mut p = load(&node);
    let mut words = node.program.init.clone();
    let mut seed = 7u64;
    for n in 1..=500 {
        for (channel, at) in [("a", 0..2), ("b", 2..3)] {
            for word in &mut words[at.clone()] {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                *word = (seed >> 40) as f64 / 2e6 - 4.0;
            }
            deliver(&mut p, channel, &bytes(&words[at]));
        }
        let want = bytes(&step(&node.program, &mut words));
        assert_eq!(
            tick(&mut p, n),
            [("bench/out".to_string(), want)],
            "tick {n}"
        );
    }
}

#[test]
fn a_node_waits_for_every_input_and_ignores_what_does_not_fit() {
    let node = node();
    let mut p = load(&node);
    assert!(tick(&mut p, 1).is_empty());
    deliver(&mut p, "a", &bytes(&[1.0, 2.0]));
    assert!(tick(&mut p, 2).is_empty());
    for odd in [&[][..], &[0; 7], &bytes(&[1.0, 2.0])] {
        deliver(&mut p, "b", odd);
        assert!(tick(&mut p, 3).is_empty());
    }
    let warned = |p: &mut Payload<Bench>| {
        let odd = p
            .device()
            .logs
            .iter()
            .filter(|l| l.contains("wrong length"));
        odd.count()
    };
    assert_eq!(warned(&mut p), 1);
    deliver(&mut p, "b", &bytes(&[3.0]));
    assert_eq!(tick(&mut p, 4).len(), 1);
    // The last values hold, and a message that does not fit changes none.
    deliver(&mut p, "a", &[0xff; 24]);
    let mut words = [1.0, 2.0, 3.0, 0.25, -1.5];
    step(&node.program, &mut words);
    let outputs = step(&node.program, &mut words);
    assert_eq!(tick(&mut p, 5)[0].1, bytes(&outputs));
}

#[test]
fn a_node_without_inputs_or_outputs_still_runs() {
    let mut source = node();
    source.inputs = Vec::new();
    assert_eq!(tick(&mut load(&source), 1).len(), 1);
    let mut sink = node();
    sink.output = None;
    sink.program.outputs = Vec::new();
    let mut p = load(&sink);
    deliver(&mut p, "a", &bytes(&[1.0, 2.0]));
    deliver(&mut p, "b", &bytes(&[1.0]));
    assert!(tick(&mut p, 1).is_empty());
    assert!(p.device().logs.is_empty());
}

#[test]
fn what_a_payload_cannot_be_is_refused() {
    let refused = |change: &dyn Fn(&mut Node)| {
        let mut n = node();
        change(&mut n);
        compile_node(&n).expect_err("refused")
    };
    let inputs = |n: usize| {
        move |node: &mut Node| {
            node.program.init.resize(n + 8, 0.0);
            node.inputs = (0..n).map(|i| port(&format!("i{i}"), 1)).collect();
        }
    };
    assert_eq!(refused(&inputs(9)), NodeError::TooManyChannels);
    let mut most = node();
    inputs(8)(&mut most);
    assert!(compile_node(&most).is_ok());

    let shortest = wasm_abi::MIN_TICK_MS as u32;
    assert_eq!(refused(&|n| n.period_ms = shortest - 1), NodeError::Period);
    assert_eq!(refused(&|n| n.period_ms = 3_600_001), NodeError::Period);
    for name in ["", "A", "a b", "out", "é", &"x".repeat(25)] {
        let bad = refused(&|n| n.inputs[1].name = name.to_string());
        assert_eq!(bad, NodeError::ChannelName(name.to_string()));
        assert!(bad.to_string().contains("cannot name a channel"));
    }
    let long = refused(&|n| {
        n.program.init.resize(80, 0.0);
        n.inputs[0].len = 65;
    });
    assert_eq!(long.to_string(), "channel `a` has more than 64 numbers");

    let reason = |change: &dyn Fn(&mut Node)| match refused(change) {
        NodeError::Program(why) => why,
        other => panic!("{other:?}"),
    };
    assert!(reason(&|n| n.inputs[0].len = 5).contains("fewer words"));
    assert!(reason(&|n| n.program.ops[0] = Op::Chan(0)).contains("channels"));
    assert!(reason(&|n| n.program.ops[0] = Op::State(5)).contains("a word"));
    assert!(reason(&|n| n.program.stores[0].0 = 5).contains("a word"));
    assert!(reason(&|n| n.program.outputs.truncate(5)).contains("do not fill"));
    assert!(reason(&|n| n.program.outputs[0] = 19).contains("not a number"));
    assert!(reason(&|n| n.program.stores[0].1 = 99).contains("not a number"));
}
