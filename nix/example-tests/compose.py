import os

SETTINGS = {
    "DOMAIN": "example.com",
    "CLOUDFLARE_DNS_API_TOKEN": "cloudflare-token-0123456789abcdef0123456",
    "AWS_ENDPOINT_URL": "http://store:7070",
    "AWS_ACCESS_KEY_ID": "id",
    "AWS_SECRET_ACCESS_KEY": "secret",
    "SEAL_KEY_0": "07" * 32,
    "WORKERD_CLUSTER_KEY": "08" * 32,
}
SERVICES = ["workerme-caddy-1", "workerme-firewall-1", "workerme-seal-1", "workerme-workerd-1"]


def alice(machine, command):
    return machine.succeed(f"cd /home/alice/workerme && sudo -u alice sh -c '{command}' < /dev/null 2>&1")


def configure(machine, *more, **settings):
    """Fills in .env, and adds the lines `more` to it."""
    machine.succeed("systemctl start example")  # Or waits for it.
    alice(machine, "cp .env.example .env")
    for name, value in (SETTINGS | settings).items():
        alice(machine, f"grep -q ^{name}= .env && sed -i \"s|^{name}=.*|{name}={value}|\" .env")
    # workerd reads the second before its AWS_ENDPOINT_URL.
    for line in ("AWS_ENDPOINT_URL_S3=http://store:7070", *more):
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


def point_domain(*addresses):
    """What the README says to do by hand: an A record for each machine."""
    for record in cloudflare("GET", "zones/zone/dns_records?type=A"):
        cloudflare("DELETE", f"zones/zone/dns_records/{record['id']}")
    for address in addresses:
        cloudflare("POST", "zones/zone/dns_records", {"type": "A", "name": "example.com", "content": address})


def listening(machine):
    """What listens other than on loopback, without what the machine has of its own."""
    lines = machine.succeed("ss -Hltnp").splitlines()
    return sorted({line.split()[3] for line in lines if re.search(r'"(seal|workerd|caddy|docker-proxy)"', line)})


def reached_by_neighbour(machine, address):
    """The ports that the store reaches at the machine's private address, which it sends to its public one."""
    store.succeed(f"ip route replace {address} via {lan_address(machine)}")
    [ports] = reached(store, [address], 80, 443, 2019, 7000, 8080, 9000)
    return ports


def answers_quic(machine, address):
    """Whether Caddy answers the machine over UDP, to a packet of an unknown version."""
    packet = "printf '\\xc0\\x0a\\x0a\\x0a\\x0a\\x08AAAAAAAA\\x08BBBBBBBB%01200d' 0 > /tmp/packet"
    send = f"exec 3<>/dev/udp/{address}/443; cat /tmp/packet >&3; timeout 2 head -c 1 <&3 | wc -c"
    return machine.succeed(f"bash -c \"{packet}; {send}\"").strip() == "1"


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
        point_domain("100.64.0.1")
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
        assert answers_quic(two, "100.64.0.1")
        assert reached(store, [lan_address(one)], *ports) == [[]]
        assert reached_by_neighbour(one, "100.64.0.1") == []
        assert not answers_quic(store, "100.64.0.1")

    with subtest("the firewall comes back after another program flushes it"):
        one.succeed("nft flush ruleset")
        one.succeed("timeout 10 sh -c 'until nft list table inet workerme; do sleep 0.1; done'")
        assert reached_by_neighbour(one, "100.64.0.1") == []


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
        point_domain("100.64.0.1", "100.64.0.2")
        one.succeed("docker stop workerme-caddy-1")
        for _ in range(4):
            visits(two, https(), "Hello again!")
        one.succeed("docker start workerme-caddy-1")
        point_domain("100.64.0.1")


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
        assert reached(store, [lan_address(one)], 443, 7000) == [[443, 7000]]

    with subtest("the public variant"):
        configure(one, "HTTPS_IP=0.0.0.0", "COMPOSE_PROFILES=public")
        edit("s/Hello!/Hello again!/")
        deploy(one)
        assert running(one) == sorted([*SERVICES, "workerme-cloudflare-ddns-1"])
        wait(store, f"host example.com | grep -F {lan_address(one)}")
        visits(store, https(), "Hello again!")
        assert reached(store, [lan_address(one)], 80, 443, 2019, 7000, 8080, 9000) == [[443]]
        assert reached_by_neighbour(one, "100.64.0.1") == []

    with subtest("secrets"):
        assert "SEAL_KEY_0=" + "07" * 32 in environment(one, "seal")
        ours = environment(one, "workerd")
        assert "WORKERD_CLUSTER_KEY=" in ours
        assert "07" * 32 not in ours and "cloudflare-token-0123456789abcdef0123456" not in ours, ours

    with subtest("stopped, it leaves no firewall"):
        one.succeed("nft list table inet workerme")
        alice(one, "docker compose down")
        one.fail("nft list table inet workerme")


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
        assert [reached_by_neighbour(machine, f"100.64.0.{n}") for n, machine in ((1, one), (2, two))] == [[], []]
        check_store()


globals()[os.environ["scenario"]]()
