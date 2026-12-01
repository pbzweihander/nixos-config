from dataclasses import dataclass
from pathlib import Path
import logging
import os


@dataclass(frozen=True)
class Reading:
    free_gb: float
    busy: float


def read_gpu(root=Path("/sys/class/drm")):
    readings = []
    for device in sorted(root.glob("card[0-9]*/device")):
        try:
            total = int((device / "mem_info_vram_total").read_text())
            used = int((device / "mem_info_vram_used").read_text())
            busy = int((device / "gpu_busy_percent").read_text())
            if total > 0 and 0 <= used <= total and 0 <= busy <= 100:
                readings.append((total, Reading((total - used) / 1e9, busy)))
        except (OSError, ValueError):
            continue
    # On the target host this selects the discrete Radeon, not an integrated GPU.
    return max(readings, key=lambda pair: pair[0])[1] if readings else None


class ComputeProbe:
    def __init__(self, root=Path("/sys/class/kfd/kfd/proc"), proc=Path("/proc")):
        self.root = root
        self.proc = proc
        self.warned = False

    def _ours(self, pid):
        own = os.getpid()
        seen = set()
        while pid > 0 and pid not in seen:
            if pid == own:
                return True
            seen.add(pid)
            try:
                stat = (self.proc / str(pid) / "stat").read_bytes()
                pid = int(stat.rsplit(b")", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                return False
        return False

    def __call__(self):
        try:
            pids = [int(p.name) for p in self.root.iterdir() if p.name.isascii() and p.name.isdecimal() and int(p.name) > 0]
        except OSError:
            if not self.warned:
                logging.getLogger(__name__).warning(
                    "KFD process directory unavailable; using VRAM/busy policy")
                self.warned = True
            return {}
        if self.warned:
            logging.getLogger(__name__).info("KFD process directory available again")
            self.warned = False
        foreign = {}
        for pid in pids:
            if self._ours(pid):
                continue
            try:
                (self.root / str(pid)).stat()
            except (FileNotFoundError, NotADirectoryError):
                continue
            except OSError:
                foreign[pid] = "unknown"
                continue
            try:
                comm = (self.proc / str(pid) / "comm").read_bytes().decode("utf-8", "replace").strip()
            except OSError:
                comm = "unknown"
            foreign[pid] = comm
        return foreign


class TierPolicy:
    """Decide when the GPU tier may hold the card, and when it must let go.

    Loading requires enough VRAM and no foreign KFD compute context. Busy
    percent is not a loading gate: graphics-only desktop clients can keep it high.
    Foreign compute yields immediately; VRAM and sustained busy still protect
    graphics clients. Reclaim requires sixty seconds without compute contention.

    Reclaiming is patient and the first load is not: waiting a minute at login only
    buys an initial index on the CPU, which takes eleven minutes instead of nine
    seconds.
    """

    def __init__(self, disabled=False, started=False):
        self.disabled = disabled
        self.wants_gpu = False
        self.busy_since = None
        self.calm_since = None
        self.started = started
        self.reason = None

    def step(self, now, reading, idle, foreign_compute=False):
        if foreign_compute:
            self.started = True
            return self.reset("kfd")
        if self.disabled or reading is None:
            return self.reset("disabled" if self.disabled else "unavailable")
        if self.wants_gpu:
            self.calm_since = None
            if idle and reading.busy >= 50:
                if self.busy_since is None:
                    self.busy_since = now
            else:
                self.busy_since = None
            if reading.free_gb < 6 or (self.busy_since is not None and now - self.busy_since >= 5):
                return self.reset("vram" if reading.free_gb < 6 else "busy")
        else:
            self.busy_since = None
            if reading.free_gb >= 8:
                if self.calm_since is None:
                    self.calm_since = now
                # The first load happens as soon as the card has room; only a
                # reload after yielding waits out the settling period.
                if not self.started or now - self.calm_since >= 60:
                    self.wants_gpu = True
                    self.started = True
                    self.calm_since = None
                    return "load"
            else:
                self.calm_since = None
        return None

    def reset(self, reason="failure"):
        self.reason = reason
        # Yielding counts as having started: the next load is a reclaim and waits.
        self.started = self.started or self.wants_gpu
        action = "unload" if self.wants_gpu else None
        self.wants_gpu = False
        self.calm_since = self.busy_since = None
        return action
