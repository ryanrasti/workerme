#!/usr/bin/env bash
# Rebuilds one machine after the other. If the app doesn't work on one, the rest keep the old version.
# usage, in the folder of your flake: deploy.sh <machine>...
# A machine is a name in nixosConfigurations, and also for SSH, as a user who can use sudo there.
set -euo pipefail

for machine in "$@"; do
  echo "== $machine"
  # This fails if workerd doesn't become ready. The machine builds for itself, so it needn't trust this one.
  nixos-rebuild switch --flake ".#$machine" --build-host "$machine" --target-host "$machine" \
    --sudo --ask-sudo-password
  url=$(nix eval --raw ".#nixosConfigurations.$machine.config.services.workerd.url")
  status=$(ssh -n "$machine" "curl -s -m 20 -o /dev/null -w '%{http_code}' $url/" || true)
  echo "The app answers $status"
  [[ $status == [234]* ]]
done
