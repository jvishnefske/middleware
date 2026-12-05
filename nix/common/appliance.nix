# What every middleware appliance image leaves out: nix/robot-pi.nix (a
# 512 MiB Raspberry Pi Zero 2 W) and nix/kd240.nix (the Kria K24 SOM) both
# ship a headless board that is deployed to, not worked on.
#
# Image size is the reason for most of it. The nixpkgs source in the flake
# registry and in NIX_PATH is about 200 MiB; the installer tools bring their
# own Python; the manual, the man pages, the font cache, the container
# runtime and the default perl/rsync/strace set are never read on a board
# with no console user. An appliance is updated with `nixos-rebuild
# --target-host` from another machine, or by writing a new card, so none of
# it has to be rebuildable in place. userborn replaces the Perl user
# activation script.
#
# What is deliberately not here, because the two images disagree: sudo (the
# Pi has no user who could run it, the KD240's admin deploys with it), SSH,
# the kernel, and the service set.
{ ... }:
{
  documentation.enable = false;
  documentation.man.enable = false;
  documentation.nixos.enable = false;
  programs.command-not-found.enable = false;
  fonts.fontconfig.enable = false;
  programs.ssh.setXAuthLocation = false;
  boot.enableContainers = false;
  environment.defaultPackages = [ ];
  environment.stub-ld.enable = false;
  nixpkgs.flake.setFlakeRegistry = false;
  nixpkgs.flake.setNixPath = false;
  system.disableInstallerTools = true;
  services.userborn.enable = true;
}
