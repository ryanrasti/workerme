# What the machines have: Tailscale, SSH, and the store as their internet.
{ nodes, pkgs, ... }:

let
  certificate = pkgs.callPackage ./certificate.nix { };
  sshKeys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  authorized.openssh.authorizedKeys.keys = [ sshKeys.snakeOilEd25519PublicKey ];
in
{
  imports = [ ./vm.nix ];
  services.tailscale.enable = true;
  # The private address appears late after a boot.
  systemd.services.tailscaled.serviceConfig.ExecStartPre = "${pkgs.coreutils}/bin/sleep 40";
  security.pki.certificateFiles = [ "${certificate}/cert.pem" ];
  networking.nameservers = [ nodes.store.networking.primaryIPAddress ];

  services.openssh.enable = true;
  users.users.root = authorized;
  users.users.alice = authorized // {
    isNormalUser = true;
  };
}
