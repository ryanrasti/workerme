# The app on two nodes, used with a browser. Only what is in the build's sandbox can be reached.
{
  app,
  seal,
  workerd,
  cacert,
  chromium,
  curl,
  dejavu_fonts,
  fetchzip,
  makeFontsConf,
  nodejs_24,
  playwright-driver,
  runCommand,
  versitygw,
}:
let
  # A client for the app's API.
  capnweb = fetchzip {
    url = "https://registry.npmjs.org/capnweb/-/capnweb-0.13.1.tgz";
    hash = "sha256-tNTZV1JsGhH93QDpJaHrxNYh/7cHjJDM+a33n39qKHE=";
  };
in
runCommand "example-cloudflare-os"
  {
    nativeBuildInputs = [
      cacert # workerd won't start without CA certificates.
      chromium
      curl
      nodejs_24
      seal
      versitygw
      workerd
    ];
    FONTCONFIG_FILE = makeFontsConf { fontDirectories = [ dejavu_fonts ]; };
  }
  ''
    export HOME=$PWD
    cp ${./test.ts} test.ts
    ln -s ${capnweb} capnweb
    ln -s ${playwright-driver} playwright
    node test.ts ${app} $(command -v chromium)
    touch $out
  ''
