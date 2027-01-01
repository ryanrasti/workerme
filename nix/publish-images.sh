# Pushes the image of seal, for both architectures under one tag. .github/workflows/images.yml runs this with
# the archives it has checked, and GitHub sets the variables.
# usage: publish-images.sh <directory of amd64.tar.gz and arm64.tar.gz>
set -euo pipefail

registry=${REGISTRY:-ghcr.io}
image=$registry/${GITHUB_REPOSITORY_OWNER,,}/workerme/seal # The registry wants lowercase.

if [[ $GITHUB_EVENT_NAME == push ]]; then
  tags=("${GITHUB_REF_NAME#v}" latest)
else
  tags=("sha-${GITHUB_SHA::12}")
fi

# Joins them on disk, as a copy sets the tag only once all of what it refers to is there.
local=ocidir://$(mktemp -d)
for arch in amd64 arm64; do
  regctl image import "$local:$arch" "$1/$arch.tar.gz"
done
regctl index create "$local:all" --ref "$local:amd64" --ref "$local:arm64"

regctl registry login "$registry" --user "$GITHUB_ACTOR" --pass-stdin <<< "$GITHUB_TOKEN"
for tag in "${tags[@]}"; do
  regctl image copy "$local:all" "$image:$tag"
done
