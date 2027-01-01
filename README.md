# workerme

Self-hosting [workerd](https://github.com/cloudflare/workerd), Cloudflare's Workers runtime, on several
machines that serve as one. They share nothing but an S3 bucket, where workerd keeps its state. This
repository adds:

- [`seal`](crates/seal/README.md): an S3 proxy between workerd and the bucket. It encrypts object
  contents, so the bucket sees only names, metadata, sizes and timing.
- [`examples/`](examples): a complete setup, for Docker Compose and for NixOS.

## Setup

You'll need:

1. an S3-compatible bucket (such as one on R2)
2. a domain for hosting (examples assume one on Cloudflare)
3. secure routes between nodes (examples assume Tailscale)

Fill in a copy of [`.env.example`](examples/.env.example), the same for every machine. Then, on each machine:

- **Docker Compose**: put it at `~/workerme/.env`. Give your domain an A record, "DNS only", for each
  machine's Tailscale address.
- **NixOS**: put it at `/etc/workerme.env`, readable by root only. Start from
  [`examples/nixos`](examples/nixos), or add its `services.workerme` to your own configuration. It adds the DNS
  records itself.

Only your Tailscale network can reach the app, unless you turn on the example's option to make it public.

**Keep a copy of the seal key.** Without it, nobody can read what is in the bucket, including you.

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
