# The QEMU variant the development VMs share: nix/robot-vm.nix
# (`nix run .#robot-vm`) and nix/demo-vm.nix (`just demo`). Headless, 1 GiB,
# two cores -- enough for Envoy, spire-agent and the node, small enough to
# run several at once on a laptop.
#
# `virtualisation.vmVariant` only, so the hardware image a system also
# builds (the x86_64 UEFI disk, an SD card) is untouched.
{ ... }:
{
  virtualisation.vmVariant.virtualisation = {
    memorySize = 1024;
    cores = 2;
    graphics = false;
  };
}
