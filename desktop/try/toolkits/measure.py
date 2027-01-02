#!/usr/bin/env -S python3 -I
"""Throwaway: measure one test program in a nested niri on a hidden screen.

measure.py <name> full|memory -- <command...>
BUILDS holds env.sh (starts a program in the nested niri) and run.txt (the agent run)."""

import glob, json, os, re, signal, subprocess, sys, tempfile, time

BUILDS = "/mnt/scratch/builds/workspace-toolkits"
RUN = open(f"{BUILDS}/run.txt").readline().strip()
HANDLE = f"{RUN}-1"
CLOCK = (1253, 48)


def agent(*args):
    return subprocess.run(["workspace-agent", *args], capture_output=True, text=True).stdout


def revision():
    return str(next(w for w in json.loads(agent("windows", RUN)) if w["handle"] == HANDLE)["revision"])


def start(name, command, extra):
    log = f"{BUILDS}/logs/{name}.log"
    if os.path.exists(log):
        os.truncate(log, 0)
    env = ["env", *[f"{k}={v}" for k, v in extra.items()]]
    child = subprocess.Popen([f"{BUILDS}/env.sh", log, *env, *command])
    for _ in range(100):
        time.sleep(0.1)
        found = re.search(r"^pid=(\d+)", open(log, errors="replace").read() if os.path.exists(log) else "", re.M)
        if found:
            return child, int(found[1]), log
    raise SystemExit(f"{name} did not start: {open(log).read()}")


def stop(child, pid):
    os.kill(pid, signal.SIGTERM)
    child.wait(timeout=20)
    time.sleep(1)


def memory(pid):
    text = open(f"/proc/{pid}/smaps_rollup").read()
    kb = {m[1]: int(m[2]) for m in re.finditer(r"^(\w+):\s+(\d+) kB", text, re.M)}
    clients = {}
    for path in glob.glob(f"/proc/{pid}/fdinfo/*"):
        try:
            info = open(path).read()
        except OSError:
            continue
        client = re.search(r"drm-client-id:\s+(\d+)", info)
        if client:
            clients[client[1]] = sum(int(v) for v in re.findall(r"drm-memory-(?:vram|gtt):\s+(\d+)", info))
    return {
        "pss": kb["Pss"] / 1024,
        "private": (kb["Private_Clean"] + kb["Private_Dirty"]) / 1024,
        "gpu": sum(clients.values()) / 1024,
        "rss": kb["Rss"] / 1024,
        "swap": kb.get("Swap", 0) / 1024,
        "name": open(f"/proc/{pid}/comm").read().strip(),
    }


def usage(pid):
    ns = switches = 0
    for task in glob.glob(f"/proc/{pid}/task/*"):
        try:
            ns += int(open(f"{task}/schedstat").read().split()[0])
            switches += int(re.search(r"^voluntary_ctxt_switches:\s+(\d+)", open(f"{task}/status").read(), re.M)[1])
        except OSError:
            pass
    return ns / 1e6, switches


def values(log, key):
    return [float(v) for v in re.findall(rf"^{key}=([\d.]+)", open(log, errors="replace").read(), re.M)]


def median(v):
    return sorted(v)[len(v) // 2] if v else None


def click_clock():
    agent("click", RUN, HANDLE, revision(), str(CLOCK[0]), str(CLOCK[1]))


def animate(name, command, mode, out):
    child, pid, log = start(name, command, {"BENCH": mode})
    time.sleep(3)
    if mode == "scroll":
        click_clock()
        time.sleep(2)
    before, t = usage(pid)[0], time.time()
    frames, builds = len(values(log, "frame_us")), len(values(log, "drawn"))
    time.sleep(10)
    cpu, seconds = usage(pid)[0] - before, time.time() - t
    drawn = values(log, "frame_us")[frames:]
    # GPUI and iced only say that they built a frame, not how long drawing took.
    built = len(values(log, "drawn")) - builds
    out[f"{mode}_cpu_pct"] = cpu / seconds / 10
    out[f"{mode}_fps"] = (len(drawn) or built) / seconds
    out[f"{mode}_frame_us"] = median(drawn)
    out[f"{mode}_frame_p99_us"] = sorted(drawn)[int(len(drawn) * 0.99)] if drawn else None
    stop(child, pid)


def main():
    name, kind, command = sys.argv[1], sys.argv[2], sys.argv[4:]
    agent("move", RUN, HANDLE, revision(), "500", "600")
    out = {"load": os.getloadavg()[0]}
    # A first start, without the shader cache and the other caches of earlier starts.
    fresh = tempfile.mkdtemp(prefix="cold-", dir=f"{BUILDS}/home")
    child, pid, log = start(name, command, {"XDG_CACHE_HOME": fresh})
    time.sleep(8)
    first = values(log, "first_frame_ms")
    out["cold_start_ms"] = first[0] if first else None
    stop(child, pid)
    child, pid, log = start(name, command, {})
    time.sleep(30)
    m = memory(pid)
    out.update(start_ms=values(log, "first_frame_ms")[0] if values(log, "first_frame_ms") else None,
               pss=m["pss"], private=m["private"], gpu=m["gpu"],
               rss=m["rss"], swap=m["swap"], process=m["name"],
               threads=len(os.listdir(f"/proc/{pid}/task")))
    if kind == "full":
        cpu, switches = usage(pid)
        time.sleep(60)
        cpu2, switches2 = usage(pid)
        out.update(idle_cpu_ms=cpu2 - cpu, idle_wakeups=switches2 - switches)
    for _ in range(5):
        click_clock()
        time.sleep(0.8)
        agent("key", RUN, HANDLE, revision(), "Escape")
        time.sleep(0.6)
    agent("move", RUN, HANDLE, revision(), "500", "600")
    time.sleep(2)
    m = memory(pid)
    opened = values(log, "popup_ms")
    out.update(pss_after=m["pss"], private_after=m["private"], gpu_after=m["gpu"],
               popup_ms=median(opened), popup_first_ms=opened[0] if opened else None, popups=len(opened))
    stop(child, pid)
    child, pid, log = start(name, command, {"DOCK": "1"})
    time.sleep(15)
    m = memory(pid)
    out.update(dock_pss=m["pss"], dock_private=m["private"], dock_gpu=m["gpu"])
    stop(child, pid)
    if kind == "full":
        animate(name, command, "anim", out)
        animate(name, command, "scroll", out)
    print(json.dumps(out), flush=True)
    with open(f"{BUILDS}/results/{name}.jsonl", "a") as f:
        f.write(json.dumps(out) + "\n")


main()
