{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.workerme.url = "github:ryanrasti/workerme";

  outputs =
    { nixpkgs, workerme, ... }:
    {
      nixosConfigurations.machine-a = nixpkgs.lib.nixosSystem {
        modules = [
          workerme.nixosModules.default
          ./configuration.nix
          ./machine-a/configuration.nix # Yours, from its /etc/nixos: hardware, boot loader, users, SSH.
        ];
      };
    };
}
