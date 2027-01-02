# What the options of services.workerme change, without starting a machine.
{
  lib,
  runCommand,
  nixpkgs,
  nixosModules,
}:

let
  system =
    options:
    (nixpkgs.lib.nixosSystem {
      modules = [
        nixosModules.default
        {
          services.workerme = {
            enable = true;
            domain = "example.com";
            app = ../../examples/hello;
          }
          // options;
          nixpkgs.hostPlatform = "x86_64-linux";
          boot.loader.grub.device = "nodev";
          fileSystems."/".device = "/dev/sda";
          fileSystems."/".fsType = "ext4";
          system.stateVersion = lib.trivial.release;
        }
      ];
    }).config;
  facts =
    options:
    let
      config = system options;
      inherit (config.systemd) services;
    in
    # Its path alone makes Nix evaluate all of it, and check its assertions.
    builtins.seq config.system.build.toplevel.drvPath {
      open = config.networking.firewall.allowedTCPPorts;
      private = config.networking.firewall.interfaces.tailscale0.allowedTCPPorts;
      updater =
        if services ? cloudflare-ddns then config.services.cloudflare-ddns.provider.ipv4 else null;
      records = config.services.cloudflare-ddns.domains;
      token = services.cloudflare-env.requiredBy;
      hosts = builtins.attrNames config.services.caddy.virtualHosts;
    };
  certificate = "acme-order-renew-example.com.service";
  default = {
    open = [ ];
    private = [
      443
      7000
    ];
    updater = null;
    records = [ ];
    token = [ certificate ];
    hosts = [ "example.com" ];
  };
  updated = default // {
    updater = "local.iface:tailscale0";
    records = [ "example.com" ];
    token = [
      certificate
      "cloudflare-ddns.service"
    ];
  };
in
assert facts { } == default;
assert facts { ddns = true; } == updated;
assert facts { public = true; } == default // { open = [ 443 ]; };
assert
  facts {
    ddns = true;
    public = true;
  } == updated
  // {
    open = [ 443 ];
    updater = "cloudflare.trace";
  };
assert
  facts { host = "app.example.com"; } == default
  // {
    hosts = [
      "app.example.com"
      "example.com"
    ];
  };
assert
  (facts {
    ddns = true;
    host = "app.example.com";
  }).records == [
    "example.com"
    "app.example.com"
  ];
runCommand "example-nixos-options" { } "touch $out"
