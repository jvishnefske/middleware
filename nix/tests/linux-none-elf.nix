# Every nix/binaries.nix entry (and zenohd) is a static, non-PIE executable
# for the right machine, with no libc (design.md MS49, MS59): ELF type EXEC,
# no program interpreter, no dynamic section (so no shared-library
# dependency) and no undefined symbol but weak ones (null in a static
# executable). readelf and nm read any ELF machine, so this runs on either
# build machine.
#
#   machine  readelf's `Machine:` field: "AArch64" or "Advanced Micro
#            Devices X86-64".
{ pkgs, lib, binaries, machine, name ? "linux-none-elf" }:
pkgs.runCommand name { nativeBuildInputs = [ pkgs.binutils ]; } ''
  set -euo pipefail
  check() {
    exe=$1
    [ -x "$exe" ] || { echo "$exe missing" >&2; exit 1; }
    readelf -hW "$exe" | grep -Eq 'Machine:[[:space:]]+${machine}' \
      || { echo "$exe: not ${machine}" >&2; exit 1; }
    readelf -hW "$exe" | grep -Eq 'Type:[[:space:]]+EXEC' \
      || { echo "$exe: not ET_EXEC (position-independent?)" >&2; exit 1; }
    if readelf -lW "$exe" | grep -Eq 'INTERP|DYNAMIC'; then
      echo "$exe: dynamically linked" >&2; exit 1
    fi
    undefined=$(nm -u "$exe" 2>/dev/null | grep -v ' w ' || true)
    [ -z "$undefined" ] || { echo "$exe: undefined symbols:" >&2; echo "$undefined" >&2; exit 1; }
    echo "$exe: static ${machine}, no libc"
  }
  ${lib.concatMapStringsSep "\n" (b: "check ${b}/bin/${b.exe}") (lib.attrValues binaries)}
  touch $out
''
