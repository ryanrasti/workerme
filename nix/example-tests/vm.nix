# Makes the virtual machines boot fast, and keeps their clocks exact.
{ lib, pkgs, ... }:

{
  virtualisation.cores = 2;
  networking.useDHCP = false; # Only QEMU's own network has it, which leads nowhere.
  virtualisation.fileSystems."/".options = [ "barrier=0" ]; # Doesn't wait for the real disk.
  # That of the test driver's choice takes an exit to QEMU for each look at it.
  boot.kernelParams = lib.mkAfter [ "clocksource=kvm-clock" ];

  # A busy host makes the clock seconds late at boot, and workerd stops when it is 2 off the store's.
  boot.kernelModules = [ "ptp_kvm" ]; # The host's clock.
  systemd.services.clock = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = "${pkgs.linuxptp}/bin/phc2sys -s /dev/ptp0 -O 0 -l 5";
    serviceConfig.Restart = "on-failure";
  };
}
