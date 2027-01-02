//! Edits of a model file (`aluda_edit`) in any order, with any names and
//! texts, on any file.
//!
//! The input is a file and a list of edits, separated by a line `%%`. An
//! edit is a line: a letter, then its arguments separated by `|`. A file
//! that is empty stands for one of the example models.
//!
//! Oracles: an edit that is refused changes nothing; what an edit leaves
//! is TOML, reads back as the view the editor has, and edits on from there
//! in the same way; and an edit never panics.
#![no_main]
#![forbid(unsafe_code)]

use aluda_edit::{Contract, Editor, ParamView, PortView, Refused, Side, Starter, block_at};
use libfuzzer_sys::fuzz_target;

const SPEED: &str = include_str!("../../models/speed_control.toml");

fuzz_target!(|data: &[u8]| {
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    let (file, edits) = text.split_once("\n%%\n").unwrap_or(("", text));
    let file = if file.trim().is_empty() { SPEED } else { file };
    let Ok(mut editor) = Editor::open(file) else {
        return;
    };
    for line in edits.lines().take(10) {
        let before = editor.text();
        let made = apply(&mut editor, line);
        let after = editor.text();
        if made.is_err() {
            // Lists may have been written out as tables to look in them.
            assert_eq!(
                Editor::open(&before).map(|e| e.view()).ok(),
                Some(editor.view()),
                "a refused edit changed the model"
            );
        }
        let again = Editor::open(&after);
        let again = again.unwrap_or_else(|e| panic!("{line}: {e}\n{after}"));
        assert_eq!(again.view(), editor.view(), "{line}\n{after}");
        assert_eq!(again.text(), after);
        let _ = block_at(&after, line.len() * 37 % after.len().max(1));
        editor = again;
    }
});

fn apply(e: &mut Editor, line: &str) -> Result<(), Refused> {
    let mut words = line.split('|');
    let what = words.next().unwrap_or_default();
    let mut word = || words.next().unwrap_or_default();
    let (a, b, c) = (word(), word(), word());
    let number = |s: &str| s.parse::<f64>().ok();
    let side = if c.len() % 2 == 0 {
        Side::Input
    } else {
        Side::Output
    };
    match what {
        "add" => {
            let starter = match a {
                "plant" => Starter::Plant,
                "source" => Starter::Source,
                _ => Starter::Controller,
            };
            e.add_block(starter, number(b).zip(number(c)));
        }
        "drop" => e.remove_block(a)?,
        "name" => e.rename_block(a, b)?,
        "model" => e.set_model_name(a),
        "kind" => e.set_kind(a, b)?,
        "place" => e.place(a, (number(b).unwrap_or(0.0), number(c).unwrap_or(0.0)))?,
        "every" => e.set_sample_ms(a, b.parse().ok())?,
        "eq" => e.set_equations(a, &b.replace('~', "\n"))?,
        "req" => e.set_contract(a, Contract::Requires, &lines(b))?,
        "ens" => e.set_contract(a, Contract::Ensures, &lines(b))?,
        "inv" => e.set_contract(a, Contract::Invariants, &lines(b))?,
        "fn" => e.set_functions(&lines(a)),
        "port" => drop(e.add_port(a, side)?),
        "noport" => e.remove_port(a, side, b)?,
        "portname" => {
            let side = if e
                .view()
                .block(a)
                .is_some_and(|v| v.inputs.iter().any(|p| p.name == b))
            {
                Side::Input
            } else {
                Side::Output
            };
            e.rename_port(a, side, b, c)?;
        }
        "setport" => {
            let port = PortView {
                name: b.to_owned(),
                unit: c.to_owned(),
                range: number(c).map(|v| (v, v + 1.0)),
                safe: number(c),
                condition: c.is_empty(),
            };
            e.set_port(a, side, &port)?;
        }
        "param" => drop(e.add_param(a)?),
        "noparam" => e.remove_param(a, b)?,
        "paramname" => e.rename_param(a, b, c)?,
        "setparam" => {
            let param = ParamView {
                name: b.to_owned(),
                value: number(c).unwrap_or(1.0),
                unit: c.to_owned(),
                range: number(c).map(|v| (v, v)),
            };
            e.set_param(a, &param)?;
        }
        "wire" => e.connect(a, b)?,
        "unwire" => e.disconnect(a),
        "case" => drop(e.add_scenario()),
        "nocase" => e.remove_scenario(a)?,
        "casename" => e.rename_scenario(a, b)?,
        "for" => e.set_duration(a, number(b).unwrap_or(1.0))?,
        "set" => e.set_input(a, b, number(c))?,
        "with" => e.set_override(a, b, number(c))?,
        "expect" => e.set_expect(a, &lines(b))?,
        _ => {}
    }
    Ok(())
}

fn lines(text: &str) -> Vec<&str> {
    text.split('~').filter(|l| !l.is_empty()).collect()
}
