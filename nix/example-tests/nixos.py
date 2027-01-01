import os
import time

HOST = "app.example.com"
TOKEN = "cloudflare-token-0123456789abcdef0123456"


def deploy(version, *machines, fails=False):
    """Deploys that version to the machines, as a user at a terminal."""
    store.succeed(f"rm -rf /root/flake && cp -rL /etc/flakes/{version} /root/flake")
    script = (
        f"set timeout 600; spawn bash {EXAMPLES}/nixos/deploy.sh {' '.join(machines)}; "
        'expect -re {password[^\\n]*: ?$} { send "alice\\r"; exp_continue } timeout { exit 99 } eof; '
        "exit [lindex [wait] 3]"
    )
    status, output = store.execute(f"cd /root/flake && expect -c '{script}' 2>&1")
    print(output)
    assert status == 1 or status == 4 if fails else status == 0, status
    return output


def process(machine, unit="workerd"):
    return machine.succeed(f"systemctl show -P MainPID {unit}").strip()


def records(machine):
    """The A records with the machine's name on them, by name and address, and their IDs."""
    found = cloudflare("GET", "zones/zone/dns_records?type=A")
    return {(r["name"], r["content"]): r["id"] for r in found if r["comment"] == machine.name}


def names(*addresses):
    return {(name, address) for name in ("example.com", "*.example.com") for address in addresses}


def update_records(machine, *addresses):
    """Has the updater look at once, rather than within 5 minutes, and waits for just these addresses."""
    machine.succeed("systemctl restart cloudflare-ddns")
    while records(machine).keys() != names(*addresses):
        time.sleep(0.1)


# What a user fills in, besides placeholders that the test's network makes real (store.nix).
SETTINGS = {
    "AWS_ENDPOINT_URL": "http://store:7070",
    "AWS_ACCESS_KEY_ID": "id",
    "AWS_SECRET_ACCESS_KEY": "secret",
    "SEAL_KEY_0": "07" * 32,
    "SEAL_KEY_1": "09" * 32,
    "WORKERD_CLUSTER_KEY": "08" * 32,
    "CLOUDFLARE_DNS_API_TOKEN": TOKEN,
    # Not in the example.
    "AWS_ENDPOINT_URL_S3": "http://store:7070",  # workerd reads it before the other one.
    "GREETING": "secret",
}


def write_settings(machine):
    machine.succeed(f"install -m 600 {EXAMPLES}/.env.example /etc/workerme.env")
    more = {}
    if machine is public:
        more["PRIVATE_IP"] = "100.64.0.9"  # Nothing reads it.
    for name, value in {**SETTINGS, **more}.items():
        machine.succeed(f"sed -i '/^{name}=/d' /etc/workerme.env && echo '{name}={value}' >> /etc/workerme.env")
    # A user has the file before the services: these two try only once.
    machine.succeed("systemctl start --no-block acme-order-renew-example.com cloudflare-ddns")


def start(*machines):
    """Up to where they only miss the tailnet."""
    for machine in (store, *machines):
        machine.start()
    wait_for_internet(*machines)
    for machine in machines:
        write_settings(machine)


def join(*machines):
    # The firewall of NixOS is then the only one.
    join_tailnet(*machines, options="--netfilter-mode=off")


def start_app(*machines):
    """Everything, with an app that answers."""
    start(*machines)
    join(*machines)
    for machine in machines:
        machine.succeed("systemctl start --no-block seal workerd")  # Rather than at their next try.
    for machine in machines:
        visits(machine, LOCAL)


def file_settings(machine):
    return machine.succeed("stat -c '%U %a %Y' /etc/workerme.env; sha256sum /etc/workerme.env")


def network():
    start(private, public)
    with subtest("the app starts once the machine is in the tailnet"):
        for machine in (public, private):
            machine.succeed("systemctl start tailscaled")
            wait(machine, "journalctl -u workerd | grep 'tailscale0 has no IPv4 address'")
            machine.fail("ss -Hltn | grep :7000")
        join(private, public)
        for machine in (public, private):
            wait(machine, "systemctl is-active workerd")

    with subtest("one Durable Object, from both machines, each with its own certificate"):
        assert visits(public, LOCAL) == 1
        assert visits(private, LOCAL) == 2
        assert visits(private, at("100.64.0.1")) == 3
        assert visits(private, at("100.64.0.2")) == 4
        check_store()

    with subtest("each machine keeps its own address in the DNS"):
        update_records(private, "100.64.0.1")
        update_records(public, "100.64.0.2")
        theirs = records(public)
        private.succeed("ip address add 100.64.0.9/32 dev tailscale0")
        update_records(private, "100.64.0.1", "100.64.0.9")
        private.succeed("ip address del 100.64.0.9/32 dev tailscale0")
        update_records(private, "100.64.0.1")
        assert records(public) == theirs
        for name in ("example.com", HOST):
            for address in ("100.64.0.1", "100.64.0.2"):
                wait(store, f"host {name} | grep -F {address}")
        assert visits(private, https()) == 5

    with subtest("a machine becomes public"):
        # As without `ddns`, which the option's description says to turn off on the others.
        private.succeed("systemctl stop cloudflare-ddns")
        for record in records(private).values():
            cloudflare("DELETE", f"zones/zone/dns_records/{record}")
        public.succeed("/run/current-system/specialisation/public/bin/switch-to-configuration test")
        update_records(public, lan_address(public))
        wait(store, f"host {HOST} | grep -F {lan_address(public)}")
        visits(store, https())

    with subtest("nobody else reaches anything"):
        ports = (80, 443, 2019, 7000, 8080, 9000)
        addresses = []
        for number, machine in enumerate((private, public), 1):
            store.succeed(f"ip route add 100.64.0.{number} via {lan_address(machine)}")
            addresses += [lan_address(machine), f"100.64.0.{number}"]
        assert reached(store, addresses, *ports) == [[], [], [443], [443]]
        assert reached(public, ["100.64.0.1"], *ports) == [[443, 7000]]
        public.succeed("curl -sS -m 3 http://100.64.0.1:7000/ready")


def services():
    start_app(private, public)
    with subtest("the domain redirects to the app, with a certificate for both"):
        answer = "curl -sS -o /dev/null -w '%{http_code} %{redirect_url}' --cacert /root/ca.pem"
        at_domain = "--resolve example.com:443:100.64.0.1 'https://example.com/a?b=c'"
        visits(private, at("100.64.0.1"))
        answer = private.succeed(f"{answer} {at_domain}")
        assert answer == f"302 https://{HOST}/a?b=c", answer
        certificate = private.succeed(f"curl -sS -o /dev/null -w '%{{certs}}' {at('100.64.0.1')}")
        assert "DNS:*.example.com" in certificate and "DNS:example.com" in certificate, certificate

    with subtest("a renewed certificate is served"):
        serial = f"curl -sS -o /dev/null -w '%{{certs}}' {at('100.64.0.1')} | grep -m1 'Serial'"
        old = private.succeed(serial).strip()
        # As if it were due.
        private.succeed("rm -r /var/lib/acme/.lego/example.com && systemctl restart acme-order-renew-example.com")
        wait(private, f"{serial} | grep -vF '{old}'")

    with subtest("workerd can't read seal's secrets, nor Cloudflare's token"):
        assert "SEAL_KEY_0=" + "07" * 32 in environment(public, "seal")
        ours = environment(public, "workerd")
        assert "SEAL_KEY_" not in ours and TOKEN not in ours, ours
        seal = public.succeed("pgrep -xo seal").strip()
        user = public.succeed("stat -c %u /proc/$(pgrep -xo workerd)").strip()
        for file in (f"/proc/{seal}/environ", "/etc/workerme.env", "/run/cloudflare.env"):
            error = public.fail(f"setpriv --reuid={user} --clear-groups cat {file} 2>&1")
            assert "Permission denied" in error, error

    with subtest("only Caddy's user reaches its API, and a reload still works"):
        socket = "/run/caddy/admin.sock"
        query = f"curl -sS -m 3 --unix-socket {socket} http://localhost/config/"
        public.fail("curl -sS -m 3 http://127.0.0.1:2019/config/")
        assert "Permission denied" in public.fail(f"setpriv --reuid={user} --clear-groups ls /run/caddy 2>&1")
        public.fail(f"setpriv --reuid={user} --clear-groups {query}")
        assert HOST in public.succeed(f"setpriv --reuid=caddy --clear-groups {query}")
        caddy = public.succeed("systemctl show -p MainPID --value caddy")
        public.succeed("systemctl reload caddy")
        assert public.succeed("systemctl show -p MainPID --value caddy") == caddy
        visits(public, at("100.64.0.2"))

    with subtest("workerd survives many open connections to its cluster port, and leaves no core"):
        # Ten at a time, and again after a while: workerd closes those without a request after 15 seconds.
        connect = "for _ in {1..150}; do exec {fd}<>/dev/tcp/100.64.0.2/7000; done; sleep 15"
        private.succeed(
            "systemd-run --unit=connections --setenv=PATH=$PATH -p Restart=always "
            f"bash -c 'for _ in {{1..10}}; do ({connect}) & done; wait'"
        )
        wait(public, "[ $(ss -Htn state established sport = :7000 | wc -l) -ge 1500 ]")
        public.succeed("curl -fsS -m 3 http://100.64.0.2:7000/ready")
        count = visits(public, LOCAL)
        private.succeed("systemctl stop connections")
        for program in ("seal", "workerd"):
            limits = public.succeed(f"cat /proc/$(pgrep -xo {program})/limits")
            assert re.search(r"Max core file size +1 +1 ", limits), limits

    with subtest("the DNS updater and the certificate get only the token"):
        token = f"CLOUDFLARE_DNS_API_TOKEN={TOKEN}\nCLOUDFLARE_API_TOKEN={TOKEN}\n"
        assert public.succeed("cat /run/cloudflare.env") == token
        assert public.succeed("stat -c '%U %a' /run/cloudflare.env") == "root 600\n"
        for unit in ("cloudflare-ddns", "acme-order-renew-example.com"):
            files = public.succeed(f"systemctl show -P EnvironmentFiles {unit}")
            assert files == "/run/cloudflare.env (ignore_errors=no)\n", files
        theirs = public.succeed(f"cat /proc/{process(public, 'cloudflare-ddns')}/environ")
        assert TOKEN in theirs and "07" * 32 not in theirs and "08" * 32 not in theirs

    with subtest("a machine that stops hands over its Durable Objects"):
        private.succeed("systemctl stop workerd")
        assert visits(public, LOCAL) == count + 1
        public.succeed("systemctl stop workerd")
        private.succeed("systemctl start workerd")
        assert visits(private, LOCAL) == count + 2
        public.succeed("systemctl start workerd")


def crash():
    start_app(public)
    count = visits(public, LOCAL)
    with subtest("a crash leaves no keys in the journal"):
        # workerd handles SIGABRT itself.
        for program in ("seal", "workerd"):
            old = public.succeed(f"systemctl show -P MainPID {program}").strip()
            public.succeed(f"kill -QUIT {old}")
            wait(public, f"journalctl -u {program} | grep -E 'status=3/QUIT'")
            wait(public, f"p=$(systemctl show -P MainPID {program}); [ $p != 0 ] && [ $p != {old} ]")
            wait(public, f"systemctl is-active {program}")
        assert visits(public, LOCAL) == count + 1
        public.succeed("journalctl --sync")
        for secret in ("07" * 32, "08" * 32, TOKEN):
            public.fail(f"journalctl -o export | grep -aF {secret}")


def update():
    start_app(private, public)
    settings = file_settings(private)
    with subtest("an update while the app is in use"):
        visits(private, at("100.64.0.1"))
        visits(public, at("100.64.0.2"))
        count = visits(private, LOCAL)
        start_visits(private, at("100.64.0.1"))
        start_visits(public, at("100.64.0.2"))
        deploy("updated", "private", "public")
        answered = 0
        for machine in (private, public):
            answers, gap = stop_visits(machine, "update")
            answered += answers
            assert gap < 15
        after = visits(public, LOCAL, "Hello again!")
        assert after > count + answered, f"lost visits: {count} + {answered} > {after}"
    assert file_settings(private) == settings


def stops(version):
    with subtest(f"a {version} app stops the deployment"):
        visits(public, at("100.64.0.2"))
        start_visits(public, at("100.64.0.2"))
        assert "== public" not in deploy(version, "private", "public", fails=True)
        assert stop_visits(public, version)[1] < 15
        visits(public, LOCAL)


def broken():
    start_app(private, public)
    stops("broken")
    with subtest("going back to the earlier version"):
        deploy("unrelated", "private", "public")
        count = visits(private, LOCAL)
        assert visits(public, LOCAL) == count + 1


def failing():
    start_app(private, public)
    with subtest("workerd restarts only for a change of its own"):
        before = process(private)
        deploy("unrelated", "private")
        assert process(private) == before

    stops("failing")


def capnp():
    start_app(private, public)
    with subtest("a config.capnp, with a secret of the app"):
        deploy("capnp", "private", "public")
        assert private.succeed(f"curl -sSf {LOCAL}") == "secret 3"


def reboot():
    start_app(private, public)
    with subtest("reboot"):
        settings = file_settings(public)
        count = visits(public, at("100.64.0.2"))
        public.shutdown()
        public.start()
        # tailscaled starts later than workerd.
        wait(public, "journalctl -b -u workerd | grep 'Device \"tailscale0\" does not exist'")
        public.succeed("systemctl start tailscaled")
        assert visits(public, at("100.64.0.2")) == count + 1
        assert public.succeed("ss -Hltn sport = :7000").split()[3] == "100.64.0.2:7000"
        assert settings.startswith("root 600 ")
        assert file_settings(public) == settings


globals()[os.environ["scenario"]]()
