# Runs the tests of versitygw's S3 suite that supported.txt names, through seal.
# usage: suite.sh <directory of this script>, in an empty directory
set -euo pipefail
source "$1/common.sh"
shards=6

# Each shard has a store of its own, as the tests' buckets all have one name.
shard() {
  trap 'kill $(jobs -p) 2> /dev/null || true' EXIT
  mkdir "shard$1" && cd "shard$1"
  start $((7100 + $1)) $((7200 + $1))
  local test
  awk "NR % $shards == $1" "$here/supported.txt" | while read -r test; do
    find store meta -mindepth 1 -delete
    if ! timeout 60 versitygw test --access client --secret client-secret \
      --endpoint "http://127.0.0.1:$((7200 + $1))" "$test" > "$test.log" 2>&1 \
      || ! grep -q PASS "$test.log"; then
      echo "FAIL $test: $(grep FAIL "$test.log" | head -1)"
    fi
  done > failures
}

here=$1
pids=()
for ((i = 0; i < shards; i++)); do
  (shard "$i") &
  pids+=($!)
done
for pid in "${pids[@]}"; do wait "$pid"; done

cat shard*/failures
[[ $(cat shard*/failures | wc -l) == 0 ]]
echo "$(wc -l < "$here/supported.txt") tests passed"
