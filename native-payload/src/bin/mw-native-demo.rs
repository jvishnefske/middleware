//! The demo native payload: what a first `mwctl native install` runs, and
//! what the node's tests run as a real child.
//!
//! It publishes a count on `app/native-demo/count` every 200 ms, answers
//! `app/native-demo/echo` with the request's bytes and
//! `app/native-demo/node` with the node id, republishes whatever it is
//! sent on `app/native-demo/in` to `app/native-demo/out`, and ends when
//! the node closes the link.
#![forbid(unsafe_code)]

use std::time::Duration;

use middleware::transport::{HandlerError, handler_fn};

fn main() {
    let (outbound, mut inbound) = mw_native_payload::stdio();
    eprintln!(
        "mw-native-demo up on node {}",
        mw_native_payload::node_id().unwrap_or_else(|| "?".to_owned())
    );
    let ticker = outbound.clone();
    std::thread::spawn(move || {
        let mut count = 0u32;
        while ticker
            .publish("app/native-demo/count", count.to_string().as_bytes())
            .is_ok()
        {
            count += 1;
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let echo = outbound.clone();
    mw_native_payload::serve(
        &mut inbound,
        &outbound,
        handler_fn(|req, response| {
            let answer = match req.key.as_str() {
                "app/native-demo/echo" => req.body.to_vec(),
                "app/native-demo/node" => mw_native_payload::node_id()
                    .unwrap_or_default()
                    .into_bytes(),
                _ => return Err(HandlerError::NotFound),
            };
            response
                .get_mut(..answer.len())
                .ok_or(HandlerError::BufferTooSmall)?
                .copy_from_slice(&answer);
            Ok(answer.len())
        }),
        |key, body| {
            if key == "app/native-demo/in" {
                let _ = echo.publish("app/native-demo/out", body);
            }
        },
    );
    eprintln!("mw-native-demo: link closed, ending");
}
