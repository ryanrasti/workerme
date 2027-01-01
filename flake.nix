{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      arm = pkgs.pkgsCross.aarch64-multiplatform;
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
        seal-image-arm64 = arm.callPackage ./nix/seal/image.nix {
          seal = arm.callPackage ./nix/seal/package.nix { };
        };
        workerd = pkgs.callPackage ./nix/workerd/package.nix { };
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

      nixosModules = {
        default = self.nixosModules.workerme;
        workerme = ./nix/workerme/module.nix; # All of it, with the two below.
        seal = ./nix/seal/module.nix;
        workerd = ./nix/workerd/module.nix;
      };

      # `nix flake check` runs S3's own test suite and workerd's cluster tests through seal, and both
      # examples in virtual machines.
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
        example-compose = pkgs.callPackage ./nix/example-tests/compose.nix {
          inherit (packages) seal-image;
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
