{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.cloudflare-os = {
    url = "github:cloudflare/cloudflare-os";
    flake = false;
  };

  outputs =
    {
      self,
      nixpkgs,
      cloudflare-os,
    }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      packages = self.packages.x86_64-linux;
      s3Test =
        name:
        pkgs.runCommand "s3-${name}" {
          nativeBuildInputs = [
            packages.seal
            pkgs.curl
            pkgs.python3
            pkgs.versitygw
          ];
        } "bash ${./nix/s3-tests}/${name}.sh ${./nix/s3-tests} && touch $out";
    in
    {
      packages.x86_64-linux = {
        seal = pkgs.callPackage ./nix/seal/package.nix { };
        seal-image = pkgs.callPackage ./nix/seal/image.nix { inherit (packages) seal; };
        workerd = pkgs.callPackage ./nix/workerd/package.nix { };
        cloudflare-os-release = pkgs.callPackage ./examples/cloudflare-os/release.nix {
          src = cloudflare-os;
        };
        update-workerd = pkgs.writeShellApplication {
          name = "update-workerd";
          runtimeInputs = with pkgs; [
            curl
            jq
            nix-prefetch-docker
            nix-prefetch-git
          ];
          text = builtins.readFile ./nix/workerd/update.sh;
        };
      };

      # For the published image.
      packages.aarch64-linux.seal-image =
        let
          arm = nixpkgs.legacyPackages.aarch64-linux;
        in
        arm.callPackage ./nix/seal/image.nix { seal = arm.callPackage ./nix/seal/package.nix { }; };

      # Cloudflare OS as an app, for the address where you will open it.
      lib.cloudflareOs =
        { url }:
        pkgs.callPackage ./examples/cloudflare-os/app.nix {
          inherit url;
          inherit (packages) cloudflare-os-release;
        };

      nixosModules = {
        default = self.nixosModules.workerme;
        workerme = ./nix/workerme/module.nix; # All of it, with the two below.
        seal = ./nix/seal/module.nix;
        workerd = ./nix/workerd/module.nix;
      };

      # `nix flake check` runs S3's own test suite and workerd's cluster tests through seal, Cloudflare OS
      # with a browser, and both examples in virtual machines.
      checks.x86_64-linux = {
        inherit (packages) seal workerd;
        s3-suite = s3Test "suite";
        s3-tamper = s3Test "tamper";
        s3-answers = s3Test "answers";
        workerd-cluster =
          pkgs.runCommand "workerd-cluster"
            {
              nativeBuildInputs = [
                packages.seal
                packages.workerd
                pkgs.cacert # workerd won't start without CA certificates.
                pkgs.glibc.bin # ldd
                pkgs.nodejs_24
              ];
            }
            ''
              bash ${./nix/cluster-tests}/run.sh ${./nix/cluster-tests} \
                ${pkgs.callPackage ./nix/workerd/cluster-tests.nix { }}
              touch $out
            '';
        example-cloudflare-os = pkgs.callPackage ./examples/cloudflare-os/test.nix {
          app = self.lib.cloudflareOs { url = "http://os.localhost"; };
          inherit (packages) seal workerd;
        };
        example-compose = pkgs.callPackage ./nix/example-tests/compose.nix {
          inherit (packages) seal-image;
          inherit (self) nixosModules;
        };
        example-nixos = pkgs.callPackage ./nix/example-tests/nixos.nix {
          inherit (self) nixosModules;
        };
        example-nixos-options = pkgs.callPackage ./nix/example-tests/nixos-options.nix {
          inherit nixpkgs;
          inherit (self) nixosModules;
        };
        example-nixos-flake = pkgs.callPackage ./nix/example-tests/nixos-flake.nix {
          inherit nixpkgs;
          workerme = self;
        };
      };

      devShells.x86_64-linux.default = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          clippy
          rustc
          rustfmt
        ];
      };
    };
}
