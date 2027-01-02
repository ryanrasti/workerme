# The app's folder, for one address. Building the release takes minutes, and this only seconds.
{
  url,
  lib,
  cloudflare-os-release,
  runCommand,
  nodejs_24,
}:
runCommand "cloudflare-os" { nativeBuildInputs = [ nodejs_24 ]; } ''
  mkdir $out
  cp -r ${cloudflare-os-release}/{assets,modules} $out/
  node ${./generate.ts} ${cloudflare-os-release}/manifest.json ${lib.escapeShellArg url} > $out/config.capnp
''
