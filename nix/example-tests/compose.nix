# examples/compose on two machines of a tailnet, deployed to from the store.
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
}:

let
  # Caddy and its plugin have the versions of the example.
  compose = builtins.readFile ../../examples/compose/compose.yml;
  plugin = builtins.head (builtins.match ".* --with ([^\n]+).*" compose);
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
  # Containers need to trust the store too.
  trust = "SSL_CERT_FILE=${
    runCommand "ca-bundle.crt" { } ''
      cat ${cacert}/etc/ssl/certs/ca-bundle.crt ${callPackage ./certificate.nix { }}/cert.pem > $out
    ''
  }";
  # What compose.yml builds from the stock images, which needs the internet.
  caddy-image =
    assert lib.hasInfix "FROM caddy:${caddy.version}\n" compose;
    dockerTools.buildLayeredImage {
      name = "workerme-caddy";
      tag = "latest";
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
  ddns-image = dockerTools.buildLayeredImage {
    name = "favonia/cloudflare-ddns";
    tag = "1";
    config = {
      Entrypoint = [ (lib.getExe cloudflare-ddns) ];
      User = "1000:1000";
      Env = [ trust ];
    };
  };
  images = [
    seal-image
    workerd-image
    caddy-image
    ddns-image
  ];
  machine =
    { pkgs, ... }:
    {
      imports = [ ./machine.nix ];
      virtualisation.docker.enable = true;
      networking.firewall.enable = false; # As on most distributions.
      virtualisation.memorySize = 2048;
      virtualisation.diskSize = 4096;
      environment.systemPackages = [ pkgs.rsync ];
      users.users.alice.extraGroups = [ "docker" ];
      systemd.services.example = {
        wantedBy = [ "multi-user.target" ];
        requires = [ "docker.service" ];
        after = [ "docker.service" ];
        unitConfig.ConditionPathExists = "!/home/alice/workerme";
        path = [ pkgs.docker ];
        script = ''
          ${lib.concatMapStrings (image: "docker load < ${image}\n") images}
          install -d -o alice /home/alice/workerme
          install -o alice ${../../examples}/{compose/compose.yml,.env.example} /home/alice/workerme/
        '';
        serviceConfig.Type = "oneshot";
        serviceConfig.RemainAfterExit = true;
      };
    };
in
testers.runNixOSTest {
  name = "example-compose";
  nodes = {
    store = ./store.nix;
    one = machine;
    two = machine;
  };
  testScript = ''
    EXAMPLES = "${../../examples}"
    CAPNP = "${./capnp}"
    ${builtins.readFile ./common.py}
    ${builtins.readFile ./compose.py}
  '';
}
