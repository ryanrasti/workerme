# Runs workerd's own cluster tests, with stock workerd, through seal.
# usage: run.sh <directory of this script> <workerd's directory of cluster tests>, in an empty directory
set -euo pipefail

cp -r --no-preserve=mode "$2" tests
cp "$1/seal.mjs" tests
patch --quiet tests/cluster-test.mjs "$1/cluster-test.patch"

# These look at the store behind seal's back.
skipped=(
  # The bytes that the store served.
  'a KV namespace is an object, seen from every node'
  'a node caches KV blobs on its disk'
  'nodes serving a wrangler project join a cluster with --cluster-addr'
  # A write's contents, to hold it.
  'a DO whose handoff outlasts its deadline moves once its stopping node left'
  # One node uses the store without seal.
  "a peer's request that waited for a handoff follows the DO to a slow new owner"
  "a peer's request that waited for a handoff is sent on when its caller retries too briefly"
)
skip=$(IFS='|'; echo "${skipped[*]}")

export WORKERD_BINARY WD_TEST_CONFIG=$PWD/tests/cluster-test.wd-test
WORKERD_BINARY=$(command -v workerd)
export NODE_CONFIG=$PWD/tests/cluster-node.wd-test
export DEPLOYMENT_CONFIG=$PWD/tests/cluster-deployment.wd-test
export BROKEN_NODE_CONFIG=$PWD/tests/cluster-broken-node.wd-test
export BROKEN_DEPLOYMENTS_CONFIG=$PWD/tests/cluster-broken-deployments.wd-test

shards=5
pids=()
for ((i = 0; i < shards; i++)); do
  CLUSTER_TESTS="^(?!cluster: (a cron|($skip)\$))" TEST_TOTAL_SHARDS=$shards TEST_SHARD_INDEX=$i \
    node tests/cluster-test.mjs > "$i.log" 2>&1 &
  pids+=($!)
done
CLUSTER_TESTS='^cluster: a cron' WD_TEST_CONFIG=$PWD/tests/cluster-cron.wd-test \
  node tests/cluster-test.mjs > cron.log 2>&1 &
pids+=($!)

failed=0
for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
# The logs have binary data.
if ((failed)); then
  for log in *.log; do grep -a -A 1000 '^✖ failing tests' "$log" || tail -n 20 "$log"; done
  exit 1
fi
echo "$(cat ./*.log | grep -ac '^✔ ') tests passed, ${#skipped[@]} skipped"
