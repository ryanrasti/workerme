using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  sockets = [(name = "http", address = "127.0.0.1:1", http = (), service = "app")],
  services = [
    (name = "do-storage", disk = (writable = true)),
    (name = "app", worker = (
      compatibilityDate = "2026-12-01",
      modules = [(name = "index.js", esModule = embed "index.js")],
      bindings = [
        (name = "GREETING", fromEnvironment = "GREETING"),
        (name = "COUNTER", durableObjectNamespace = "Counter"),
      ],
      durableObjectNamespaces = [(className = "Counter", uniqueKey = "counter", enableSql = true)],
      durableObjectStorage = (localDisk = "do-storage"),
    )),
  ],
);
