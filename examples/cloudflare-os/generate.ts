// Writes workerd's config for a release of Cloudflare OS, whose files are beside it in modules/ and
// assets/. usage: node generate.ts <release>/manifest.json <url> > config.capnp
//
// Browser rendering, Workers AI and version metadata exist only at Cloudflare, so they are left out.

import { readFileSync } from "node:fs";

// The parts of the manifest that are used.
interface Release {
  manifestVersion: number;
  workers: Record<string, Worker>;
}
interface Worker {
  kind: "backend" | "router" | "gatekeeper" | "internal";
  shortName?: string;
  mainModule: string;
  modules: { name: string; type: string; sha256: string }[];
  compatibilityDate: string;
  compatibilityFlags: string[];
  migrations: { tag: string; new_sqlite_classes?: string[] }[];
  bindings: { type: string; name: string; service?: string; entrypoint?: string }[];
  vars: Record<string, unknown>;
  // Binds the Worker to every gatekeeper.
  gatekeeperBindingExpansion?: { entrypoint?: string; propsByPackage: Record<string, object> };
  assetsConfig?: { not_found_handling: string; run_worker_first: string[] };
}

const [manifest, url] = process.argv.slice(2);
const release: Release = JSON.parse(
  readFileSync(manifest, "utf8").replaceAll("$PUBLIC_BASE_URL", new URL(url).origin),
);
if (release.manifestVersion !== 1) throw new Error(`unknown manifest version ${release.manifestVersion}`);
const workers = Object.entries(release.workers);

const str = (text: string) => JSON.stringify(text);
const json = (value: unknown) => str(JSON.stringify(value));
const list = (items: string[]) => `[${items.map((item) => `\n      ${item},`).join("")}\n    ]`;
const upper = (name: string) => name.toUpperCase().replaceAll("-", "_");

function service(name: string, entrypoint?: string, props?: object) {
  const parts = [`name = ${str(name)}`];
  if (entrypoint) parts.push(`entrypoint = ${str(entrypoint)}`);
  if (props) parts.push(`props = (json = ${json(props)})`);
  return `(${parts.join(", ")})`;
}

// The value of a binding, or undefined to leave it out.
function binding(worker: Worker, { type, name, service: target, entrypoint }: Worker["bindings"][number]) {
  switch (type) {
    case "kv_namespace":
      return `kvNamespace = ${service("kv", undefined, { namespace: name })}`;
    case "r2_bucket":
      return `r2Bucket = ${service("r2", undefined, { bucket: name })}`;
    case "service":
      return `service = ${service(target!.replace(/^\$WORKER_NAME\((.*)\)$/, "$1"), entrypoint)}`;
    case "assets":
      return `service = ${service("assets", "AssetWorker")}`;
    case "worker_loader":
      return "workerLoader = ()";
    case "secret_text": {
      const prefix = `${upper(worker.shortName!)}_`;
      const variable = name.startsWith(prefix) ? name : prefix + name;
      return `fromEnvironment = ${str(variable)}`; // null if it isn't set.
    }
    case "browser":
    case "ai":
    case "version_metadata":
      return undefined;
    default:
      throw new Error(`unknown type of binding: ${type}`);
  }
}

function workerService([name, worker]: [string, Worker]) {
  const bindings = worker.bindings.map((b) => [b.name, binding(worker, b)]);
  for (const [key, value] of Object.entries(worker.vars)) {
    bindings.push([key, typeof value === "string" ? `text = ${str(value)}` : `json = ${json(value)}`]);
  }
  if (worker.kind === "backend") bindings.push(["ADMINS", 'fromEnvironment = "ADMINS"']);
  if (worker.gatekeeperBindingExpansion) {
    const { entrypoint, propsByPackage } = worker.gatekeeperBindingExpansion;
    for (const [gatekeeper, { kind, shortName }] of workers) {
      if (kind !== "gatekeeper") continue;
      const value = `service = ${service(gatekeeper, entrypoint, propsByPackage[gatekeeper])}`;
      bindings.push([`GATEKEEPER_${upper(shortName!)}`, value]);
    }
  }

  const classes = worker.migrations.flatMap(({ tag, new_sqlite_classes = [], ...others }) => {
    if (Object.keys(others).length) throw new Error(`${name}: migration ${tag} has ${Object.keys(others)}`);
    return new_sqlite_classes;
  });
  const kinds: Record<string, string> = { esm: "esModule", text: "text", wasm: "wasm" };
  const modules = worker.modules.map(({ name, type, sha256 }) => {
    if (!kinds[type]) throw new Error(`unknown type of module: ${type}`);
    return `(name = ${str(name)}, ${kinds[type]} = embed ${str(`modules/${sha256}`)})`;
  });
  // The first is the main one.
  const main = worker.modules.findIndex((module) => module.name === worker.mainModule);
  modules.unshift(...modules.splice(main, 1));

  return `(name = ${str(name)}, worker = (
    compatibilityDate = ${str(worker.compatibilityDate)},
    compatibilityFlags = [${worker.compatibilityFlags.map(str).join(", ")}],
    modules = ${list(modules)},
    bindings = ${list(bindings.filter(([, value]) => value).map(([key, value]) => `(name = ${str(key!)}, ${value})`))},
    # An object's data belongs to its uniqueKey.
    durableObjectNamespaces = ${list(classes.map((c) => `(className = ${str(c)}, uniqueKey = ${str(`${name}-${c}`)}, enableSql = true)`))},
    durableObjectStorage = (localDisk = "do-storage"),
  ))`;
}

const [routerName, router] = workers.find(([, { kind }]) => kind === "router")!;
const assets = {
  ...router.assetsConfig,
  variants: undefined,
  // workerd's ETag is of a file's size and time. In the Nix store, all have the same time, so a browser would
  // keep the page of the last version. Those in assets/ have a hash of their contents in their names.
  headers: "/*\n  ! ETag\n/assets/*\n  Cache-Control: public, max-age=31536000, immutable\n",
};

console.log(`using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  # The proxy in front tells that the browser uses HTTPS.
  sockets = [(name = "http", address = "127.0.0.1:8080", service = "assets",
    http = (forwardedProtoHeader = "X-Forwarded-Proto"))],
  services = [
  (name = "do-storage", disk = (writable = true)),
  (name = "assets", assets = (path = "assets", userWorker = ${service(routerName)}, config = ${json(assets)})),
  # KV and R2 are workerd's own, and keep their contents in the cluster's bucket.
  (name = "kv", worker = (
    compatibilityDate = "2026-01-01",
    modules = [(name = "kv.js", bundled = "/workerd/kv.js")],
    bindings = [
      (name = "SHARD", durableObjectNamespace = "KVNamespace"),
      (name = "BLOBS", service = "kv-blobs"),
      (name = "BLOB_CACHE", service = "do-storage"),
      (name = "CLUSTERED", json = "true"),
    ],
    durableObjectNamespaces = [(className = "KVNamespace", uniqueKey = "kv", enableSql = true)],
    durableObjectStorage = (localDisk = "do-storage"),
  )),
  (name = "kv-blobs", bucket = (path = "kv")),
  (name = "r2", worker = (
    compatibilityDate = "2026-01-01",
    modules = [(name = "r2.js", bundled = "/workerd/r2.js")],
    bindings = [(name = "BLOBS", service = "r2-blobs")],
  )),
  (name = "r2-blobs", bucket = (path = "r2")),
  ${workers.map(workerService).join(",\n  ")},
  ],
);`);
