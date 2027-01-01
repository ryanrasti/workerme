# Usage, from the repository's root: nix run .#update-workerd [version]
# Moves to that workerd release, or the latest: its binary, its Docker image and its cluster tests.

file=nix/workerd/release.json
compose=examples/compose/compose.yml
version=${1:-}
version=${version#v}

# GitHub publishes each asset's SHA-256, so the binary isn't downloaded. A release can exist before its
# binaries do, hence the check for the one we use.
release=$(
  curl --fail --silent --show-error --location \
    "https://api.github.com/repos/cloudflare/workerd/releases/${version:+tags/v}${version:-latest}" |
    jq '{
      version: .tag_name | ltrimstr("v"),
      hash: (.assets | map(select(.name == "workerd-linux-64.gz"))[0].digest)
    } | if .hash then . else error("no digest") end'
)
version=$(jq --raw-output .version <<< "$release")

# Not every release has an image, and it can take days.
image=$(nix-prefetch-docker --quiet --json --image-name cloudflare/workerd --image-tag "$version" --arch amd64)

# As cluster-tests.nix fetches them.
tests=$(
  nix-prefetch-git --quiet --url https://github.com/cloudflare/workerd.git --rev "refs/tags/v$version" \
    --root-dir src/workerd/server/tests/cluster
)
release=$(
  jq --argjson image "$image" --argjson tests "$tests" \
    '.image = ($image | {imageDigest, hash}) | .testsHash = $tests.hash' <<< "$release"
)

# Changes nothing until all of it has succeeded.
printf '%s\n' "$release" > "$file"
sed -i "s|cloudflare/workerd:.*|cloudflare/workerd:$version|" "$compose"
echo "workerd $version. Now run: nix flake check"
