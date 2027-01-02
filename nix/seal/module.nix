# seal as a service. `url` is what to give an S3 client as its endpoint.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  inherit (lib) mkOption types;
  cfg = config.services.seal;
  address = import ../address.nix lib cfg.listenAddress cfg.port;
in
{
  options.services.seal = {
    enable = lib.mkEnableOption "seal, an S3 proxy that encrypts object contents";
    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = "seal";
      description = "The seal package.";
    };
    environmentFile = mkOption {
      type = types.path;
      example = "/etc/workerme.env";
      description = ''
        Sets AWS_ENDPOINT_URL, AWS_REGION, AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, all of the store
        itself, and SEAL_KEY_0. Clients sign with the same credentials.
      '';
    };
    listenAddress = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "The address to listen on.";
    };
    port = mkOption {
      type = types.port;
      default = 9000;
      description = "The port to listen on.";
    };
    url = mkOption {
      type = types.str;
      readOnly = true;
      default = "http://${address}";
      defaultText = "http://<listenAddress>:<port>";
      description = "The endpoint for clients.";
    };
  };

  config = lib.mkIf cfg.enable {
    # With this, from Linux 6.19, systemd-coredump logs the environment whatever LimitCORE is. Without, it
    # takes the machine's dumps as on older kernels.
    systemd.services.systemd-coredumpd.enable = false;

    systemd.services.seal = {
      description = "S3 proxy that encrypts object contents";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      startLimitIntervalSec = 0;
      environment.SEAL_LISTEN = address;
      serviceConfig = {
        ExecStart = lib.getExe cfg.package;
        # systemd reads it as root: seal's user needs no access to it.
        EnvironmentFile = cfg.environmentFile;
        Restart = "always";
        RestartSec = 2;

        LimitCORE = 1; # Not 0, with which systemd-coredump still logs the environment, and so the keys.
        DynamicUser = true;
        CapabilityBoundingSet = "";
        MemoryDenyWriteExecute = true;
        PrivateDevices = true;
        ProtectHome = true;
      };
    };
  };
}
