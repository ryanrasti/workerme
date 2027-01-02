# examples/compose on two machines of a tailnet, deployed to from the store, or on one beside one with NixOS.
{
  lib,
  dockerTools,
  runCommand,
  testers,
  cacert,
  caddy,
  callPackage,
  cloudflare-ddns,
  seal-image,
  nixosModules,
}:

let
  # Caddy and its plugin have the versions of the example.
  compose = builtins.readFile ../../examples/compose/compose.yml;
  plugin = builtins.head (builtins.match ".* --with ([^\n]+).*" compose);
  caddy-tag = "${caddy.version}-${lib.last (lib.splitString "@v" plugin)}";
  # The official image, as the example has it.
  release = lib.importJSON ../workerd/release.json;
  workerd-image =
    assert lib.hasInfix "image: cloudflare/workerd:${release.version}\n" compose;
    dockerTools.pullImage (
      {
        imageName = "cloudflare/workerd";
        finalImageTag = release.version;
      }
      // release.image
    );
  # What a user gets is the image that is tested here.
  sealed =
    assert lib.hasInfix "image: ${seal-image.imageName}:${seal-image.imageTag}\n" compose;
    seal-image;
  # Containers need to trust the store too.
  trust = "SSL_CERT_FILE=${
    runCommand "ca-bundle.crt" { } ''
      cat ${cacert}/etc/ssl/certs/ca-bundle.crt ${callPackage ./certificate.nix { }}/cert.pem > $out
    ''
  }";
  # What compose.yml builds from the stock images, which needs the internet.
  caddy-image =
    assert lib.hasInfix "FROM caddy:${caddy.version}\n" compose;
    assert lib.hasInfix "image: workerme-caddy:${caddy-tag} " compose;
    dockerTools.buildLayeredImage {
      name = "workerme-caddy";
      tag = caddy-tag;
      config = {
        Cmd = [
          "${
            caddy.withPlugins {
              plugins = [ plugin ];
              hash = "sha256-QSiwKqKvSxhksWBF4/MlBOpyXba5xOQ2sRwA0R7399E=";
            }
          }/bin/caddy"
          "run"
          "--config"
          "/etc/caddy/Caddyfile"
        ];
        Env = [
          trust
          "XDG_DATA_HOME=/data"
        ];
      };
    };
  # What the stock image has.
  ddns-image =
    assert lib.hasInfix "image: favonia/cloudflare-ddns:${cloudflare-ddns.version}\n" compose;
    dockerTools.buildLayeredImage {
      name = "favonia/cloudflare-ddns";
      tag = cloudflare-ddns.version;
      config = {
        Entrypoint = [ (lib.getExe cloudflare-ddns) ];
        Env = [ trust ];
      };
    };
  images = [
    sealed
    workerd-image
    caddy-image
    ddns-image
  ];
  # Docker's disk with the images, so that no machine spends its time on loading them.
  docker-disk =
    (testers.runNixOSTest {
      name = "docker-disk";
      nodes.machine = {
        imports = [ ./vm.nix ];
        virtualisation.docker.enable = true;
        virtualisation.emptyDiskImages = [ 4096 ];
        virtualisation.fileSystems."/var/lib/docker" = {
          device = "/dev/vdb";
          fsType = "ext4";
          autoFormat = true;
        };
      };
      testScript = ''
        for image in "${toString images}".split():
            machine.succeed(f"docker load -i {image}")
        machine.shutdown()
        (machine.state_dir / "empty0.qcow2").copy(driver.out_dir / "disk.qcow2")
      '';
    })
    + "/disk.qcow2";
  machine =
    { config, pkgs, ... }:
    let
      qemu-img = "${config.virtualisation.qemu.package}/bin/qemu-img";
    in
    {
      imports = [ ./machine.nix ];
      virtualisation.docker.enable = true;
      networking.firewall.enable = false; # As on most distributions.
      virtualisation.memorySize = 2048;
      virtualisation.qemu.drives = [
        {
          # Of its own, above that one, and the same after a reboot.
          file = "$([ -e docker.qcow2 ] || ${qemu-img} create -q -f qcow2 -F qcow2 -b ${docker-disk} docker.qcow2; echo docker.qcow2)";
          deviceExtraOpts.serial = "docker";
        }
      ];
      virtualisation.fileSystems."/var/lib/docker" = {
        device = "/dev/disk/by-id/virtio-docker";
        fsType = "ext4";
        options = [ "barrier=0" ];
      };
      environment.systemPackages = [ pkgs.rsync ];
      users.users.alice.extraGroups = [ "docker" ];
      systemd.services.example = {
        wantedBy = [ "multi-user.target" ];
        unitConfig.ConditionPathExists = "!/home/alice/workerme";
        script = ''
          install -d -o alice /home/alice/workerme
          install -o alice ${../../examples}/{compose/compose.yml,.env.example} /home/alice/workerme/
        '';
        serviceConfig.Type = "oneshot";
        serviceConfig.RemainAfterExit = true;
      };
    };
in
callPackage ./scenarios.nix { }
  [
    "first"
    "second"
    "update"
    "broken"
    "variants"
    "reboot"
    "mixed"
  ]
  {
    name = "example-compose";
    nodes = {
      store = ./store.nix;
      one = machine;
      two = machine;
      nixos = {
        imports = [
          ./machine.nix
          nixosModules.default
          ../../examples/nixos/configuration.nix
        ];
        services.workerme.app = lib.mkForce ../../examples/hello;
        systemd.services."acme-order-renew-example.com".environment.CLOUDFLARE_POLLING_INTERVAL = "1";
      };
    };
    testScript = ''
      EXAMPLES = "${../../examples}"
      CAPNP = "${./capnp}"
      ${builtins.readFile ./common.py}
      ${builtins.readFile ./compose.py}
    '';
  }
