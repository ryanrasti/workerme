{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "seal";
  inherit ((lib.importTOML ../../crates/seal/Cargo.toml).package) version;
  src = lib.fileset.toSource {
    root = ../../.;
    fileset = lib.fileset.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../crates
    ];
  };
  # nixpkgs' hook demands AWS-LC from the system, but its version is refused: build the bundled one.
  preBuild = "export AWS_LC_SYS_USE_SYSTEM=0";
  cargoLock.lockFile = ../../Cargo.lock;
  meta.mainProgram = "seal";
}
