# workerme

Self-hosting tools and examples for [workerd](https://github.com/cloudflare/workerd), Cloudflare's Workers
runtime, which clusters several nodes with only an S3-compatible bucket for state and coordination.

This repository adds:

- [`seal`](crates/seal/README.md): an S3 proxy between workerd and the bucket. It encrypts object
  contents, so the bucket sees only names, metadata, sizes and timing.
- [`examples/`](examples): complete examples for hosting clustered workerd with encrypted data and domain/DNS
  setup.

## Setup

You'll need:

1. an S3-compatible bucket (such as one on R2)
2. a domain for hosting (examples assume one on Cloudflare)
3. secure routes between nodes (examples assume Tailscale)

Fill in a copy of [`.env.example`](examples/.env.example), the same for every machine. Then, on each machine:

- **Docker Compose**: put it at `~/workerme/.env`. The machine needs `rsync`, and your user there must be able
  to use Docker. Recommended: a firewall that lets in only Tailscale. The example listens only on the Tailscale
  address, but Linux can still accept crafted packets for it from the local network.
- **NixOS**: put it at `/etc/workerme.env`, readable by root only. Start from
  [`examples/nixos`](examples/nixos), or add its `services.workerme` to your own configuration.

Each machine keeps its own DNS record for your domain. Only your Tailscale network can reach the app, unless
you turn on the example's option to make it public.

**Keep a copy of the seal key.** It is the only way to read data in the bucket. So, if you lose it, you will
lose your data.

## Deploying

From your own computer, which needs SSH access to the machines:

```sh
examples/compose/deploy.sh ./my-app machine-a machine-b    # Docker Compose
path/to/examples/nixos/deploy.sh machine-a machine-b       # NixOS, in the folder of your flake
```

The app is a wrangler project with `"no_bundle": true`, like [`examples/hello`](examples/hello). One in
TypeScript or with npm packages needs bundling first, which `compose.yml` and the NixOS option `app` explain.
[`examples/cloudflare-os`](examples/cloudflare-os) builds Cloudflare OS as such an app.

This updates one machine at a time and restarts its workerd, which hands its Durable Objects to the others.
If the app doesn't start on a machine, or its front page fails, the script stops there, and the rest keep the
old version. To roll back, deploy the old version again.
