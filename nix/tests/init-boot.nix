# checks.init-boot: the static `mw` as PID 1 under QEMU.
#
# An initramfs holding nothing but the multicall binary (as /init — the
# kernel execs it with argv[0] "/init", whose basename selects the init
# applet) and /etc/mw-init.conf: no other file, no symlink farm, so `sh`,
# `uname` and `kill` below are served by the executable itself (the
# shell's own-applet fallback, tools/mw/src/sh.rs). The one
# configured service writes a marker to /dev/console — which exists only
# because `mw init` mounted devtmpfs — and then asks PID 1 to power off
# (SIGUSR2 through the embedded `kill` applet). The check passes when the
# serial log carries the marker and init's own shutdown line.
#
# No KVM: TCG is enough for a kernel boot and keeps the check runnable in
# the nix sandbox and on CI runners without /dev/kvm.
{ pkgs, mw }:
let
  conf = pkgs.writeText "mw-init.conf" ''
    # The boot test's one service: prove the console (devtmpfs), the shell
    # (sequences and redirects; it has no command substitution), an
    # embedded coreutil, and the signal path to PID 1.
    run=sh -c "uname -s > /dev/console; echo mw-init-boot: userland ok > /dev/console; kill -USR2 1"
    respawn=never
  '';
  initrd = pkgs.runCommand "mw-initrd" { nativeBuildInputs = [ pkgs.cpio pkgs.gzip ]; } ''
    mkdir -p root/etc
    cp ${mw}/bin/mw root/mw
    ln -s /mw root/init
    cp ${conf} root/etc/mw-init.conf
    (cd root && find . -print0 | cpio --null -o -H newc --owner 0:0) | gzip -1 > $out
  '';
in
pkgs.runCommand "init-boot"
{
  nativeBuildInputs = [ pkgs.qemu ];
  requiredSystemFeatures = [ "big-parallel" ];
} ''
  set -eu
  timeout 600 qemu-system-x86_64 \
    -machine pc -m 512 -accel tcg -no-reboot -nographic \
    -kernel ${pkgs.linux}/bzImage \
    -initrd ${initrd} \
    -append "console=ttyS0 panic=-1 init=/init rdinit=/init quiet" \
    -serial file:console.log -monitor none </dev/null || true
  echo "---- console ----"; cat console.log
  grep -q "^Linux" console.log \
    || { echo "FAIL: uname never reached the console" >&2; exit 1; }
  grep -q "mw-init-boot: userland ok" console.log \
    || { echo "FAIL: the service never reached the console" >&2; exit 1; }
  grep -q "mw init: " console.log \
    || { echo "FAIL: PID 1 never spoke (console reopen or shutdown path)" >&2; exit 1; }
  touch $out
''
