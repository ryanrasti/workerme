# Everything that a machine runs, with one set of options: workerd in a cluster, seal between it and the
# bucket, and HTTPS at your domain, which only your tailnet can reach. To change anything else, set the
# options of the services below, or copy this file and make it yours.
{ config, lib, ... }:

let
  inherit (lib) mkDefault mkOption types;
  cfg = config.services.workerme;
  inherit (cfg) domain host;
  inherit (config.services) seal workerd;
  inherit (config.networking) hostName;
in
{
  imports = [
    ../seal/module.nix
    ../workerd/module.nix
  ];

  options.services.workerme = {
    enable = lib.mkEnableOption "workerd in a cluster, with encrypted storage and HTTPS";
    domain = mkOption {
      type = types.str;
      example = "example.com";
      description = ''
        Your domain, a zone on Cloudflare. The certificate is for it and `*.<domain>`. Its name becomes
        public, in the logs of certificates.
      '';
    };
    host = mkOption {
      type = types.str;
      default = cfg.domain;
      defaultText = lib.literalExpression "config.services.workerme.domain";
      example = "app.example.com";
      description = ''
        Where the app is: the domain, or a name directly in it. In the second case the domain redirects
        there.
      '';
    };
    app = mkOption {
      type = types.path;
      example = lib.literalExpression "./app";
      description = "The app's folder, as for `services.workerd.app`.";
    };
    environmentFile = mkOption {
      type = types.path;
      default = "/etc/workerme.env";
      description = ''
        The settings and keys, as in examples/.env.example. Make it on the machine, with owner root and mode
        0600. A path of sops-nix or agenix works too.
      '';
    };
    ddns = mkOption {
      type = types.bool;
      default = false;
      description = ''
        Keeps the A records of the domain and `*.<domain>` at this machine's address, beside those of the
        other machines. Without this, add them yourself, as "DNS only", with each machine's address. A
        machine that leaves for good keeps its records: delete those with its name as the comment.
      '';
    };
    public = mkOption {
      type = types.bool;
      default = false;
      description = ''
        Opens port 443 to everyone, on one machine, not only to the private network. Your router must
        forward it. With `ddns`, the records then have the machine's public IPv4 address, which everyone can
        see. Visitors can't reach the private addresses of the other machines: turn off `ddns` on those, and
        delete the records that have their names as the comment.
        There is no hardening for this, and workerd isn't a hardened sandbox.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    services.seal = {
      enable = true;
      inherit (cfg) environmentFile; # Its AWS_ENDPOINT_URL is the store.
    };

    services.workerd = {
      enable = true;
      inherit (cfg) app environmentFile;
      endpoint = seal.url; # Not the store, or nothing would be encrypted.
    };

    services.caddy = {
      enable = true;
      # Whoever reaches its API can read the certificate's key: not every program here, as by default.
      globalConfig = "admin unix//run/caddy/admin.sock";
      virtualHosts = {
        ${host} = {
          useACMEHost = domain;
          # Requests wait while workerd restarts.
          extraConfig = ''
            reverse_proxy ${workerd.url} {
              lb_try_duration 15s
            }
          '';
        };
      }
      // lib.optionalAttrs (host != domain) {
        ${domain} = {
          useACMEHost = domain;
          extraConfig = "redir https://${host}{uri}";
        };
      };
    };

    systemd.services.caddy.serviceConfig = {
      RuntimeDirectory = "caddy";
      RuntimeDirectoryMode = "0700";
    };

    # The certificate takes no connections from outside: this proves through Cloudflare's DNS that the
    # domain is yours.
    security.acme = {
      acceptTerms = true; # Of Let's Encrypt.
      certs.${domain} = {
        extraDomainNames = [ "*.${domain}" ];
        dnsProvider = "cloudflare";
        environmentFile = "/run/cloudflare.env";
        inherit (config.services.caddy) group;
      };
    };

    # Points the domain, and every name in it, at each machine.
    services.cloudflare-ddns = lib.mkIf cfg.ddns {
      enable = true;
      domains = [
        domain
        "*.${domain}"
      ];
      provider.ipv4 = mkDefault (
        if cfg.public then "cloudflare.trace" else "local.iface:${workerd.clusterInterface}"
      );
      provider.ipv6 = mkDefault "none";
      # A machine changes only the records with its own name on them, and leaves those of the others.
      recordComment = hostName;
      credentialsFile = "/run/cloudflare.env";
    };
    systemd.services.cloudflare-ddns = lib.mkIf cfg.ddns {
      environment.MANAGED_RECORDS_COMMENT_REGEX = "^${hostName}$";
      serviceConfig.RestrictAddressFamilies = [ "AF_NETLINK" ]; # To read the interface's address.
    };

    # Only the token, for the updater and for the certificate: the other keys aren't for them.
    systemd.services.cloudflare-env = rec {
      requiredBy = [
        "acme-order-renew-${domain}.service"
      ]
      ++ lib.optional cfg.ddns "cloudflare-ddns.service";
      before = requiredBy;
      serviceConfig = {
        Type = "oneshot";
        EnvironmentFile = cfg.environmentFile;
        UMask = "0077";
      };
      # The certificate's program and the updater each have a name for it.
      script = ''
        token=''${CLOUDFLARE_DNS_API_TOKEN:?}
        printf '%s\n' "CLOUDFLARE_DNS_API_TOKEN=$token" "CLOUDFLARE_API_TOKEN=$token" > /run/cloudflare.env
      '';
    };

    services.tailscale.enable = mkDefault true;
    networking.firewall = {
      # Only there: workerd doesn't encrypt what the machines send each other.
      interfaces.${workerd.clusterInterface}.allowedTCPPorts = [
        443
        workerd.clusterPort
      ];
      allowedTCPPorts = lib.mkIf cfg.public [ 443 ];
    };
  };
}
