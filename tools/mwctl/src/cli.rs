//! Command-line parsing (pure).
//!
//! [`parse`] turns the arguments after the program name into a [`Cli`]
//! (device commands, which need `--port`), a local [`KeyCmd`] (no port) or
//! a [`Parsed::Help`] request. Options may appear before or after the
//! command; command-specific options are rejected on other commands.
//! [`HELP`] is the usage text printed by `--help` and on usage errors.
//!
//! `--json` is a global like `--port` and `--timeout`: accepted anywhere
//! in the arguments, it asks for the machine contract ([`Cli::json`],
//! [`crate::report::envelope_ok`]) — one JSON object on stdout and a typed
//! exit status ([`crate::error::Error::exit_status`]). `wire` and `probe`
//! are parsed apart from the device commands (`parse_wire_or_probe`), so
//! `wire --json <FILE>` is still wire's own option (a wiring in JSON) and
//! `probe --json` is still an unknown option.
//!
//! `fw info|update|confirm|abort|reboot` drive a board's A/B firmware
//! updater (`middleware::fw_ota`: the RP2350 and the RT1050 today) over its
//! serial port, or over Zenoh (`--espnow` is refused). `fw update` takes
//! `--key`/`--pkcs11` (sign the commit), `--version MAJOR.MINOR` (a
//! cross-check of the image's own version) and `--no-reboot` (stop after
//! the commit).
//!
//! `--zenoh <ENDPOINT>` (connect) or `--zenoh-listen <ENDPOINT>` with
//! `--node <ID>` sends the command to that board over a Zenoh session
//! instead of a port (mwctl built with feature `zenoh`): `info`, `board`, `manifest`,
//! `trust info`, `request`, `upload`, `start`, `stop` and `fw *`. There
//! `upload`, `start`, `stop`, `fw update`, `fw reboot`, `fw confirm` and
//! `fw abort` need a key (signed commits, signed control requests for the
//! board's `--target` address, by default the RT1050 rule from the node
//! id); `trust claim`, `monitor` and `reset` are refused.
//!
//! `--espnow <MAC>` makes `--port` the USB↔ESP-NOW bridge and sends the
//! command over the air to the device with that MAC (default baud
//! [`crate::bridge::BAUD`]); only `info`, `upload`, `start`, `stop` and
//! `trust info|claim` travel over the air (`monitor` and `reset` act on the
//! port's own board). Over the air `upload`, `start` and `stop` need
//! `--key` (a claimed device accepts only signed commits and signed
//! control requests there); `start`/`stop --key` is refused without
//! `--espnow`, where they need no signature. `--counter` overrides the
//! control counter (default: Unix time in milliseconds).

use std::path::PathBuf;
use std::time::Duration;

/// Usage text.
pub const HELP: &str = "\
mwctl - talk to the middleware ESP base firmware over one serial port

USAGE:
    mwctl --port <PATH> [--baud <N>] [--timeout <MS>] <COMMAND>
    mwctl --port <BRIDGE> --espnow <MAC> <COMMAND>    (over the air, see below)
    mwctl --udp <HOST[:PORT]> [--timeout <MS>] <COMMAND>   (over UDP, see below)
    mwctl --zenoh <ENDPOINT> | --zenoh-listen <ENDPOINT> --node <ID> [--timeout <MS>] <COMMAND>
                                                    (network, see below)
    mwctl scout [--seconds <N>]                     (Zenoh nodes on the LAN, see below)
    mwctl [--port <PATH>] wire <STATEMENT>... | --json <FILE>   (signal wiring, see below)
    mwctl --port <PATH> probe [--usb <VID:PID>]     (ready to flash or to update?)
    mwctl key new <KEYFILE> | key pub <KEYFILE>
    mwctl key new --pkcs11 <LABEL> | key pub --pkcs11 <LABEL> | key init-token <TOKEN>
    mwctl key new --p256 <KEYFILE> | key pub --p256 <KEYFILE>   (a mesh identity key)
    mwctl key csr <KEYFILE> | --pkcs11 <LABEL> --cn <CN> [--dns <NAME>]... [--out <FILE>]
    mwctl signer [--key <KEYFILE> | --pkcs11 <LABEL>]   (the payload signer, see THE SIGNER)
    mwctl auth login [--short] | auth token | auth logout | auth status   (sign-in, below)
    mwctl enroll --profile node|tool|router --cn <CN> <KEY> [--dns <NAME>]... --out-dir <DIR>
                                                    (a mesh certificate, see below)

COMMANDS:
    info                       Print chip, firmware, ABI, capacity and payload status
    board                      Print the board description (sys/board): pin classes,
                               PWM pins, limits; firmware 0.6 or later
    manifest                   Print what the node offers payloads (sys/manifest):
                               import groups, buses, sources and their rates, links,
                               limits
    bind <FILE.wasm> [CHANNEL=TARGET ...]
                               Bind the payload's channels (ABI 8, sys/payload/bind);
                               TARGET is key:<key>, remote:<node16>:<key>,
                               mic:<rate>:<levels|mulaw|pcm>[:<gain>],
                               imu:<rate>[:<range>[:mag]] or adapt:<adapter>:<TARGET>;
                               applies at the payload's next start
        --key <KEYFILE>            sign it (required over Zenoh on a claimed board)
                                   [default: the signer, see THE SIGNER]
        --version <N>              binding version (default: the Unix time)
    binding                    Print the stored binding (sys/payload/binding)
    peers                      Print the node ids the board has heard (sys/peers)
        manifest --of <ID>         a peer's manifest, asked through the board
                                   (sys/peer/<ID>/manifest; the RT1050 over Zenoh)
    upload <FILE.wasm>         Install a payload (sys/loader begin/chunk/commit)
        --key <KEYFILE>            sign the commit (Ed25519) [default: the signer, see
                                   THE SIGNER]; with no signer the commit is unsigned,
                                   which only an unclaimed device accepts
        --pkcs11 <LABEL>           sign with that key in a PKCS#11 token instead (P-256
                                   or Ed25519; see KEYS IN A TOKEN)
        --version <N>              signed version, must exceed the device's last one
                                   [default: current Unix time in seconds]
        --start                    then send sys/payload/start (signed with --key
                                   over --espnow)
        --corrupt-chunk <INDEX>    test hook: flip a byte in that chunk's data but
                                   declare the original CRC, so commit must fail
    start                      sys/payload/start
    stop                       sys/payload/stop
        --key <KEYFILE>            (with --espnow or --zenoh, required) sign the request
                                   for the device named by --espnow (Ed25519 control
                                   request) [default: the signer; over a serial port
                                   start and stop are not signed]
        --counter <N>              control counter, must exceed the last one the device
                                   accepted [default: current Unix time in milliseconds]
    net [--link <N>]           Colorlight 5A-75B: print one link's addresses (sys/net/addr):
                               IP, MAC and the peer publications go to [default link 0]
        --ip <A.B.C.D>             set the link's IP address
        --mac <MAC>                set the link's MAC address
        --peer <A.B.C.D:PORT>      pin the peer; `--peer learn` returns to learning it
                                   from the latest unicast sender. Changes apply after
                                   the reply and are kept across resets
    monitor [--seconds <N>]    Print sys/log and sys/payload/status publications
                               (and other publications) until N seconds pass or Ctrl-C
        --samples                  decode sample batches (middleware::stream::samples):
                                   one line per batch with its header and values
    reset                      Reboot into run mode: RTS asserted for 100 ms with DTR
                               deasserted (EN pulse through the DTR/RTS auto-reset circuit)
    trust info                 Print the root of trust: unclaimed, or the pinned key and
                               the last signed version installed
    trust claim [--key <KEYFILE> | --pkcs11 <LABEL>]
                               Pin the signer's public key (sys/trust/claim) [default:
                               the signer, see THE SIGNER]. Accepted when unclaimed, or
                               within 60 s after BOOT was held for 3 s
    fw info                    Firmware update state, running slot, slot versions (RP2350,
                               RT1050, and every board with A/B firmware updates)
    fw update <IMAGE>          Install a firmware image (UF2, .bin, .slot) in the
                               inactive A/B slot, reboot into it on trial, reconnect to the
                               same --port and confirm it once its self-test passes
        --key <KEYFILE>            sign the commit (a claimed device requires it)
                                   [default: the signer, see THE SIGNER]
        --version <MAJOR.MINOR>    expected image version (checked against its IMAGE_DEF)
        --no-reboot                stop after the commit (then fw reboot, fw confirm)
    request <KEY> [TEXT]       Send one request (body TEXT, UTF-8, or empty) and print the
                               reply as text, or hex if it is not text (e.g.
                               sys/link/sub app/**, sys/zenoh/endpoint tcp/192.168.1.10:7447)
    fw reboot                  Reboot into the committed image on trial
    fw confirm                 Keep the image on trial (explicit buy)
    os info                    The Linux A/B root: running slot, state, version, floor
    os update <IMAGE> [CERT] --version N
                               Write a root (squashfs store) into the inactive slot and
                               commit it with its root-signed Os cert (a claimed root
                               needs CERT); then os reboot, then os confirm
    os reboot                  Boot the committed root on trial (one try)
    os confirm                 Make the running trial root permanent
    os abort                   Drop an update; from a trial, reboot into the old root
    native info                A Linux node's native payload: state, version, floor
    native install <EXE> [--start] [--version N]
                               Sign a release of the executable for the node's chip with
                               the signer, send it and commit it (the node must be
                               claimed by that key and run with MW_POSIX_NODE_NATIVE=1;
                               there is no unsigned native payload); --start runs it
    native start               Run the installed native payload (signed over Zenoh)
    native stop                Stop it (signed over Zenoh); it stays stopped
    fw abort                   Abandon a transfer or a committed update, or
                               reject the image on trial (reboot into the previous one)
    reflash <FILE> [--version <N>]
                               Install an application image through the nRF52 bootloader
                               (MWFW over the VCOM port; one application slot, no A/B).
                               First hold button A while pressing reset: the board must be
                               in reflash mode, mwctl does not reset it. FILE is at most
                               0x6A000 bytes; --version (default 0) is the image version
                               and the anti-rollback floor. The image is verified by SHA-256
                               on the device before the reply is done.
    wire <STATEMENT>...        Build a payload from a signal wiring: pins and constants drive
                               named channels (each an i32; a boolean is 0 or 1), functions
                               of channels drive channels, and channels drive outputs. One
                               statement per argument:
                                   button=gpio15,pullup,invert   digital input (pullup |
                                                                 pulldown, invert: 1 when low)
                                   raw=adc26                     analog input, 0 to 4095
                                   limit=1200                    constant
                                   lit=and(button,armed)         function of channels
                                   level=lowpass(raw,shift=4)    function with settings
                                   gpio25=lit[,invert]           digital output
                                   pwm0.1=level[,freq=1000]      PWM timer 0 output 1; the duty
                                                                 is the channel, 0 to 65535
                               Functions (arguments are channels, in order):
                                   and or xor nand nor xnor (2 to 8), not (1)
                                   add min max (2 to 8), sub mul (2), abs (1)
                                   gt lt ge le eq ne (2), select(cond,a,b)
                                   scale(x,mul=1,div=1) clamp(x,lo=,hi=)
                                   delay(x)  lowpass(x,shift=1..16)  mean(x,n=2..4096)
                                   diff(x)  hyst(x,lo=,hi=)  debounce(x,n=1..60000)
                                   rising(x)  falling(x)  count(clock[,reset])
                                   latch(set,reset)  ton(x,ms=)
                               Model-based blocks compute in f64 (a channel is value*scale,
                               scale=1000 by default), drive one channel per output, and
                               take their models as quoted expressions separated by ';'
                               over x0.. (state), u0.. (controls), dt (seconds), pi, with
                               + - * / sqrt abs sin cos sq min max:
                                   'pos,vel=ukf(z,n=2,f=\"x0+dt*x1; x1\",h=\"x0\",q=\"1e-6;1e-4\",
                                       r=\"0.01\")@20ms'
                                     unscented Kalman filter: x' = f(x,u,dt), z = h(x); reads
                                     the measurements, then controls; drives the n estimates
                                     [then n standard deviations]; also x0= p0= alpha= beta=
                                     kappa=
                                   'u,flag=cbf(unom,x,n=1,h=\"2-x0\",f=\"0\",g=\"1\",alpha=5)'
                                     safety filter for xdot = f(x) + g(x) u (g by rows) and
                                     safe set h(x) >= 0: reads 1 or 2 nominal controls, then
                                     the n states; drives the safe controls [then a flag: 0
                                     passed, 1 modified, 2 the control cannot act on h]; also
                                     umin= umax=. A barrier of relative degree above 1 (h
                                     without a state the control moves directly) gives flag 2:
                                     write a higher-order barrier. Two cbf in a row project
                                     in turn; that is not the joint problem
                               A statement ending in @<N>ms updates its node every N ms, a
                               multiple of --period (raw=adc26@100ms); a channel holds its
                               last value. Each period the payload updates the nodes that
                               are due, in one order from inputs to outputs; a feedback
                               loop needs a delay in it. Without --port it needs -o or
                               --emit; with --port the wiring is checked against the
                               board's own chip, uploaded and started
        --json <FILE>              the wiring as JSON (nodes and edges, what the web
                                   page's canvas saves) instead of statements; - is stdin
        --name <NAME>              shown in the payload's log line [default: wire]
        --period <MS>              base period, 10 to 60000 [default: 10]
        --trace [A,B]              publish these channels (all without a list) on
                                   wire/<CHANNEL> when they change, 4 bytes little-endian
        --chip <CHIP>              check the pins against this chip's board (esp32,
                                   esp32s3, esp32c3, esp8266, rp2040, rp2350, rt1050)
        -o, --out <FILE.wasm>      write the payload to FILE
        --emit <WHAT>              print statements, json (the wiring with a canvas
                                   position per node) or report (one JSON object: issues,
                                   statements, command line, wiring, size, node kinds)
        --no-start                 with --port: install without starting
        --key, --pkcs11, --version with --port: sign the commit, as for upload
    probe [--usb <VID:PID>]    Say whether the board on --port is ready to update (a base
                               firmware answers sys/info) or ready to flash, and how: an
                               Espressif ROM bootloader answering on this port, or what
                               the port's USB id says about the board's bootloader. Never
                               resets the board. First line: ready: update | flash | unknown
                               [--timeout default 500]
    scout [--seconds <N>]      List the middleware nodes on the local network (mwctl built
                               with --features zenoh): Zenoh multicast scouting for N s
                               [default 1], each router's and peer's sessions from its
                               admin space (clients such as the RT1050 appear there), and
                               every node's sys/info. Not seen: ESP-NOW nodes (ask a
                               gateway's `peers`), sessions behind no scouted router, and
                               other subnets. Needs no --port
    auth login                 Sign in to the OpenID Connect provider MW_AUTH_ISSUER (mwctl
                               built with --features auth) as client MW_AUTH_CLIENT_ID
                               [default mwctl]: prints a URL and a code to approve in any
                               browser. Tokens are kept in MW_AUTH_STORE [default
                               ~/.config/mwctl/auth.json, mode 0600]. Needs no --port.
                               The sign-in is an OFFLINE session: it keeps working after
                               the browser session that approved it has gone, so a
                               machine driven over SSH does not need the operator again
                               every half hour. The provider sets the limit (30 days,
                               idle or not, on this realm) and auth status prints the
                               date. --offline is still accepted and means this, the
                               default
    auth login --short         Ask for a SHORT session instead: the sign-in dies with the
                               browser session that approved it (30 minutes idle on this
                               realm), which is what plain login used to be. For a
                               machine that should not keep a weeks-long credential on
                               disk
    auth token                 Print a valid access token (renewed first when it is about
                               to expire), for a service that takes a bearer token
    auth logout | auth status  Forget (and revoke) the sign-in | say whether one is held
    signer                     Print the signer in effect (see THE SIGNER): its setting,
                               where that came from, the key's kind and its public key
                               as a board pins it (what `key pub` prints). With
                               --key/--pkcs11, that key instead. Exit status 1 when no
                               signer is named. Needs no --port
    key new <KEYFILE>          Create a signing key: 32 random bytes (the Ed25519 seed),
                               mode 0600, never overwriting; prints the public key
    key pub <KEYFILE>          Print a key file's public key (hex)
    key new --pkcs11 <LABEL>   Generate a P-256 key pair inside the PKCS#11 token (the
                               private key never leaves it); refuses a label in use
    key pub --pkcs11 <LABEL>   Print the token key's public key (hex, as pinned)
    key init-token <TOKEN>     Initialise the module's one UNinitialised token with label
                               TOKEN, SO PIN PKCS11_SO_PIN and user PIN PKCS11_PIN;
                               refuses when every token is initialised (that would erase it)
    key new --p256 <KEYFILE>   Create a mesh identity key: a P-256 private key as PKCS#8
                               PEM, mode 0600, never overwriting; prints the public key.
                               This is the key a certificate is for (mutual TLS to the
                               mesh router), not a payload-signing seed
    key pub --p256 <KEYFILE>   Print a mesh key file's public key (hex, compressed SEC1)
    key csr <KEY> --cn <CN>    Write a PKCS#10 certificate request for that key (a
                               <KEYFILE> made by `key new --p256`, or --pkcs11 <LABEL>):
                               --dns <NAME> for each name a server certificate must be
                               valid for, --out <FILE> or stdout. The private key is not
                               read: the request is signed where the key lives. Needs no
                               --port
    enroll                     Ask the admin server for a certificate for a key here and
                               write it beside the key: makes the request (`key csr`),
                               takes a bearer token (`auth token`), POSTs both to
                               MW_ADMIN_URL/api/enroll, and writes `cert` (the chain it
                               presents: its own certificate, then every CA certificate
                               the server sent), `ca` (what to trust) and `serial` into
                               --out-dir, mode 0600.
                               --profile node (kd240-<16 hex>), tool (tool-<id>) or
                               router (serverAuth and --dns names, which the server
                               allows only from its own list). The request and its id
                               are kept in --out-dir, so running it again after a lost
                               answer gets the same certificate, not a second one.
                               Prints neither the token nor the key. Needs no --port

OPTIONS:
    --port <PATH>      Serial port to open, e.g. /dev/ttyUSB0 (required; never scanned)
    --json             Print one JSON object on stdout and nothing else:
                       {\"ok\":true,\"result\":...} or
                       {\"ok\":false,\"error\":{\"code\":...,\"message\":...}}, with the exit
                       status saying what happened (1 failure, 2 usage, 3 timeout,
                       4 refused, 5 file, 6 key). Accepted anywhere in the arguments.
                       A command without machine output yet refuses it: the error
                       envelope with code json_unsupported, status 2.
                       (`wire --json <FILE>` is wire's own option: a wiring in JSON.)
    --baud <N>         Baud rate [default: 115200]
    --timeout <MS>     Per-attempt response timeout [default: 300 on a serial port and
                       over UDP, 2000 over Zenoh]; on a serial port and over UDP each
                       request is retried once on timeout. A request the device
                       answers only after some work waits at least its floor, however
                       short MS is: 1000 ms for payload start and bind, a net set, fw
                       chunk, abort and reboot and a peer's info, manifest or board;
                       5000 ms (8000 over Zenoh) for upload begin and commit, trust
                       claim, fw begin and confirm; 15000 ms (8000 over Zenoh) for fw
                       commit; 8000 ms for every os request but os info. Over Zenoh
                       the first sys/info is asked again until the board answers, for
                       5 s; MS does not shorten that wait (the board may still be
                       connecting) and lengthens it only when MS is more than 5000.
                       Not with --espnow, which has its own timing (below)
    --espnow <MAC>     Talk to the device with this Wi-Fi MAC over ESP-NOW, through the
                       USB-ESP-NOW bridge (tools/espnow-bridge) on --port [baud default
                       460800]. Requests go unicast with retransmission (300 ms per
                       attempt, 5000 ms for begin/commit/start, 10 attempts); uploads use
                       217-byte chunks. The device answers only when claimed, only
                       info, trust info, upload, start and stop; upload, start and stop
                       need --key (signed commit, signed control request). An upload
                       stages beside the running payload, which keeps running until
                       the signed commit. trust claim is always refused over the air.
                       Not for monitor or reset.
    --udp <HOST[:PORT]>
                       Talk to a node over UDP instead of a serial port: one raw frame
                       (no COBS) per datagram, port 7448 by default (the Colorlight
                       5A-75B gateware). Not with --port, --baud or --espnow; not for
                       reset or fw.
    --zenoh <ENDPOINT> Talk to one board over a Zenoh session that connects to ENDPOINT
                       (a router, e.g. tcp/192.168.1.10:7447) [needs mwctl built with
                       --features zenoh]
    --zenoh-listen <ENDPOINT>
                       The same, but listen on ENDPOINT for boards that connect (the
                       RT1050 is a Zenoh client of its sys/zenoh/endpoint)
    --node <ID>        The board's node id (16 hex digits, as `info` prints it)
    --target <MAC>     Address signed control requests name [default: the RT1050's
                       Ethernet MAC, 02 and the node id's last five bytes]. Over Zenoh
                       upload, start, stop and fw update/reboot/confirm/abort need a key
                       (signed commits and signed control requests); trust claim,
                       monitor and reset do not go over Zenoh.
    --p256 <KEYFILE>   A mesh identity key in a file (P-256, PEM) instead of --key's
                       Ed25519 signing seed: `key new`, `key pub`, `key csr` and
                       `enroll` take it. A key file is not a token: whoever reads the
                       file has the key
    --cn <CN>          The common name of the certificate `key csr` or `enroll` asks for
    --dns <NAME>       A DNS name the certificate must be valid for, repeatable; only for
                       a server (router) certificate
    --out <FILE>       Where `key csr` writes the request [default: stdout]
    --out-dir <DIR>    Where `enroll` keeps the request, its id and the certificate
    --profile <KIND>   What `enroll` asks for: node, tool or router
    --url <URL>        The admin server `enroll` asks [default: MW_ADMIN_URL]
    -h, --help         Print this help

THE SIGNER:
    The key that signs payload and firmware commits, bindings, control requests and
    trust claim is named once: MW_SIGNER, else a line such as
    signer = \"pkcs11:mw-payload\" in $XDG_CONFIG_HOME/mwctl/config.toml [default
    ~/.config/mwctl/config.toml, beside auth.json]. The value is pkcs11:<LABEL> (a key
    in a token, below), file:<PATH> or a path (a key file; give a path with a colon as
    file:<PATH>). --key or --pkcs11 on a command wins over MW_SIGNER, and MW_SIGNER
    over the file; an empty MW_SIGNER is unset. A mesh identity key (--p256) is never
    the signer. Every command that signs takes it when no --key or --pkcs11 is given:
    upload, bind, fw update, trust claim and wire --port, and start, stop,
    fw reboot|confirm|abort and os reboot|confirm|abort where they are signed
    (--espnow, --zenoh). `mwctl signer` prints the one in effect. When a claimed board
    refuses a signed request, mwctl reads its sys/trust/info and says which key it
    pinned and which key signed.

KEYS IN A TOKEN:
    Every --key option also takes --pkcs11 <LABEL> (the release key is mw-release). The
    module is PKCS11_MODULE [default /usr/lib/x86_64-linux-gnu/opensc-pkcs11.so; a TPM
    2.0 is /usr/lib/x86_64-linux-gnu/pkcs11/libtpm2_pkcs11.so], the token PKCS11_TOKEN
    [default: the one token holding LABEL] and the PIN PKCS11_PIN. Each is read from the
    environment, else from a NAME=value line of ~/.env; a PIN is never taken from the
    command line. A browser cannot reach a token: sign with mwctl.

IN A BROWSER:
    mwctl built for wasm32-wasip1 runs in the web page (web/src/mwctl): --port web is
    the serial port the page was granted, files are the page's in-memory files, and
    there are no tokens, UDP or Zenoh.
The port is opened with DTR and RTS deasserted so opening it neither resets
the board nor selects the ROM bootloader. Exit status is 0 on success, 1 when
the device or port fails, 2 on a usage error.
";

/// How `--zenoh` / `--zenoh-listen` reach the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZenohRoute {
    /// `--zenoh <ENDPOINT>`: connect to it (a router or the board).
    Connect(String),
    /// `--zenoh-listen <ENDPOINT>`: listen for boards that connect.
    Listen(String),
}

/// The device over Zenoh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZenohTarget {
    /// How the session reaches it.
    pub route: ZenohRoute,
    /// Its node id (`--node`, 16 hex digits, as `info` prints it).
    pub node: [u8; 8],
    /// The address signed control requests name (`--target`); `None`
    /// derives the RT1050's Ethernet MAC from the node id.
    pub target: Option<[u8; 6]>,
    /// `--zenoh-tls-dir`: the directory with `ca`, `cert` and `key` (PEM) for
    /// mutual TLS to a `tls/` router (`mwctl::zlink::tls_from_dir`).
    pub tls_dir: Option<std::path::PathBuf>,
    /// `--timeout`, when given: the per-query timeout of ordinary keys
    /// (`mwctl::zlink::query_timeout`); `None` uses Zenoh's own default,
    /// not [`DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
}

/// Default baud rate of the base firmware's console UART.
pub const DEFAULT_BAUD: u32 = 115_200;
/// Default per-attempt timeout on a serial port and over UDP. Requests
/// that take longer have floors ([`crate::link::Timeouts::for_key`]).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(300);

/// Where a signing key lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySpec {
    /// `--key <FILE>`: a raw 32-byte Ed25519 seed file.
    File(PathBuf),
    /// `--pkcs11 <LABEL>`: the key with this label in a PKCS#11 token
    /// (module, token and PIN from `PKCS11_*`, see [`crate::pkcs11`]).
    Pkcs11(String),
    /// `--p256 <FILE>`: a mesh identity key, a P-256 private key in a PEM
    /// file ([`crate::csr::FileKey`]). It signs certificate requests, not
    /// payloads: the device protocol's signatures are Ed25519.
    P256File(PathBuf),
}

impl From<&str> for KeySpec {
    fn from(file: &str) -> Self {
        KeySpec::File(PathBuf::from(file))
    }
}

impl std::fmt::Display for KeySpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeySpec::File(p) => write!(f, "{}", p.display()),
            KeySpec::Pkcs11(l) => write!(f, "PKCS#11 key '{l}'"),
            KeySpec::P256File(p) => write!(f, "{}", p.display()),
        }
    }
}

/// A local key command (no device, no port).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCmd {
    /// `key new <file>` or `key new --pkcs11 <label>`.
    New {
        /// Key file to create, or token key to generate (P-256).
        key: KeySpec,
    },
    /// `key pub <file>` or `key pub --pkcs11 <label>`.
    Pub {
        /// Key whose public half is printed.
        key: KeySpec,
    },
    /// `key init-token <TOKEN-LABEL>`: initialise the one uninitialised
    /// token of `PKCS11_MODULE` (SO PIN `PKCS11_SO_PIN`, user PIN
    /// `PKCS11_PIN`).
    InitToken {
        /// The new token's label.
        token: String,
    },
    /// `key csr <KEY> --cn <CN> [--dns <NAME>]... [--out <FILE>]`: a
    /// PKCS#10 certificate request for a mesh identity key.
    Csr {
        /// The key the request is for (a P-256 key file, or a token key).
        key: KeySpec,
        /// The common name asked for.
        cn: String,
        /// The DNS names a server certificate must be valid for.
        dns: Vec<String>,
        /// Where to write the request; `None` is stdout.
        out: Option<PathBuf>,
        /// `--json`: the request in one envelope object.
        json: bool,
    },
}

/// A device subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// `info`.
    Info,
    /// `board`.
    Board,
    /// `manifest [--of <ID>]`: this node's, or a peer's through it.
    Manifest {
        /// The peer (`--of`), asked through the connected board.
        of: Option<[u8; 8]>,
    },
    /// `peers`.
    Peers,
    /// `bind <FILE.wasm> [CHANNEL=TARGET ...]`.
    Bind {
        /// The payload image the binding is for (its SHA-256).
        file: PathBuf,
        /// `CHANNEL=TARGET` specs ([`crate::bindspec`]).
        specs: Vec<String>,
        /// Signing key; `None` sends an unsigned binding.
        key: Option<KeySpec>,
        /// Binding version; `None` uses the current Unix time.
        version: Option<u32>,
    },
    /// `binding`.
    Binding,
    /// `upload`.
    Upload {
        /// Payload image.
        file: PathBuf,
        /// Start after commit.
        start: bool,
        /// Test hook: chunk to corrupt.
        corrupt_chunk: Option<usize>,
        /// Signing key; `None` sends an unsigned commit.
        key: Option<KeySpec>,
        /// Signed version; `None` uses the current Unix time.
        version: Option<u32>,
    },
    /// `trust info`.
    TrustInfo,
    /// `trust claim --key <file>`.
    TrustClaim {
        /// Key whose public key is pinned.
        key: KeySpec,
    },
    /// `start`.
    Start {
        /// Signing key for a control request (`--espnow` only).
        key: Option<KeySpec>,
        /// Control counter; `None` uses the current Unix time in ms.
        counter: Option<u64>,
    },
    /// `stop`.
    Stop {
        /// Signing key for a control request (`--espnow` only).
        key: Option<KeySpec>,
        /// Control counter; `None` uses the current Unix time in ms.
        counter: Option<u64>,
    },
    /// `net`: read one link's addresses, then set what is given.
    Net {
        /// The link.
        link: u8,
        /// New IP address.
        ip: Option<[u8; 4]>,
        /// New MAC address.
        mac: Option<[u8; 6]>,
        /// New pinned peer (`[0; 4]`, 0 to learn it again).
        peer: Option<([u8; 4], u16)>,
    },
    /// `monitor`; `None` runs until interrupted.
    Monitor {
        /// How long to listen.
        seconds: Option<u64>,
        /// Decode sample batches (`--samples`).
        samples: bool,
    },
    /// `reset`.
    Reset,
    /// `fw info`.
    FwInfo,
    /// `fw update`.
    FwUpdate {
        /// Image file (UF2 or raw binary).
        file: PathBuf,
        /// Signing key.
        key: Option<KeySpec>,
        /// Expected version.
        version: Option<middleware::loader::trust::Version>,
        /// Reboot into the new image and confirm it.
        reboot: bool,
    },
    /// `fw reboot`.
    FwReboot {
        /// Signs the request (over Zenoh only).
        key: Option<KeySpec>,
    },
    /// `request <KEY> [TEXT]`: one request with a UTF-8 body (empty if
    /// none); the reply is printed as text, or hex if it is not text.
    Request {
        /// The key.
        key: String,
        /// The body.
        body: String,
    },
    /// `fw confirm`.
    FwConfirm {
        /// Signs the request (over Zenoh only).
        key: Option<KeySpec>,
    },
    /// `os info`: the Linux A/B root's state (sys/os/info).
    OsInfo,
    /// `os update <IMAGE> [CERT] --version N`: write the root image into the
    /// inactive slot and commit it; CERT is the `Os` release's `[cert][sig]`
    /// (a claimed root needs it). `os reboot`, then `os confirm`, finish it.
    OsUpdate {
        /// The squashfs store image.
        file: PathBuf,
        /// The release cert file (`mw-release publish --kind os` output).
        cert: Option<PathBuf>,
        /// The image's version (above the root's floor).
        version: u32,
    },
    /// `os reboot`: the trial boot of the committed root.
    OsReboot {
        /// Signs the request (over Zenoh; a claimed node requires it).
        key: Option<KeySpec>,
    },
    /// `os confirm`: the trial becomes the committed root.
    OsConfirm {
        /// Signs the request (over Zenoh; a claimed node requires it).
        key: Option<KeySpec>,
    },
    /// `os abort`: drop an update in progress (from a trial, reboot back).
    OsAbort {
        /// Signs the request (over Zenoh; a claimed node requires it).
        key: Option<KeySpec>,
    },
    /// `native info`: a Linux node's native payload (sys/native/info).
    NativeInfo,
    /// `native install <EXE> [--start] [--version N]`: sign a native
    /// release of the executable for the node's chip, send it and commit
    /// it.
    NativeInstall {
        /// The executable.
        file: PathBuf,
        /// Run it after the commit.
        start: bool,
        /// Signs the release (and, over Zenoh, the start). Required.
        key: Option<KeySpec>,
        /// The release's version; the Unix time in seconds by default.
        version: Option<u32>,
    },
    /// `native start`.
    NativeStart {
        /// Signs the request (over Zenoh; the node requires it).
        key: Option<KeySpec>,
    },
    /// `native stop`.
    NativeStop {
        /// Signs the request (over Zenoh; the node requires it).
        key: Option<KeySpec>,
    },
    /// `fw abort`.
    FwAbort {
        /// Signs the request (over Zenoh only).
        key: Option<KeySpec>,
    },
    /// `probe [--usb VID:PID]`: ready to update or to flash
    /// ([`crate::ready`]); the port only.
    Probe {
        /// The port's USB id, when the caller knows it.
        usb: Option<crate::ready::UsbId>,
    },
    /// `reflash <FILE> [--version N]`: an application image to the nRF52
    /// bootloader ([`crate::reflash`]); the port only, no device protocol.
    Reflash {
        /// Application image (raw binary).
        file: PathBuf,
        /// Image version, also the anti-rollback floor (0 when not given).
        version: u32,
    },
}

/// Parsed arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    /// Serial port path; empty with [`Cli::udp`] or [`Cli::zenoh`].
    pub port: String,
    /// Over UDP to this `host:port` (the default port filled in) instead
    /// of a serial port.
    pub udp: Option<String>,
    /// Baud rate.
    pub baud: u32,
    /// Per-attempt timeout.
    pub timeout: Duration,
    /// Over ESP-NOW to the device with this MAC, through the bridge on
    /// `port`.
    pub espnow: Option<[u8; 6]>,
    /// Over Zenoh to this board instead of a port.
    pub zenoh: Option<ZenohTarget>,
    /// `--json`: print one envelope object on stdout and nothing else
    /// ([`crate::report::envelope_ok`]) instead of the human report. Set
    /// only for a command with machine output; any other is refused at
    /// parse time ([`Parsed::JsonUnsupported`]).
    pub json: bool,
    /// What to do.
    pub cmd: Cmd,
}

/// Result of a successful parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Run a device command.
    Run(Cli),
    /// Run a local key command.
    Key(KeyCmd),
    /// `scout [--seconds N]`: list the nodes on the local network.
    Scout {
        /// How long to scout.
        seconds: u64,
    },
    /// `wire ...`: build a signal wiring, and with `--port` write it.
    Wire(WireCli),
    /// `auth <login|token|logout|status>`: the sign-in to MW_AUTH_ISSUER.
    Auth(AuthCmd),
    /// `enroll ...`: a mesh certificate from the admin server.
    Enroll(EnrollCli),
    /// `signer [--key <KEYFILE> | --pkcs11 <LABEL>]`: print the signer in
    /// effect ([`crate::signer`]); `None` when none is named anywhere.
    Signer(Option<crate::signer::Setting>),
    /// Print [`HELP`] and exit successfully.
    Help,
    /// `--json` on a command that has no machine output yet: `main` answers
    /// with the error envelope (`json_unsupported`) and status 2 rather
    /// than run the command and print prose where a caller expects one
    /// JSON object. The command line was otherwise valid.
    JsonUnsupported {
        /// The command, as named in the help (`info`, `trust claim`).
        command: String,
    },
}

/// The refusal for `--json` on `command` ([`Parsed::JsonUnsupported`]).
/// Commands join the machine contract one by one (`fleet seen` and
/// `fleet approve` first); until then their report is for people only.
fn json_unsupported(command: String) -> Parsed {
    Parsed::JsonUnsupported { command }
}

/// `mwctl wire`: the wiring and, with a port, where to write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireCli {
    /// The wiring and the local outputs.
    pub request: crate::wire::Request,
    /// Write the payload to the board on this port.
    pub port: Option<String>,
    /// Baud rate.
    pub baud: u32,
    /// Per-attempt timeout.
    pub timeout: Duration,
    /// Start the payload after installing it.
    pub start: bool,
    /// Signing key; `None` sends an unsigned commit.
    pub key: Option<KeySpec>,
    /// Signed version; `None` uses the current Unix time.
    pub version: Option<u32>,
}

/// Probe's per-attempt timeout unless `--timeout` is given.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// The command word: the first argument that is neither an option of the
/// link (`--port`, `--baud`, `--timeout`) nor such an option's value.
fn command_word(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" | "--baud" | "--timeout" => {
                it.next();
            }
            s if s.starts_with('-') => return None,
            s => return Some(s),
        }
    }
    None
}

/// `wire` and `probe`: commands with options of their own, parsed apart
/// from the device commands.
fn parse_wire_or_probe(
    word: &str,
    args: Vec<String>,
    signer: &Result<Option<KeySpec>, String>,
) -> Result<Parsed, String> {
    let mut args = args.into_iter().peekable();
    let mut port = None;
    let mut baud = DEFAULT_BAUD;
    let mut timeout = None;
    let mut usb = None;
    let mut key: Option<KeySpec> = None;
    let mut key_flags = 0;
    let mut version = None;
    let mut start = true;
    let mut seen_word = false;
    let mut request = crate::wire::Request {
        statements: Vec::new(),
        json: None,
        name: None,
        period_ms: None,
        trace: None,
        chip: None,
        out: None,
        emit: None,
    };
    let wire = word == "wire";
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--port" => port = Some(args.next().ok_or("--port needs a path")?),
            "--baud" => baud = number("--baud", args.next())?,
            "--timeout" => {
                timeout = Some(Duration::from_millis(number("--timeout", args.next())?));
            }
            "--usb" if !wire => {
                let v = args.next().ok_or("--usb needs VID:PID such as 303a:1001")?;
                usb = Some(crate::ready::UsbId::parse(&v).ok_or_else(|| {
                    format!("--usb: '{v}' is not VID:PID in hex, such as 303a:1001")
                })?);
            }
            "--json" if wire => {
                request.json = Some(PathBuf::from(args.next().ok_or("--json needs a file")?));
            }
            "--name" if wire => request.name = Some(args.next().ok_or("--name needs a name")?),
            "--period" if wire => request.period_ms = Some(number("--period", args.next())?),
            "--trace" if wire => {
                // The next argument is the channel list unless it is a
                // statement (it has '=') or another option.
                let list = args.next_if(|next| !next.contains('=') && !next.starts_with('-'));
                let names: Vec<String> = list
                    .iter()
                    .flat_map(|l| l.split(','))
                    .map(|name| name.trim().to_string())
                    .collect();
                if names.iter().any(String::is_empty) {
                    return Err(
                        "--trace takes channel names such as a,b (or nothing: every \
                                channel)"
                            .into(),
                    );
                }
                // Every channel, once asked for, stays asked for.
                match &mut request.trace {
                    Some(all) if all.is_empty() => {}
                    Some(some) if !names.is_empty() => some.extend(names),
                    trace => *trace = Some(names),
                }
            }
            "--chip" if wire => request.chip = Some(args.next().ok_or("--chip needs a chip")?),
            "-o" | "--out" if wire => {
                request.out = Some(PathBuf::from(args.next().ok_or("--out needs a file")?));
            }
            "--emit" if wire => {
                let v = args
                    .next()
                    .ok_or("--emit needs statements, json or report")?;
                request.emit =
                    Some(crate::wire::Emit::parse(&v).ok_or_else(|| {
                        format!("--emit: '{v}' is not statements, json or report")
                    })?);
            }
            "--no-start" if wire => start = false,
            "--key" if wire => {
                key = Some(KeySpec::File(PathBuf::from(
                    args.next().ok_or("--key needs a key file")?,
                )));
                key_flags += 1;
            }
            "--pkcs11" if wire => {
                key = Some(KeySpec::Pkcs11(
                    args.next()
                        .ok_or("--pkcs11 needs a key label, e.g. mw-release")?,
                ));
                key_flags += 1;
            }
            "--version" if wire => version = Some(number("--version", args.next())?),
            s if s.starts_with('-') && s != "-" => {
                return Err(format!("unknown option '{s}' for {word}"));
            }
            s if !seen_word && s == word => seen_word = true,
            _ if wire => request.statements.push(a),
            _ => return Err(format!("unexpected argument '{a}'")),
        }
    }
    if baud == 0 {
        return Err("--baud must be positive".into());
    }
    if timeout.is_some_and(|t| t.is_zero()) {
        return Err("--timeout must be positive".into());
    }
    if !wire {
        return Ok(Parsed::Run(Cli {
            port: port.ok_or("probe needs --port <PATH> (mwctl never scans for ports)")?,
            udp: None,
            baud,
            timeout: timeout.unwrap_or(PROBE_TIMEOUT),
            espnow: None,
            zenoh: None,
            // `probe --json` is probe's unknown option, not the global.
            json: false,
            cmd: Cmd::Probe { usb },
        }));
    }
    if key_flags > 1 {
        return Err("give one of --key <KEYFILE> and --pkcs11 <LABEL>".into());
    }
    if request.json.is_some() && !request.statements.is_empty() {
        return Err("give statements or --json <FILE>, not both".into());
    }
    if request.json.is_none() && request.statements.is_empty() {
        return Err(
            "wire needs statements such as button=gpio15,pullup 'lit=not(button)' \
                    gpio25=lit, or --json <FILE>"
                .into(),
        );
    }
    if port.is_none() {
        if request.out.is_none() && request.emit.is_none() {
            return Err(
                "wire needs somewhere to put the payload: --port <PATH> (write it to \
                        the board), -o <FILE.wasm> or --emit statements|json|report"
                    .into(),
            );
        }
        if key.is_some() || version.is_some() || !start {
            return Err(
                "--key, --pkcs11, --version and --no-start apply when writing to a \
                        board (--port)"
                    .into(),
            );
        }
    } else if key.is_none() {
        // Written to a board: signed by the signer setting, if any.
        key = signer.clone()?;
    }
    Ok(Parsed::Wire(WireCli {
        request,
        port,
        baud,
        timeout: timeout.unwrap_or(DEFAULT_TIMEOUT),
        start,
        key,
        version,
    }))
}

/// `mwctl auth` subcommands (feature `auth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthCmd {
    /// Sign in with the device login.
    Login {
        /// Ask for an offline session, whose refresh token keeps working
        /// after the browser session that approved it has gone. True unless
        /// `--short` was given: the decision is made here, so what the
        /// default is can be read off a test. How long either kind lasts is
        /// the provider's to say.
        offline: bool,
    },
    /// Print a valid access token.
    Token,
    /// Forget the sign-in and revoke it.
    Logout,
    /// Say whether, and for how long, mwctl is signed in.
    Status,
}

/// The profiles `enroll --profile` takes, in the admin server's own words.
pub const PROFILES: [&str; 3] = ["node", "tool", "router"];

/// `mwctl enroll`: what to ask the admin server for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollCli {
    /// One of [`PROFILES`].
    pub profile: String,
    /// The certificate's common name.
    pub cn: String,
    /// The key the certificate is for.
    pub key: KeySpec,
    /// DNS names for a server certificate.
    pub dns: Vec<String>,
    /// Where the request, its id and the answer are kept.
    pub out_dir: PathBuf,
    /// `--url`; `None` takes the admin server from `MW_ADMIN_URL`.
    pub url: Option<String>,
    /// `--json`: one envelope object instead of a line of prose.
    pub json: bool,
}

/// The flags `key csr` and `enroll` share. Nothing here reaches a device,
/// so none of the link options apply.
#[derive(Debug, Default)]
struct CertFlags {
    key: Option<KeySpec>,
    keys_given: u8,
    cn: Option<String>,
    dns: Vec<String>,
    out: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    profile: Option<String>,
    url: Option<String>,
    json: bool,
    positional: Vec<String>,
}

/// The flags of `who` (`key csr` or `enroll`). A flag that belongs to the
/// other one is still parsed here and refused by the caller, so the message
/// names the command rather than calling the flag unknown.
fn cert_flags(rest: &[String], who: &str) -> Result<CertFlags, String> {
    let mut f = CertFlags::default();
    let mut it = rest.iter();
    let value = |it: &mut std::slice::Iter<'_, String>, flag: &str| {
        it.next()
            .cloned()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{flag} needs a value"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--key" => {
                f.keys_given += 1;
                f.key = Some(KeySpec::File(value(&mut it, "--key")?.into()));
            }
            "--p256" => {
                f.keys_given += 1;
                f.key = Some(KeySpec::P256File(value(&mut it, "--p256")?.into()));
            }
            "--pkcs11" => {
                f.keys_given += 1;
                f.key = Some(KeySpec::Pkcs11(value(&mut it, "--pkcs11")?));
            }
            "--cn" => f.cn = Some(value(&mut it, "--cn")?),
            "--dns" => f.dns.push(value(&mut it, "--dns")?),
            "--out" => f.out = Some(value(&mut it, "--out")?.into()),
            "--out-dir" => f.out_dir = Some(value(&mut it, "--out-dir")?.into()),
            "--profile" => f.profile = Some(value(&mut it, "--profile")?),
            "--url" => f.url = Some(value(&mut it, "--url")?),
            "--json" => f.json = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option '{other}' for {who}"));
            }
            other => f.positional.push(other.to_owned()),
        }
    }
    Ok(f)
}

/// `key csr <KEY> --cn <CN> [--dns <NAME>]... [--out <FILE>]`: the key is
/// one positional file or one key option.
fn parse_key_csr(rest: &[String]) -> Result<Parsed, String> {
    let mut f = cert_flags(rest, "key csr")?;
    for (flag, given) in [
        ("--profile", f.profile.is_some()),
        ("--url", f.url.is_some()),
        ("--out-dir", f.out_dir.is_some()),
    ] {
        if given {
            return Err(format!(
                "{flag} applies to `mwctl enroll`, not to `key csr`"
            ));
        }
    }
    if f.keys_given > 1 {
        return Err("give one key: <KEYFILE>, --p256 <KEYFILE> or --pkcs11 <LABEL>".into());
    }
    let key = match (f.key, f.positional.len()) {
        (Some(k), 0) => k,
        (Some(_), _) => {
            return Err(format!(
                "unexpected argument '{}' (the key is already named by an option)",
                f.positional[0]
            ));
        }
        (None, 1) => KeySpec::P256File(PathBuf::from(f.positional.remove(0))),
        (None, 0) => {
            return Err(
                "key csr needs the key the request is for: <KEYFILE> or --pkcs11 <LABEL>".into(),
            );
        }
        (None, _) => return Err(format!("unexpected argument '{}'", f.positional[1])),
    };
    Ok(Parsed::Key(KeyCmd::Csr {
        key,
        cn: f
            .cn
            .ok_or("key csr needs --cn <CN>: the certificate's common name")?,
        dns: f.dns,
        out: f.out,
        json: f.json,
    }))
}

/// `enroll --profile <KIND> --cn <CN> <KEY> [--dns <NAME>]... --out-dir <DIR>`.
fn parse_enroll(rest: &[String]) -> Result<Parsed, String> {
    let f = cert_flags(rest, "enroll")?;
    if let Some(extra) = f.positional.first() {
        return Err(format!(
            "unexpected argument '{extra}' (enroll takes only options)"
        ));
    }
    if f.out.is_some() {
        return Err("--out applies to `key csr`; enroll writes into --out-dir".into());
    }
    if f.keys_given > 1 {
        return Err("give one key: --key <KEYFILE>, --p256 <KEYFILE> or --pkcs11 <LABEL>".into());
    }
    let profile = f
        .profile
        .ok_or_else(|| format!("enroll needs --profile: {}", PROFILES.join(", ")))?;
    if !PROFILES.contains(&profile.as_str()) {
        return Err(format!(
            "unknown profile '{profile}': {}",
            PROFILES.join(", ")
        ));
    }
    Ok(Parsed::Enroll(EnrollCli {
        profile,
        cn: f
            .cn
            .ok_or("enroll needs --cn <CN>: the certificate's common name")?,
        key: f.key.ok_or(
            "enroll needs the key the certificate is for: --key <KEYFILE> or --pkcs11 <LABEL>",
        )?,
        dns: f.dns,
        out_dir: f
            .out_dir
            .ok_or("enroll needs --out-dir <DIR>: where the certificate is written")?,
        url: f.url,
        json: f.json,
    }))
}

/// `auth <SUB>`: one subcommand, and `--short` on `login` alone. The
/// provider comes from the environment, so no flag names it. `--offline`,
/// which used to be how an offline session was asked for, is accepted and
/// does nothing, because that is now what a plain `login` gets -- scripts
/// that name it keep working and keep meaning what they meant.
fn parse_auth(rest: &[String]) -> Result<Parsed, String> {
    let (sub, flags) = match rest {
        [s, flags @ ..] => (s.as_str(), flags),
        [] => return Err("auth needs a subcommand: login, token, logout or status".into()),
    };
    let no_flags = |cmd: AuthCmd| match flags.first() {
        Some(extra) => Err(format!(
            "unexpected argument '{extra}' (auth {sub} takes no flags)"
        )),
        None => Ok(cmd),
    };
    Ok(Parsed::Auth(match sub {
        "login" => {
            let mut short = false;
            let mut offline = false;
            for f in flags {
                match f.as_str() {
                    "--short" => short = true,
                    "--offline" => offline = true,
                    other => {
                        return Err(format!(
                            "unexpected argument '{other}' (auth login takes only --short)"
                        ));
                    }
                }
            }
            // Together they ask for opposite sessions, and guessing which one
            // is meant would hand out a credential nobody chose.
            if short && offline {
                return Err(
                    "--short and --offline ask for opposite sessions: --offline is now the default, so give --short alone for the browser-length one"
                        .into(),
                );
            }
            AuthCmd::Login { offline: !short }
        }
        "token" => no_flags(AuthCmd::Token)?,
        "logout" => no_flags(AuthCmd::Logout)?,
        "status" => no_flags(AuthCmd::Status)?,
        other => {
            return Err(format!(
                "unknown auth subcommand '{other}': login, token, logout or status"
            ));
        }
    }))
}

/// Parses a node id: 16 hex digits.
pub fn parse_node(s: &str) -> Option<[u8; 8]> {
    if s.len() != 16 || !s.is_ascii() {
        return None;
    }
    let mut id = [0u8; 8];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(id)
}

fn number<T: std::str::FromStr>(flag: &str, v: Option<String>) -> Result<T, String> {
    let v = v.ok_or_else(|| format!("{flag} needs a value"))?;
    v.parse()
        .map_err(|_| format!("{flag}: '{v}' is not a valid number"))
}

/// Parses the arguments (without the program name), with no signer
/// setting: [`parse_with`] and `Ok(None)`.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, String> {
    parse_with(args, &Ok(None))
}

/// The signer for a command that signs and was given no `--key` or
/// `--pkcs11`: the setting's key, or the setting's error.
fn setting_key(
    signer: &Result<Option<crate::signer::Setting>, String>,
) -> Result<Option<KeySpec>, String> {
    match signer {
        Ok(s) => Ok(s.as_ref().map(|s| s.key.clone())),
        Err(e) => Err(e.clone()),
    }
}

/// `signer [--key <KEYFILE> | --pkcs11 <LABEL>] [--json]`: a flag, else the
/// setting.
fn parse_signer(
    rest: &[String],
    signer: &Result<Option<crate::signer::Setting>, String>,
) -> Result<Parsed, String> {
    let mut key = None;
    let mut keys = 0;
    let mut json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--json" => json = true,
            "--key" => {
                keys += 1;
                key = Some(KeySpec::File(PathBuf::from(
                    it.next().ok_or("--key needs a key file")?,
                )));
            }
            "--pkcs11" => {
                keys += 1;
                key = Some(KeySpec::Pkcs11(
                    it.next()
                        .ok_or("--pkcs11 needs a key label, e.g. mw-release")?
                        .clone(),
                ));
            }
            "--p256" => {
                return Err(
                    "--p256 names a mesh identity key, which signs certificate requests, not \
                     payloads or control requests: it cannot be the signer"
                        .into(),
                );
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for signer")),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }
    if keys > 1 {
        return Err("give one key: --key <KEYFILE> or --pkcs11 <LABEL>".into());
    }
    let setting = match key {
        Some(key) => Some(crate::signer::Setting {
            key,
            source: crate::signer::Source::Flag,
        }),
        None => signer.clone()?,
    };
    if json {
        return Ok(json_unsupported("signer".into()));
    }
    Ok(Parsed::Signer(setting))
}

/// Parses the arguments (without the program name). `signer` is the signer
/// setting ([`crate::signer::load`]): a command that signs and is given no
/// `--key` or `--pkcs11` takes its key, and its error is reported only by
/// such a command (or by `signer`).
pub fn parse_with<I: IntoIterator<Item = String>>(
    args: I,
    signer: &Result<Option<crate::signer::Setting>, String>,
) -> Result<Parsed, String> {
    let args: Vec<String> = args.into_iter().collect();
    if let Some((first, rest)) = args.split_first()
        && first == "signer"
    {
        return parse_signer(rest, signer);
    }
    // `auth` talks to the sign-in provider, never to a device: none of the
    // link flags below apply, so it is parsed on its own.
    if let Some((first, rest)) = args.split_first()
        && first == "auth"
    {
        return parse_auth(rest);
    }
    // `key csr` and `enroll` are about a certificate for a key here: the
    // link options below apply to neither, and both have flags of their own.
    if let Some((first, rest)) = args.split_first()
        && first == "enroll"
    {
        return parse_enroll(rest);
    }
    if let [first, second, rest @ ..] = args.as_slice()
        && first == "key"
        && second == "csr"
    {
        return parse_key_csr(rest);
    }
    if let Some(word @ ("wire" | "probe")) = command_word(&args) {
        let word = word.to_owned();
        return parse_wire_or_probe(&word, args, &setting_key(signer));
    }
    let mut args = args.into_iter();
    let mut port = None;
    let mut baud = None;
    let mut espnow = None;
    let mut udp = None;
    let mut timeout_given: Option<Duration> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut start = false;
    let mut corrupt_chunk = None;
    let mut seconds = None;
    let mut key: Option<KeySpec> = None;
    let mut key_flags = 0;
    let mut version: Option<String> = None;
    let mut counter = None;
    let mut no_reboot = false;
    let mut link: Option<u8> = None;
    let mut net_ip = None;
    let mut net_mac = None;
    let mut net_peer = None;
    let mut samples = false;
    let mut zroute: Option<ZenohRoute> = None;
    let mut zroutes = 0;
    let mut node: Option<[u8; 8]> = None;
    let mut of: Option<[u8; 8]> = None;
    let mut ztarget: Option<[u8; 6]> = None;
    let mut ztls_dir: Option<std::path::PathBuf> = None;
    let mut json = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            // A global with no value, like --help: it changes how the
            // result is printed, not which device is talked to, so it
            // applies to every command and may sit anywhere.
            "--json" => json = true,
            "--port" => port = Some(args.next().ok_or("--port needs a path")?),
            "--udp" => {
                let v = args.next().ok_or("--udp needs HOST[:PORT]")?;
                udp = Some(crate::udp::with_default_port(&v)?);
            }
            "--baud" => baud = Some(number("--baud", args.next())?),
            "--espnow" => {
                let v = args
                    .next()
                    .ok_or("--espnow needs a MAC such as e4:b0:63:81:d3:24")?;
                espnow = Some(
                    crate::bridge::parse_mac(&v)
                        .ok_or_else(|| format!("--espnow: '{v}' is not a MAC"))?,
                );
            }
            "--timeout" => {
                timeout_given = Some(Duration::from_millis(number("--timeout", args.next())?));
            }
            "--start" => start = true,
            "--corrupt-chunk" => corrupt_chunk = Some(number("--corrupt-chunk", args.next())?),
            "--seconds" => seconds = Some(number("--seconds", args.next())?),
            "--key" => {
                key = Some(KeySpec::File(PathBuf::from(
                    args.next().ok_or("--key needs a key file")?,
                )));
                key_flags += 1;
            }
            "--pkcs11" => {
                key = Some(KeySpec::Pkcs11(
                    args.next()
                        .ok_or("--pkcs11 needs a key label, e.g. mw-release")?,
                ));
                key_flags += 1;
            }
            "--p256" => {
                key = Some(KeySpec::P256File(PathBuf::from(
                    args.next().ok_or("--p256 needs a key file")?,
                )));
                key_flags += 1;
            }
            "--version" => version = Some(args.next().ok_or("--version needs a value")?),
            "--no-reboot" => no_reboot = true,
            "--samples" => samples = true,
            "--counter" => counter = Some(number("--counter", args.next())?),
            "--link" => link = Some(number("--link", args.next())?),
            "--ip" => {
                let v = args
                    .next()
                    .ok_or("--ip needs an address such as 192.168.1.50")?;
                net_ip = Some(
                    parse_ipv4(&v).ok_or_else(|| format!("--ip: '{v}' is not an IPv4 address"))?,
                );
            }
            "--mac" => {
                let v = args
                    .next()
                    .ok_or("--mac needs a MAC such as 02:5a:75:b0:00:00")?;
                net_mac = Some(
                    crate::bridge::parse_mac(&v)
                        .ok_or_else(|| format!("--mac: '{v}' is not a MAC"))?,
                );
            }
            "--peer" => {
                let v = args.next().ok_or("--peer needs A.B.C.D:PORT or 'learn'")?;
                net_peer = Some(parse_peer(&v).ok_or_else(|| {
                    format!("--peer: '{v}' is not A.B.C.D:PORT (port 1..65535) or 'learn'")
                })?);
            }
            "--zenoh" => {
                zroute = Some(ZenohRoute::Connect(
                    args.next()
                        .ok_or("--zenoh needs an endpoint such as tcp/192.168.1.10:7447")?,
                ));
                zroutes += 1;
            }
            "--zenoh-tls-dir" => {
                ztls_dir = Some(std::path::PathBuf::from(
                    args.next()
                        .ok_or("--zenoh-tls-dir needs a directory with ca, cert and key")?,
                ));
            }
            "--zenoh-listen" => {
                zroute = Some(ZenohRoute::Listen(
                    args.next()
                        .ok_or("--zenoh-listen needs an endpoint such as tcp/0.0.0.0:7447")?,
                ));
                zroutes += 1;
            }
            "--of" => {
                let v = args.next().ok_or("--of needs a node id (16 hex digits)")?;
                of = Some(
                    parse_node(&v)
                        .ok_or_else(|| format!("--of: '{v}' is not a node id (16 hex digits)"))?,
                );
            }
            "--node" => {
                let v = args
                    .next()
                    .ok_or("--node needs a node id (16 hex digits)")?;
                node = Some(parse_node(&v).ok_or_else(|| {
                    format!("--node: '{v}' is not a node id (16 hex digits, as `info` prints it)")
                })?);
            }
            "--target" => {
                let v = args
                    .next()
                    .ok_or("--target needs a MAC such as 02:d2:65:f8:24:84")?;
                ztarget = Some(
                    crate::bridge::parse_mac(&v)
                        .ok_or_else(|| format!("--target: '{v}' is not a MAC"))?,
                );
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => positional.push(a),
        }
    }
    let baud_given = baud.is_some();
    let baud = baud.unwrap_or(if espnow.is_some() {
        crate::bridge::BAUD
    } else {
        DEFAULT_BAUD
    });
    if baud == 0 {
        return Err("--baud must be positive".into());
    }
    if timeout_given.is_some_and(|t| t.is_zero()) {
        return Err("--timeout must be positive".into());
    }
    let timeout = timeout_given.unwrap_or(DEFAULT_TIMEOUT);
    if zroutes > 1 {
        return Err("give one of --zenoh <ENDPOINT> or --zenoh-listen <ENDPOINT>".into());
    }
    if ztls_dir.is_some() && !matches!(zroute, Some(ZenohRoute::Connect(_))) {
        return Err(
            "--zenoh-tls-dir applies only with --zenoh (a connection to a TLS router)".into(),
        );
    }
    let zenoh = match (zroute, node) {
        (Some(route), Some(node)) => Some(ZenohTarget {
            route,
            node,
            target: ztarget,
            tls_dir: ztls_dir,
            timeout: timeout_given,
        }),
        (Some(_), None) => {
            return Err("--zenoh needs --node <ID> (the board's node id, from `info`)".into());
        }
        (None, Some(_)) => return Err("--node applies only with --zenoh or --zenoh-listen".into()),
        (None, None) if ztarget.is_some() => {
            return Err("--target applies only with --zenoh or --zenoh-listen".into());
        }
        (None, None) => None,
    };
    if zenoh.is_some() && espnow.is_some() {
        return Err("--espnow and --zenoh exclude each other".into());
    }
    if zenoh.is_some() && udp.is_some() {
        return Err("--udp and --zenoh exclude each other".into());
    }
    let mut pos = positional.into_iter();
    let first = pos.next().ok_or("no command given")?;
    // Two-word commands are named "trust info", "key new", ...
    let name = match first.as_str() {
        "trust" | "key" | "fw" | "os" | "native" => {
            let sub = pos
                .next()
                .ok_or_else(|| format!("'{first}' needs a subcommand"))?;
            format!("{first} {sub}")
        }
        _ => first,
    };
    if name == "scout" {
        if port.is_some() || udp.is_some() || espnow.is_some() || zenoh.is_some() || baud_given {
            return Err(
                "scout finds the nodes itself: drop --port, --udp, --espnow and --zenoh".into(),
            );
        }
        let other = start
            || corrupt_chunk.is_some()
            || key.is_some()
            || version.is_some()
            || counter.is_some()
            || no_reboot
            || samples
            || link.is_some()
            || net_ip.is_some()
            || net_mac.is_some()
            || net_peer.is_some()
            || of.is_some();
        if other {
            return Err("scout takes only --seconds <N>".into());
        }
        if let Some(extra) = pos.next() {
            return Err(format!("unexpected argument '{extra}'"));
        }
        let seconds = seconds.unwrap_or(crate::scout::DEFAULT_SECONDS);
        if seconds == 0 {
            return Err("--seconds must be positive".into());
        }
        if json {
            return Ok(json_unsupported(name));
        }
        return Ok(Parsed::Scout { seconds });
    }
    let only = |flag: &str, set: bool, cmds: &[&str]| {
        if set && !cmds.contains(&name.as_str()) {
            Err(format!("{flag} applies only to '{}'", cmds.join("' or '")))
        } else {
            Ok(())
        }
    };
    if zenoh.is_some()
        && matches!(
            name.as_str(),
            "trust claim" | "monitor" | "reset" | "key new" | "key pub" | "key init-token"
        )
    {
        return Err(format!(
            "'{name}' does not go over Zenoh; use the board's serial port"
        ));
    }
    only("--start", start, &["upload", "native install"])?;
    only("--corrupt-chunk", corrupt_chunk.is_some(), &["upload"])?;
    only("--seconds", seconds.is_some(), &["monitor"])?;
    only("--samples", samples, &["monitor"])?;
    if key_flags > 1 {
        return Err("give one key: --key <KEYFILE> or --pkcs11 <LABEL>".into());
    }
    let key_cmds: &[&str] = if zenoh.is_some() {
        &[
            "upload",
            "bind",
            "start",
            "stop",
            "fw update",
            "fw reboot",
            "fw confirm",
            "fw abort",
            "os reboot",
            "os confirm",
            "os abort",
            "native install",
            "native start",
            "native stop",
        ]
    } else {
        &[
            "upload",
            "bind",
            "trust claim",
            "start",
            "stop",
            "fw update",
            "native install",
        ]
    };
    match &key {
        Some(KeySpec::File(_)) => only("--key", true, key_cmds)?,
        Some(KeySpec::Pkcs11(_)) => only(
            "--pkcs11",
            true,
            &[key_cmds, &["key new", "key pub"]].concat(),
        )?,
        // A mesh identity key is made and read by `key new`/`key pub`; it
        // signs certificate requests (`key csr`, `enroll`), never a payload
        // or a control request, so it is in no other command's list.
        Some(KeySpec::P256File(_)) => only("--p256", true, &["key new", "key pub"])?,
        None => {}
    }
    let control = matches!(name.as_str(), "start" | "stop");
    // A command that signs and was given no key takes the signer setting.
    // Over a serial port or UDP, start and stop are not signed.
    let signs =
        key_cmds.contains(&name.as_str()) && !(control && espnow.is_none() && zenoh.is_none());
    if key.is_none() && signs {
        key = setting_key(signer)?;
    }
    only(
        "--version",
        version.is_some(),
        &[
            "upload",
            "bind",
            "fw update",
            "reflash",
            "os update",
            "native install",
        ],
    )?;
    only("--no-reboot", no_reboot, &["fw update"])?;
    let fw_version = match (&version, name.as_str()) {
        (Some(v), "fw update") => Some(
            crate::fw::parse_version(v)
                .ok_or_else(|| format!("--version: '{v}' is not MAJOR.MINOR (each 0..65535)"))?,
        ),
        _ => None,
    };
    let version: Option<u32> = match (version, name.as_str()) {
        (Some(v), "upload" | "bind" | "reflash" | "os update" | "native install") => {
            Some(number("--version", Some(v))?)
        }
        _ => None,
    };
    let os_version = version;
    if name == "reflash" && (espnow.is_some() || zenoh.is_some() || udp.is_some()) {
        return Err(
            "'reflash' talks to the nRF52 bootloader over --port only; drop --espnow, --zenoh and --udp"
                .into(),
        );
    }
    if name.starts_with("fw ") && espnow.is_some() {
        return Err(format!(
            "'{name}' goes over the serial port only; drop --espnow and use the device's own port"
        ));
    }
    only("--counter", counter.is_some(), &["start", "stop"])?;
    only("--link", link.is_some(), &["net"])?;
    only("--ip", net_ip.is_some(), &["net"])?;
    only("--mac", net_mac.is_some(), &["net"])?;
    only("--peer", net_peer.is_some(), &["net"])?;
    only("--of", of.is_some(), &["manifest"])?;
    if zenoh.is_some() {
        let signed = matches!(
            name.as_str(),
            "upload"
                | "start"
                | "stop"
                | "fw update"
                | "fw reboot"
                | "fw confirm"
                | "fw abort"
                | "os reboot"
                | "os confirm"
                | "os abort"
                | "native install"
                | "native start"
                | "native stop"
        );
        if signed && key.is_none() {
            return Err(format!(
                "over Zenoh a claimed board accepts '{name}' only signed by its pinned key, so it needs a signer: {}",
                crate::signer::HOW
            ));
        }
    }
    if version.is_some()
        && key.is_none()
        && !matches!(name.as_str(), "bind" | "reflash" | "os update")
    {
        return Err(format!(
            "--version needs a signer: {} (only signed commits carry a version)",
            crate::signer::HOW
        ));
    }
    if counter.is_some() && key.is_none() {
        return Err(format!(
            "--counter needs a signer: {} (only signed control requests carry a counter)",
            crate::signer::HOW
        ));
    }
    if control && key.is_some() && espnow.is_none() && zenoh.is_none() {
        return Err(format!(
            "'{name} --key' signs a control request for --espnow or --zenoh; over serial '{name}' needs no signature"
        ));
    }
    if espnow.is_some() && key.is_none() && (control || name == "upload") {
        return Err(format!(
            "over ESP-NOW a claimed device accepts '{name}' only signed by its pinned key, so it needs a signer: {}",
            crate::signer::HOW
        ));
    }
    let key_arg = |pos: &mut std::vec::IntoIter<String>, key: Option<KeySpec>, cmd: &str| match key
    {
        Some(k) => Ok(k),
        None => pos
            .next()
            .map(|f| KeySpec::File(PathBuf::from(f)))
            .ok_or_else(|| format!("{cmd} needs a key file (or --pkcs11 <LABEL>)")),
    };
    let local = match name.as_str() {
        "key new" => Some(KeyCmd::New {
            key: key_arg(&mut pos, key.clone(), "key new")?,
        }),
        "key pub" => Some(KeyCmd::Pub {
            key: key_arg(&mut pos, key.clone(), "key pub")?,
        }),
        "key init-token" => Some(KeyCmd::InitToken {
            token: pos
                .next()
                .ok_or("key init-token needs the new token's label")?,
        }),
        _ => None,
    };
    if let Some(k) = local {
        if let Some(extra) = pos.next() {
            return Err(format!("unexpected argument '{extra}'"));
        }
        if json {
            return Ok(json_unsupported(name));
        }
        return Ok(Parsed::Key(k));
    }
    let cmd = match name.as_str() {
        "info" => Cmd::Info,
        "board" => Cmd::Board,
        "manifest" => Cmd::Manifest { of },
        "peers" => Cmd::Peers,
        "bind" => Cmd::Bind {
            file: PathBuf::from(pos.next().ok_or("bind needs the payload's .wasm file")?),
            specs: pos.by_ref().collect(),
            key,
            version,
        },
        "binding" => Cmd::Binding,
        "upload" => Cmd::Upload {
            file: PathBuf::from(pos.next().ok_or("upload needs a .wasm file")?),
            start,
            corrupt_chunk,
            key,
            version,
        },
        "trust info" => Cmd::TrustInfo,
        "trust claim" => Cmd::TrustClaim {
            key: key.ok_or_else(|| {
                format!(
                    "trust claim pins the signer's public key, so it needs a signer: {}",
                    crate::signer::HOW
                )
            })?,
        },
        "start" => Cmd::Start { key, counter },
        "stop" => Cmd::Stop { key, counter },
        "net" => Cmd::Net {
            link: link.unwrap_or(0),
            ip: net_ip,
            mac: net_mac,
            peer: net_peer,
        },
        "monitor" => Cmd::Monitor { seconds, samples },
        "reset" => Cmd::Reset,
        "fw info" => Cmd::FwInfo,
        "fw update" => Cmd::FwUpdate {
            file: PathBuf::from(
                pos.next()
                    .ok_or("fw update needs an image file (.uf2 or .bin)")?,
            ),
            key,
            version: fw_version,
            reboot: !no_reboot,
        },
        "fw reboot" => Cmd::FwReboot { key },
        "request" => Cmd::Request {
            key: pos.next().ok_or("request needs a key")?,
            body: pos.next().unwrap_or_default(),
        },
        "fw confirm" => Cmd::FwConfirm { key },
        "os info" => Cmd::OsInfo,
        "os update" => Cmd::OsUpdate {
            file: PathBuf::from(pos.next().ok_or("os update needs a root image file")?),
            cert: pos.next().map(PathBuf::from),
            version: os_version.ok_or("os update needs --version N (the root's version)")?,
        },
        "os reboot" => Cmd::OsReboot { key },
        "os confirm" => Cmd::OsConfirm { key },
        "os abort" => Cmd::OsAbort { key },
        "fw abort" => Cmd::FwAbort { key },
        "native info" => Cmd::NativeInfo,
        "native install" => Cmd::NativeInstall {
            file: PathBuf::from(pos.next().ok_or("native install needs an executable file")?),
            start,
            // On every link: a node runs no native code its key did not sign.
            key: Some(key.ok_or_else(|| {
                format!(
                    "a node takes a native payload only signed by its pinned key, so 'native install' needs a signer: {}",
                    crate::signer::HOW
                )
            })?),
            version,
        },
        "native start" => Cmd::NativeStart { key },
        "native stop" => Cmd::NativeStop { key },
        "reflash" => Cmd::Reflash {
            file: PathBuf::from(
                pos.next()
                    .ok_or("reflash needs the application image file")?,
            ),
            version: version.unwrap_or(0),
        },
        other => return Err(format!("unknown command '{other}'")),
    };
    if let Some(extra) = pos.next() {
        return Err(format!("unexpected argument '{extra}'"));
    }
    if espnow.is_some() && matches!(cmd, Cmd::Monitor { .. } | Cmd::Reset) {
        return Err(format!(
            "'{name}' does not go over the air; drop --espnow and use the device's own port"
        ));
    }
    if udp.is_some() {
        if port.is_some() || baud_given || espnow.is_some() || zenoh.is_some() {
            return Err(
                "--udp replaces --port, --baud, --espnow and --zenoh; give only one link".into(),
            );
        }
        if matches!(cmd, Cmd::Reset) || name.starts_with("fw ") {
            return Err(format!(
                "'{name}' needs the board's serial port; drop --udp and use --port"
            ));
        }
        if json {
            return Ok(json_unsupported(name));
        }
        return Ok(Parsed::Run(Cli {
            port: String::new(),
            udp,
            baud,
            timeout,
            espnow,
            zenoh,
            json,
            cmd,
        }));
    }
    let port = match (&zenoh, port) {
        (Some(_), Some(_)) => return Err("--port and --zenoh exclude each other".into()),
        (Some(_), None) => String::new(),
        (None, port) => {
            port.ok_or("--port <PATH> (or --udp <HOST>) is required (mwctl never scans for ports)")?
        }
    };
    if json {
        return Ok(json_unsupported(name));
    }
    Ok(Parsed::Run(Cli {
        port,
        udp,
        baud,
        timeout,
        espnow,
        zenoh,
        json,
        cmd,
    }))
}

/// `A.B.C.D`.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let a: std::net::Ipv4Addr = s.parse().ok()?;
    Some(a.octets())
}

/// `A.B.C.D:PORT` (port 1..=65535), or `learn` for 0.0.0.0:0.
pub fn parse_peer(s: &str) -> Option<([u8; 4], u16)> {
    if s == "learn" {
        return Some(([0; 4], 0));
    }
    let a: std::net::SocketAddrV4 = s.parse().ok()?;
    if a.port() == 0 || a.ip().is_unspecified() {
        return None;
    }
    Some((a.ip().octets(), a.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cl8_net_reads_or_sets_a_link() {
        assert_eq!(
            run("--udp 192.168.1.50 net").cmd,
            Cmd::Net {
                link: 0,
                ip: None,
                mac: None,
                peer: None
            }
        );
        assert_eq!(
            run("--udp 192.168.1.50 net --link 1 --ip 192.168.2.51 --mac 02:5a:75:b0:00:11 --peer 10.0.1.9:7000").cmd,
            Cmd::Net {
                link: 1,
                ip: Some([192, 168, 2, 51]),
                mac: Some([0x02, 0x5a, 0x75, 0xb0, 0x00, 0x11]),
                peer: Some(([10, 0, 1, 9], 7000)),
            }
        );
        assert_eq!(
            run("--udp h net --peer learn").cmd,
            Cmd::Net {
                link: 0,
                ip: None,
                mac: None,
                peer: Some(([0; 4], 0))
            }
        );
        assert!(
            p("--udp h net --peer 10.0.0.1")
                .unwrap_err()
                .contains("--peer")
        );
        assert!(
            p("--udp h net --peer 0.0.0.0:5")
                .unwrap_err()
                .contains("--peer")
        );
        assert!(
            p("--udp h net --ip 300.1.1.1")
                .unwrap_err()
                .contains("--ip")
        );
        assert!(
            p("--udp h info --link 1")
                .unwrap_err()
                .contains("applies only to 'net'")
        );
        assert!(p("--udp h net --link x").unwrap_err().contains("--link"));
    }

    #[test]
    fn key_csr_names_one_key_and_a_common_name() {
        assert_eq!(
            p("key csr router.key --cn mesh.example --dns mesh.example --out r.csr"),
            Ok(Parsed::Key(KeyCmd::Csr {
                key: KeySpec::P256File("router.key".into()),
                cn: "mesh.example".into(),
                dns: vec!["mesh.example".into()],
                out: Some("r.csr".into()),
                json: false,
            }))
        );
        // The key may be named by an option instead, and --dns repeats.
        assert_eq!(
            p("key csr --pkcs11 mesh-id --cn tool-laptop --dns a.example --dns b.example --json"),
            Ok(Parsed::Key(KeyCmd::Csr {
                key: KeySpec::Pkcs11("mesh-id".into()),
                cn: "tool-laptop".into(),
                dns: vec!["a.example".into(), "b.example".into()],
                out: None,
                json: true,
            }))
        );
        assert_eq!(
            p("key csr --p256 id.key --cn tool-x"),
            p("key csr id.key --cn tool-x"),
            "--p256 <FILE> and a positional file are the same key"
        );
        for (line, want) in [
            ("key csr --cn tool-x", "needs the key"),
            ("key csr id.key", "needs --cn"),
            (
                "key csr id.key other.key --cn tool-x",
                "unexpected argument",
            ),
            (
                "key csr --p256 id.key other.key --cn tool-x",
                "already named",
            ),
            ("key csr --p256 a --pkcs11 b --cn tool-x", "give one key"),
            ("key csr id.key --cn", "--cn needs a value"),
            ("key csr id.key --cn tool-x --dns", "--dns needs a value"),
            (
                "key csr id.key --cn tool-x --profile node",
                "applies to `mwctl enroll`",
            ),
            (
                "key csr id.key --cn tool-x --out-dir d",
                "applies to `mwctl enroll`",
            ),
            (
                "key csr id.key --cn tool-x --port /dev/ttyUSB0",
                "unknown option",
            ),
        ] {
            let e = p(line).unwrap_err();
            assert!(e.contains(want), "{line}: {e} (wanted {want})");
        }
    }

    #[test]
    fn enroll_needs_a_profile_a_name_a_key_and_somewhere_to_write() {
        assert_eq!(
            p(
                "enroll --profile router --cn mesh.example --p256 r.key --dns mesh.example --out-dir /tmp/r"
            ),
            Ok(Parsed::Enroll(EnrollCli {
                profile: "router".into(),
                cn: "mesh.example".into(),
                key: KeySpec::P256File("r.key".into()),
                dns: vec!["mesh.example".into()],
                out_dir: "/tmp/r".into(),
                url: None,
                json: false,
            }))
        );
        assert_eq!(
            p(
                "enroll --profile node --cn kd240-0a1b2c3d4e5f6071 --key b.key --out-dir d --url https://admin.example --json"
            ),
            Ok(Parsed::Enroll(EnrollCli {
                profile: "node".into(),
                cn: "kd240-0a1b2c3d4e5f6071".into(),
                key: KeySpec::File("b.key".into()),
                dns: Vec::new(),
                out_dir: "d".into(),
                url: Some("https://admin.example".into()),
                json: true,
            }))
        );
        for (line, want) in [
            ("enroll --cn tool-x --p256 k --out-dir d", "needs --profile"),
            (
                "enroll --profile tools --cn tool-x --p256 k --out-dir d",
                "unknown profile",
            ),
            ("enroll --profile tool --p256 k --out-dir d", "needs --cn"),
            (
                "enroll --profile tool --cn tool-x --out-dir d",
                "needs the key",
            ),
            (
                "enroll --profile tool --cn tool-x --p256 k",
                "needs --out-dir",
            ),
            (
                "enroll --profile tool --cn tool-x --p256 k --out-dir d --out f",
                "--out applies to",
            ),
            (
                "enroll --profile tool --cn tool-x --p256 k --pkcs11 l --out-dir d",
                "give one key",
            ),
            (
                "enroll --profile tool --cn tool-x --p256 k --out-dir d extra",
                "unexpected argument",
            ),
            ("enroll --profile", "--profile needs a value"),
        ] {
            let e = p(line).unwrap_err();
            assert!(e.contains(want), "{line}: {e} (wanted {want})");
        }
        // Every profile the help names parses.
        for profile in PROFILES {
            let line = format!("enroll --profile {profile} --cn tool-x --p256 k --out-dir d");
            assert!(matches!(p(&line), Ok(Parsed::Enroll(_))), "{line}");
        }
    }

    #[test]
    fn a_mesh_key_is_for_the_certificate_commands_only() {
        assert_eq!(
            p("key new --p256 id.key"),
            Ok(Parsed::Key(KeyCmd::New {
                key: KeySpec::P256File("id.key".into())
            }))
        );
        assert_eq!(
            p("key pub --p256 id.key"),
            Ok(Parsed::Key(KeyCmd::Pub {
                key: KeySpec::P256File("id.key".into())
            }))
        );
        for line in [
            "--port /dev/ttyUSB0 upload p.wasm --p256 id.key",
            "--port /dev/ttyUSB0 trust claim --p256 id.key",
            "--port /dev/ttyUSB0 --espnow e4:b0:63:81:d3:24 start --p256 id.key",
        ] {
            let e = p(line).unwrap_err();
            assert!(e.contains("--p256"), "{line}: {e}");
        }
        assert!(
            p("key new --p256 a --pkcs11 b")
                .unwrap_err()
                .contains("one key")
        );
        assert_eq!(
            KeySpec::P256File("id.key".into()).to_string(),
            "id.key",
            "a key spec names the file, never its contents"
        );
    }

    #[test]
    fn auth_takes_one_subcommand_and_short_on_login_alone() {
        // THE DEFAULT: a plain login asks for an offline session.
        assert_eq!(
            p("auth login"),
            Ok(Parsed::Auth(AuthCmd::Login { offline: true }))
        );
        assert_eq!(
            p("auth login --short"),
            Ok(Parsed::Auth(AuthCmd::Login { offline: false }))
        );
        // --offline is the old name for what a plain login now does: taken,
        // and the same command as one without it.
        assert_eq!(
            p("auth login --offline"),
            Ok(Parsed::Auth(AuthCmd::Login { offline: true }))
        );
        assert!(
            p("auth login --short --offline")
                .unwrap_err()
                .contains("opposite sessions")
        );
        assert_eq!(p("auth token"), Ok(Parsed::Auth(AuthCmd::Token)));
        assert_eq!(p("auth logout"), Ok(Parsed::Auth(AuthCmd::Logout)));
        assert_eq!(p("auth status"), Ok(Parsed::Auth(AuthCmd::Status)));
        assert!(p("auth").unwrap_err().contains("needs a subcommand"));
        assert!(
            p("auth sudo")
                .unwrap_err()
                .contains("unknown auth subcommand")
        );
        assert!(
            p("auth login --port /dev/x")
                .unwrap_err()
                .contains("only --short")
        );
        // The session's length is a sign-in's choice, so neither flag
        // belongs to anything else.
        for c in [
            "auth token --short",
            "auth status --short",
            "auth token --offline",
            "auth status --offline",
        ] {
            assert!(p(c).unwrap_err().contains("takes no flags"), "{c}");
        }
        assert!(HELP.contains("auth login [--short]"));
        assert!(HELP.contains("auth login --short"));
        // The help says which one a plain login is, and that the old flag
        // still names it.
        assert!(HELP.contains("--offline is still accepted"));
    }

    #[test]
    fn h4_scout_needs_no_link_and_takes_only_seconds() {
        assert_eq!(p("scout"), Ok(Parsed::Scout { seconds: 1 }));
        assert_eq!(crate::scout::DEFAULT_SECONDS, 1);
        assert!(HELP.contains("scouting for N s\n                               [default 1]"));
        assert_eq!(p("scout --seconds 10"), Ok(Parsed::Scout { seconds: 10 }));
        assert_eq!(p("--seconds 1 scout"), Ok(Parsed::Scout { seconds: 1 }));
        assert!(p("scout --seconds 0").unwrap_err().contains("positive"));
        assert!(p("--port p scout").unwrap_err().contains("drop --port"));
        assert!(p("--udp h scout").unwrap_err().contains("drop --port"));
        assert!(p("scout --key k").unwrap_err().contains("only --seconds"));
        assert!(
            p("scout extra")
                .unwrap_err()
                .contains("unexpected argument")
        );
        // --seconds still belongs to monitor elsewhere.
        assert!(
            p("--port p info --seconds 2")
                .unwrap_err()
                .contains("applies only to 'monitor'")
        );
    }

    fn p(s: &str) -> Result<Parsed, String> {
        parse(s.split_whitespace().map(String::from))
    }

    /// [`parse_with`] with the signer setting `value` from MW_SIGNER.
    fn ps(s: &str, value: &str) -> Result<Parsed, String> {
        let setting = crate::signer::resolve(Some(value), None);
        parse_with(s.split_whitespace().map(String::from), &setting)
    }

    fn runs(s: &str, value: &str) -> Cli {
        match ps(s, value) {
            Ok(Parsed::Run(c)) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn the_signer_setting_signs_every_command_that_signs() {
        let tok = || Some(KeySpec::Pkcs11("mw-payload".into()));
        let v = "pkcs11:mw-payload";
        match runs("--port p upload a.wasm", v).cmd {
            Cmd::Upload { key, .. } => assert_eq!(key, tok()),
            other => panic!("{other:?}"),
        }
        match runs("--port p bind a.wasm x=key:a/b", v).cmd {
            Cmd::Bind { key, .. } => assert_eq!(key, tok()),
            other => panic!("{other:?}"),
        }
        match runs("--port p fw update a.uf2", v).cmd {
            Cmd::FwUpdate { key, .. } => assert_eq!(key, tok()),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            runs("--port p trust claim", v).cmd,
            Cmd::TrustClaim {
                key: KeySpec::Pkcs11("mw-payload".into())
            }
        );
        // --version and --counter need a signer, and have one.
        match runs("--port p upload a.wasm --version 3", v).cmd {
            Cmd::Upload { key, version, .. } => assert_eq!((key, version), (tok(), Some(3))),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            runs("--port p --espnow e4:b0:63:81:d3:24 stop --counter 5", v).cmd,
            Cmd::Stop {
                key: tok(),
                counter: Some(5)
            }
        );
        for (s, want) in [
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw reboot",
                Cmd::FwReboot { key: tok() },
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw confirm",
                Cmd::FwConfirm { key: tok() },
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw abort",
                Cmd::FwAbort { key: tok() },
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 os reboot",
                Cmd::OsReboot { key: tok() },
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 start",
                Cmd::Start {
                    key: tok(),
                    counter: None,
                },
            ),
        ] {
            assert_eq!(runs(s, v).cmd, want, "{s}");
        }
        // The setting is a bare path, a file key.
        match runs("--port p upload a.wasm", "/k/a.key").cmd {
            Cmd::Upload { key, .. } => assert_eq!(key, Some(KeySpec::File("/k/a.key".into()))),
            other => panic!("{other:?}"),
        }
        // wire signs what it writes to a board, and nothing without one.
        let w = |s: &str| match ps(s, v) {
            Ok(Parsed::Wire(w)) => w,
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(w("--port p wire gpio25=1").key, tok());
        assert_eq!(w("wire gpio25=1 -o a.wasm").key, None);
    }

    #[test]
    fn a_flag_wins_over_the_setting_and_unsigned_requests_stay_unsigned() {
        let v = "pkcs11:mw-payload";
        match runs("--port p upload a.wasm --key k.key", v).cmd {
            Cmd::Upload { key, .. } => assert_eq!(key, Some(KeySpec::File("k.key".into()))),
            other => panic!("{other:?}"),
        }
        match runs("--port p upload a.wasm --pkcs11 other", v).cmd {
            Cmd::Upload { key, .. } => assert_eq!(key, Some(KeySpec::Pkcs11("other".into()))),
            other => panic!("{other:?}"),
        }
        // Over a serial port start and stop are not signed: no key, no error.
        assert_eq!(
            runs("--port p start", v).cmd,
            Cmd::Start {
                key: None,
                counter: None
            }
        );
        assert_eq!(
            runs("--udp 10.0.0.2 stop", v).cmd,
            Cmd::Stop {
                key: None,
                counter: None
            }
        );
        // Commands that never sign take nothing from it.
        assert_eq!(runs("--port p info", v).cmd, Cmd::Info);
        assert_eq!(
            runs("--port p fw reboot", v).cmd,
            Cmd::FwReboot { key: None }
        );
    }

    #[test]
    fn a_bad_setting_is_an_error_only_where_a_signer_is_needed() {
        let bad = "p256:/k/id.key";
        assert_eq!(runs("--port p info", bad).cmd, Cmd::Info);
        assert!(
            runs("--port p start", bad).cmd
                == Cmd::Start {
                    key: None,
                    counter: None
                }
        );
        let e = ps("--port p upload a.wasm", bad).unwrap_err();
        assert!(
            e.starts_with("MW_SIGNER: ") && e.contains("mesh identity key"),
            "{e}"
        );
        // A flag needs no setting, so a bad one does not matter.
        assert!(ps("--port p upload a.wasm --key k", bad).is_ok());
    }

    #[test]
    fn a_missing_signer_names_the_one_setting() {
        for s in [
            "--port p trust claim",
            "--port p upload a.wasm --version 3",
            "--port p --espnow e4:b0:63:81:d3:24 start",
            "--zenoh tcp/h:7447 --node 310441d265f82484 upload a.wasm",
            "--zenoh tcp/h:7447 --node 310441d265f82484 os abort",
        ] {
            let e = p(s).unwrap_err();
            assert!(
                e.contains(
                    "needs a signer: set MW_SIGNER (pkcs11:<LABEL> or a key file) or pass --key/--pkcs11"
                ),
                "{s}: {e}"
            );
        }
    }

    #[test]
    fn signer_prints_the_setting_in_effect() {
        let env = |v: &str| crate::signer::resolve(Some(v), None);
        let sig = |s: &str, v: &str| parse_with(s.split_whitespace().map(String::from), &env(v));
        assert_eq!(
            sig("signer", "pkcs11:mw-payload"),
            Ok(Parsed::Signer(Some(crate::signer::Setting {
                key: KeySpec::Pkcs11("mw-payload".into()),
                source: crate::signer::Source::Env,
            })))
        );
        assert_eq!(p("signer"), Ok(Parsed::Signer(None)));
        assert_eq!(
            sig("signer --key k.key", "pkcs11:mw-payload"),
            Ok(Parsed::Signer(Some(crate::signer::Setting {
                key: KeySpec::File("k.key".into()),
                source: crate::signer::Source::Flag,
            })))
        );
        assert_eq!(
            p("signer --pkcs11 mw"),
            Ok(Parsed::Signer(Some(crate::signer::Setting {
                key: KeySpec::Pkcs11("mw".into()),
                source: crate::signer::Source::Flag,
            })))
        );
        for (s, why) in [
            ("signer --p256 id.key", "mesh identity key"),
            ("signer --key a --pkcs11 b", "give one"),
            ("signer extra", "unexpected argument 'extra'"),
            ("signer --port p", "unknown option '--port' for signer"),
            ("signer --key", "--key needs"),
        ] {
            let e = p(s).unwrap_err();
            assert!(e.contains(why), "{s}: {e}");
        }
        assert!(
            sig("signer", "nope:x")
                .unwrap_err()
                .starts_with("MW_SIGNER: ")
        );
        assert_eq!(
            p("signer --json"),
            Ok(Parsed::JsonUnsupported {
                command: "signer".into()
            })
        );
    }

    #[test]
    fn help_names_the_signer_setting() {
        assert!(
            HELP.contains("trust claim [--key <KEYFILE> | --pkcs11 <LABEL>]"),
            "stale trust claim"
        );
        assert!(HELP.contains("mwctl signer"));
        assert!(HELP.contains("MW_SIGNER"));
        assert!(HELP.contains("~/.config/mwctl/config.toml"));
        assert!(HELP.contains("signer = \"pkcs11:"));
    }

    fn run(s: &str) -> Cli {
        match p(s) {
            Ok(Parsed::Run(c)) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn json_is_global_anywhere() {
        // Like --port and --timeout: before the command, after it, or
        // between the words of a two-word command.
        for s in [
            "--json --port p info",
            "--port p --json info",
            "--port p info --json",
            "--port p --json fw info",
            "--port p fw --json info",
            "--port p fw info --json",
            "--json --udp 10.0.0.2 info",
        ] {
            let command = if s.contains("fw") { "fw info" } else { "info" };
            assert_eq!(
                p(s),
                Ok(Parsed::JsonUnsupported {
                    command: command.into()
                }),
                "{s}"
            );
        }
        // Not asked for, not set. A command line --json makes invalid was
        // invalid without it: usage errors come first.
        assert!(!run("--port p --timeout 250 upload x.wasm").json);
        assert_eq!(
            p("--json --timeout 250 upload x.wasm"),
            p("--timeout 250 upload x.wasm")
        );
        // No command has machine output before `fleet` (P1-8): each is
        // refused by name, the local and node-less ones included.
        for (s, command) in [
            ("--json key pub k.key", "key pub"),
            ("scout --json", "scout"),
            (
                "--json --zenoh tcp/h:7447 --node 0102030405060708 info",
                "info",
            ),
        ] {
            assert_eq!(
                p(s),
                Ok(Parsed::JsonUnsupported {
                    command: command.into()
                }),
                "{s}"
            );
        }
        // `fleet seen` and `fleet approve` (P1-8, P1-9) read it the same
        // wherever it sits: the two orders parse alike, and --json is
        // never the unknown option.
        for cmd in ["fleet seen", "fleet approve"] {
            let after = p(&format!("{cmd} --json"));
            let before = p(&format!("--json {cmd}"));
            assert_eq!(after, before, "{cmd}");
            if let Err(e) = after {
                assert!(
                    !e.contains("--json"),
                    "--json is a global, not an unknown option: {e}"
                );
            }
        }
        // The two commands parsed apart keep their own meaning: wire's
        // --json takes a file, probe has none.
        assert_eq!(
            wire("wire --json lamp.json -o lamp.wasm").request.json,
            Some(PathBuf::from("lamp.json"))
        );
        assert!(
            p("--port p probe --json")
                .unwrap_err()
                .contains("unknown option '--json' for probe")
        );
    }

    #[test]
    fn request_takes_a_key_and_an_optional_text_body() {
        assert_eq!(
            run("--port p request sys/zenoh/endpoint tcp/192.168.1.10:7447").cmd,
            Cmd::Request {
                key: "sys/zenoh/endpoint".into(),
                body: "tcp/192.168.1.10:7447".into()
            }
        );
        assert_eq!(
            run("--port p request sys/info").cmd,
            Cmd::Request {
                key: "sys/info".into(),
                body: String::new()
            }
        );
        assert!(p("--port p request").is_err());
    }

    #[test]
    fn o9_espnow_selects_the_bridge_and_refuses_local_commands() {
        let c = run("--port /dev/ttyUSB0 --espnow e4:b0:63:81:d3:24 upload a.wasm --key k --start");
        assert_eq!(c.espnow, Some([0xe4, 0xb0, 0x63, 0x81, 0xd3, 0x24]));
        assert_eq!(c.baud, crate::bridge::BAUD);
        assert_eq!(
            run("--port p --espnow e4:b0:63:81:d3:24 --baud 115200 info").baud,
            115_200
        );
        assert_eq!(run("--port p info").espnow, None);
        assert_eq!(
            run("--port p --espnow e4:b0:63:81:d3:24 trust claim --key k").cmd,
            Cmd::TrustClaim { key: "k".into() }
        );
        assert_eq!(
            run("--port p --espnow e4:b0:63:81:d3:24 stop --key k").cmd,
            Cmd::Stop {
                key: Some("k".into()),
                counter: None
            }
        );
        assert_eq!(
            run("--port p --espnow e4:b0:63:81:d3:24 start --key k --counter 77").cmd,
            Cmd::Start {
                key: Some("k".into()),
                counter: Some(77)
            }
        );
        for bad in [
            "--port p --espnow e4:b0:63:81:d3 info",
            "--port p --espnow",
            "--port p --espnow e4:b0:63:81:d3:24 monitor",
            "--port p --espnow e4:b0:63:81:d3:24 reset",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn zenoh_tls_dir_is_a_connect_option() {
        let c = run(
            "--zenoh tls/mesh.updates.example:443 --node 310441d265f82484 --zenoh-tls-dir /etc/mesh/tls info",
        );
        assert_eq!(
            c.zenoh.as_ref().and_then(|z| z.tls_dir.clone()),
            Some("/etc/mesh/tls".into())
        );
        assert!(
            p("--zenoh-listen tcp/0.0.0.0:7447 --node 310441d265f82484 --zenoh-tls-dir /x info")
                .is_err()
        );
        assert!(p("--port p --zenoh-tls-dir /x info").is_err());
    }

    #[test]
    fn zenoh_routes_need_a_node_and_keys_for_what_changes_the_board() {
        let c = run(
            "--zenoh-listen tcp/0.0.0.0:7447 --node 310441d265f82484 fw update a.slot --pkcs11 mw-release",
        );
        let z = c.zenoh.unwrap();
        assert_eq!(z.route, ZenohRoute::Listen("tcp/0.0.0.0:7447".into()));
        assert_eq!(z.node, [0x31, 0x04, 0x41, 0xd2, 0x65, 0xf8, 0x24, 0x84]);
        assert_eq!(z.target, None);
        assert_eq!(c.port, "");
        let c = run(
            "--zenoh tcp/10.0.0.2:7447 --node 310441d265f82484 --target 02:01:02:03:04:05 stop --key k",
        );
        assert_eq!(c.zenoh.unwrap().target, Some([2, 1, 2, 3, 4, 5]));
        assert_eq!(
            c.cmd,
            Cmd::Stop {
                key: Some("k".into()),
                counter: None
            }
        );
        assert_eq!(
            run("--zenoh tcp/h:7447 --node 310441d265f82484 info").cmd,
            Cmd::Info
        );
        for (args, want) in [
            ("--zenoh tcp/h:7447 info", "needs --node"),
            ("--node 310441d265f82484 --port p info", "only with --zenoh"),
            (
                "--target 02:01:02:03:04:05 --port p info",
                "only with --zenoh",
            ),
            (
                "--zenoh tcp/h:7447 --zenoh-listen tcp/0:1 --node 310441d265f82484 info",
                "one of",
            ),
            ("--zenoh tcp/h:7447 --node 3104 info", "16 hex digits"),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 --port p info",
                "exclude",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 --port p --espnow e4:b0:63:81:d3:24 info",
                "exclude",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 trust claim --key k",
                "does not go over Zenoh",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 monitor",
                "does not go over Zenoh",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 upload a.wasm",
                "only signed",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw reboot",
                "only signed",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw confirm",
                "only signed",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 fw abort",
                "only signed",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 stop",
                "only signed",
            ),
            ("--port p fw reboot --key k", "only to"),
            (
                "--port p upload a.wasm --key k --pkcs11 mw-release",
                "give one key",
            ),
        ] {
            let e = p(args).unwrap_err();
            assert!(e.contains(want), "{args}: {e}");
        }
        // Signed os controls over Zenoh: a claimed node takes them only so
        // (design.md OS5a).
        for (cmd, want) in [
            (
                "os reboot",
                Cmd::OsReboot {
                    key: Some(KeySpec::File("k".into())),
                },
            ),
            (
                "os confirm",
                Cmd::OsConfirm {
                    key: Some(KeySpec::File("k".into())),
                },
            ),
            (
                "os abort",
                Cmd::OsAbort {
                    key: Some(KeySpec::File("k".into())),
                },
            ),
        ] {
            assert_eq!(
                run(&format!(
                    "--zenoh tcp/h:7447 --node 310441d265f82484 {cmd} --key k"
                ))
                .cmd,
                want,
                "{cmd}"
            );
        }
        // Signed fw controls over Zenoh.
        assert_eq!(
            run("--zenoh tcp/h:7447 --node 310441d265f82484 fw confirm --pkcs11 mw-release").cmd,
            Cmd::FwConfirm {
                key: Some(KeySpec::Pkcs11("mw-release".into()))
            }
        );
    }

    #[test]
    fn pkcs11_keys_name_a_token_label() {
        assert_eq!(
            run("--port p trust claim --pkcs11 mw-release").cmd,
            Cmd::TrustClaim {
                key: KeySpec::Pkcs11("mw-release".into())
            }
        );
        assert_eq!(
            p("key new --pkcs11 mw-release"),
            Ok(Parsed::Key(KeyCmd::New {
                key: KeySpec::Pkcs11("mw-release".into())
            }))
        );
        assert_eq!(
            p("key pub --pkcs11 mw-release"),
            Ok(Parsed::Key(KeyCmd::Pub {
                key: KeySpec::Pkcs11("mw-release".into())
            }))
        );
        assert_eq!(
            p("key init-token mw"),
            Ok(Parsed::Key(KeyCmd::InitToken { token: "mw".into() }))
        );
        assert!(p("key init-token").unwrap_err().contains("label"));
        assert!(
            p("--port p info --pkcs11 x")
                .unwrap_err()
                .contains("only to")
        );
    }

    #[test]
    fn parses_every_command() {
        let c = run("--port /dev/ttyUSB0 info");
        assert_eq!(
            c,
            Cli {
                port: "/dev/ttyUSB0".into(),
                baud: 115_200,
                timeout: DEFAULT_TIMEOUT,
                espnow: None,
                udp: None,
                zenoh: None,
                json: false,
                cmd: Cmd::Info
            }
        );
        assert_eq!(
            run("upload a.wasm --start --port p --baud 921600 --corrupt-chunk 3"),
            Cli {
                port: "p".into(),
                baud: 921_600,
                timeout: DEFAULT_TIMEOUT,
                espnow: None,
                udp: None,
                zenoh: None,
                json: false,
                cmd: Cmd::Upload {
                    file: "a.wasm".into(),
                    start: true,
                    corrupt_chunk: Some(3),
                    key: None,
                    version: None,
                }
            }
        );
        assert_eq!(
            run("--port p start").cmd,
            Cmd::Start {
                key: None,
                counter: None
            }
        );
        assert_eq!(
            run("--port p stop").cmd,
            Cmd::Stop {
                key: None,
                counter: None
            }
        );
        assert_eq!(run("--port p reset").cmd, Cmd::Reset);
        assert_eq!(
            run("--port p monitor").cmd,
            Cmd::Monitor {
                seconds: None,
                samples: false
            }
        );
        assert_eq!(
            run("--port p monitor --samples").cmd,
            Cmd::Monitor {
                seconds: None,
                samples: true
            }
        );
        assert_eq!(
            run("--port p monitor --seconds 5").cmd,
            Cmd::Monitor {
                seconds: Some(5),
                samples: false
            }
        );
        assert_eq!(
            run("--port p --timeout 250 info").timeout,
            Duration::from_millis(250)
        );
        assert_eq!(p("info --help"), Ok(Parsed::Help));
    }

    #[test]
    fn the_default_timeout_is_300_ms_on_a_port_and_over_udp() {
        assert_eq!(DEFAULT_TIMEOUT, Duration::from_millis(300));
        assert_eq!(run("--port p info").timeout, DEFAULT_TIMEOUT);
        assert_eq!(run("--udp 10.0.0.9 info").timeout, DEFAULT_TIMEOUT);
        assert_eq!(
            run("--udp 10.0.0.9 --timeout 40 info").timeout,
            Duration::from_millis(40)
        );
        assert!(
            p("--port p --timeout 0 info")
                .unwrap_err()
                .contains("positive")
        );
        assert!(HELP.contains("[default: 300 on a serial port and"));
        assert!(!HELP.contains("[default: 1000]"));
    }

    #[test]
    fn timeout_is_kept_for_a_zenoh_route_only_when_given() {
        let z = |line: &str| run(line).zenoh.unwrap();
        // Not given: Zenoh's own default applies, not the serial 300 ms.
        assert_eq!(
            z("--zenoh tcp/10.0.0.1:7447 --node 310441d265f82484 info").timeout,
            None
        );
        assert_eq!(
            z("--zenoh tcp/10.0.0.1:7447 --node 310441d265f82484 --timeout 750 info").timeout,
            Some(Duration::from_millis(750))
        );
        assert_eq!(
            z("--timeout 9000 --zenoh-listen tcp/0.0.0.0:7447 --node 310441d265f82484 fw info")
                .timeout,
            Some(Duration::from_millis(9000))
        );
        let zero = p("--zenoh tcp/10.0.0.1:7447 --node 310441d265f82484 --timeout 0 info");
        assert!(zero.unwrap_err().contains("positive"));
        assert!(HELP.contains("2000 over Zenoh"));
        assert!(HELP.contains("MS does not shorten that wait"));
    }

    #[test]
    fn parses_trust_key_and_signed_upload_commands() {
        assert_eq!(run("--port p trust info").cmd, Cmd::TrustInfo);
        assert_eq!(run("--port p board").cmd, Cmd::Board);
        assert_eq!(run("--port p manifest").cmd, Cmd::Manifest { of: None });
        assert_eq!(
            run("--port p manifest --of 0011223344556677").cmd,
            Cmd::Manifest {
                of: Some([0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77])
            }
        );
        assert_eq!(run("--port p peers").cmd, Cmd::Peers);
        assert_eq!(run("--port p binding").cmd, Cmd::Binding);
        assert_eq!(
            run("--port p bind m.wasm audio=mic:16000:levels level=key:lab/level --version 7").cmd,
            Cmd::Bind {
                file: "m.wasm".into(),
                specs: vec![
                    "audio=mic:16000:levels".into(),
                    "level=key:lab/level".into()
                ],
                key: None,
                version: Some(7),
            }
        );
        assert_eq!(
            run("trust claim --key k.key --port p").cmd,
            Cmd::TrustClaim {
                key: "k.key".into()
            }
        );
        assert_eq!(
            run("--port p upload a.wasm --key k.key").cmd,
            Cmd::Upload {
                file: "a.wasm".into(),
                start: false,
                corrupt_chunk: None,
                key: Some("k.key".into()),
                version: None,
            }
        );
        match run("--port p upload a.wasm --key k --version 42").cmd {
            Cmd::Upload { version, .. } => assert_eq!(version, Some(42)),
            other => panic!("{other:?}"),
        }
        // Key commands are local: no port needed.
        assert_eq!(
            p("key new k.key"),
            Ok(Parsed::Key(KeyCmd::New {
                key: "k.key".into()
            }))
        );
        assert_eq!(
            p("key pub k.key"),
            Ok(Parsed::Key(KeyCmd::Pub {
                key: "k.key".into()
            }))
        );
        assert_eq!(
            p("--port p key pub k.key"),
            Ok(Parsed::Key(KeyCmd::Pub {
                key: "k.key".into()
            }))
        );
    }

    /// NP10: `native` is a two-word command; `install` always has a
    /// signer, `start` and `stop` have one over Zenoh only.
    #[test]
    fn np10_parses_the_native_commands() {
        assert_eq!(run("--port p native info").cmd, Cmd::NativeInfo);
        assert_eq!(
            run("--port p native start").cmd,
            Cmd::NativeStart { key: None }
        );
        assert_eq!(
            run("--port p native stop").cmd,
            Cmd::NativeStop { key: None }
        );
        assert_eq!(
            run("--port p native install rec --key k --start --version 9").cmd,
            Cmd::NativeInstall {
                file: "rec".into(),
                start: true,
                key: Some(KeySpec::File("k".into())),
                version: Some(9),
            }
        );
        // The signer setting serves where no key is named.
        let with_setting = match ps("--port p native install rec", "k.key") {
            Ok(Parsed::Run(c)) => c.cmd,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            with_setting,
            Cmd::NativeInstall {
                file: "rec".into(),
                start: false,
                key: Some(KeySpec::File("k.key".into())),
                version: None,
            }
        );
        let z = "--zenoh tcp/h:7447 --node 310441d265f82484";
        assert_eq!(
            run(&format!("{z} native stop --key k")).cmd,
            Cmd::NativeStop {
                key: Some(KeySpec::File("k".into()))
            }
        );
        assert_eq!(
            run(&format!("{z} native start --key k")).cmd,
            Cmd::NativeStart {
                key: Some(KeySpec::File("k".into()))
            }
        );
        assert_eq!(run(&format!("{z} native info")).cmd, Cmd::NativeInfo);
        for (args, why) in [
            ("--port p native", "needs a subcommand"),
            ("--port p native frob", "unknown command"),
            ("--port p native install", "needs an executable file"),
            ("--port p native install rec", "needs a signer"),
            ("--port p native install rec extra --key k", "unexpected"),
            ("--port p native start --key k", "only to"),
            (
                "--port p native info --start",
                "only to 'upload' or 'native install'",
            ),
            ("--port p native start --version 3", "only to"),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 native start",
                "needs a signer",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 native stop",
                "needs a signer",
            ),
            (
                "--zenoh tcp/h:7447 --node 310441d265f82484 native install rec",
                "needs a signer",
            ),
        ] {
            let e = p(args).unwrap_err();
            assert!(e.contains(why), "{args}: {e}");
        }
    }

    #[test]
    fn rejects_bad_trust_and_key_usage() {
        for (args, why) in [
            ("--port p trust claim", "needs a signer: set MW_SIGNER"),
            ("--port p trust", "needs a subcommand"),
            ("--port p trust frob", "unknown command"),
            ("key", "needs a subcommand"),
            ("key new", "needs a key file"),
            ("key pub", "needs a key file"),
            ("key new a b", "unexpected"),
            ("trust info", "--port"),
            ("--port p upload a.wasm --version 3", "needs a signer"),
            (
                "--port p upload a.wasm --key k --version x",
                "not a valid number",
            ),
            (
                "--port p upload a.wasm --key k --version 4294967296",
                "not a valid number",
            ),
            (
                "--port p info --key k",
                "only to 'upload' or 'bind' or 'trust claim'",
            ),
            ("--port p trust info --key k", "only to"),
            (
                "--port p trust claim --key k --version 1",
                "only to 'upload'",
            ),
            ("--port p upload a.wasm --key", "needs a key file"),
            ("--port p start --key k", "needs no signature"),
            ("--port p stop --key k --counter 5", "needs no signature"),
            ("--port p --espnow e4:b0:63:81:d3:24 start", "pass --key"),
            ("--port p --espnow e4:b0:63:81:d3:24 stop", "pass --key"),
            (
                "--port p --espnow e4:b0:63:81:d3:24 upload a.wasm",
                "pass --key",
            ),
            (
                "--port p --espnow e4:b0:63:81:d3:24 stop --counter 5",
                "needs a signer",
            ),
            ("--port p upload a.wasm --key k --counter 5", "only to"),
            (
                "--port p --espnow e4:b0:63:81:d3:24 stop --key k --counter x",
                "not a valid number",
            ),
        ] {
            match p(args) {
                Err(e) => assert!(e.contains(why), "{args}: {e}"),
                Ok(v) => panic!("{args}: accepted as {v:?}"),
            }
        }
    }

    #[test]
    fn y9_parses_fw_commands() {
        use middleware::loader::trust::Version;
        assert_eq!(run("--port p fw info").cmd, Cmd::FwInfo);
        assert_eq!(run("--port p fw confirm").cmd, Cmd::FwConfirm { key: None });
        assert_eq!(run("--port p fw abort").cmd, Cmd::FwAbort { key: None });
        assert_eq!(run("--port p os info").cmd, Cmd::OsInfo);
        assert_eq!(run("--port p os reboot").cmd, Cmd::OsReboot { key: None });
        assert_eq!(run("--port p os confirm").cmd, Cmd::OsConfirm { key: None });
        assert_eq!(run("--port p os abort").cmd, Cmd::OsAbort { key: None });
        assert_eq!(
            run("--port p os update root.sqfs --version 12").cmd,
            Cmd::OsUpdate {
                file: "root.sqfs".into(),
                cert: None,
                version: 12
            }
        );
        assert_eq!(
            run("--zenoh tcp/h:7447 --node 77b67d8e9011adef os update root.sqfs root.cert --version 12").cmd,
            Cmd::OsUpdate {
                file: "root.sqfs".into(),
                cert: Some("root.cert".into()),
                version: 12
            }
        );
        // The version is required, and a root image is a file.
        assert!(p("--port p os update root.sqfs").is_err());
        assert!(p("--port p os update --version 3").is_err());
        assert_eq!(run("--port p fw reboot").cmd, Cmd::FwReboot { key: None });
        assert_eq!(
            run("--port p fw update fw.uf2").cmd,
            Cmd::FwUpdate {
                file: "fw.uf2".into(),
                key: None,
                version: None,
                reboot: true
            }
        );
        assert_eq!(
            run("fw update fw.bin --key k --version 1.2 --no-reboot --port p").cmd,
            Cmd::FwUpdate {
                file: "fw.bin".into(),
                key: Some("k".into()),
                version: Some(Version(0x0001_0002)),
                reboot: false
            }
        );
        for (args, why) in [
            ("--port p fw update", "needs an image"),
            ("--port p fw update a --version 3", "MAJOR.MINOR"),
            ("--port p fw info --no-reboot", "only to 'fw update'"),
            ("--port p upload a.wasm --no-reboot", "only to 'fw update'"),
            ("--port p fw confirm --key k", "only to"),
            ("--port p fw frob", "unknown command"),
            ("--port p fw", "needs a subcommand"),
            (
                "--port p --espnow e4:b0:63:81:d3:24 fw info",
                "serial port only",
            ),
            ("--port p fw info extra", "unexpected"),
        ] {
            match p(args) {
                Err(e) => assert!(e.contains(why), "{args}: {e}"),
                Ok(v) => panic!("{args}: accepted as {v:?}"),
            }
        }
    }

    #[test]
    fn parses_reflash_and_refuses_options_it_does_not_take() {
        assert_eq!(
            run("--port p reflash app.bin").cmd,
            Cmd::Reflash {
                file: "app.bin".into(),
                version: 0
            }
        );
        assert_eq!(
            run("reflash app.bin --version 7 --port p").cmd,
            Cmd::Reflash {
                file: "app.bin".into(),
                version: 7
            }
        );
        for (args, why) in [
            ("--port p reflash", "needs the application image"),
            ("--port p reflash a.bin extra", "unexpected"),
            ("--port p reflash a.bin --version x", "not a valid number"),
            ("--port p reflash a.bin --key k", "--key applies only to"),
            (
                "--port p reflash a.bin --pkcs11 mw",
                "--pkcs11 applies only to",
            ),
            ("--port p reflash a.bin --start", "--start applies only"),
            ("--port p reflash a.bin --no-reboot", "only to 'fw update'"),
            (
                "--port p reflash a.bin --counter 5",
                "--counter applies only",
            ),
            ("--port p reflash a.bin --samples", "only to 'monitor'"),
            (
                "--port p --espnow e4:b0:63:81:d3:24 reflash a.bin",
                "--port only",
            ),
            ("--udp 192.168.1.50 reflash a.bin", "--port only"),
        ] {
            match p(args) {
                Err(e) => assert!(e.contains(why), "{args}: {e}"),
                Ok(v) => panic!("{args}: accepted as {v:?}"),
            }
        }
    }

    #[test]
    fn rejects_bad_usage() {
        for (args, why) in [
            ("info", "--port"),
            ("--port p", "no command"),
            ("--port p upload", ".wasm"),
            ("--port p frob", "unknown command"),
            ("--port p info extra", "unexpected"),
            ("--port p --baud x info", "not a valid number"),
            ("--port p --baud 0 info", "positive"),
            ("--port p info --start", "only to 'upload'"),
            ("--port p start --seconds 1", "only to 'monitor'"),
            ("--port p info --samples", "only to 'monitor'"),
            ("--port p info --verbose", "unknown option"),
            ("--port", "needs a path"),
        ] {
            match p(args) {
                Err(e) => assert!(e.contains(why), "{args}: {e}"),
                Ok(v) => panic!("{args}: accepted as {v:?}"),
            }
        }
    }

    #[test]
    fn cl1_udp_replaces_the_port() {
        let c = run("--udp 192.168.1.50 info");
        assert_eq!(c.udp.as_deref(), Some("192.168.1.50:7448"));
        assert!(c.port.is_empty());
        assert_eq!(
            run("upload a.wasm --start --udp b:9").udp.as_deref(),
            Some("b:9")
        );
        for bad in [
            "--udp h --port p info",
            "--udp h --baud 9600 info",
            "--udp h --espnow e4:b0:63:81:d3:24 info",
            "--udp h reset",
            "--udp h fw info",
            "--udp h:99999 info",
            "--udp",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    fn wire(s: &str) -> WireCli {
        match p(s) {
            Ok(Parsed::Wire(w)) => w,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn wr9_wire_takes_statements_or_json_and_somewhere_to_put_the_payload() {
        let w = wire("wire button=gpio15,pullup lit=not(button) gpio25=lit -o lamp.wasm");
        assert_eq!(
            w.request.statements,
            ["button=gpio15,pullup", "lit=not(button)", "gpio25=lit"]
        );
        assert_eq!(w.request.out, Some(PathBuf::from("lamp.wasm")));
        assert_eq!((w.port, w.start, w.baud), (None, true, DEFAULT_BAUD));

        let w = wire(
            "--port /dev/ttyACM0 --timeout 250 wire --json lamp.json --name lamp --period 20 --no-start",
        );
        assert_eq!(w.port.as_deref(), Some("/dev/ttyACM0"));
        assert_eq!(w.timeout, Duration::from_millis(250));
        assert_eq!(w.request.json, Some(PathBuf::from("lamp.json")));
        assert_eq!(
            (w.request.name.as_deref(), w.request.period_ms),
            (Some("lamp"), Some(20))
        );
        assert!(!w.start && w.request.statements.is_empty());

        let w = wire("wire --json - --chip rp2350 --emit report");
        assert_eq!(w.request.json, Some(PathBuf::from("-")));
        assert_eq!(w.request.chip.as_deref(), Some("rp2350"));
        assert_eq!(w.request.emit, Some(crate::wire::Emit::Report));
        assert_eq!(
            wire("wire a=gpio1 --emit statements").request.emit,
            Some(crate::wire::Emit::Statements)
        );
        assert_eq!(
            wire("wire a=gpio1 --emit json").request.emit,
            Some(crate::wire::Emit::Json)
        );

        let w = wire("--port p wire a=gpio1 gpio2=a --key k.key --version 7");
        assert_eq!(w.key, Some(KeySpec::File(PathBuf::from("k.key"))));
        assert_eq!(w.version, Some(7));

        let err = |s: &str| p(s).unwrap_err();
        assert!(err("wire").contains("wire needs statements"));
        assert!(err("wire a=gpio1").contains("somewhere to put the payload"));
        assert!(err("wire a=gpio1 --json f -o x").contains("not both"));
        assert!(err("wire a=gpio1 --emit yaml").contains("is not statements, json or report"));
        assert!(err("wire a=gpio1 -o x --no-start").contains("apply when writing to a board"));
        assert!(err("wire a=gpio1 -o x --key k").contains("apply when writing to a board"));
        assert!(err("--port p wire a=gpio1 --key k --pkcs11 l").contains("one of --key"));
        assert!(err("wire a=gpio1 -o x --usb 1:2").contains("unknown option '--usb' for wire"));
        assert!(err("wire a=gpio1 -o x --period soon").contains("not a valid number"));
        assert_eq!(p("wire --help"), Ok(Parsed::Help));
    }

    #[test]
    fn ms1_wire_takes_trace_with_or_without_a_channel_list() {
        // Nothing asked: no trace.
        assert_eq!(wire("wire a=gpio1 -o x").request.trace, None);
        // Alone, before an option, before a statement, or last: every channel.
        let all = Some(Vec::new());
        assert_eq!(wire("wire a=gpio1 --trace -o x").request.trace, all);
        let w = wire("wire --trace a=gpio1 gpio2=a -o x");
        assert_eq!(
            (w.request.trace, w.request.statements.len()),
            (all.clone(), 2)
        );
        let w = wire("wire --trace y=lowpass(x,shift=4)@100ms x=adc26 -o x");
        assert_eq!(
            (w.request.trace, w.request.statements.len()),
            (all.clone(), 2)
        );
        assert_eq!(wire("wire a=gpio1 -o x --trace").request.trace, all);
        // A word without '=' is the list.
        let w = wire("wire --trace a,lit a=gpio1 lit=not(a) -o x");
        assert_eq!(
            w.request.trace,
            Some(vec!["a".to_string(), "lit".to_string()])
        );
        assert_eq!(w.request.statements, ["a=gpio1", "lit=not(a)"]);
        assert_eq!(
            wire("wire a=gpio1 -o x --trace a").request.trace,
            Some(vec!["a".to_string()])
        );
        // Given twice, the lists add up; every channel stays every channel.
        assert_eq!(
            wire("wire --trace a --trace b a=gpio1 b=gpio2 -o x")
                .request
                .trace,
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            wire("wire --trace --trace b b=gpio2 -o x").request.trace,
            all
        );
        assert_eq!(
            wire("wire --trace b --trace b=gpio2 -o x").request.trace,
            all
        );
        let err = |s: &str| p(s).unwrap_err();
        assert!(err("wire --trace a,,b a=gpio1 -o x").contains("--trace takes channel names"));
        assert!(err("--port p probe --trace").contains("unknown option '--trace' for probe"));
        // Statements with rates and settings pass through as they are.
        let w = wire("wire raw=adc26@100ms pwm0.1=raw,freq=2000 k=-7 --emit report");
        assert_eq!(
            w.request.statements,
            ["raw=adc26@100ms", "pwm0.1=raw,freq=2000", "k=-7"]
        );
        assert!(
            HELP.contains("--trace [A,B]")
                && HELP.contains("@<N>ms")
                && HELP.contains("pwm0.1=level")
        );
    }

    #[test]
    fn kf1_wire_takes_statements_with_quoted_expressions() {
        // One argument each, as a shell hands them over: quotes, commas,
        // spaces, '=' and ';' inside are the statement's own.
        let ukf = "pos,vel=ukf(z,n=2,f=\"x0+dt*x1; x1\",h=\"x0\",q=\"1e-6;1e-4\",r=\"0.01\")@20ms";
        let cbf = "u,flag=cbf(push,pos,n=1,h=\"2 - x0\",f=\"0\",g=\"1\",alpha=2.5)";
        let args = [
            "wire",
            "--trace",
            ukf,
            "z=adc26",
            "push=500",
            cbf,
            "--emit",
            "statements",
        ];
        let Ok(Parsed::Wire(w)) = parse(args.iter().map(|a| a.to_string())) else {
            panic!("the arguments parse");
        };
        assert_eq!(w.request.statements, [ukf, "z=adc26", "push=500", cbf]);
        assert_eq!(
            w.request.trace,
            Some(Vec::new()),
            "a statement after --trace is not its list"
        );
        assert!(
            HELP.contains("pos,vel=ukf(z,n=2")
                && HELP.contains("u,flag=cbf(unom,x,n=1")
                && HELP.contains("relative degree")
        );
    }

    #[test]
    fn rd5_probe_needs_a_port_and_takes_the_ports_usb_id() {
        let c = run("--port /dev/ttyUSB0 probe --usb 10c4:ea60");
        assert_eq!(
            c.cmd,
            Cmd::Probe {
                usb: Some(crate::ready::UsbId {
                    vid: 0x10c4,
                    pid: 0xea60
                })
            }
        );
        assert_eq!(c.timeout, PROBE_TIMEOUT);
        let c = run("probe --port web --timeout 200");
        assert_eq!(
            (c.cmd, c.timeout),
            (Cmd::Probe { usb: None }, Duration::from_millis(200))
        );
        let err = |s: &str| p(s).unwrap_err();
        assert!(err("probe").contains("probe needs --port"));
        assert!(err("--port p probe --usb cp2102").contains("is not VID:PID"));
        assert!(err("--port p probe extra").contains("unexpected argument 'extra'"));
        assert!(err("--port p probe --json f").contains("unknown option '--json' for probe"));
        // A device command's own word is still a device command.
        assert_eq!(run("--port p info").cmd, Cmd::Info);
    }
}
