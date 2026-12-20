"""Host pressure readings and admission thresholds for heavy jobs (CL-775).

Reads Linux pressure stall information (/proc/pressure/io and memory) and
/proc/meminfo. A container on Nalgrove sees the host's files, so the same
readings work on the host and in agent containers.
"""

from pathlib import Path


class PressureError(RuntimeError):
    """A pressure or memory file is missing or malformed."""


def parse_pressure(text):
    """Return {"some": {"avg10": float, ...}, "full": {...}} from a PSI file."""
    lines = {}
    for line in text.splitlines():
        kind, *fields = line.split() or [""]
        if kind not in ("some", "full"):
            raise PressureError(f"unexpected pressure line {line!r}")
        values = {}
        for field in fields:
            name, _, value = field.partition("=")
            try:
                values[name] = float(value)
            except ValueError as error:
                raise PressureError(f"unexpected pressure field {field!r}") from error
        if not {"avg10", "avg60"} <= values.keys():
            raise PressureError(f"pressure line without avg10/avg60: {line!r}")
        lines[kind] = values
    if "some" not in lines:
        raise PressureError("pressure file has no 'some' line")
    return lines


def parse_meminfo(text):
    """Return MemAvailable and SwapFree in MiB from /proc/meminfo text."""
    fields = {}
    for line in text.splitlines():
        name, _, rest = line.partition(":")
        parts = rest.split()
        if parts and parts[0].isdigit():
            fields[name] = int(parts[0])
    missing = {"MemAvailable", "SwapFree", "SwapTotal"} - fields.keys()
    if missing:
        raise PressureError(f"meminfo lacks {', '.join(sorted(missing))}")
    return {
        "mem_available_mib": fields["MemAvailable"] // 1024,
        "swap_free_mib": fields["SwapFree"] // 1024,
        "swap_total_mib": fields["SwapTotal"] // 1024,
    }


def read_host(proc_root="/proc"):
    """Read io and memory pressure plus memory headroom from proc_root."""
    root = Path(proc_root)
    try:
        io = parse_pressure((root / "pressure/io").read_text())
        memory = parse_pressure((root / "pressure/memory").read_text())
        meminfo = parse_meminfo((root / "meminfo").read_text())
    except OSError as error:
        raise PressureError(f"cannot read host pressure: {error}") from error
    return {
        "io_some_avg10": io["some"]["avg10"],
        "io_some_avg60": io["some"]["avg60"],
        "memory_some_avg10": memory["some"]["avg10"],
        **meminfo,
    }


def blockers(budget, reading):
    """Return the thresholds that the reading exceeds (empty: admit)."""
    found = []
    for field in ("io_some_avg10", "io_some_avg60", "memory_some_avg10"):
        limit = float(budget[field + "_max"])
        if reading[field] > limit:
            found.append(f"{field.replace('_', ' ')} {reading[field]:.1f} % > {limit:g} %")
    for field in ("mem_available_mib", "swap_free_mib"):
        floor = int(budget[field.replace("_mib", "_min_mib")])
        if field == "swap_free_mib" and reading["swap_total_mib"] == 0:
            continue
        if reading[field] < floor:
            found.append(f"{field.replace('_mib', '').replace('_', ' ')} {reading[field]} MiB < {floor} MiB")
    return found


def describe(reading):
    """Return a one-line summary of a reading for logs and evidence."""
    return (
        f"io some avg10 {reading['io_some_avg10']:.1f} % avg60 {reading['io_some_avg60']:.1f} %, "
        f"memory some avg10 {reading['memory_some_avg10']:.1f} %, "
        f"available {reading['mem_available_mib']} MiB, swap free {reading['swap_free_mib']} MiB"
    )
