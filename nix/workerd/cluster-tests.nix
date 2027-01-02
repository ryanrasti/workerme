# workerd's own cluster tests, of the release that package.nix has.
{ lib, fetchgit }:

let
  release = lib.importJSON ./release.json;
in
fetchgit {
  url = "https://github.com/cloudflare/workerd.git";
  tag = "v${release.version}";
  rootDir = "src/workerd/server/tests/cluster"; # Downloads only this.
  hash = release.testsHash;
}
