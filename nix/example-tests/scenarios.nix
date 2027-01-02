# Runs these functions of the test's script at the same time, each in virtual machines of its own. One alone
# is an attribute of the result: nix build .#checks.x86_64-linux.example-nixos.reboot
{
  lib,
  linkFarm,
  testers,
}:

names: test:
let
  inherit
    (testers.runNixOSTest {
      imports = [ test ];
      globalTimeout = 600;
    })
    config
    ;
  scenarios = lib.genAttrs names (
    scenario:
    config.rawTestDerivation.overrideAttrs {
      name = "${config.name}-${scenario}";
      inherit scenario;
    }
  );
in
linkFarm config.name scenarios // scenarios // { inherit (config) driver; }
