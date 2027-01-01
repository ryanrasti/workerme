# examples/nixos, copied elsewhere and with what a user adds, evaluates to a whole system.
{
  lib,
  runCommand,
  writeText,
  nixpkgs,
  workerme,
}:

let
  machine = writeText "configuration.nix" ''
    {
      nixpkgs.hostPlatform = "x86_64-linux";
      boot.loader.grub.device = "nodev";
      fileSystems."/".device = "/dev/sda";
      fileSystems."/".fsType = "ext4";
      system.stateVersion = "${lib.trivial.release}";
    }
  '';
  folder = runCommand "example" { } ''
    cp -r --no-preserve=mode ${../../examples/nixos} $out
    cp -r ${../../examples/hello} $out/app
    install -D ${machine} $out/machine-a/configuration.nix
  '';
  outputs = (import "${folder}/flake.nix").outputs { inherit nixpkgs workerme; };
  inherit (outputs.nixosConfigurations.machine-a.config.system.build) toplevel;
in
runCommand "example-nixos-flake" { } ''
  echo ${builtins.unsafeDiscardStringContext toplevel.drvPath} > $out
''
