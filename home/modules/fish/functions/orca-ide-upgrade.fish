function orca-ide-upgrade --description "Upgrade Orca and refresh its desktop cache"
    command nix run github:pbzweihander/orca-ide-nix#update
    or return $status
    command python3 -I -c '
import os, sys
from pathlib import Path
proc = Path("/proc")
unknown = not (proc / "self/exe").is_symlink()
for pid in proc.iterdir():
    try:
        if not pid.name.isdigit() or pid.stat().st_uid != os.geteuid(): continue
        try:
            exe = (pid / "exe").readlink().name.removesuffix(" (deleted)")
        except PermissionError:
            prior, unknown = unknown, True
            with (pid / "cmdline").open("rb") as f:
                name, end, _ = f.read(4096).partition(b"\0")
            unknown = prior or not end or not os.path.basename(name).strip() or b"orca" in name.lower()
            continue
        if exe not in ("orca-ide", "orca-runtime"): continue
        args = (pid / "cmdline").read_bytes().split(b"\0")[1:]
        if args[:2] != [b"--orca-internal-child", b"daemon-entry"]:
            if exe == "orca-runtime" or any(a.startswith(b"--type=") for a in args):
                continue
            entry = next((a for a in args if not a.startswith(b"-")), b"")
            if b"/app.asar.unpacked/" in entry and not entry.endswith(b"/daemon-entry.js"):
                continue
        print("경고: Orca IDE가 실행 중입니다. GUI와 데몬을 모두 완전히 종료한 뒤 다시 시작하세요.")
        break
    except (FileNotFoundError, ProcessLookupError): pass
    except OSError: unknown = True
else:
    if unknown: sys.exit(1)
    print("실행 중인 Orca IDE가 없습니다.")
' 2>/dev/null
    or echo "Orca IDE 실행 상태를 확인하지 못했습니다." >&2
    return 0
end
