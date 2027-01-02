# What the machines of both examples have: Tailscale, SSH, and the store as their internet.
{
  lib,
  nodes,
  pkgs,
  ...
}:

let
  certificate = pkgs.callPackage ./certificate.nix { };
  sshKeys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  authorized.openssh.authorizedKeys.keys = [ sshKeys.snakeOilEd25519PublicKey ];
in
{
  imports = [ ./vm.nix ];
  services.tailscale.enable = true;
  # The test starts it, so that the private address appears late after a boot.
  systemd.services.tailscaled.wantedBy = lib.mkForce [ ];
  security.pki.certificateFiles = [ "${certificate}/cert.pem" ];
  networking.nameservers = [ nodes.store.networking.primaryIPAddress ];

  services.openssh.enable = true;
  users.users.root = authorized;
  users.users.alice = authorized // {
    isNormalUser = true;
    uid = 1001; # Not that of workerd's image.
  };
}
