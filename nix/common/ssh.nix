# Key-only SSH, the one access policy every appliance image here agrees on:
# sshd runs, and no password or keyboard-interactive attempt can ever
# succeed. A board on a lab LAN is not worth guessing at.
#
# Who may log in and where the keys come from is per image and stays there:
# nix/robot-pi.nix lets root in with a key from a runtime file that the card
# is provisioned with, nix/kd240.nix has an `admin` user with keys baked in
# from nix/kd240-authorized-keys.
{ ... }:
{
  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
    };
  };
}
