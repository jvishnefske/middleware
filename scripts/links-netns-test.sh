#!/usr/bin/env bash
# The node's links end to end (posix-node/src/ifaces.rs), in network
# namespaces, unprivileged (a user namespace maps you to root in them):
#
#   ns "node"   mw-posix-node + its loopback zenohd; links n0 (10.10.0.1/24)
#               and, later, n1 (10.20.0.1/24)
#   ns "lan"    q0 10.10.0.2/24, the far end of n0: a LAN with a browser
#   ns "lab"    r1 10.20.0.2/24, the far end of n1: a second LAN, plugged in
#               after the node started
#
# Checks: the node is scouted (`mwctl scout`, Zenoh multicast) and found by
# DNS-SD (scripts/mdns-browse.py) on the LAN with the LAN's address; once
# n1 comes up the node restarts by itself (the service manager's part is a
# loop here) and is then found on the second LAN too, with that LAN's
# address, and still on the first with its own; once n1 goes away it
# restarts again and announces on n0 only.
#
#   scripts/links-netns-test.sh <mw-posix-node> <zenohd> <mwctl>
#
# Needs unprivileged user namespaces, iproute2 and python3. ~2 minutes (the
# node waits SETTLE = 20 s before it restarts).
#
# MW_LINKS_FALLBACK=1: where sockets cannot be bound to a device (QEMU user
# mode, which runs the aarch64 build here, refuses SO_BINDTODEVICE), the
# node announces DNS-SD on the default interface only; check that instead
# of an announcer per link. MW_LINKS_NO_SCOUT=1 skips the Zenoh scouting
# checks: under QEMU user mode no node is scouted, the one from before the
# links either. The link scan and the restarts are checked either way.
set -euo pipefail

if [[ "${MW_LINKS_IN_NS:-}" != 1 ]]; then
  [[ $# -eq 3 ]] || { echo "usage: $0 <mw-posix-node> <zenohd> <mwctl>" >&2; exit 2; }
  node=$(readlink -f "$1") zenohd=$(readlink -f "$2") mwctl=$(readlink -f "$3")
  exec unshare --user --map-root-user --net --mount --fork \
    env MW_LINKS_IN_NS=1 MW_LINKS_FALLBACK="${MW_LINKS_FALLBACK:-0}" \
      MW_LINKS_NO_SCOUT="${MW_LINKS_NO_SCOUT:-0}" "$0" "$node" "$zenohd" "$mwctl"
fi

node=$1 zenohd=$2 mwctl=$3
fallback=${MW_LINKS_FALLBACK:-0}
if [[ "$fallback" = 1 ]]; then on1=default on2=default; else on1=n0 on2="n0, n1"; fi
here=$(cd "$(dirname "$0")" && pwd)
browse="$here/mdns-browse.py"
t=$(mktemp -d)
log=$t/node.log
pids=()
cleanup() {
  touch "$t/stop"
  for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if [[ "${keep:-}" != 1 ]]; then rm -rf "$t"; fi
}
trap cleanup EXIT
fail() {
  echo "FAIL: $*" >&2
  echo "--- node log" >&2
  cat "$log" >&2 || true
  keep=1
  exit 1
}
pass() {
  case "$*" in
    *scouted*) [[ "${MW_LINKS_NO_SCOUT:-0}" = 1 ]] && { echo "skip - $*"; return; } ;;
  esac
  echo "ok - $*"
}

# A private /etc/hostname so the node announces a known host name.
echo mw-links-test > "$t/hostname"
mount --bind "$t/hostname" /etc/hostname

# This namespace's interfaces in /sys/class/net: the announcer's on-link
# check reads their flags there (src/mdns/origin.rs).
mount -t sysfs sysfs /sys

ip link set lo up

# Two peer namespaces, each held open by a sleeping process (not in a
# command substitution: the sleeper would hold its pipe open).
peer_ns() { # <variable>
  unshare --net sleep 1000 > /dev/null 2>&1 &
  local p=$!
  pids+=("$p")
  # Wait until the child is in its own namespace.
  for _ in $(seq 50); do
    [[ "$(readlink /proc/$p/ns/net)" != "$(readlink /proc/self/ns/net)" ]] && break
    sleep 0.1
  done
  printf -v "$1" %s "$p"
}
peer_ns lan
peer_ns lab
in_ns() { local p=$1; shift; nsenter --target "$p" --net -- "$@"; }

link_up() { # <local> <peer> <peer-ns-pid> <subnet-prefix e.g. 10.10.0>
  ip link add "$1" type veth peer name "$2"
  ip link set "$2" netns "$3"
  ip addr add "$4.1/24" dev "$1"
  ip link set "$1" up
  in_ns "$3" ip link set lo up
  in_ns "$3" ip addr add "$4.2/24" dev "$2"
  in_ns "$3" ip link set "$2" up
  # The peer's multicast (scouts, mDNS queries) leaves through its link.
  in_ns "$3" ip route add 224.0.0.0/4 dev "$2"
}

link_up n0 q0 "$lan" 10.10.0
ip route add default via 10.10.0.2 dev n0

"$zenohd" --listen tcp/127.0.0.1:17447 --no-multicast-scouting > "$t/zenohd.log" 2>&1 &
pids+=($!)

# The service manager: start the node again whenever it ends.
mkdir -p "$t/state"
(
  while [[ ! -e "$t/stop" ]]; do
    MW_ZENOH_ROUTER=tcp/127.0.0.1:17447 \
    MW_ZENOH_LISTEN=tcp/0.0.0.0:7447 \
    MW_POSIX_NODE_STATE="$t/state" \
    MW_POSIX_NODE_NODE_ID=00000000000a11ce \
      "$node" >> "$log" 2>&1 || true
    echo "=== node ended" >> "$log"
    sleep 1
  done
) &
pids+=($!)

wait_log() { # <seconds> <count> <fixed string>: the string appears <count> times
  local deadline=$((SECONDS + $1))
  while [[ $SECONDS -lt $deadline ]]; do
    local n
    n=$(grep -cF -- "$3" "$log" 2>/dev/null || true)
    [[ "${n:-0}" -ge "$2" ]] && return 0
    sleep 1
  done
  return 1
}

scouted_at() { # <peer-ns-pid> <address>: mwctl scout from there lists the node at it
  [[ "${MW_LINKS_NO_SCOUT:-0}" = 1 ]] && return 0
  local out
  out=$(in_ns "$1" "$mwctl" scout --seconds 3 2>&1 || true)
  echo "$out" > "$t/scout-$1-$2"
  grep -q "$2" <<<"$out"
}

browsed() { # <peer-ns-pid>: the addresses DNS-SD gives for the node there
  in_ns "$1" python3 "$browse" --seconds 3 --json 2> "$t/browse-$1.err" | tee "$t/browse-$1.json" |
    python3 -c 'import json,sys
for s in json.load(sys.stdin):
    for a in s.get("addresses", []): print(a)' | sort -u
}

# --- one link
wait_log 60 1 "links n0 10.10.0.1; watching" || fail "the node did not start on n0"
wait_log 60 1 "on port 7447 on $on1" || fail "no DNS-SD on $on1"
pass "the node starts on n0 and announces there"
scouted_at "$lan" 10.10.0.1 || fail "not scouted from the LAN: $(cat "$t/scout-$lan-10.10.0.1")"
pass "scouted from the LAN at 10.10.0.1"
[[ "$(browsed "$lan")" = 10.10.0.1 ]] || fail "DNS-SD from the LAN gave '$(browsed "$lan")'"
pass "DNS-SD from the LAN gives 10.10.0.1"

# --- a second LAN plugged in
link_up n1 r1 "$lab" 10.20.0
wait_log 90 1 "links changed (+n1 10.20.0.1/24)" || fail "no restart for n1"
pass "the node restarts once n1 has settled"
wait_log 60 1 "links n0 10.10.0.1, n1 10.20.0.1; watching" || fail "did not come back on both links"
wait_log 60 1 "on port 7447 on $on2" || fail "no DNS-SD on $on2"
pass "it comes back on n0 and n1, announcing on $on2"
scouted_at "$lab" 10.20.0.1 || fail "not scouted from the second LAN: $(cat "$t/scout-$lab-10.20.0.1")"
pass "scouted from the second LAN at 10.20.0.1"
scouted_at "$lan" 10.10.0.1 || fail "no longer scouted from the first LAN"
pass "still scouted from the first LAN"
[[ "$(browsed "$lan")" = 10.10.0.1 ]] || fail "DNS-SD from the first LAN gave '$(browsed "$lan")'"
if [[ "$fallback" = 1 ]]; then
  pass "DNS-SD (default interface only) gives the first LAN its address"
else
  [[ "$(browsed "$lab")" = 10.20.0.1 ]] || fail "DNS-SD from the second LAN gave '$(browsed "$lab")'"
  pass "DNS-SD gives each LAN its own address"
fi

# --- the second LAN unplugged
ip link del n1
wait_log 90 1 "links changed (-n1 10.20.0.1/24)" || fail "no restart once n1 went away"
wait_log 60 2 "links n0 10.10.0.1; watching" || fail "did not come back on n0 alone"
pass "it restarts once n1 is gone and runs on n0 alone"
scouted_at "$lan" 10.10.0.1 || fail "not scouted from the LAN after n1 went away"
pass "scouted from the LAN after that"

echo "PASS: links-netns-test"
