#!/usr/bin/env bash
# One executable per Linux architecture on the release: `mw-x86_64-linux`
# and `mw-aarch64-linux`, nothing else. Everything else in the release is
# data (firmware images for the boards' own bootloaders or a debug probe,
# disk images, board support packages, checksums, notes).
#
# A Linux executable is recognised by its contents, not its name: an ELF
# whose machine is x86-64 or AArch64. The firmware `.elf` assets are ELF
# too, but for Cortex-M (EM_ARM) or Xtensa, so they pass as data; a static
# binary smuggled in under any name does not.
#
#   scripts/check-release-assets.sh <dist-dir>   check a release staging dir
#   scripts/check-release-assets.sh --self-test  check this script instead
set -euo pipefail

# ELF e_machine values (u16, little-endian, at offset 18) of the Linux
# architectures the release ships executables for.
EM_X86_64=62
EM_AARCH64=183

# Prints the file's ELF machine number, or nothing when it is not ELF.
elf_machine() {
    local f="$1" magic
    magic="$(od -An -tx1 -N4 -- "$f" | tr -d ' \n')"
    [[ "$magic" == "7f454c46" ]] || return 0
    od -An -tu2 -j18 -N2 -- "$f" | tr -d ' '
}

check_dist() {
    local dist="$1" status=0
    [[ -d "$dist" ]] || { echo "check-release-assets: no such directory: $dist" >&2; return 2; }

    local f name machine
    local -A exe_for=() # arch -> the one expected asset name
    exe_for[x86_64]="mw-x86_64-linux"
    exe_for[aarch64]="mw-aarch64-linux"
    local -A found=()

    while IFS= read -r -d '' f; do
        name="$(basename -- "$f")"
        machine="$(elf_machine "$f")"
        case "$machine" in
        "$EM_X86_64") arch=x86_64 ;;
        "$EM_AARCH64") arch=aarch64 ;;
        *) continue ;; # not a Linux executable: data is fine
        esac
        if [[ "$name" != "${exe_for[$arch]}" ]]; then
            echo "FAIL: $name is a $arch Linux executable; the release ships exactly one, ${exe_for[$arch]}" >&2
            status=1
        elif [[ -n "${found[$arch]:-}" ]]; then
            echo "FAIL: more than one $arch Linux executable: ${found[$arch]} and $name" >&2
            status=1
        else
            found[$arch]="$name"
        fi
    done < <(find "$dist" -type f -print0 | sort -z)

    local arch
    for arch in x86_64 aarch64; do
        if [[ -z "${found[$arch]:-}" ]]; then
            echo "FAIL: no $arch Linux executable (${exe_for[$arch]}) in $dist" >&2
            status=1
        fi
    done

    if [[ "$status" -eq 0 ]]; then
        echo "OK: one Linux executable per architecture (${found[x86_64]}, ${found[aarch64]})"
    fi
    return "$status"
}

# A minimal ELF header: magic, then zeros up to e_machine at offset 18.
fake_elf() { # path, e_machine
    local m="$2"
    {
        printf '\x7fELF'
        printf '\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00'
        # e_machine, little-endian: each byte as a %b-interpreted \xNN escape.
        printf '%b%b' "$(printf '\\x%02x' $((m % 256)))" "$(printf '\\x%02x' $((m / 256)))"
        printf '\x01\x00\x00\x00'
    } >"$1"
}

self_test() {
    # Not `local`: the EXIT trap runs after the function has returned.
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    # The good release: one executable per arch, plus data of every kind.
    mkdir "$tmp/good"
    fake_elf "$tmp/good/mw-x86_64-linux" "$EM_X86_64"
    fake_elf "$tmp/good/mw-aarch64-linux" "$EM_AARCH64"
    fake_elf "$tmp/good/firmware-stm32-ebb42.elf" 40 # EM_ARM: a probe image, data
    printf 'not elf' >"$tmp/good/esp-base-esp32.bin"
    printf 'sums' >"$tmp/good/SHA256SUMS"
    check_dist "$tmp/good" >/dev/null || { echo "self-test FAIL: the good layout was refused" >&2; return 1; }

    # A second executable for an arch must fail, whatever it is called.
    mkdir "$tmp/extra"
    fake_elf "$tmp/extra/mw-x86_64-linux" "$EM_X86_64"
    fake_elf "$tmp/extra/mw-aarch64-linux" "$EM_AARCH64"
    fake_elf "$tmp/extra/zenohd-x86_64-linux-none" "$EM_X86_64"
    if check_dist "$tmp/extra" >/dev/null 2>&1; then
        echo "self-test FAIL: a second x86_64 executable was accepted" >&2
        return 1
    fi

    # A missing architecture must fail.
    mkdir "$tmp/missing"
    fake_elf "$tmp/missing/mw-x86_64-linux" "$EM_X86_64"
    if check_dist "$tmp/missing" >/dev/null 2>&1; then
        echo "self-test FAIL: a release without the aarch64 executable was accepted" >&2
        return 1
    fi

    echo "OK: check-release-assets self-test"
}

case "${1:-}" in
--self-test) self_test ;;
"") echo "usage: $0 <dist-dir> | --self-test" >&2; exit 2 ;;
*) check_dist "$1" ;;
esac
