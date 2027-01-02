# Stock workerd as a node of a cluster. It does no hardening for a public-facing service.
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:

let
  inherit (lib) mkOption types;
  cfg = config.services.workerd;
  address = import ../address.nix lib cfg.listenAddress cfg.port;
  # Prints <address>:<port>, for the machine's first address on the interface.
  clusterAddress = pkgs.writeShellScript "workerd-cluster-address" ''
    interface=${lib.escapeShellArg cfg.clusterInterface}
    read -r _ _ _ ip _ < <(${pkgs.iproute2}/bin/ip -4 -o address show dev "$interface" scope global) ||
      { echo "$interface has no IPv4 address" >&2; exit 1; }
    echo "''${ip%/*}:${toString cfg.clusterPort}"
  '';
  serve =
    if builtins.pathExists "${cfg.app}/config.capnp" then
      "config.capnp --directory-path=do-storage=/var/lib/workerd"
    else
      ". --data-dir=/var/lib/workerd";
in
{
  options.services.workerd = {
    enable = lib.mkEnableOption "workerd, the runtime of Cloudflare Workers, as a node of a cluster";
    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = "workerd";
      description = "The workerd package.";
    };
    app = mkOption {
      type = types.path;
      example = lib.literalExpression "./my-app";
      description = ''
        The folder to run: a wrangler project with `"no_bundle": true`, or one with a `config.capnp`, whose
        socket must be named `http`, and the disk of its Durable Objects `do-storage`.
        A project in TypeScript or with npm packages needs bundling first: with `"main": "dist/index.js"`,
        and `src/index.ts` as the source, run this in it:
        `npx wrangler deploy src/index.ts --dry-run --bundle --outdir dist`
        A flake in Git sees the result only once Git tracks it.
      '';
    };
    listenAddress = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "The address to serve the app on, over HTTP.";
    };
    port = mkOption {
      type = types.port;
      default = 8080;
      description = "The port to serve the app on.";
    };
    url = mkOption {
      type = types.str;
      readOnly = true;
      default = "http://${address}";
      defaultText = "http://<listenAddress>:<port>";
      description = "The app, for a reverse proxy.";
    };
    clusterPort = mkOption {
      type = types.port;
      default = 7000;
      description = ''
        The port for the other machines, on `clusterInterface`. Its traffic isn't encrypted, so open it only
        on that interface, with `networking.firewall.interfaces`.
      '';
    };
    clusterInterface = mkOption {
      type = types.str;
      default = "tailscale0";
      description = ''
        The network interface of the private network between the machines. They reach this one at its first
        IPv4 address there, which is looked up whenever workerd starts.
      '';
    };
    endpoint = mkOption {
      type = types.nullOr types.str;
      example = lib.literalExpression "config.services.seal.url";
      description = ''
        The S3 endpoint of the bucket: seal, for its contents to be encrypted. It wins over that in
        `environmentFile`. With null, workerd uses the one in the file, and nothing encrypts.
      '';
    };
    environmentFile = mkOption {
      type = types.path;
      example = "/etc/workerme.env";
      description = ''
        Sets WORKERD_CLUSTER_BUCKET, WORKERD_CLUSTER_KEY, AWS_REGION, AWS_ACCESS_KEY_ID,
        AWS_SECRET_ACCESS_KEY, and the app's own secrets. It can be the same on every machine.
      '';
    };
    extraArgs = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "More arguments for `workerd serve`.";
    };
  };

  config = lib.mkIf cfg.enable {
    # With this, from Linux 6.19, systemd-coredump logs the environment whatever LimitCORE is. Without, it
    # takes the machine's dumps as on older kernels.
    systemd.services.systemd-coredumpd.enable = false;

    systemd.services.workerd = {
      description = "Runtime of Cloudflare Workers";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "seal.service"
      ];
      # The private address may appear late, and the store may be away.
      startLimitIntervalSec = 0;
      stopIfChanged = false; # An update stops it only once the new version is in place.
      serviceConfig = {
        WorkingDirectory = cfg.app;
        # A file wins over what systemd is told to set, so `env` sets the endpoint. workerd reads the first
        # of the two.
        ExecStart = lib.concatStringsSep " " [
          (lib.optionalString (cfg.endpoint != null) (
            "${pkgs.coreutils}/bin/env AWS_ENDPOINT_URL_S3=${cfg.endpoint} AWS_ENDPOINT_URL=${cfg.endpoint}"
          ))
          (pkgs.writeShellScript "workerd-serve" ''
            address=$(${clusterAddress}) || exit
            exec ${cfg.package}/bin/workerd serve ${serve} --experimental \
              --socket-addr="http=${address}" --cluster-addr="$address" "$@"
          '')
          (utils.escapeSystemdExecArgs cfg.extraArgs)
        ];
        # Started means ready, so a rebuild with an app that doesn't start fails.
        ExecStartPost = pkgs.writeShellScript "workerd-ready" ''
          until ${lib.getExe pkgs.curl} -fs "http://$(${clusterAddress} 2>/dev/null)/ready"; do
            kill -0 "$MAINPID" || exit 1
            sleep 1
          done
        '';
        # systemd reads it as root: workerd's user needs no access to it.
        EnvironmentFile = cfg.environmentFile;
        # The file can be the same as that of others.
        UnsetEnvironment = [
          "CLOUDFLARE_DNS_API_TOKEN"
          "CLOUDFLARE_API_TOKEN"
        ]
        ++ map (id: "SEAL_KEY_${toString id}") (lib.range 0 255); # All that seal can have.
        StateDirectory = "workerd";
        # Out of file descriptors, workerd hangs, and anyone who reaches the cluster port can open connections.
        LimitNOFILE = 524288;
        LimitCORE = 1; # Not 0, with which systemd-coredump still logs the environment, and so the keys.
        Restart = "always";
        RestartSec = 2;
        TimeoutStopSec = 30; # It hands its Durable Objects to the other machines.

        # A user of its own, so it can't read seal's key from its process.
        DynamicUser = true;
      };
    };
  };
}
