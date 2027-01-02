# Cloudflare OS's own release.
{
  src, # github:cloudflare/cloudflare-os
  stdenv,
  fetchPnpmDeps,
  nodejs_24,
  pnpm_11,
  pnpmConfigHook,
}:
stdenv.mkDerivation (finalAttrs: {
  pname = "cloudflare-os-release";
  version = src.shortRev;
  inherit src;

  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname src;
    pnpm = pnpm_11;
    fetcherVersion = 4;
    hash = "sha256-n5s5ORe+H4TISHi+doK4ISddPJDstPNfOQGiIW0m9T0=";
  };
  nativeBuildInputs = [
    nodejs_24
    pnpm_11
    pnpmConfigHook
  ];

  # The release's frontend is for Cloudflare Access: this one signs in with a password.
  # A cache is no use here, and with it, tasks don't get pnpm's settings from the hook, and sometimes hang.
  postPatch = ''
    substituteInPlace scripts/release/build-release.ts \
      --replace-fail 'VITE_CF_ACCESS_MODE: "true"' 'VITE_CF_ACCESS_MODE: "false"' \
      --replace-fail '"vp", "run",' '"vp", "run", "--no-cache",'
    substituteInPlace package.json packages/gatekeeper-{context,scheduler}/package.json \
      --replace-fail '--cache build' '--no-cache build'
  '';
  env.CI_COMMIT_SHA = src.rev;
  # The second command bundles the Workers, with what the first generates, and describes them in manifest.json.
  buildPhase = ''
    runHook preBuild
    pnpm build
    node scripts/release/build-release.ts --release-id ${finalAttrs.version} --out release
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir $out
    mv release/{manifest.json,modules} $out/
    mv packages/workshop-frontend/dist $out/assets
    runHook postInstall
  '';
  dontFixup = true;
})
