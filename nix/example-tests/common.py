import json
import re

LOCAL = "http://127.0.0.1:8080"
HOST = "example.com"  # Where the app is.
TOKEN = "cloudflare-token-0123456789abcdef0123456"


def https():
    return f"--cacert /root/ca.pem https://{HOST}"


def wait(machine, command):
    """Retries without the second in between that the test driver takes. The whole test has a time limit."""
    return machine.succeed(f"until {command}; do sleep 0.1; done")


def visits(machine, url, greeting="Hello!"):
    """The count that examples/hello answers, once it does."""
    answer = wait(machine, f"curl -sSf -m 20 {url}/")
    match = re.fullmatch(rf"{greeting} Visit (\d+) to /", answer.strip())
    assert match, answer
    return int(match[1])


def check_store():
    """Everything in the bucket is sealed: none of it has the app's code or data."""
    assert int(store.succeed("find /srv/store -type f | wc -l")) > 3
    store.fail("grep -raE 'DurableObject|Hello|visits|do-storage' /srv/store")


def environment(machine, program):
    pid = machine.succeed(f"pgrep -xo {program}").strip()
    return machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/environ")


def join_tailnet(*machines, options=""):
    """The addresses are 100.64.0.1 and so on, in this order."""
    for machine in machines:
        machine.succeed("systemctl start --no-block tailscaled")
    wait(store, "headscale users list")
    store.succeed("headscale users create test")
    key = store.succeed("headscale preauthkeys create --user 1 --reusable").strip()
    for number, machine in enumerate(machines, 1):
        machine.succeed("systemctl start tailscaled")
        machine.succeed(f"tailscale up --login-server https://store:8443 --auth-key {key} {options}")
        assert machine.succeed("tailscale ip -4").strip() == f"100.64.0.{number}"


def wait_for_internet(*machines):
    for port in (53, 443, 7070, 8001, 15000):
        wait(store, f"nc -z localhost {port}")
    root = store.succeed("curl -sSfk https://127.0.0.1:15000/roots/0")
    for machine in (store, *machines):
        machine.succeed(f"echo '{root}' > /root/ca.pem")
    for machine in machines:
        machine.succeed("systemctl start sshd")  # Or waits for it.


def cloudflare(method, path, body=None):
    data = f"-d '{json.dumps(body)}'" if body else ""
    command = f"curl -sSf -X {method} -H 'Authorization: Bearer {TOKEN}' {data} 'http://127.0.0.1:8001/{path}'"
    return json.loads(store.succeed(command))["result"]


def at(address):
    """The app over HTTPS, for curl, on that machine."""
    return f"--resolve {HOST}:443:{address} {https()}"


def lan_address(machine):
    return store.succeed(f"getent ahostsv4 {machine.name} | head -1 | cut -d' ' -f1").strip()


def reached(machine, addresses, *ports):
    """Those of the ports that the machine can connect to, for each address.

    A firewall doesn't answer, so this tries them all at once, for 2 seconds. That they don't answer only
    counts if SSH, which every machine has open, does in a quarter of that."""
    tries = [(address, port, 0.5 if port == 22 else 2) for address in addresses for port in (22, *ports)]
    command = " ".join(
        f"timeout {limit} bash -c '</dev/tcp/{address}/{port}' && echo {address} {port} &" for address, port, limit in tries
    )
    while True:
        found = machine.succeed(f"{command} wait").splitlines()
        if all(f"{address} 22" in found for address in addresses):
            return [[port for port in ports if f"{address} {port}" in found] for address in addresses]


def start_visits(machine, url):
    """Visits the app all the time, and writes down when it answered."""
    machine.succeed(
        "rm -f /tmp/visits; systemd-run --unit=visits --setenv=PATH=$PATH bash -c "
        f"'while :; do curl -fsS -m 30 {url}/ && date +%s.%N >> /tmp/visits; sleep 0.05; done'"
    )


def stop_visits(machine, during):
    """The number of answers, and the longest time without one."""
    machine.succeed("systemctl stop visits")
    times = [float(time) for time in machine.succeed("cat /tmp/visits; date +%s.%N").split()]
    failed = machine.succeed("journalctl -u visits --no-pager | grep -c 'curl: (' || true").strip()
    gap = max(after - before for before, after in zip(times, times[1:]))
    print(f"GAP {during}, on {machine.name}: {gap:.1f} s, {len(times) - 1} visits, {failed} errors so far")
    return len(times) - 1, gap
