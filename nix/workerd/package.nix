# Cloudflare's release binary of workerd: building it from source means building V8.
{
  lib,
  stdenvNoCC,
  fetchurl,
  autoPatchelfHook,
}:

let
  release = lib.importJSON ./release.json;
  # `workerd --version` prints the release's date: 1.20261227.1 is "workerd 2026-12-27".
  date = lib.concatStringsSep "-" (lib.match "1\\.(.{4})(.{2})(.{2})\\..*" release.version);
in
stdenvNoCC.mkDerivation {
  pname = "workerd";
  inherit (release) version;

  src = fetchurl {
    url = "https://github.com/cloudflare/workerd/releases/download/v${release.version}/workerd-linux-64.gz";
    inherit (release) hash;
  };

  # It links dynamically to glibc only.
  nativeBuildInputs = [ autoPatchelfHook ];

  dontUnpack = true;
  dontStrip = true; # Stock symbols, for readable crash traces.

  installPhase = ''
    runHook preInstall
    mkdir -p $out/bin
    gunzip -c $src > $out/bin/workerd
    chmod +x $out/bin/workerd
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    $out/bin/workerd --version | grep -x "workerd ${date}"
    runHook postInstallCheck
  '';

  meta = {
    description = "Cloudflare's JavaScript and WebAssembly server runtime";
    homepage = "https://github.com/cloudflare/workerd";
    license = lib.licenses.asl20;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    mainProgram = "workerd";
    platforms = [ "x86_64-linux" ];
  };
}
