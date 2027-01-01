# Cloudflare OS

[Cloudflare OS](https://github.com/cloudflare/cloudflare-os) on your own machines, one or several. It is an
app for the [Docker Compose](../compose) or the [NixOS](../nixos) example, so first follow
[their setup](../../README.md#setup), with the domain you want for it.

Nix builds it, from the version in this repository's `flake.lock`. The first build takes a few minutes. The
address is where you will open it, and where integrations send you back to.

## NixOS

In your `flake.nix`, add this to `modules`, and remove the line `app = ./app;` from `configuration.nix`:

```nix
{ services.workerme.app = workerme.lib.cloudflareOs { url = "https://os.example.com"; }; }
```

## Docker Compose

Add this to `.env` on each machine:

```sh
SERVE=config.capnp --directory-path=do-storage=/data
```

Then build and deploy it, from the root of this repository:

```sh
nix build --impure --expr \
  '(builtins.getFlake "git+file://${toString ./.}").lib.cloudflareOs { url = "https://os.example.com"; }'
examples/compose/deploy.sh result machine-a machine-b
```

## The first account

1. Choose your username, and add it to the env file of each machine before the first start:
   `ADMINS='["you"]'`. It makes that account an admin.
2. Open the address and create the account at once. Until then, whoever can reach the address can take the
   name, and would be the admin.
3. In Admin, under Access, turn off "Allow new sign-ups".

## Settings

They are in the same env file, `.env` or `/etc/workerme.env`, and the same on every machine. Restart workerd
after a change: `docker compose up -d`, or `sudo systemctl restart workerd`.

- `ADMINS`: the usernames of the admins, as above.
- `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` and so on: an OAuth app for each integration you want. Without
  them, it can't connect accounts. `grep fromEnvironment` in the built `config.capnp` lists them.

## Before you rely on it

- **Keep it private**, as the examples are by default.
- **It runs code that AI wrote, and workerd isn't a hardened sandbox.** Code that breaks out reaches the
  credentials of your bucket and the key of your cluster. A virtual machine of its own is better.
- PDF export, Workers AI and receiving email need Cloudflare, and don't work here.
- On one machine, it is away while workerd restarts. With several, a machine that stops hands its documents
  to the others within 10 seconds. After a crash, that takes up to 25. Pages that were open may then have to
  be reloaded, which loses what was typed since.

## Updating

Run `nix flake update cloudflare-os` in this repository, build, and deploy. If pnpm then can't install the
dependencies, set `hash = "";` in `release.nix`, build again, and put in the hash that Nix prints.

## Test

`nix build .#checks.x86_64-linux.example-cloudflare-os` uses the app with a browser, on two nodes. It takes
about a minute. It edits a document through both, stops one and kills the other, deletes their disks, looks
for the text in the bucket, and has an agent run code.
