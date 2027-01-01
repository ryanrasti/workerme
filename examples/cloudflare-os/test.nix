# The app on two nodes, used with a browser. Only what is in the build's sandbox can be reached.
{
  app,
  seal,
  workerd,
  cloudflare-os-release,
  cacert,
  chromium,
  curl,
  dejavu_fonts,
  makeFontsConf,
  nodejs_24,
  playwright-driver,
  runCommand,
  versitygw,
}:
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
    cp ${./test.mjs} test.mjs
    ln -s ${cloudflare-os-release.testHelpers} helpers.mjs
    ln -s ${playwright-driver} playwright
    node test.mjs ${app} $(command -v chromium)
    touch $out
  ''
