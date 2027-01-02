import os
import time

SETTINGS = {
    "DOMAIN": "example.com",
    "CLOUDFLARE_DNS_API_TOKEN": TOKEN,
    "AWS_ENDPOINT_URL": "http://store:7070",
    "AWS_ACCESS_KEY_ID": "id",
    "AWS_SECRET_ACCESS_KEY": "secret",
    "SEAL_KEY_0": "07" * 32,
    "WORKERD_CLUSTER_KEY": "08" * 32,
}
SERVICES = ["workerme-caddy-1", "workerme-cloudflare-ddns-1", "workerme-seal-1", "workerme-workerd-1"]


def alice(machine, command):
    return machine.succeed(f"cd /home/alice/workerme && sudo -u alice sh -c '{command}' < /dev/null 2>&1")


def configure(machine, *more, **settings):
    """Fills in .env, and adds the lines `more` to it."""
    machine.succeed("systemctl start example")  # Or waits for it.
    alice(machine, "cp .env.example .env")
    for name, value in (SETTINGS | settings).items():
        alice(machine, f"grep -q ^{name}= .env && sed -i \"s|^{name}=.*|{name}={value}|\" .env")
    # workerd reads the second before its AWS_ENDPOINT_URL.
    for line in ("AWS_ENDPOINT_URL_S3=http://store:7070", "SEAL_KEY_1=" + "09" * 32, *more):
        alice(machine, f"echo \"{line}\" >> .env")


def running(machine):
    return machine.succeed("docker ps --format '{{.Names}}' | sort").split()


def edit(change):
    """Makes /root/app the example with that change."""
    store.succeed(f"rm -rf /root/app && cp -r --no-preserve=mode {EXAMPLES}/hello /root/app")
    store.succeed(f"sed -i '{change}' /root/app/index.js")


def deploy(*machines, fails=False):
    names = " ".join(f"alice@{machine.name}" for machine in machines)
    run = store.fail if fails else store.succeed
    output = run(f"bash {EXAMPLES}/compose/deploy.sh /root/app {names} 2>&1")
    print(output)
    return output


def wait_for_records(*addresses):
    """Waits until the app's name has just these addresses."""
    while sorted(r["content"] for r in cloudflare("GET", f"zones/zone/dns_records?type=A&name={HOST}")) != sorted(addresses):
        time.sleep(0.1)


def listening(machine):
    """What listens other than on loopback, without what the machine has of its own."""
    lines = machine.succeed("ss -Hltnp").splitlines()
    return sorted({line.split()[3] for line in lines if re.search(r'"(seal|workerd|caddy|docker-proxy)"', line)})


def start(*machines):
    for machine in (store, *machines):
        machine.start()
    wait_for_internet(*machines)


def start_app(*machines):
    """The example on each machine of a tailnet, by hand, with an app that answers."""
    start(*machines)
    join_tailnet(*machines)
    for number, machine in enumerate(machines, 1):
        configure(machine, f"PRIVATE_IP=100.64.0.{number}")
        alice(machine, f"cp -r --no-preserve=mode {EXAMPLES}/hello app")
    for machine in machines:
        alice(machine, "docker compose up -d")
    for machine in machines:
        visits(machine, LOCAL)


def first():
    start(one, two)
    with subtest("without a private address, nothing starts"):
        edit("")
        configure(one)
        error = one.fail("cd /home/alice/workerme && docker compose up -d 2>&1")
        assert "deploy.sh adds it to .env" in error, error
        one.succeed("systemctl start tailscaled")
        wait(one, "ip link show tailscale0")
        assert "tailscale0 has no IPv4 address" in deploy(one, fails=True)
        configure(one, "PRIVATE_INTERFACE=missing")
        assert "missing has no IPv4 address" in deploy(one, fails=True)
        assert one.succeed("docker ps -aq") == ""

    join_tailnet(one, two)
    # As a user may have set it, to use Docker Compose without deploy.sh.
    private_ip = "PRIVATE_IP=100.64.0.1"

    with subtest("without the store's address, seal says so"):
        configure(one, private_ip, AWS_ENDPOINT_URL="")
        one.fail("cd /home/alice/workerme && docker compose run --rm seal > /tmp/seal 2>&1 < /dev/null")
        assert "AWS_ENDPOINT_URL" in one.succeed("cat /tmp/seal")

    with subtest("one machine"):
        configure(one, private_ip)
        alice(one, f"cp -r --no-preserve=mode {EXAMPLES}/hello app && docker compose up -d")
        assert visits(one, LOCAL) == 1
        assert running(one) == SERVICES
        assert visits(two, https()) == 2
        check_store()

    with subtest("only the tailnet reaches the app, and only this machine seal"):
        expected = ["100.64.0.1:443", "100.64.0.1:7000", "127.0.0.1:8080", "127.0.0.1:9000"]
        assert listening(one) == expected, listening(one)
        ports = (80, 443, 2019, 7000, 8080, 9000)
        assert reached(two, ["100.64.0.1"], *ports) == [[443, 7000]]
        assert reached(store, [lan_address(one)], *ports) == [[]]


def second():
    start(one, two)
    join_tailnet(one, two)
    configure(one, "PRIVATE_IP=100.64.0.1")
    alice(one, f"cp -r --no-preserve=mode {EXAMPLES}/hello app && docker compose up -d")
    assert visits(one, LOCAL) == 1
    with subtest("an update, with a new second machine, each with its own certificate"):
        edit("s/Hello!/Hello again!/")
        configure(two)
        deploy(one, two)
        assert running(two) == SERVICES
        count = visits(one, LOCAL, "Hello again!")
        assert count == 4, count  # The script made a visit on each.
        count = visits(one, at("100.64.0.2"), "Hello again!")
        assert visits(two, at("100.64.0.1"), "Hello again!") == count + 1
        certificates = {one.succeed(f"curl -sS -o /dev/null -w '%{{certs}}' {at(f'100.64.0.{n}')} | grep -m1 'Serial'") for n in (1, 2)}
        assert len(certificates) == 2, certificates
        # By hand, this now works, and has nothing to change.
        workerd = two.succeed("docker ps -q --no-trunc -f name=workerd")
        alice(two, "docker compose up -d")
        assert two.succeed("docker ps -q --no-trunc -f name=workerd") == workerd

    with subtest("the domain has an address for each machine, and works while one is away"):
        wait_for_records("100.64.0.1", "100.64.0.2")
        one.succeed("docker stop workerme-caddy-1")
        for _ in range(4):
            visits(two, https(), "Hello again!")
        one.succeed("docker start workerme-caddy-1")

    with subtest("a machine takes away only its own record"):
        alice(two, "echo IP4_PROVIDER=static.empty >> .env && docker compose up -d")
        wait_for_records("100.64.0.1")


def update():
    start_app(one, two)
    with subtest("an update while the app is in use"):
        visits(one, at("100.64.0.1"))
        visits(two, at("100.64.0.2"))
        before = visits(one, LOCAL)
        start_visits(one, at("100.64.0.1"))
        start_visits(two, at("100.64.0.2"))
        edit("s/Hello!/Hello again!/")
        deploy(one, two)
        answered = 0
        for machine in (one, two):
            answers, gap = stop_visits(machine, "update")
            answered += answers
            assert gap < 15
        after = visits(one, LOCAL, "Hello again!")
        assert after > before + answered, f"lost visits: {before} + {answered} > {after}"


def broken():
    start_app(one, two)
    visits(two, at("100.64.0.2"))
    for name, change in {
        "an app that doesn't start": '1a throw new Error("broken");',
        "an app that starts, and fails": "s/return new Response/throw new Error/",
    }.items():
        with subtest(f"{name} stops the deployment"):
            start_visits(two, at("100.64.0.2"))
            edit(change)
            assert "alice@two" not in deploy(one, two, fails=True)
            assert stop_visits(two, name)[1] < 15
            visits(two, LOCAL)

    with subtest("going back to the earlier version"):
        edit("")
        deploy(one)
        count = visits(one, LOCAL)
        assert visits(two, LOCAL) == count + 1


def variants():
    start_app(one)
    with subtest("a config.capnp, with a secret of the app, on another interface"):
        store.succeed(f"rm -rf /root/app && cp -r --no-preserve=mode {CAPNP} /root/app")
        serve = "SERVE=config.capnp --directory-path=do-storage=/data"
        private = ("PRIVATE_IP=100.64.0.9", "PRIVATE_INTERFACE=eth1")  # The first is out of date.
        configure(one, serve, "GREETING=secret", *private, WORKERD_CLUSTER_BUCKET="s3://my-bucket/other")
        deploy(one)
        assert one.succeed(f"curl -sSf {LOCAL}") == "secret 2"
        assert f"{lan_address(one)}:7000" in listening(one), listening(one)

    with subtest("the public variant"):
        configure(one, "HTTPS_IP=0.0.0.0", "IP4_PROVIDER=cloudflare.trace")
        edit("s/Hello!/Hello again!/")
        deploy(one)
        assert running(one) == SERVICES
        wait(store, f"host example.com | grep -F {lan_address(one)}")
        visits(store, https(), "Hello again!")
        assert reached(store, [lan_address(one)], 80, 443, 2019, 7000, 8080, 9000) == [[443]]

    with subtest("a change in .env, which seal reads too, lets workerd hand over first"):
        alice(one, "echo NEW=1 >> .env && docker compose up -d")
        visits(one, LOCAL, "Hello again!")
        one.fail("journalctl | grep -F 'publishing the drain failed'")

    with subtest("a front page that breaks off stops the deployment, and says so"):
        edit("s/return new Response.*/return new Response(new ReadableStream({ pull(c) { c.error(1); } }));/")
        assert "the app answers with curl error" in deploy(one, fails=True)

    with subtest("limits"):
        for program in ("seal", "workerd"):
            limits = one.succeed(f"cat /proc/$(pgrep -xo {program})/limits")
            assert re.search(r"Max core file size +1 +1 ", limits), limits
            assert re.search(r"Max open files +524288 +524288 ", limits), limits

    with subtest("secrets"):
        for key in ("SEAL_KEY_0=" + "07" * 32, "SEAL_KEY_1=" + "09" * 32):
            assert key in environment(one, "seal")
        assert one.succeed("stat -c %a /home/alice/workerme/.env") == "600\n"
        ours = environment(one, "workerd")
        assert "WORKERD_CLUSTER_KEY=" in ours
        assert "07" * 32 not in ours and "09" * 32 not in ours and TOKEN not in ours, ours


def reboot():
    start_app(one, two)
    with subtest("reboot, with the private address appearing late"):
        count = visits(two, LOCAL)
        for machine in (two, one):
            machine.execute("poweroff", check_output=False)
        for machine in (two, one):
            machine.wait_for_shutdown()
        two.start()
        one.start()
        for machine in (two, one):
            wait(machine, "docker inspect -f '{{.RestartCount}}' workerme-workerd-1 | grep -v '^0$'")
            machine.fail("ip address show | grep 100.64")
            machine.succeed("systemctl start tailscaled")
        assert visits(two, LOCAL) == count + 1
        assert visits(one, LOCAL) == count + 2
        assert visits(one, at("100.64.0.2")) == count + 3
        check_store()


def mixed():
    """A machine with this, and one with NixOS, where the app's name is one in the domain."""
    global HOST
    HOST = "app.example.com"
    start(one, nixos)
    join_tailnet(one, nixos)
    configure(one, DOMAIN=HOST)
    edit("")
    deploy(one)
    nixos.succeed(f"cat > /etc/workerme.env <<'END'\n{one.succeed('cat /home/alice/workerme/.env')}\nEND")
    nixos.succeed("systemctl restart --no-block seal workerd cloudflare-ddns acme-order-renew-example.com")
    with subtest("one Durable Object, from both"):
        count = visits(one, LOCAL)
        assert visits(nixos, LOCAL) == count + 1
        assert visits(nixos, at("100.64.0.1")) == count + 2
        assert visits(one, at("100.64.0.2")) == count + 3

    with subtest("the app's name has both addresses, and works while either is away"):
        wait_for_records("100.64.0.1", "100.64.0.2")
        for machine, stop, go in (
            (nixos, "systemctl stop caddy workerd", "systemctl start caddy workerd"),
            (one, "docker stop workerme-caddy-1 workerme-workerd-1", "docker start workerme-workerd-1 workerme-caddy-1"),
        ):
            count = visits(one, LOCAL)
            machine.succeed(stop)
            for visit in range(1, 5):
                assert visits(one, https()) == count + visit
            machine.succeed(go)
            visits(machine, LOCAL)


globals()[os.environ["scenario"]]()
