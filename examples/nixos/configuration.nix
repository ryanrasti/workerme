# Every machine: workerd, seal, HTTPS and Tailscale. Log in to Tailscale once, with `sudo tailscale up`.
{
  services.workerme = {
    enable = true;
    domain = "example.com"; # On Cloudflare.
    host = "app.example.com"; # Where the app is. Without this, it is at the domain itself.
    ddns = true; # Keeps the DNS records of the domain at the addresses of the machines.
    app = ./app; # Your app's folder, bundled already: such as a copy of examples/hello.
    environmentFile = "/etc/workerme.env"; # Make it on the machine, from examples/.env.example.
  };
}
