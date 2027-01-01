# Runs answers.sh against the Docker image of seal, on a machine of the image's architecture.
# usage: check-image.sh <archive of the image>
set -euo pipefail
tests=$(realpath "$(dirname "$0")/s3-tests")
image=$(docker load --quiet --input "$1" | sed -n 's/^Loaded image: //p')
export image

seal() { # What the tests start in the background, and kill: hence the exec.
  exec docker run --rm --pull never --platform "linux/$(uname -m)" --network host \
    --env SEAL_LISTEN --env SEAL_KEY_0 --env AWS_ENDPOINT_URL --env AWS_REGION \
    --env AWS_ACCESS_KEY_ID --env AWS_SECRET_ACCESS_KEY "$image"
}
export -f seal

cd "$(mktemp -d)"
bash "$tests/answers.sh" "$tests" || { cat seal.log; exit 1; }
