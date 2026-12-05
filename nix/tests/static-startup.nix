# MS57: the static service binaries get past their Zenoh configuration at
# start.
#
# On the main thread of a static musl binary the stack could not be
# measured, and the Zenoh configuration parse (pest, through json5) refused
# to run there ("stack limit reached"), so mw-gateway and mw-posix-node
# exited at once. The binaries are libc-free now (MS59); this keeps them
# honest the same way.
#
# Each binary here is started with a router on loopback that nothing
# listens on, in a fresh state directory, for a few seconds: it must not
# report a configuration error, and it must show that it got further: the
# node is still running when the time is up (waiting for the router), and
# the gateway has reached its serial port (/dev/null, which is no tty).
# A binary that does not start at all (a wrong machine, a missing
# interpreter) fails here rather than passing quietly.
#
#   runner  runs a binary of another machine: qemu-user for the aarch64
#           build on x86_64 (checks.aarch64-startup).
{ pkgs, binaries, name ? "static-startup", runner ? "" }:
let
  # got: an extended regex over the binary's output and "exit=<status>".
  run = exe: env: got: ''
    echo "== ${exe}"
    state=$(mktemp -d)
    set +e
    env -i ${env} MW_ZENOH_ROUTER=tcp/127.0.0.1:7 \
      ${pkgs.coreutils}/bin/timeout 5 ${runner} ${binaries.${exe}}/bin/${exe} > "$state/log" 2>&1
    echo "exit=$?" >> "$state/log"
    set -e
    cat "$state/log"
    if grep -qE 'zenoh config|stack limit reached' "$state/log"; then
      echo "${exe}: the Zenoh configuration did not parse" >&2
      exit 1
    fi
    if ! grep -qE '${got}' "$state/log"; then
      echo "${exe}: did not get past its start (expected /${got}/)" >&2
      exit 1
    fi
  '';
in
pkgs.runCommand name { nativeBuildInputs = [ pkgs.coreutils pkgs.gnugrep ]; } (''
  set -eu
  ${run "mw-gateway" ''MW_GATEWAY_SERIAL=/dev/null MW_GATEWAY_STATE="$state"'' "^serial: /dev/null|^exit=124$"}
'' + pkgs.lib.optionalString (binaries ? mw-posix-node) ''
  ${run "mw-posix-node" ''MW_POSIX_NODE_STATE="$state" MW_POSIX_NODE_NODE_ID=0102030405060708'' "^exit=124$"}
'' + ''
  touch $out
'')
