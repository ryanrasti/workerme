#!/usr/bin/env bash
# Updates the app on one machine after the other. If it doesn't work on one, the rest keep the old version.
# usage: ./deploy.sh <app folder> <machine>...
# A machine is a name for SSH, and has your .env in ~/workerme. This sets PRIVATE_IP there, to the machine's
# first IPv4 address on PRIVATE_INTERFACE.
set -euo pipefail
: "${2:?usage: ./deploy.sh <app folder> <machine>...}"
app=$1
shift

# Runs on the machine. The old workerd keeps its folder, now old/, until it stops.
update='
  set -e
  cd workerme
  chmod 600 .env
  interface=$(sed -n s/^PRIVATE_INTERFACE=//p .env)
  interface=${interface:-tailscale0}
  ip=$(ip -4 -o address show dev "$interface" scope global | sed -n "s/.* inet \([0-9.]*\).*/\1/p;q")
  : "${ip:?$interface has no IPv4 address}"
  sed -i -e "1i PRIVATE_IP=$ip" -e "/^PRIVATE_IP=/d" .env
  mkdir -p app && rm -rf old && mv app old && mv new app
  docker compose up -d --force-recreate workerd
  docker compose up -d
  for _ in $(seq 60); do
    if curl -fs -m 2 "http://$ip:7000/ready"; then
      status=$(curl -s -m 20 -o /dev/null -w "%{http_code}" http://127.0.0.1:8080/) || status="with curl error $?"
      echo ": the app answers $status"
      case $status in [234]*) exit 0 ;; *) break ;; esac
    fi
    # An app that stops as it starts stays like that.
    [ "$(docker inspect -f "{{.RestartCount}}" "$(docker compose ps -aq workerd)")" -lt 5 ] || break
    sleep 1
  done
  docker compose logs --tail 20 workerd
  exit 1
'

for machine in "$@"; do
  echo "== $machine"
  rsync -a "$(dirname "$0")/compose.yml" "$machine:workerme/"
  # Files that are the same as in app/ take no copying. In the Nix store, all have one time, so this compares
  # their contents, and are read-only. workerd's user must be able to read them,
  # and so can everyone on the machine: no secrets that are only for development.
  rsync -ac --exclude=.git --exclude=".env*" --exclude=".dev.vars*" --chmod=u+w,a+rX --delete --link-dest=../app "$app/" "$machine:workerme/new/"
  ssh -n "$machine" "$update"
done
