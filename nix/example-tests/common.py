import json
import re

LOCAL = "http://127.0.0.1:8080"
HOST = "example.com"  # Where the app is.


def https():
    return f"--cacert /root/ca.pem https://{HOST}"


def visits(machine, url, greeting="Hello!"):
    """The count that examples/hello answers, once it does."""
    answer = machine.wait_until_succeeds(f"curl -sSf -m 20 {url}/")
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
    store.wait_for_open_port(8443)
    store.succeed("headscale users create test")
    key = store.succeed("headscale preauthkeys create --user 1 --reusable").strip()
    for number, machine in enumerate(machines, 1):
        machine.wait_for_unit("tailscaled.service")
        machine.succeed(f"tailscale up --login-server https://store:8443 --auth-key {key} {options}")
        assert machine.succeed("tailscale ip -4").strip() == f"100.64.0.{number}"


def wait_for_internet(*machines):
    for port in (53, 443, 7070, 8001, 15000):
        store.wait_for_open_port(port)
    root = store.wait_until_succeeds("curl -sSfk https://127.0.0.1:15000/roots/0")
    for machine in (store, *machines):
        machine.succeed(f"echo '{root}' > /root/ca.pem")


def cloudflare(method, path, body=None):
    data = f"-d '{json.dumps(body)}'" if body else ""
    command = f"curl -sSf -X {method} -H 'Authorization: Bearer cloudflare-token-0123456789abcdef0123456' {data} 'http://127.0.0.1:8001/{path}'"
    return json.loads(store.succeed(command))["result"]


def at(address):
    """The app over HTTPS, for curl, on that machine."""
    return f"--resolve {HOST}:443:{address} {https()}"


def lan_address(machine):
    return store.succeed(f"getent ahostsv4 {machine.name} | head -1 | cut -d' ' -f1").strip()


def reached(address, *ports):
    """Those of the ports that the store, which isn't in the tailnet, can connect to."""
    return [port for port in ports if store.execute(f"timeout 3 bash -c '</dev/tcp/{address}/{port}'")[0] == 0]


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
