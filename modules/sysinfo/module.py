"""J.A.R.V.I.S. module: live device readings as chat context.

Protocol: JSON Lines over stdin/stdout (see docs/MODULES.md). Uses only the
Python standard library and reads /sys and /proc (read-only in the sandbox).
"""

import glob
import json
import os
import sys
import unicodedata

KEYWORDS = (
    "teplot", "horko", "prehri", "cpu", "procesor", "pamet", "ram", "bateri",
    "nabij", "vykon", "zatez", "pocitac", "notebook", "zarizeni", "system",
    "temperature", "memory", "battery", "charger", "load", "computer", "device",
)


def fold(text):
    """Lowercase and strip diacritics so Czech keywords match loosely."""
    decomposed = unicodedata.normalize("NFKD", text.lower())
    return "".join(c for c in decomposed if not unicodedata.combining(c))


def read(path):
    try:
        with open(path, encoding="utf-8") as handle:
            return handle.read().strip()
    except OSError:
        return None


def cpu_temperature():
    for hwmon in glob.glob("/sys/class/hwmon/hwmon*"):
        if read(os.path.join(hwmon, "name")) != "coretemp":
            continue
        for label_path in sorted(glob.glob(os.path.join(hwmon, "temp*_label"))):
            if (read(label_path) or "").startswith("Package"):
                value = read(label_path.replace("_label", "_input"))
                if value and value.isdigit():
                    return int(value) / 1000
    return None


def memory():
    fields = {}
    for line in (read("/proc/meminfo") or "").splitlines():
        name, _, rest = line.partition(":")
        parts = rest.split()
        if parts and parts[0].isdigit():
            fields[name] = int(parts[0]) / 1024
    if "MemTotal" in fields and "MemAvailable" in fields:
        return fields["MemTotal"], fields["MemAvailable"]
    return None


def power():
    ac, battery = None, None
    for supply in glob.glob("/sys/class/power_supply/*"):
        kind = read(os.path.join(supply, "type"))
        if kind == "Mains":
            ac = read(os.path.join(supply, "online")) == "1"
        elif kind == "Battery":
            capacity = read(os.path.join(supply, "capacity"))
            if capacity and capacity.isdigit():
                battery = int(capacity)
    return ac, battery


def readings():
    lines = []
    temperature = cpu_temperature()
    if temperature is not None:
        lines.append(f"CPU package temperature: {temperature:.0f} °C (critical at about 105 °C)")
    load = (read("/proc/loadavg") or "").split()
    if load:
        lines.append(f"Load average (1/5/15 min): {' / '.join(load[:3])} on {os.cpu_count()} logical CPUs")
    mem = memory()
    if mem:
        total, available = mem
        lines.append(f"Memory: {total - available:.0f} MiB used of {total:.0f} MiB ({available:.0f} MiB available)")
    ac, battery = power()
    if battery is not None:
        lines.append(f"Battery: {battery} %")
    if ac is not None:
        lines.append(f"Charger: {'connected' if ac else 'not connected'}")
    return lines


def handle(method, params):
    if method == "init":
        return {"ok": True}
    if method == "context":
        message = fold(params.get("message", ""))
        if not any(keyword in message for keyword in KEYWORDS):
            return {"reason": "not_relevant"}
        lines = readings()
        if not lines:
            return {"reason": "no_sensors"}
        return {
            "reason": "device_question",
            "section": {"title": "Live device readings (measured just now)", "body": "\n".join(lines)},
        }
    raise ValueError(f"unknown method {method!r}")


def send(message):
    sys.stdout.write(json.dumps(message, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main():
    for line in sys.stdin:
        if not line.strip():
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError as error:
            print(f"invalid request: {error}", file=sys.stderr)
            continue
        method = request.get("method")
        if method == "shutdown":
            return
        request_id = request.get("id")
        try:
            send({"id": request_id, "result": handle(method, request.get("params") or {})})
        except Exception as error:  # report, keep running
            send({"id": request_id, "error": str(error)})


if __name__ == "__main__":
    main()
