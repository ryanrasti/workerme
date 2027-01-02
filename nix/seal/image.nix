# The Docker image, for `docker load`.
{
  cacert,
  dockerTools,
  seal,
}:

dockerTools.buildLayeredImage {
  name = "ghcr.io/ryanrasti/workerme/seal";
  tag = seal.version;
  config = {
    Entrypoint = [ "${seal}/bin/seal" ];
    User = "65530:65530"; # Of no one else on the machine, who could then read the keys.
    Env = [ "SSL_CERT_FILE=${cacert}/etc/ssl/certs/ca-bundle.crt" ];
  };
}
