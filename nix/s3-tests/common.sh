# usage: start_seal <store port> <seal port>
start_seal() {
  SEAL_LISTEN=127.0.0.1:$2 AWS_ENDPOINT_URL=http://127.0.0.1:$1 AWS_REGION=us-east-1 \
    AWS_ACCESS_KEY_ID=client AWS_SECRET_ACCESS_KEY=client-secret \
    SEAL_KEY_0=$(printf '07%.0s' {1..32}) seal > seal.log 2>&1 &
}

# Waits until something listens. usage: listening <port>
listening() {
  for _ in {1..100}; do
    if (: < "/dev/tcp/127.0.0.1/$1") 2> /dev/null; then return; fi
    sleep 0.1
  done
  echo "nothing listens on port $1" >&2
  return 1
}

# Starts a versitygw store and seal in front of it, in the current directory. Its files are in
# store/, with their metadata beside them in meta/, as a build sandbox has no extended attributes.
# usage: start <store port> <seal port>
start() {
  mkdir store meta
  ROOT_ACCESS_KEY=client ROOT_SECRET_KEY=client-secret \
    versitygw --port "127.0.0.1:$1" posix --sidecar "$PWD/meta" "$PWD/store" > store.log 2>&1 &
  start_seal "$1" "$2"
  listening "$1"
  listening "$2"
}
