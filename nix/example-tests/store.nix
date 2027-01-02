# The computer that the deploy scripts run on. It also stands in for the internet: R2, Tailscale's
# servers, Let's Encrypt, Cloudflare's API and the DNS.
{ config, pkgs, ... }:

let
  certificate = pkgs.callPackage ./certificate.nix { };
  tls = "tls ${certificate}/cert.pem ${certificate}/key.pem";
  sshKeys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  address = config.networking.primaryIPAddress;
  zone = "/run/zone/example.com";
  pebble = pkgs.writeText "pebble.json" (
    builtins.toJSON {
      pebble = {
        listenAddress = "127.0.0.1:14000";
        managementListenAddress = "127.0.0.1:15000";
        certificate = "${certificate}/cert.pem";
        privateKey = "${certificate}/key.pem";
        httpPort = 80;
        tlsPort = 443;
        # In seconds.
        retryAfter.authz = 1;
        retryAfter.order = 1;
      };
    }
  );
  service = service: { wantedBy = [ "multi-user.target" ]; } // service;
in
{
  imports = [ ./vm.nix ];
  networking.firewall.enable = false;
  systemd.services.store = service {
    environment = {
      ROOT_ACCESS_KEY = "id";
      ROOT_SECRET_KEY = "secret";
    };
    script = ''
      mkdir -p /srv/store/my-bucket /srv/meta
      exec ${pkgs.versitygw}/bin/versitygw --port :7070 --region auto posix --sidecar /srv/meta /srv/store
    '';
  };

  services.headscale = {
    enable = true;
    address = "0.0.0.0";
    port = 8443;
    settings = {
      server_url = "https://store:8443";
      tls_cert_path = "${certificate}/cert.pem";
      tls_key_path = "${certificate}/key.pem";
      derp.urls = [ ];
      derp.server = {
        enabled = true;
        region_id = 999;
        stun_listen_addr = "0.0.0.0:3478";
      };
      dns.magic_dns = false;
      dns.base_domain = "tailnet";
      dns.override_local_dns = true;
      dns.nameservers.global = [ address ];
      tuning.node_store_batch_timeout = "10ms";
      tuning.batch_change_delay = "10ms";
    };
  };

  systemd.services.pebble = service {
    environment.PEBBLE_VA_NOSLEEP = "1";
    serviceConfig.ExecStart = "${pkgs.pebble}/bin/pebble -config ${pebble} -dnsserver ${address}:53";
  };
  systemd.services.cloudflare = service {
    serviceConfig.RuntimeDirectory = "zone";
    serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${./cloudflare.py} ${address} ${zone}";
  };
  # Every name outside example.com is this machine.
  services.coredns = {
    enable = true;
    config = ''
      example.com {
        file ${zone} {
          reload 100ms
        }
      }
      . {
        template IN A {
          answer "{{ .Name }} 60 IN A ${address}"
        }
        template ANY ANY {
          rcode NOERROR
        }
      }
    '';
  };
  systemd.services.coredns.after = [ "cloudflare.service" ];
  networking.nameservers = [ address ];
  services.caddy = {
    enable = true;
    virtualHosts."https://acme-v02.api.letsencrypt.org" = {
      serverAliases = [ "https://acme-staging-v02.api.letsencrypt.org" ]; # Caddy retries there first.
      extraConfig = ''
        ${tls}
        rewrite /directory /dir
        reverse_proxy https://127.0.0.1:14000 {
          header_up Host {host}
          transport http {
            tls_insecure_skip_verify
          }
        }
      '';
    };
    virtualHosts."https://api.cloudflare.com" = {
      serverAliases = [
        "https://www.cloudflare.com"
        "https://connectivity.cloudflareclient.com"
      ];
      extraConfig = ''
        ${tls}
        respond /cdn-cgi/trace <<END
          h={host}
          ip={remote_host}
          END
        reverse_proxy 127.0.0.1:8001
      '';
    };
  };

  environment.systemPackages = [
    pkgs.dig.host
    pkgs.rsync
  ];
  environment.etc."ssh-key" = {
    source = sshKeys.snakeOilEd25519PrivateKey;
    mode = "0600";
  };
  programs.ssh.extraConfig = ''
    IdentityFile /etc/ssh-key
    StrictHostKeyChecking no
  '';
}
