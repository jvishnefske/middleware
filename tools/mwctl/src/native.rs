//! `mwctl native`: a native payload on a Linux node (design.md, "Native
//! payloads (Linux)") over `sys/native/*`.
//!
//! `native install` signs a release of the executable for the node's own
//! chip with the signer (the key the node pinned), sends it in chunks and
//! commits it with that cert; there is no unsigned form, because the node
//! runs the executable with its own rights. `native start` and `native
//! stop` are control requests, signed over Zenoh and plain over the
//! node's serial port. Every request goes through the `Endpoint` link, so
//! the serial port (512-byte chunks) and Zenoh (64 KiB chunks) both work.

use middleware::loader::release::{
    CertKind, RELEASE_MESSAGE_MAX, SignedCert, SoftwareCert, release_message,
};
use middleware::loader::trust::{SignedControl, Version};
use middleware::native::{CHUNK_LEN, Command, NativeInfo, keys};

use crate::device::{Device, Progress};
use crate::error::Error;
use crate::link::Endpoint;
use crate::sign::{SignError, Signer, image_sha256};

/// The channel a pushed native release names (devices do not check it).
pub const PUSH_CHANNEL: &str = "push";

/// `mwctl native info`, as lines.
pub fn format_native_info(i: &NativeInfo) -> String {
    format!(
        "state:        {}{}\nversion:      {}\nfloor:        {}\nsize:         {} bytes\ncapacity:     {} bytes\nrestarts:     {}\n",
        i.state.name(),
        if i.receiving {
            " (a transfer is under way)"
        } else {
            ""
        },
        i.version,
        i.floor,
        i.len,
        i.capacity,
        i.restarts,
    )
}

/// The `sys/info` chip an ELF executable is built for (`linux-x86_64`,
/// `linux-aarch64`, `linux-arm`); `None` for anything else, a script
/// included.
pub fn elf_chip(image: &[u8]) -> Option<&'static str> {
    if image.get(..4)? != b"\x7fELF" {
        return None;
    }
    // e_machine, little-endian (EI_DATA 1) on every chip a node runs on.
    if *image.get(5)? != 1 {
        return None;
    }
    match u16::from_le_bytes([*image.get(18)?, *image.get(19)?]) {
        62 => Some("linux-x86_64"),
        183 => Some("linux-aarch64"),
        40 => Some("linux-arm"),
        _ => None,
    }
}

/// The release of `image` as `version` for nodes reporting `chip`, signed
/// by `signer`: the `[cert][signature]` a `sys/native/commit` carries.
pub fn sign_release(
    signer: &dyn Signer,
    chip: &str,
    image: &[u8],
    version: Version,
) -> Result<Vec<u8>, SignError> {
    let len = u32::try_from(image.len()).map_err(|_| SignError::TooLarge(image.len()))?;
    let cert = SoftwareCert {
        kind: CertKind::Native,
        target: chip,
        channel: PUSH_CHANNEL,
        version,
        len,
        sha256: image_sha256(image),
    };
    let mut buf = [0u8; RELEASE_MESSAGE_MAX];
    // A chip name is 1..=32 bytes on every node; one that is not cannot be
    // released for.
    let message =
        release_message(&cert, &mut buf).ok_or(SignError::Token("chip name".to_owned()))?;
    let signed = SignedCert {
        cert,
        signature: signer.sign(message)?,
    };
    let mut out = vec![0u8; middleware::loader::release::COMMIT_BODY_MAX];
    let n = signed
        .encode(&mut out)
        .ok_or(SignError::TooLarge(image.len()))?;
    out.truncate(n);
    Ok(out)
}

impl<L: Endpoint> Device<L> {
    fn native(&mut self, cmd: &Command<'_>) -> Result<Vec<u8>, Error> {
        let mut body = vec![0u8; 4 + CHUNK_LEN];
        let n = cmd.encode_body(&mut body).ok_or(Error::Frame(
            middleware::serial::frame::FrameError::TooLarge,
        ))?;
        self.link_mut().request(cmd.key(), &body[..n])
    }

    /// `sys/native/info`.
    pub fn native_info(&mut self) -> Result<NativeInfo, Error> {
        let body = self.native(&Command::Info)?;
        NativeInfo::decode(&body).ok_or_else(|| Error::Malformed {
            key: keys::INFO.as_str().to_owned(),
        })
    }

    /// Sends `image` and commits it with `release` (`[cert][signature]`,
    /// [`sign_release`]). Refuses locally, before anything is sent, a
    /// release that is not for this image, a version that does not exceed
    /// the node's floor and an image larger than the node takes.
    pub fn native_install(
        &mut self,
        image: &[u8],
        release: &[u8],
        mut progress: impl FnMut(Progress),
    ) -> Result<(), Error> {
        let signed = SignedCert::decode(release)
            .ok_or_else(|| Error::Fw("not a [cert][sig] release".into()))?;
        let cert = signed.cert;
        if cert.kind != CertKind::Native
            || cert.len as usize != image.len()
            || cert.sha256 != image_sha256(image)
        {
            return Err(Error::Fw(
                "the release is not a native release of this image".into(),
            ));
        }
        let info = self.native_info()?;
        if cert.version.0 <= info.floor {
            return Err(Error::Fw(format!(
                "version {} does not exceed the node's {}",
                cert.version.0, info.floor
            )));
        }
        if cert.len > info.capacity {
            return Err(Error::Fw(format!(
                "{} bytes is more than the node takes ({} bytes, MW_POSIX_NODE_NATIVE_MAX_BYTES)",
                cert.len, info.capacity
            )));
        }
        let chunk = self.link().bulk_chunk_size().clamp(1, CHUNK_LEN);
        let steps = 2 + image.len().div_ceil(chunk);
        let wrap = |step: usize, key: middleware::Key<'static>, e: Error| Error::Upload {
            step,
            steps,
            key: key.as_str().to_owned(),
            cause: Box::new(e),
        };
        let begin = Command::Begin {
            len: cert.len,
            version: cert.version,
            sha256: cert.sha256,
        };
        self.native(&begin).map_err(|e| wrap(0, keys::BEGIN, e))?;
        for (i, data) in image.chunks(chunk).enumerate() {
            let offset = (i * chunk) as u32;
            self.native(&Command::Chunk { offset, data })
                .map_err(|e| wrap(i + 1, keys::CHUNK, e))?;
            progress(Progress {
                step: i + 1,
                steps,
                done: offset + data.len() as u32,
                total: cert.len,
                events: self.take_events(),
            });
        }
        self.native(&Command::Commit { cert: Some(signed) })
            .map_err(|e| wrap(steps - 1, keys::COMMIT, e))?;
        Ok(())
    }

    /// `sys/native/start`, signed when `control` is given (a node reached
    /// over the network requires it).
    pub fn native_start(&mut self, control: Option<SignedControl>) -> Result<(), Error> {
        self.native(&Command::Start { control }).map(drop)
    }

    /// `sys/native/stop`, signed when `control` is given.
    pub fn native_stop(&mut self, control: Option<SignedControl>) -> Result<(), Error> {
        self.native(&Command::Stop { control }).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::Event;
    use crate::sign::{Seed, verify};
    use middleware::Key;
    use middleware::native::StateCode;
    use middleware::transport::HandlerError;
    use std::time::Instant;

    fn seed() -> Seed {
        Seed::new([3; 32])
    }

    /// A node's `sys/native/*` as far as a host can tell: it records the
    /// requests and answers `info` from a fixed floor and capacity.
    struct Node {
        info: NativeInfo,
        chunk: usize,
        seen: Vec<(String, Vec<u8>)>,
        fail: Option<&'static str>,
    }

    impl Node {
        fn new(chunk: usize) -> Self {
            Node {
                info: NativeInfo {
                    state: StateCode::Empty,
                    receiving: false,
                    version: 0,
                    floor: 10,
                    len: 0,
                    capacity: 4096,
                    restarts: 0,
                },
                chunk,
                seen: Vec::new(),
                fail: None,
            }
        }
    }

    impl Endpoint for Node {
        fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, Error> {
            if key == keys::INFO {
                let mut out = [0u8; 24];
                self.info.encode(&mut out).unwrap();
                return Ok(out.to_vec());
            }
            self.seen.push((key.as_str().to_owned(), body.to_vec()));
            if self.fail == Some(key.as_str()) {
                return Err(Error::Device {
                    key: key.as_str().to_owned(),
                    status: HandlerError::Denied,
                });
            }
            Ok(Vec::new())
        }
        fn take_events(&mut self) -> Vec<Event> {
            Vec::new()
        }
        fn next_event(&mut self, _: Instant) -> Result<Option<Event>, Error> {
            Ok(None)
        }
        fn chunk_size(&self) -> usize {
            self.chunk
        }
    }

    #[test]
    fn np10_a_release_is_the_signers_native_cert_for_the_chip_and_the_image() {
        let image = b"#!/bin/sh\nexit 0\n";
        let body = sign_release(&seed(), "linux-x86_64", image, Version(42)).unwrap();
        let signed = SignedCert::decode(&body).expect("a [cert][sig]");
        assert_eq!(
            signed.cert,
            SoftwareCert {
                kind: CertKind::Native,
                target: "linux-x86_64",
                channel: PUSH_CHANNEL,
                version: Version(42),
                len: image.len() as u32,
                sha256: image_sha256(image),
            }
        );
        let mut buf = [0u8; RELEASE_MESSAGE_MAX];
        let message = release_message(&signed.cert, &mut buf).unwrap();
        assert!(verify(&seed().public_key(), message, &signed.signature));
        // A chip name no cert can carry.
        assert!(sign_release(&seed(), "", image, Version(1)).is_err());
        assert!(sign_release(&seed(), &"x".repeat(33), image, Version(1)).is_err());
    }

    #[test]
    fn np10_install_sends_begin_ordered_chunks_and_the_cert() {
        let image: Vec<u8> = (0..1300u32).map(|i| i as u8).collect();
        let release = sign_release(&seed(), "linux-x86_64", &image, Version(11)).unwrap();
        let mut dev = Device::new(Node::new(512));
        let mut steps = Vec::new();
        dev.native_install(&image, &release, |p| steps.push((p.step, p.steps, p.done)))
            .expect("install");
        assert_eq!(steps, [(1, 5, 512), (2, 5, 1024), (3, 5, 1300)]);
        let seen = &dev.link().seen;
        let keys: Vec<&str> = seen.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "sys/native/begin",
                "sys/native/chunk",
                "sys/native/chunk",
                "sys/native/chunk",
                "sys/native/commit"
            ]
        );
        assert_eq!(
            Command::parse(keys::BEGIN, &seen[0].1),
            Ok(Some(Command::Begin {
                len: 1300,
                version: Version(11),
                sha256: image_sha256(&image),
            }))
        );
        let mut sent = Vec::new();
        for (i, (_, body)) in seen[1..4].iter().enumerate() {
            assert_eq!(body[..4], ((i * 512) as u32).to_le_bytes());
            sent.extend_from_slice(&body[4..]);
        }
        assert_eq!(sent, image);
        assert_eq!(seen[4].1, release);
        // A link that carries more sends 64 KiB chunks at most.
        let mut wide = Device::new(Node::new(1 << 20));
        wide.native_install(&image, &release, |_| {}).unwrap();
        assert_eq!(wide.link().seen.len(), 3);
        // Start and stop carry the control request, or nothing.
        dev.native_start(None).unwrap();
        dev.native_stop(None).unwrap();
        let seen = &dev.link().seen;
        assert_eq!(seen[5], ("sys/native/start".to_owned(), Vec::new()));
        assert_eq!(seen[6], ("sys/native/stop".to_owned(), Vec::new()));
    }

    #[test]
    fn np10_install_refuses_before_sending_what_the_node_would_refuse() {
        let image = vec![7u8; 100];
        let release = |v: u32| sign_release(&seed(), "linux-x86_64", &image, Version(v)).unwrap();
        let mut dev = Device::new(Node::new(512));
        let refused = |dev: &mut Device<Node>, image: &[u8], release: &[u8]| {
            let e = dev.native_install(image, release, |_| {}).unwrap_err();
            assert!(dev.link().seen.is_empty(), "{e}");
            e.to_string()
        };
        assert!(refused(&mut dev, &image, &[1, 2, 3]).contains("not a [cert][sig]"));
        assert!(refused(&mut dev, &image[1..], &release(11)).contains("not a native release"));
        assert!(refused(&mut dev, &image, &release(10)).contains("does not exceed the node's 10"));
        let big = vec![1u8; 5000];
        let r = sign_release(&seed(), "linux-x86_64", &big, Version(11)).unwrap();
        assert!(refused(&mut dev, &big, &r).contains("more than the node takes"));
        // A payload cert of the same image is not a native release.
        let mut other = release(11);
        other[0] = CertKind::Payload as u8;
        assert!(refused(&mut dev, &image, &other).contains("not a native release"));
        // What the node refuses names the step.
        for (key, step) in [
            ("sys/native/begin", "1/3"),
            ("sys/native/chunk", "2/3"),
            ("sys/native/commit", "3/3"),
        ] {
            let mut dev = Device::new(Node::new(512));
            dev.link_mut().fail = Some(key);
            let e = dev
                .native_install(&image, &release(11), |_| {})
                .unwrap_err()
                .to_string();
            assert!(e.contains(key), "{e}");
            assert!(e.contains(step), "{e}");
        }
        // An info that is not one.
        struct Mute;
        impl Endpoint for Mute {
            fn request(&mut self, _: Key<'_>, _: &[u8]) -> Result<Vec<u8>, Error> {
                Ok(vec![1, 2, 3])
            }
            fn take_events(&mut self) -> Vec<Event> {
                Vec::new()
            }
            fn next_event(&mut self, _: Instant) -> Result<Option<Event>, Error> {
                Ok(None)
            }
            fn chunk_size(&self) -> usize {
                512
            }
        }
        assert!(matches!(
            Device::new(Mute).native_info(),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn np10_info_lines_and_the_chip_of_an_executable() {
        let i = NativeInfo {
            state: StateCode::Running,
            receiving: true,
            version: 7,
            floor: 7,
            len: 1234,
            capacity: 1 << 26,
            restarts: 2,
        };
        let s = format_native_info(&i);
        assert!(
            s.contains("state:        running (a transfer is under way)\n"),
            "{s}"
        );
        assert!(s.contains("size:         1234 bytes\n"), "{s}");
        assert!(s.contains("restarts:     2\n"), "{s}");
        let idle = format_native_info(&NativeInfo {
            receiving: false,
            state: StateCode::Stopped,
            ..i
        });
        assert!(idle.contains("state:        stopped\n"), "{idle}");
        let elf = |machine: u16, data: u8| {
            let mut b = vec![0u8; 64];
            b[..4].copy_from_slice(b"\x7fELF");
            b[5] = data;
            b[18..20].copy_from_slice(&machine.to_le_bytes());
            b
        };
        assert_eq!(elf_chip(&elf(62, 1)), Some("linux-x86_64"));
        assert_eq!(elf_chip(&elf(183, 1)), Some("linux-aarch64"));
        assert_eq!(elf_chip(&elf(40, 1)), Some("linux-arm"));
        assert_eq!(elf_chip(&elf(243, 1)), None, "riscv: no node reports it");
        assert_eq!(elf_chip(&elf(62, 2)), None, "big-endian");
        assert_eq!(elf_chip(b"#!/bin/sh\n"), None);
        assert_eq!(elf_chip(b"\x7fELF"), None);
        assert_eq!(elf_chip(&elf(62, 1)[..19]), None);
        assert_eq!(elf_chip(b""), None);
    }
}
