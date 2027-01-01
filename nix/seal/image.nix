# The Docker image, for `docker load`.
{
  cacert,
  dockerTools,
  seal,
}:

dockerTools.buildLayeredImage {
  name = "ghcr.io/ryanrasti/workerme/seal";
  tag = "latest";
  config = {
    Entrypoint = [ "${seal}/bin/seal" ];
    User = "1000:1000";
    Env = [ "SSL_CERT_FILE=${cacert}/etc/ssl/certs/ca-bundle.crt" ];
  };
}
