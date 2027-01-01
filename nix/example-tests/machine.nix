# What the machines of both examples have: Tailscale, SSH, and the store as their internet.
{ nodes, pkgs, ... }:

let
  certificate = pkgs.callPackage ./certificate.nix { };
  sshKeys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  authorized.openssh.authorizedKeys.keys = [ sshKeys.snakeOilEd25519PublicKey ];
in
{
  services.tailscale.enable = true;
  # The private address appears late after a boot.
  systemd.services.tailscaled.serviceConfig.ExecStartPre = "${pkgs.coreutils}/bin/sleep 40";
  security.pki.certificateFiles = [ "${certificate}/cert.pem" ];
  networking.nameservers = [ nodes.store.networking.primaryIPAddress ];
  networking.resolvconf.extraConfig = "name_server_blacklist='10.0.2.3 fec0::3'"; # QEMU's, without internet.

  services.openssh.enable = true;
  users.users.root = authorized;
  users.users.alice = authorized // {
    isNormalUser = true;
    uid = 1001; # Not that of workerd's image.
  };
}
