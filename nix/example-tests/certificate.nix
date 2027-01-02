# For the services on the internet that the store stands in for. The machines trust it.
{ openssl, runCommand }:

runCommand "certificate" { nativeBuildInputs = [ openssl ]; } ''
  mkdir $out
  names=DNS:store,DNS:acme-v02.api.letsencrypt.org,DNS:acme-staging-v02.api.letsencrypt.org
  names+=,DNS:api.cloudflare.com,DNS:www.cloudflare.com,DNS:connectivity.cloudflareclient.com
  openssl req -x509 -newkey rsa:2048 -nodes -days 36500 -subj /CN=store \
    -addext subjectAltName=$names -keyout $out/key.pem -out $out/cert.pem
''
