//! The payload image, without a compiler: locate and rewrite the
//! parameter block of a prebuilt template image, and encode the binding
//! record that goes with it.
//!
//! This crate is the whole of payload production that a browser can run.
//! It is `no_std`, it has no filesystem and no process API available to
//! it at all, and it is the *only* code path that turns a parameter set
//! into deployable bytes — the native build driver
//! (`aluda-codegen-wasm`) calls the same [`patch`] as the in-page Deploy
//! pane, which is why a browser-made image and a natively-made one are
//! the same bytes rather than merely similar ones (AL-WEB-01, AL-WEB-03).
//!
//! # Why a template plus a patch, and not a compiler
//!
//! `aluda_lower::payload_gen` emits a `no_std` crate that links
//! `aluda-robot-core` — the same controller the simulator runs, which is
//! what makes rung C3 bit-identity hold by construction — and
//! `aluda-codegen-wasm` turns it into `payload.wasm` with `cargo` and
//! `rustc`. Neither runs in a page. Of the three ways out, only this one
//! survives measurement (`docs/payload-image.md` records the numbers):
//!
//! * emitting wasm straight from the IR would mean re-implementing the
//!   six `libm` kernels the controller calls (`sqrt`, `atan2`, `sin`,
//!   `cos`, `tanh`, `fabs`) bit-for-bit in hand-written wasm, which is
//!   precisely the equality C3 exists to prove and would make the
//!   payload and the reference two independent implementations again;
//! * rewriting the parameter *constants* of a built image cannot work:
//!   the optimizer folds derived values (`-wmax`, four sites) and for
//!   `kw = 1.0` deletes the multiply outright, so two of the three
//!   reference images are not byte-substitutions of each other;
//! * so the generated payload keeps its parameters in a contiguous
//!   56-byte block of image **data**, read once behind an optimization
//!   barrier, and producing an image is writing 56 bytes.
//!
//! # The contract with the generated image
//!
//! [`TEMPLATE_PARAMS`] is a parameter set of seven deliberately ugly,
//! distinct, non-special values. An image built from it carries their
//! bit patterns, little-endian, in [`PARAM_NAMES`] order, contiguously,
//! exactly once — and [`locate`] refuses the image if it does not, so a
//! toolchain change that breaks the layout is a loud failure and never a
//! silently wrong controller.

#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use core::fmt;

use aluda_robot_core::CtrlParams;
use middleware::Key;
use middleware::loader::binding::{Binding, Target};
use middleware::loader::sha256::ImageHash;
use middleware::loader::trust::Version;

/// The seven [`CtrlParams`] fields, in the order the image lays them out.
///
/// This order is the parameter block's wire format: the generator emits
/// the values in it, and [`patch`] writes them back in it.
pub const PARAM_NAMES: [&str; 7] = ["r", "track", "kv", "kw", "vmax", "wmax", "rho_gate"];

/// Length of the parameter block in bytes: seven `f64`s, little-endian.
pub const PARAM_BLOCK_LEN: usize = 8 * PARAM_NAMES.len();

/// Name of the template parameter set, and of the directory a native
/// build leaves it in.
pub const TEMPLATE_SET_NAME: &str = "template";

/// The parameter set the template image is compiled with.
///
/// Every value is deliberately ugly: distinct from the others, not a
/// power of two, not `0.0` or `1.0`, and not reachable by halving or
/// negating another. Two properties follow, and both are load-bearing:
/// the optimizer gets no special-case opportunity that a real parameter
/// set would not get, and the 56-byte block occurs exactly once in the
/// built image, so [`locate`] cannot be fooled by a coincidence.
/// Written as each value's shortest round-trip decimal, so the literal
/// and the `f64` it denotes are the same thing — a longer literal would
/// name the same bits while implying precision an `f64` has not got, and
/// clippy's `excessive_precision` says so.
pub const TEMPLATE_PARAMS: CtrlParams = CtrlParams {
    r: 0.0713579246813579,
    track: 0.3178291567341289,
    kv: 0.8213567891234567,
    kw: 3.1172839456712347,
    vmax: 0.5731928456123789,
    wmax: 12.317829345671234,
    rho_gate: 0.05173829456712345,
};

/// Version stamped into every emitted binding record.
pub const BINDING_VERSION: Version = Version(1);

/// The channel names and the middleware keys the standard binding maps
/// them to (used by the native build driver's `binding.bin`, by the
/// in-page Deploy pane, and by `mwctl bind` on real hardware).
pub const CHANNEL_KEYS: [(&str, &str); 3] = [
    ("pose", "robot/pose"),
    ("goal", "robot/goal"),
    ("wheels", "robot/wheels"),
];

/// Why an image could not be produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The template image does not carry the parameter block at all.
    /// Either the bytes are not an aluda template image, or the
    /// toolchain folded the block away despite the barrier.
    BlockMissing,
    /// The parameter block occurs more than once, so which one the
    /// controller reads is not decidable from the bytes.
    BlockAmbiguous {
        /// How many occurrences were found.
        found: usize,
    },
    /// A channel key or binding entry was rejected by middleware.
    Binding(&'static str),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::BlockMissing => write!(
                f,
                "this is not an aluda payload template: its {PARAM_BLOCK_LEN}-byte \
                 parameter block is absent (rebuild the template with \
                 `aluda build --template`)"
            ),
            ImageError::BlockAmbiguous { found } => write!(
                f,
                "the template's {PARAM_BLOCK_LEN}-byte parameter block occurs \
                 {found} times, so patching it is ambiguous"
            ),
            ImageError::Binding(msg) => write!(f, "binding encode: {msg}"),
        }
    }
}

impl core::error::Error for ImageError {}

/// The seven fields of `p` in [`PARAM_NAMES`] order.
#[must_use]
pub fn param_values(p: &CtrlParams) -> [f64; 7] {
    [p.r, p.track, p.kv, p.kw, p.vmax, p.wmax, p.rho_gate]
}

/// A [`CtrlParams`] from seven values in [`PARAM_NAMES`] order.
#[must_use]
pub fn params_from_values(v: [f64; 7]) -> CtrlParams {
    CtrlParams {
        r: v[0],
        track: v[1],
        kv: v[2],
        kw: v[3],
        vmax: v[4],
        wmax: v[5],
        rho_gate: v[6],
    }
}

/// The parameter block of `p`: seven little-endian `f64` bit patterns in
/// [`PARAM_NAMES`] order — the exact bytes a built image carries, and the
/// exact bytes [`patch`] writes.
#[must_use]
pub fn param_block(p: &CtrlParams) -> [u8; PARAM_BLOCK_LEN] {
    let mut out = [0u8; PARAM_BLOCK_LEN];
    for (slot, v) in out.chunks_exact_mut(8).zip(param_values(p)) {
        slot.copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// The parameter set recorded in `block`.
#[must_use]
pub fn params_from_block(block: &[u8; PARAM_BLOCK_LEN]) -> CtrlParams {
    let mut v = [0.0f64; 7];
    for (out, chunk) in v.iter_mut().zip(block.chunks_exact(8)) {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        *out = f64::from_le_bytes(bytes);
    }
    params_from_values(v)
}

/// Where `params`' block sits in `image`, if it sits there exactly once.
///
/// # Errors
///
/// [`ImageError::BlockMissing`] when the block is absent and
/// [`ImageError::BlockAmbiguous`] when it occurs more than once. Both are
/// refusals rather than guesses: an image whose parameter block cannot be
/// identified must not be deployed.
pub fn locate_params(image: &[u8], params: &CtrlParams) -> Result<usize, ImageError> {
    let needle = param_block(params);
    let mut found = None;
    let mut count = 0usize;
    for (i, window) in image.windows(PARAM_BLOCK_LEN).enumerate() {
        if window == needle {
            count += 1;
            if found.is_none() {
                found = Some(i);
            }
        }
    }
    match (found, count) {
        (Some(at), 1) => Ok(at),
        (Some(_), found) => Err(ImageError::BlockAmbiguous { found }),
        (None, _) => Err(ImageError::BlockMissing),
    }
}

/// Where the template's parameter block sits in `template`.
///
/// # Errors
///
/// See [`locate_params`].
pub fn locate(template: &[u8]) -> Result<usize, ImageError> {
    locate_params(template, &TEMPLATE_PARAMS)
}

/// The deployable image for `params`: `template` with its parameter block
/// rewritten. Every other byte is copied through unchanged.
///
/// This is the single definition of "the image for this parameter set",
/// used by the native build driver and by the browser alike.
///
/// # Errors
///
/// See [`locate_params`].
pub fn patch(template: &[u8], params: &CtrlParams) -> Result<Vec<u8>, ImageError> {
    let at = locate(template)?;
    let mut out = template.to_vec();
    out[at..at + PARAM_BLOCK_LEN].copy_from_slice(&param_block(params));
    Ok(out)
}

/// The parameter set an image was patched to, read back out of it.
///
/// Takes the offset [`locate`] found in the *template*, because a patched
/// image no longer carries the sentinel block to search for.
#[must_use]
pub fn params_at(image: &[u8], at: usize) -> Option<CtrlParams> {
    let bytes = image.get(at..at + PARAM_BLOCK_LEN)?;
    let mut block = [0u8; PARAM_BLOCK_LEN];
    block.copy_from_slice(bytes);
    Some(params_from_block(&block))
}

/// SHA-256 of an image, as the loader computes it.
#[must_use]
pub fn image_sha256(image: &[u8]) -> [u8; 32] {
    ImageHash::digest(image)
}

/// The standard binding record for an image with digest `sha`, mapping
/// [`CHANNEL_KEYS`] onto the given key prefix-free keys.
///
/// The same bytes serve the in-process `wasm_host::Payload::instantiate_bound`
/// and `mwctl bind` on real hardware.
///
/// # Errors
///
/// [`ImageError::Binding`] if a key is not a valid middleware key or the
/// record does not fit — unreachable for the fixed three-entry binding,
/// and reported rather than panicked because this crate denies panics.
pub fn binding_bytes(sha: [u8; 32], channel_keys: &[(&str, &str)]) -> Result<Vec<u8>, ImageError> {
    let mut b = Binding::new(sha, BINDING_VERSION);
    for (channel, key) in channel_keys {
        let key = Key::new(key).map_err(|_| ImageError::Binding("not a valid middleware key"))?;
        b.bind(channel, Target::Key(key))
            .map_err(|_| ImageError::Binding("channel could not be bound"))?;
    }
    let mut buf = [0u8; 512];
    let n = b
        .encode(&mut buf)
        .ok_or(ImageError::Binding("record does not fit"))?;
    Ok(buf[..n].to_vec())
}

/// The standard local binding record ([`CHANNEL_KEYS`] verbatim).
///
/// # Errors
///
/// See [`binding_bytes`].
pub fn standard_binding(sha: [u8; 32]) -> Result<Vec<u8>, ImageError> {
    binding_bytes(sha, &CHANNEL_KEYS)
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "tests assert success; a failure should abort the test"
)]
mod tests {
    use super::*;

    /// A stand-in template: the sentinel block surrounded by other bytes.
    fn fake_template() -> Vec<u8> {
        let mut v = alloc::vec![0xAAu8; 40];
        v.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
        v.extend_from_slice(&[0xBBu8; 24]);
        v
    }

    #[test]
    fn param_block_is_the_seven_fields_little_endian_in_order() {
        let p = CtrlParams::DEFAULT;
        let block = param_block(&p);
        assert_eq!(PARAM_BLOCK_LEN, 56);
        for (i, v) in param_values(&p).into_iter().enumerate() {
            assert_eq!(&block[i * 8..i * 8 + 8], &v.to_le_bytes());
        }
        assert_eq!(params_from_block(&block), p);
    }

    #[test]
    fn param_values_round_trip_through_params_from_values() {
        let p = CtrlParams {
            wmax: 4.0,
            ..CtrlParams::DEFAULT
        };
        assert_eq!(params_from_values(param_values(&p)), p);
    }

    #[test]
    fn template_parameters_are_distinct_and_unremarkable() {
        let v = param_values(&TEMPLATE_PARAMS);
        for (i, a) in v.into_iter().enumerate() {
            assert!(
                a.is_finite() && a > 0.0,
                "{} must be finite and positive",
                PARAM_NAMES[i]
            );
            assert_ne!(a, 1.0);
            // Not a power of two: a power of two has a zero mantissa.
            assert_ne!(a.to_bits() & 0x000F_FFFF_FFFF_FFFF, 0);
            for (j, b) in v.into_iter().enumerate() {
                if i == j {
                    continue;
                }
                assert_ne!(a.to_bits(), b.to_bits());
                // No value is another's half, double or negation, so a
                // folded derivation can never masquerade as a parameter.
                assert_ne!(a.to_bits(), (b / 2.0).to_bits());
                assert_ne!(a.to_bits(), (b * 2.0).to_bits());
                assert_ne!(a.to_bits(), (-b).to_bits());
            }
        }
    }

    #[test]
    fn patch_rewrites_only_the_parameter_block() {
        let tpl = fake_template();
        let at = locate(&tpl).unwrap();
        assert_eq!(at, 40);
        let want = CtrlParams::DEFAULT;
        let out = patch(&tpl, &want).unwrap();
        assert_eq!(out.len(), tpl.len());
        assert_eq!(&out[..at], &tpl[..at]);
        assert_eq!(&out[at + PARAM_BLOCK_LEN..], &tpl[at + PARAM_BLOCK_LEN..]);
        assert_eq!(params_at(&out, at), Some(want));
    }

    #[test]
    fn patching_is_idempotent_in_its_result() {
        let tpl = fake_template();
        let a = patch(&tpl, &CtrlParams::DEFAULT).unwrap();
        let b = patch(&tpl, &CtrlParams::DEFAULT).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn an_image_without_the_block_is_refused() {
        let err = patch(&[0u8; 200], &CtrlParams::DEFAULT).unwrap_err();
        assert_eq!(err, ImageError::BlockMissing);
        assert!(alloc::format!("{err}").contains("parameter block is absent"));
    }

    #[test]
    fn an_ambiguous_block_is_refused_rather_than_guessed() {
        let mut tpl = fake_template();
        tpl.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
        let err = locate(&tpl).unwrap_err();
        assert_eq!(err, ImageError::BlockAmbiguous { found: 2 });
        assert!(alloc::format!("{err}").contains("ambiguous"));
    }

    #[test]
    fn a_short_image_reads_no_parameters() {
        assert_eq!(params_at(&[0u8; 10], 0), None);
    }

    #[test]
    fn the_standard_binding_round_trips_with_three_entries() {
        let bytes = standard_binding([7u8; 32]).unwrap();
        let b = Binding::decode(&bytes).unwrap();
        assert_eq!(b.image_sha256, [7u8; 32]);
        assert_eq!(b.version, BINDING_VERSION);
        let entries: Vec<_> = b.entries().collect();
        assert_eq!(entries.len(), 3);
        for ((name, target), (want_name, want_key)) in entries.iter().zip(CHANNEL_KEYS) {
            assert_eq!(*name, want_name);
            match target {
                Target::Key(k) => assert_eq!(k.as_str(), want_key),
                _ => unreachable!("the standard binding maps keys"),
            }
        }
    }

    #[test]
    fn a_bad_channel_key_is_reported_not_panicked() {
        let err = binding_bytes([0u8; 32], &[("pose", "")]).unwrap_err();
        assert_eq!(err, ImageError::Binding("not a valid middleware key"));
    }

    #[test]
    fn the_image_digest_is_the_loaders_digest() {
        assert_eq!(image_sha256(b"abc"), ImageHash::digest(b"abc"));
    }
}
