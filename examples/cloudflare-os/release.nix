# Cloudflare OS's own release, and its frontend that signs in with a password.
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
  outputs = [
    "out"
    "testHelpers" # For test.nix.
  ];
  nativeBuildInputs = [
    nodejs_24
    pnpm_11
    pnpmConfigHook
  ];

  # A cache is no use here, and with it, tasks don't get pnpm's settings from the hook, and sometimes hang.
  postPatch = ''
    substituteInPlace package.json packages/gatekeeper-{context,scheduler}/package.json \
      --replace-fail '--cache build' '--no-cache build'
    substituteInPlace scripts/release/build-release.ts --replace-fail '"vp", "run",' '"vp", "run", "--no-cache",'
  '';
  env.CI_COMMIT_SHA = src.rev;
  buildPhase = ''
    runHook preBuild
    pnpm build
    # This frontend signs in with a password. The release's own is for Cloudflare Access.
    cp -r packages/workshop-frontend/dist assets
    node scripts/release/build-release.ts --release-id ${finalAttrs.version} --out release
    (
      cd packages/integration-tests/src
      echo 'export * from "./mock-model"; export * from "./rpc-client";' |
        ../../workshop-backend/node_modules/.bin/esbuild --bundle --platform=node --format=esm \
          --outfile=$testHelpers
    )
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir $out
    mv release/{manifest.json,modules} assets $out/
    runHook postInstall
  '';
  dontFixup = true;
})
