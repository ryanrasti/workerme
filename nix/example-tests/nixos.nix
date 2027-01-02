# examples/nixos on two machines of a tailnet, deployed to from the store. One becomes public for a while.
{
  callPackage,
  coreutils,
  lib,
  nixos-rebuild-ng,
  runCommand,
  nixosModules,
}:

let
  edit =
    change:
    runCommand "app" { } ''
      cp -r --no-preserve=mode ${../../examples/hello} $out
      sed -i ${lib.escapeShellArg change} $out/index.js
    '';
  app = app: { configuration.services.workerme.app = lib.mkForce app; };
  versions = {
    updated = app (edit "s/Hello!/Hello again!/");
    capnp = app ./capnp;
    unrelated.configuration.environment.etc.unrelated.text = "";
  };
  # These don't get to `public`.
  badVersions = {
    broken = app (edit ''1a throw new Error("broken");'');
    failing = app (edit "s/return new Response/throw new Error/");
  };

  machine = versions: {
    imports = [
      ./machine.nix
      nixosModules.default
      ../../examples/nixos/configuration.nix
    ];
    virtualisation.memorySize = 1536;
    systemd.services."acme-order-renew-example.com".environment.CLOUDFLARE_POLLING_INTERVAL = "1";
    virtualisation.writableStore = true;
    nix.settings.substituters = lib.mkForce [ ];
    nix.settings.extra-sandbox-paths = [ "${coreutils}" ]; # For `flake`.
    users.users.alice.extraGroups = [ "wheel" ];
    users.users.alice.password = "alice";
    services.openssh.settings.PermitRootLogin = "no";
    services.workerme.app = lib.mkOverride 90 ../../examples/hello;
    specialisation = versions;
  };

  noContext = path: builtins.unsafeDiscardStringContext "${path}";

  # Stands in for the user's flake, for nixos-rebuild to evaluate, copy, build and switch to. What it builds
  # are links to what the machines have: they can't build a system without the internet.
  flake =
    nodes: version:
    let
      link = name: target: ''
        derivation {
          name = "${name}";
          system = "x86_64-linux";
          builder = "/bin/sh";
          # Nix kills a builder that closes its output before it exits, as ln does. The shell doesn't.
          args = [ "-c" "${noContext coreutils}/bin/ln -s ${noContext target} $out; exit" ];
        }
      '';
      machine =
        name:
        let
          system = nodes.${name}.specialisation.${version}.configuration;
        in
        lib.optionalString (nodes.${name}.specialisation ? ${version}) ''
          nixosConfigurations.${name}.config = {
            services.workerd.url = "${system.services.workerd.url}";
            system.build.toplevel = ${link "nixos-system-${name}-${version}" system.system.build.toplevel};
            system.build.nixos-rebuild = ${link "nixos-rebuild" nixos-rebuild-ng};
          };
        '';
    in
    builtins.toFile "flake.nix" "{ outputs = _: { ${machine "private"} ${machine "public"} }; }";
in
callPackage ./scenarios.nix { }
  [
    "network"
    "services"
    "crash"
    "update"
    "broken"
    "failing"
    "capnp"
    "reboot"
  ]
  {
    name = "example-nixos";
    nodes = {
      store =
        { nodes, pkgs, ... }:
        {
          imports = [ ./store.nix ];
          virtualisation.memorySize = 2048;
          nix.settings.substituters = lib.mkForce [ ];
          nix.settings.extra-sandbox-paths = [ "${coreutils}" ]; # For `flake`.
          nix.settings.experimental-features = [
            "nix-command"
            "flakes"
          ];
          environment.systemPackages = [
            pkgs.expect
            nixos-rebuild-ng
          ];
          environment.etc = lib.mapAttrs' (version: _: {
            name = "flakes/${version}/flake.nix";
            value.source = flake nodes version;
          }) (versions // badVersions);
          programs.ssh.extraConfig = "User alice";
        };
      private = machine (versions // badVersions);
      public = machine (versions // { public.configuration.services.workerme.public = true; });
    };
    testScript = ''
      EXAMPLES = "${../../examples}"
      ${builtins.readFile ./common.py}
      ${builtins.readFile ./nixos.py}
    '';
  }
